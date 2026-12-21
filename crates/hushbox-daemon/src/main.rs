// Release builds on Windows are GUI-subsystem apps: no console window opens,
// and closing a terminal cannot kill the daemon. Logs go to daemon.log.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ipc;
mod jar;
mod mock;
mod notify;
mod poller;
mod slot;
mod tray;
mod viewer;

use hushbox_core::config::{AccountConfig, Config};
use hushbox_core::cookie::{CookieEntry, SecretString};
use hushbox_core::ipc::{IpcMessage, ViewerMode};
use hushbox_core::paths::AppPaths;
use poller::{build_http_client, fetch_http_feed, AccountRuntime, PollAction, PollState};
use slot::{SlotAction, SlotEvent, SlotState};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant as StdInstant};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tray::{AccountUi, SharedUiState, TrayCommand, TrayCommandSender, TrayHandle, UiState};

#[derive(Debug, Default)]
struct Args {
    mock: bool,
    mock_nocookies: bool,
    show: bool,
    show_account: Option<String>,
    grace_secs: Option<u64>,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--mock" => args.mock = true,
            "--mock-nocookies" => {
                args.mock = true;
                args.mock_nocookies = true;
            }
            "--show" => args.show = true,
            "--account" => {
                i += 1;
                args.show_account = raw.get(i).cloned();
            }
            "--grace-secs" => {
                i += 1;
                args.grace_secs = raw.get(i).and_then(|s| s.parse().ok());
            }
            "--help" | "-h" => {
                println!("usage: hushbox-daemon [--show] [--mock] [--grace-secs N]");
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    args
}

#[cfg(unix)]
fn harden_process() -> Result<(), String> {
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(format!(
                "prctl(PR_SET_DUMPABLE, 0) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0 {
            return Err(format!(
                "setrlimit(RLIMIT_CORE, 0) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut current = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        if libc::getrlimit(libc::RLIMIT_CORE, &mut current) != 0 {
            return Err(format!(
                "getrlimit(RLIMIT_CORE) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if current.rlim_cur != 0 || current.rlim_max != 0 {
            return Err("core dump limit did not stay at 0".into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn harden_process() -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode;
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn harden_process() -> Result<(), String> {
    Ok(())
}

async fn termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// A GUI-subsystem process started from Explorer or the Run key has no
/// stdout/stderr. Rust then drops `println!` output silently, so point both
/// handles at `<data dir>/daemon.log` (appended, rotated once past 1 MiB).
/// A handle the parent already gave us (console, pipe, file) is kept.
#[cfg(windows)]
fn redirect_missing_stdio_to_log() {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    // SAFETY: GetStdHandle has no preconditions.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if !out.is_null() && out != INVALID_HANDLE_VALUE {
        return;
    }
    let Ok(paths) = AppPaths::from_env() else {
        return;
    };
    if std::fs::create_dir_all(&paths.data_dir).is_err() {
        return;
    }
    let log = paths.data_dir.join("daemon.log");
    if std::fs::metadata(&log).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&log, paths.data_dir.join("daemon.log.old"));
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&log) else {
        return;
    };
    // The handle lives for the whole process; std reads the std handles on
    // every write, so later println!/eprintln! land in the file.
    let handle = file.into_raw_handle();
    // SAFETY: handle is a valid, open file handle that is never closed.
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, handle as _);
        SetStdHandle(STD_ERROR_HANDLE, handle as _);
    }
}

fn main() {
    #[cfg(windows)]
    redirect_missing_stdio_to_log();
    if let Err(e) = harden_process() {
        eprintln!("[daemon] process hardening failed: {e}");
        std::process::exit(1);
    }
    let args = parse_args();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = runtime.block_on(run(args)) {
        eprintln!("[daemon] fatal: {e}");
        std::process::exit(1);
    }
}

fn slot_event_label(ev: &SlotEvent) -> &'static str {
    match ev {
        SlotEvent::OpenRequest { .. } => "open_request",
        SlotEvent::FallbackNeeded { .. } => "fallback_needed",
        SlotEvent::Hello { .. } => "hello",
        SlotEvent::Hidden => "window_hidden",
        SlotEvent::Shown => "window_shown",
        SlotEvent::GraceExpired => "grace_expired",
        SlotEvent::ShutdownDeadline => "shutdown_deadline",
        SlotEvent::SpawnTimeout => "spawn_timeout",
        SlotEvent::FetchTimeout => "fetch_timeout",
        SlotEvent::FetchResultDelivered => "fetch_result",
        SlotEvent::Exited => "exited",
        SlotEvent::Quit => "quit",
    }
}

struct Daemon {
    paths: AppPaths,
    config: Config,
    accounts: Vec<AccountRuntime>,
    ui_state: SharedUiState,
    tray: Option<TrayHandle>,
    cmd_tx: TrayCommandSender,
    auth: ipc::AuthState,
    client: reqwest::Client,
    viewer: Option<viewer::ViewerProc>,
    slot: SlotState,
    grace_deadline: Option<Instant>,
    spawn_deadline: Option<Instant>,
    fetch_deadline: Option<Instant>,
    shutdown_deadline: Option<Instant>,
    pending_show_url: Option<String>,
    pending_fallback: Option<String>,
    pending_delete: Option<String>,
    _mock_server: Option<mock::MockFeedServer>,
    dirty: bool,
    quitting: bool,
}

async fn run(args: Args) -> Result<(), String> {
    let paths = AppPaths::from_env()?;
    paths.ensure_base_dirs()?;

    // Single instance: bind the socket/pipe first; if another daemon owns it,
    // send Show to it and exit. A Unix socket file is removed and rebound only
    // when connect() is refused (no listener); other probe errors abort.
    let listener = match ipc::bind_listener(&paths.socket_path, args.show_account.clone()).await? {
        ipc::BindResult::ExistingInstance => {
            println!("[daemon] existing_instance_show_sent");
            return Ok(());
        }
        ipc::BindResult::Listener(l) => l,
    };
    #[cfg(windows)]
    notify::register_app_id(&paths.data_dir);

    let (config, mock_server) = if args.mock {
        let server = mock::MockFeedServer::start(&["acct-mock1", "acct-mock2"])?;
        let config = Config {
            poll_secs: 2,
            grace_secs: args.grace_secs.unwrap_or(180),
            accounts: vec![
                AccountConfig {
                    id: "acct-mock1".into(),
                    name: "Mock One".into(),
                    poll_secs: Some(2),
                },
                AccountConfig {
                    id: "acct-mock2".into(),
                    name: "Mock Two".into(),
                    poll_secs: Some(2),
                },
            ],
        };
        (config, Some(server))
    } else {
        let mut cfg = Config::load(&paths.config_file)?;
        if let Some(g) = args.grace_secs {
            cfg.grace_secs = g;
        }
        (cfg, None)
    };

    let mut accounts: Vec<AccountRuntime> = Vec::new();
    for cfg in &config.accounts {
        paths.ensure_profile_dir(&cfg.id)?;
        let feed_url = match &mock_server {
            Some(server) => {
                let url = server.feed_url(&cfg.id);
                if !hushbox_core::service::is_loopback_http_url(&url) {
                    return Err("mock feed URL must be loopback http".into());
                }
                url
            }
            None => hushbox_core::service::FEED_URL.to_string(),
        };
        let mut rt = AccountRuntime::new(
            cfg.id.clone(),
            cfg.name.clone(),
            config.account_poll_secs(cfg),
            feed_url,
        );
        if mock_server.is_some() && !args.mock_nocookies {
            rt.jar.replace(vec![CookieEntry {
                name: "SID".into(),
                value: SecretString::new("mock-session-token".into()),
                domain: Some(".google.com".into()),
                path: Some("/".into()),
                secure: true,
                http_only: true,
                expires: None,
            }]);
        }
        accounts.push(rt);
    }

    let ui_state: SharedUiState = Arc::new(Mutex::new(UiState {
        accounts: accounts
            .iter()
            .map(|a| AccountUi {
                id: a.id.clone(),
                name: a.name.clone(),
                unread: 0,
                need_login: false,
                offline: false,
            })
            .collect(),
        status: "절전 중".into(),
        has_unread: false,
        pending_delete: None,
    }));
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let tray = match TrayHandle::spawn(ui_state.clone(), cmd_tx.clone()).await {
        Ok(handle) => {
            println!("[daemon] tray=ok");
            Some(handle)
        }
        Err(_) => {
            println!("[daemon] tray=unavailable");
            None
        }
    };

    let client = build_http_client()?;
    let auth = ipc::AuthState::default();
    let (ipc_tx, mut ipc_rx) = mpsc::unbounded_channel::<ipc::IpcEvent>();
    let auth_server = auth.clone();
    tokio::spawn(async move {
        if let Err(e) = ipc::run_server(listener, ipc_tx, auth_server).await {
            println!("[daemon] ipc_server_error={e}");
        }
    });

    let mut daemon = Daemon {
        paths,
        config,
        accounts,
        ui_state,
        tray,
        cmd_tx,
        auth,
        client,
        viewer: None,
        slot: SlotState::Idle,
        grace_deadline: None,
        spawn_deadline: None,
        fetch_deadline: None,
        shutdown_deadline: None,
        pending_show_url: None,
        pending_fallback: None,
        pending_delete: None,
        _mock_server: mock_server,
        dirty: true,
        quitting: false,
    };

    let _ = std::io::stdout().flush();
    println!(
        "[daemon] ready pid={} accounts={} poll_secs={} grace_secs={} mock={} mock_nocookies={}",
        std::process::id(),
        daemon.accounts.len(),
        daemon.config.poll_secs,
        daemon.config.grace_secs,
        args.mock,
        args.mock_nocookies
    );
    let _ = std::io::stdout().flush();

    if args.show {
        let target = args.show_account.clone().or_else(|| daemon.accounts.first().map(|a| a.id.clone()));
        if let Some(id) = target {
            if daemon.account_index(&id).is_some() {
                daemon
                    .dispatch_slot_event(SlotEvent::OpenRequest {
                        account_id: id,
                        url: None,
                    })
                    .await;
            }
        }
    }

    let tick_ms = 200;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(tick_ms)) => {
                daemon.tick().await;
            }
            Some(cmd) = cmd_rx.recv() => {
                daemon.handle_tray(cmd).await;
            }
            Some(ev) = ipc_rx.recv() => {
                daemon.handle_ipc(ev).await;
            }
            _ = termination_signal() => {
                daemon.request_quit().await;
            }
        }
        if daemon.quitting {
            break;
        }
    }

    daemon.shutdown_all().await;
    println!("[daemon] exit");
    let _ = std::io::stdout().flush();
    Ok(())
}

impl Daemon {
    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn account_index(&self, id: &str) -> Option<usize> {
        self.accounts.iter().position(|a| a.id == id)
    }

    async fn update_ui(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        {
            let Ok(mut ui) = self.ui_state.lock() else {
                return;
            };
            ui.accounts = self
                .accounts
                .iter()
                .map(|a| AccountUi {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    unread: a.unread,
                    need_login: a.state == PollState::NeedLogin,
                    offline: matches!(a.state, PollState::Offline { .. }),
                })
                .collect();
            ui.has_unread = self.accounts.iter().any(|a| a.unread > 0);
            ui.pending_delete = self.pending_delete.clone();
            ui.status = if self.accounts.iter().any(|a| a.state == PollState::NeedLogin) {
                "재로그인 필요".into()
            } else {
                match &self.slot {
                    SlotState::Idle => "절전 중".into(),
                    SlotState::Visible { .. } | SlotState::Grace { .. } => "열람 중".into(),
                    SlotState::Fetching { .. } => "메일 확인 중".into(),
                    SlotState::Spawning { .. } => "여는 중".into(),
                    SlotState::Stopping { .. } => "정리 중".into(),
                }
            };
        }
        if let Some(tray) = &self.tray {
            tray.refresh().await;
        }
    }

    fn sync_deadlines(&mut self, now: Instant) {
        match &self.slot {
            SlotState::Spawning { .. } => {
                if self.spawn_deadline.is_none() {
                    self.spawn_deadline =
                        Some(now + Duration::from_millis(slot::SPAWN_TIMEOUT_MS));
                }
                self.fetch_deadline = None;
                self.grace_deadline = None;
                self.shutdown_deadline = None;
            }
            SlotState::Fetching { .. } => {
                if self.fetch_deadline.is_none() {
                    self.fetch_deadline = Some(now + Duration::from_secs(slot::FETCH_TIMEOUT_SECS));
                }
                self.spawn_deadline = None;
                self.grace_deadline = None;
                self.shutdown_deadline = None;
            }
            SlotState::Grace { .. } => {
                if self.grace_deadline.is_none() {
                    self.grace_deadline =
                        Some(now + Duration::from_secs(self.config.grace_secs));
                }
                self.spawn_deadline = None;
                self.fetch_deadline = None;
                self.shutdown_deadline = None;
            }
            SlotState::Stopping { .. } => {
                if self.shutdown_deadline.is_none() {
                    self.shutdown_deadline =
                        Some(now + Duration::from_millis(slot::SHUTDOWN_DEADLINE_MS));
                }
                self.spawn_deadline = None;
                self.fetch_deadline = None;
                self.grace_deadline = None;
            }
            SlotState::Idle | SlotState::Visible { .. } => {
                self.spawn_deadline = None;
                self.fetch_deadline = None;
                self.grace_deadline = None;
                self.shutdown_deadline = None;
            }
        }
    }

    async fn dispatch_slot_event(&mut self, first: SlotEvent) {
        let mut queue = VecDeque::new();
        queue.push_back(first);
        while let Some(ev) = queue.pop_front() {
            let before = self.slot.label();
            let event = slot_event_label(&ev);
            let actions = slot::transition(&mut self.slot, ev, self.config.grace_secs);
            // Every slot change is logged with its cause, so a window that
            // closes "by itself" can be traced to the event that did it.
            if self.slot.label() != before {
                println!(
                    "[daemon] slot={before}->{} event={event} account={}",
                    self.slot.label(),
                    self.slot.active_account().unwrap_or("-")
                );
            }
            let now = Instant::now();
            self.sync_deadlines(now);
            for action in actions {
                match action {
                    SlotAction::SpawnViewer {
                        account_id,
                        mode,
                        url,
                    } => {
                        self.pending_show_url = url;
                        let mock_base = self._mock_server.as_ref().map(|s| s.base_url(&account_id));
                        if let Some(base) = &mock_base {
                            let entry = format!("{base}/entry");
                            let feed = format!("{base}/feed/atom");
                            if !hushbox_core::service::is_loopback_http_url(&entry)
                                || !hushbox_core::service::is_loopback_http_url(&feed)
                            {
                                println!("[daemon] mock_endpoint_rejected account={account_id}");
                                self.auth.clear();
                                queue.push_back(SlotEvent::Exited);
                                continue;
                            }
                        }
                        if mock_base.is_some() && !cfg!(debug_assertions) {
                            println!(
                                "[daemon] mock_viewer_disabled_in_release account={account_id}"
                            );
                            self.auth.clear();
                            queue.push_back(SlotEvent::Exited);
                            continue;
                        }
                        match viewer::spawn_viewer(&self.auth, &account_id, mode, mock_base.as_deref()).await {
                            Ok(proc) => {
                                println!(
                                    "[daemon] viewer_spawn account={account_id} mode={mode:?} pid={}",
                                    proc.pid
                                );
                                self.viewer = Some(proc);
                            }
                            Err(_) => {
                                self.auth.clear();
                                println!("[daemon] viewer_spawn_failed account={account_id}");
                                queue.push_back(SlotEvent::Exited);
                            }
                        }
                    }
                    SlotAction::Send(msg) => {
                        self.send_to_viewer(msg).await;
                    }
                    SlotAction::KillViewer => {
                        self.retire_viewer(true).await;
                    }
                    SlotAction::SlotError { kind } => {
                        println!("[daemon] slot_error={kind}");
                        notify::notify_viewer_error(self.cmd_tx.clone());
                    }
                    SlotAction::ExitDaemon => {
                        self.quitting = true;
                    }
                }
            }
            self.sync_deadlines(Instant::now());
            self.mark_dirty();
            if matches!(self.slot, SlotState::Idle) {
                if let Some(id) = self.pending_fallback.take() {
                    if self.account_index(&id).is_some() {
                        queue.push_back(SlotEvent::FallbackNeeded { account_id: id });
                    }
                }
            }
            if matches!(self.slot, SlotState::Visible { .. }) {
                if let Some(url) = self.pending_show_url.take() {
                    self.send_to_viewer(IpcMessage::Show {
                        account_id: None,
                        url: Some(url),
                    })
                    .await;
                }
            }
        }
    }

    async fn send_to_viewer(&mut self, msg: IpcMessage) {
        if let Some(v) = self.viewer.as_ref() {
            if let Some(tx) = &v.out_tx {
                let _ = tx.send(msg).await;
            }
        }
    }

    async fn retire_viewer(&mut self, force_kill: bool) {
        let Some(mut proc) = self.viewer.take() else {
            return;
        };
        self.auth.clear();
        if force_kill {
            viewer::kill_proc(&mut proc);
            let _ = tokio::time::timeout(Duration::from_secs(1), proc.child.wait()).await;
        } else {
            match tokio::time::timeout(Duration::from_millis(1200), proc.child.wait()).await {
                Ok(_) => {}
                Err(_) => {
                    viewer::kill_proc(&mut proc);
                    let _ = tokio::time::timeout(Duration::from_secs(1), proc.child.wait()).await;
                }
            }
        }
        println!(
            "[daemon] viewer_retired account={} pid={}",
            proc.account_id, proc.pid
        );
        self.mark_dirty();
    }

    async fn tick(&mut self) {
        let exited = match self.viewer.as_mut() {
            Some(v) => match v.child.try_wait() {
                Ok(Some(status)) => {
                    let account_id = v.account_id.clone();
                    let mode = v.mode;
                    let pid = v.pid;
                    Some((account_id, mode, pid, status.code()))
                }
                _ => None,
            },
            None => None,
        };
        if let Some((account_id, mode, pid, code)) = exited {
            self.viewer = None;
            self.auth.clear();
            println!(
                "[daemon] viewer_exited account={account_id} mode={mode:?} pid={pid} code={code:?}"
            );
            self.dispatch_slot_event(SlotEvent::Exited).await;
        }

        let now = Instant::now();
        if self.spawn_deadline.map(|d| now >= d).unwrap_or(false)
            && matches!(self.slot, SlotState::Spawning { .. })
        {
            self.spawn_deadline = None;
            self.dispatch_slot_event(SlotEvent::SpawnTimeout).await;
        }
        if self.fetch_deadline.map(|d| now >= d).unwrap_or(false)
            && matches!(self.slot, SlotState::Fetching { .. })
        {
            self.fetch_deadline = None;
            self.dispatch_slot_event(SlotEvent::FetchTimeout).await;
        }
        if self.grace_deadline.map(|d| now >= d).unwrap_or(false)
            && matches!(self.slot, SlotState::Grace { .. })
        {
            self.grace_deadline = None;
            self.dispatch_slot_event(SlotEvent::GraceExpired).await;
        }
        if self.shutdown_deadline.map(|d| now >= d).unwrap_or(false)
            && matches!(self.slot, SlotState::Stopping { .. })
        {
            self.shutdown_deadline = None;
            self.dispatch_slot_event(SlotEvent::ShutdownDeadline).await;
        }

        // Polling and fallback checks.
        let count = self.accounts.len();
        for index in 0..count {
            let now_std = StdInstant::now();
            if self.accounts[index].state == PollState::NeedLogin {
                continue;
            }
            if self.accounts[index].jar.is_empty() {
                let now_tokio = Instant::now();
                if self.accounts[index].is_due(now_std) {
                    if self.accounts[index].fallback_allowed(now_std) {
                        self.accounts[index].begin_fallback(now_std);
                        let poll_secs = self.accounts[index].poll_secs;
                        self.accounts[index].next_poll =
                            now_std + Duration::from_secs(poll_secs.max(1));
                        let id = self.accounts[index].id.clone();
                        println!(
                            "[daemon] account={id} no_cookies_fallback=true next_fallback_secs={}",
                            self.accounts[index].fallback_interval().as_secs()
                        );
                        self.request_fallback(id).await;
                    } else {
                        self.accounts[index].schedule_next(now_std);
                    }
                }
                let _ = now_tokio;
                continue;
            }
            if !self.accounts[index].is_due(now_std) {
                continue;
            }
            let state_before = self.accounts[index].state.label();
            let cookie_header = self.accounts[index].jar.header();
            let feed_url = self.accounts[index].feed_url.clone();
            let action = match fetch_http_feed(&self.client, &feed_url, &cookie_header).await {
                Ok(resp) => self.accounts[index].apply_http_response(
                    resp.status,
                    resp.location.as_deref(),
                    &resp.body,
                    &resp.set_cookies,
                    now_std,
                ),
                Err(_) => self.accounts[index].on_network_error(),
            };
            let next_now = StdInstant::now();
            self.accounts[index].schedule_next(next_now);
            let state_after = self.accounts[index].state.label();
            if state_after != state_before {
                println!(
                    "[daemon] account={} http_poll_state={state_before}->{state_after}",
                    self.accounts[index].id
                );
            }
            self.handle_poll_action(index, action).await;
        }

        self.update_ui().await;
    }

    async fn handle_poll_action(&mut self, index: usize, action: PollAction) {
        let id = self.accounts[index].id.clone();
        let name = self.accounts[index].name.clone();
        match action {
            PollAction::None => {}
            PollAction::Baseline { count } => {
                println!("[daemon] account={id} baseline_entries={count}");
                self.mark_dirty();
            }
            PollAction::NewMail { count, .. } => {
                let notified = notify::notify_new_mail(&id, &name, count, self.cmd_tx.clone());
                println!("[daemon] account={id} new_mail={count} notified={notified}");
                self.mark_dirty();
            }
            PollAction::NeedLogin => {
                let notified = notify::notify_need_login(&id, &name, self.cmd_tx.clone());
                println!("[daemon] account={id} need_login notified={notified}");
                self.mark_dirty();
            }
            PollAction::RequestFallback => {
                println!(
                    "[daemon] account={id} fallback_requested=true next_fallback_secs={}",
                    self.accounts[index].fallback_interval().as_secs()
                );
                self.request_fallback(id).await;
            }
            PollAction::Offline => {
                println!("[daemon] account={id} offline=true");
                self.mark_dirty();
            }
        }
    }

    async fn request_fallback(&mut self, account_id: String) {
        match self.slot.clone() {
            SlotState::Idle => {
                self.dispatch_slot_event(SlotEvent::FallbackNeeded { account_id })
                    .await;
            }
            SlotState::Visible { account_id: active } | SlotState::Grace { account_id: active }
                if active == account_id =>
            {
                self.send_to_viewer(IpcMessage::SyncCookies).await;
                self.send_to_viewer(IpcMessage::FetchFeed).await;
                println!("[daemon] account={account_id} fallback_via_visible_viewer=true");
            }
            _ => {
                if self.pending_fallback.is_none() {
                    self.pending_fallback = Some(account_id);
                }
            }
        }
    }

    async fn handle_ipc(&mut self, ev: ipc::IpcEvent) {
        match ev {
            ipc::IpcEvent::ClientShow { account_id } => {
                let id = match account_id {
                    Some(id) => {
                        if self.account_index(&id).is_some() {
                            Some(id)
                        } else {
                            None
                        }
                    }
                    None => self
                        .slot
                        .active_account()
                        .map(|s| s.to_string())
                        .or_else(|| self.accounts.first().map(|a| a.id.clone())),
                };
                if let Some(id) = id {
                    self.dispatch_slot_event(SlotEvent::OpenRequest {
                        account_id: id,
                        url: None,
                    })
                    .await;
                }
            }
            ipc::IpcEvent::ViewerHello {
                conn_id,
                account_id,
                mode,
                out,
            } => {
                let expected = match (&self.slot, self.viewer.as_ref()) {
                    (
                        SlotState::Spawning {
                            account_id: a,
                            mode: m,
                        },
                        Some(v),
                    ) if *a == account_id && *m == mode && v.account_id == account_id => true,
                    (SlotState::Fetching { account_id: a }, Some(v))
                        if *a == account_id && mode == ViewerMode::Fetch && v.account_id == account_id =>
                    {
                        true
                    }
                    _ => false,
                };
                if !expected {
                    drop(out);
                    return;
                }
                if let Some(v) = self.viewer.as_mut() {
                    v.conn_id = Some(conn_id);
                    v.out_tx = Some(out);
                }
                self.send_to_viewer(IpcMessage::HelloAck).await;
                println!("[daemon] viewer_hello account={account_id} mode={mode:?}");
                self.dispatch_slot_event(SlotEvent::Hello { account_id, mode })
                    .await;
            }
            ipc::IpcEvent::ViewerMessage { conn_id, msg } => {
                let current = self.viewer.as_ref().and_then(|v| v.conn_id) == Some(conn_id);
                if !current {
                    return;
                }
                let account_id = self
                    .viewer
                    .as_ref()
                    .map(|v| v.account_id.clone())
                    .unwrap_or_default();
                match msg {
                    IpcMessage::Ready => {
                        println!("[daemon] viewer_ready account={account_id}");
                    }
                    IpcMessage::CookieSync { cookies } => {
                        self.handle_cookie_sync(&account_id, cookies);
                    }
                    // The viewer also repeats its current window state now and
                    // then; dispatch_slot_event logs only real slot changes.
                    IpcMessage::WindowHidden => {
                        self.dispatch_slot_event(SlotEvent::Hidden).await;
                    }
                    IpcMessage::WindowShown => {
                        self.dispatch_slot_event(SlotEvent::Shown).await;
                    }
                    IpcMessage::FeedResult { result } => {
                        self.handle_feed_result(&account_id, result).await;
                        if matches!(self.slot, SlotState::Fetching { .. }) {
                            self.dispatch_slot_event(SlotEvent::FetchResultDelivered)
                                .await;
                        }
                    }
                    IpcMessage::Exiting { reason } => {
                        println!("[daemon] viewer_exiting account={account_id} reason={reason}");
                    }
                    IpcMessage::QuitRequest => {
                        println!("[daemon] viewer_quit_request account={account_id}");
                        self.request_quit().await;
                    }
                    _ => {}
                }
            }
            ipc::IpcEvent::ViewerDisconnected { conn_id } => {
                let matches_current = self.viewer.as_ref().and_then(|v| v.conn_id) == Some(conn_id);
                if !matches_current {
                    return;
                }
                let account_id = self
                    .viewer
                    .as_ref()
                    .map(|v| v.account_id.clone())
                    .unwrap_or_default();
                println!("[daemon] viewer_disconnected account={account_id}");
                self.retire_viewer(false).await;
                self.dispatch_slot_event(SlotEvent::Exited).await;
            }
        }
        self.update_ui().await;
    }

    fn handle_cookie_sync(&mut self, account_id: &str, cookies: Vec<CookieEntry>) {
        let Some(index) = self.account_index(account_id) else {
            return;
        };
        let non_empty = !cookies.is_empty();
        self.accounts[index].jar.replace(cookies);
        // fallback_failures is not reset here: a signed-out profile still
        // has Google cookies, so only a feed that parses counts as success.
        if non_empty {
            if matches!(
                self.accounts[index].state,
                PollState::NoCookies | PollState::Stale | PollState::NeedLogin
            ) {
                self.accounts[index].state = PollState::NoCookies;
                self.accounts[index].next_poll = StdInstant::now();
            }
        }
        println!(
            "[daemon] account={account_id} cookie_sync count={} empty={}",
            self.accounts[index].jar.len(),
            !non_empty
        );
        self.mark_dirty();
    }

    async fn handle_feed_result(&mut self, account_id: &str, result: hushbox_core::ipc::FeedResult) {
        let Some(index) = self.account_index(account_id) else {
            return;
        };
        let action = match result {
            hushbox_core::ipc::FeedResult::Ok { xml } => {
                println!("[daemon] account={account_id} fetch_result=ok");
                self.accounts[index].on_fallback_success(&xml)
            }
            hushbox_core::ipc::FeedResult::NeedLogin => {
                println!("[daemon] account={account_id} fetch_result=need_login");
                self.accounts[index].on_fallback_need_login()
            }
            hushbox_core::ipc::FeedResult::Error { kind } => {
                println!("[daemon] account={account_id} fetch_error={kind}");
                self.accounts[index].on_fallback_need_login()
            }
        };
        self.accounts[index].schedule_next(StdInstant::now());
        self.handle_poll_action(index, action).await;
    }

    async fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::Quit => {
                self.request_quit().await;
            }
            TrayCommand::Open(id) => {
                if self.account_index(&id).is_some() {
                    self.dispatch_slot_event(SlotEvent::OpenRequest {
                        account_id: id,
                        url: None,
                    })
                    .await;
                }
            }
            TrayCommand::OpenUrl { account_id, url } => {
                if self.account_index(&account_id).is_some() {
                    self.dispatch_slot_event(SlotEvent::OpenRequest {
                        account_id,
                        url: Some(url),
                    })
                    .await;
                }
            }
            TrayCommand::CheckNow => {
                let now = StdInstant::now();
                for account in self.accounts.iter_mut() {
                    if account.state != PollState::NeedLogin {
                        account.next_poll = now;
                    }
                }
                println!("[daemon] check_now");
            }
            TrayCommand::AddAccount => {
                self.add_account().await;
            }
            TrayCommand::DeleteAccountRequest(id) => {
                if self.account_index(&id).is_some() {
                    self.pending_delete = Some(id);
                    self.mark_dirty();
                }
            }
            TrayCommand::DeleteAccountConfirm => {
                if let Some(id) = self.pending_delete.take() {
                    self.delete_account(&id).await;
                }
                self.mark_dirty();
            }
            TrayCommand::DeleteAccountCancel => {
                self.pending_delete = None;
                self.mark_dirty();
            }
        }
        self.update_ui().await;
    }

    async fn request_quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        if self.viewer.is_some() {
            self.send_to_viewer(IpcMessage::Shutdown {
                deadline_ms: slot::SHUTDOWN_DEADLINE_MS,
            })
            .await;
        }
    }

    async fn add_account(&mut self) {
        let rand = getrandom::u32().unwrap_or(0);
        let id = format!("acct-{:08x}", rand);
        let name = format!("Hushbox {}", self.accounts.len() + 1);
        if let Err(e) = self.paths.ensure_profile_dir(&id) {
            println!("[daemon] add_account_failed error={e}");
            return;
        }
        let cfg = AccountConfig {
            id: id.clone(),
            name: name.clone(),
            poll_secs: None,
        };
        let poll_secs = self.config.poll_secs;
        self.config.accounts.push(cfg);
        if let Err(e) = self.config.save(&self.paths.config_file) {
            println!("[daemon] config_save_failed error={e}");
        }
        self.accounts.push(AccountRuntime::new(
            id.clone(),
            name,
            poll_secs,
            hushbox_core::service::FEED_URL.to_string(),
        ));
        println!("[daemon] account_added account={id}");
        self.mark_dirty();
        self.dispatch_slot_event(SlotEvent::OpenRequest {
            account_id: id,
            url: None,
        })
        .await;
    }

    async fn delete_account(&mut self, id: &str) {
        let Some(index) = self.account_index(id) else {
            return;
        };
        if matches!(
            &self.slot,
            SlotState::Visible { account_id }
                | SlotState::Grace { account_id }
                | SlotState::Spawning { account_id, .. }
                | SlotState::Fetching { account_id }
                | SlotState::Stopping { account_id, .. }
                if account_id == id
        ) {
            self.send_to_viewer(IpcMessage::Shutdown {
                deadline_ms: slot::SHUTDOWN_DEADLINE_MS,
            })
            .await;
            self.retire_viewer(false).await;
            self.dispatch_slot_event(SlotEvent::Exited).await;
        }
        if self.pending_fallback.as_deref() == Some(id) {
            self.pending_fallback = None;
        }
        self.accounts.remove(index);
        self.config.accounts.retain(|a| a.id != id);
        if let Err(e) = self.config.save(&self.paths.config_file) {
            println!("[daemon] config_save_failed error={e}");
        }
        if let Ok(dir) = self.paths.profile_dir(id) {
            if dir.starts_with(&self.paths.profiles_dir) {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        println!("[daemon] account_deleted account={id}");
        self.mark_dirty();
    }

    async fn shutdown_all(&mut self) {
        if self.viewer.is_some() {
            self.send_to_viewer(IpcMessage::Shutdown {
                deadline_ms: slot::SHUTDOWN_DEADLINE_MS,
            })
            .await;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let exhausted = match self.viewer.as_mut() {
                    Some(v) => match v.child.try_wait() {
                        Ok(Some(_)) => true,
                        _ => false,
                    },
                    None => true,
                };
                if exhausted {
                    self.viewer = None;
                    self.auth.clear();
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if self.viewer.is_some() {
                self.retire_viewer(true).await;
            }
        }
        let _ = std::fs::remove_file(&self.paths.socket_path);
    }
}
