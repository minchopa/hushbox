// Release builds on Windows are GUI-subsystem apps: no console window opens,
// and closing a terminal cannot kill the daemon. Logs go to daemon.log.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod autostart;
mod inbox;
mod ipc;
mod jar;
mod mock;
mod notify;
mod poller;
mod settings;
mod slot;
mod tray;
mod update;
mod viewer;

use hushbox_core::config::{wait_secs, Config};
use hushbox_core::cookie::{CookieEntry, SecretString};
use hushbox_core::inbox::message_url;
use hushbox_core::ipc::{IpcMessage, ViewerMode};
use hushbox_core::mailto;
use hushbox_core::paths::AppPaths;
use hushbox_core::preview::reply_subject;
use hushbox_core::settings::MAX_GRACE_SECS;
use hushbox_update::proxy::SystemProxies;
use poller::{build_http_client, fetch_http_feed, PollAction, PollState, ProbeStep, SessionRuntime};
use hushbox_core::service::{mail_url_for, GMAIL_ENTRY_URL, MAX_ACCOUNTS, SESSION_PROFILE_ID};
use hushbox_update::install::InstallDir;
use hushbox_update::version::Version;
use slot::{SlotAction, SlotEvent, SlotState};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant as StdInstant};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tray::{AccountUi, SharedUiState, TrayCommand, TrayCommandSender, TrayHandle, UiState};

/// How long a click on a not yet confirmed account stays valid.
const QUEUED_OPEN_SECS: u64 = 30;
/// Most drafts that wait for a starting viewer.
const MAX_WAITING_DRAFTS: usize = 10;
/// How long a poll waits for the proxy setting of Windows.
const PROXY_WAIT: Duration = Duration::from_secs(5);
/// Longest sleep of the main loop. Nothing should depend on it: it catches a
/// clock that moved while the machine was asleep.
const MAX_IDLE: Duration = Duration::from_secs(60);
/// Wait before another look at something that is overdue.
const RETRY: Duration = Duration::from_millis(200);

/// When the main loop has to look again if no event comes: the earliest of
/// `due`, soon if that has passed, and after `MAX_IDLE` at the latest.
fn wake_at(now: Instant, due: impl IntoIterator<Item = Option<Instant>>) -> Instant {
    match due.into_iter().flatten().min() {
        Some(earliest) if earliest <= now => now + RETRY,
        Some(earliest) => earliest.min(now + MAX_IDLE),
        None => now + MAX_IDLE,
    }
}

#[derive(Debug, Default)]
struct Args {
    mock: bool,
    mock_nocookies: bool,
    /// Show the list window.
    show: bool,
    /// Open Gmail itself instead of the list.
    gmail: bool,
    show_account: Option<String>,
    grace_secs: Option<u64>,
    /// Started by the daemon of this version as part of an update.
    after_update: Option<Version>,
    /// Only pass an update request to the running daemon.
    update: bool,
    /// Only end the running daemon.
    quit: bool,
    /// Open the settings window, in the running daemon if there is one.
    settings: bool,
    /// A `mailto:` link: open a draft instead of the inbox.
    mailto: Option<String>,
}

const USAGE: &str = "usage: hushbox-daemon [--show] [--gmail] [--account EMAIL] [--settings] [--update] [--quit] [--version] [--mock] [--mock-nocookies] [--grace-secs N] [mailto:LINK]";

#[derive(Debug)]
enum Command {
    Run(Args),
    /// `--help` or `--version`: print this and exit.
    Print(String),
}

/// Reads the command line. A mistake is an error: starting anyway would run
/// the daemon in another way than the user asked for. An error never repeats
/// what was typed: that can be an address, and on Windows errors go to a log.
fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = Args::default();
    let mut grace: Option<String> = None;
    let mut raw = raw.into_iter().enumerate();
    while let Some((index, arg)) = raw.next() {
        let mut value = || raw.next().map(|(_, text)| text).ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--mock" => args.mock = true,
            "--mock-nocookies" => {
                args.mock = true;
                args.mock_nocookies = true;
            }
            "--show" => args.show = true,
            "--gmail" => args.gmail = true,
            "--account" => {
                let email = value()?;
                if email.trim().is_empty() || email.starts_with('-') {
                    return Err("--account needs an email address, not an empty value or an option".into());
                }
                args.show_account = Some(email);
            }
            "--grace-secs" => grace = Some(value()?),
            "--update" => args.update = true,
            "--quit" => args.quit = true,
            "--settings" => args.settings = true,
            "--after-update" => {
                let version = Version::parse(&value()?);
                args.after_update = Some(version.ok_or("--after-update needs a version")?);
            }
            "--help" | "-h" => return Ok(Command::Print(USAGE.into())),
            "--version" => return Ok(Command::Print(version_line())),
            link if args.mailto.is_none() && mailto::is_mailto(link) => {
                args.mailto = Some(arg);
            }
            _ => return Err(format!("unknown option (argument {})", index + 1)),
        }
    }
    // The link comes from another program. Next to it stand only the options of
    // our own launchers, so a badly quoted link cannot add one that acts.
    if args.mailto.is_some()
        && (args.update || args.quit || args.settings || args.show_account.is_some() || args.after_update.is_some())
    {
        return Err("a mailto link cannot be combined with this option".into());
    }
    if let Some(text) = grace {
        let secs: Option<u64> = text.parse().ok();
        // The daemon of the previous version passes on its own value during an
        // update. Versions up to 0.3.0 took any number there, and refusing it
        // would undo the update.
        let allowed = |secs: &u64| {
            args.after_update.is_some() || (1..=MAX_GRACE_SECS).contains(secs)
        };
        args.grace_secs = Some(secs.filter(allowed).ok_or_else(|| {
            format!("--grace-secs needs a number from 1 to {MAX_GRACE_SECS}")
        })?);
    }
    Ok(Command::Run(args))
}

fn version_line() -> String {
    format!("hushbox-daemon {}", env!("CARGO_PKG_VERSION"))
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
    // First of all: the updater runs this on a file it has not installed yet
    // and reads our stdout.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--version") {
        println!("{}", version_line());
        return;
    }
    #[cfg(windows)]
    redirect_missing_stdio_to_log();
    if let Err(e) = harden_process() {
        eprintln!("[daemon] process hardening failed: {e}");
        std::process::exit(1);
    }
    // Not `args()`: that panics on an argument that is not valid Unicode.
    let raw = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned());
    let args = match parse_args(raw) {
        Ok(Command::Run(args)) => args,
        Ok(Command::Print(text)) => {
            println!("{text}");
            return;
        }
        Err(e) => {
            eprintln!("[daemon] {e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = runtime.block_on(run(args)) {
        eprintln!("[daemon] fatal: {e}");
        std::process::exit(1);
    }
}

/// Moves a pre-shared-session install to the one shared profile.
///
/// Before, each account had its own WebView profile (profiles/<id>). The
/// first listed account's profile is copied to profiles/main, so that
/// account stays signed in. A second Google sign-in cannot be merged into
/// another profile's cookies, so every other account is added again once,
/// in Gmail's own "Add another account" menu. All old profile folders are
/// moved to profiles/old/ (never deleted). Runs once: it does nothing when
/// profiles/main exists or the config has no legacy accounts.
fn migrate_legacy_profiles(paths: &AppPaths, cfg: &mut Config) {
    if cfg.accounts.is_empty() {
        return;
    }
    let Ok(main_dir) = paths.profile_dir(SESSION_PROFILE_ID) else {
        return;
    };
    let old_dir = paths.profiles_dir.join("old");
    if !main_dir.exists() {
        let first = cfg
            .accounts
            .iter()
            .filter_map(|a| paths.profile_dir(&a.id).ok())
            .find(|d| d.is_dir());
        if let Some(src) = first {
            match copy_dir(&src, &main_dir) {
                Ok(()) => println!("[daemon] migrate copied_first_profile=true"),
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&main_dir);
                    println!("[daemon] migrate copy_failed error={e}");
                    return;
                }
            }
        }
    }
    if hushbox_core::paths::ensure_dir_0700(&old_dir).is_err() {
        println!("[daemon] migrate old_dir_failed");
        return;
    }
    let mut moved = 0;
    for account in &cfg.accounts {
        let Ok(src) = paths.profile_dir(&account.id) else {
            continue;
        };
        if !src.is_dir() {
            continue;
        }
        match std::fs::rename(&src, old_dir.join(&account.id)) {
            Ok(()) => moved += 1,
            Err(e) => println!("[daemon] migrate move_failed error={e}"),
        }
    }
    cfg.accounts.clear();
    if let Err(e) = cfg.save(&paths.config_file) {
        println!("[daemon] config_save_failed error={e}");
    }
    println!("[daemon] migrate done moved_to_old={moved}");
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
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
    }
}

struct Daemon {
    paths: AppPaths,
    /// The values in effect. Saved only through `Config::change_file`: this
    /// copy also holds values of this run (`--grace-secs`, `--mock`).
    config: Config,
    session: SessionRuntime,
    ui_state: SharedUiState,
    tray: Option<TrayHandle>,
    cmd_tx: TrayCommandSender,
    auth: ipc::AuthState,
    client: reqwest::Client,
    proxies: SystemProxies,
    /// Looks up the proxy of Windows; the next poll waits for it.
    proxy_lookup: Option<tokio::task::JoinHandle<()>>,
    viewer: Option<viewer::ViewerProc>,
    slot: SlotState,
    settings: Option<settings::SettingsWindow>,
    inbox: Option<inbox::InboxWindow>,
    door: inbox::Door,
    grace_deadline: Option<Instant>,
    spawn_deadline: Option<Instant>,
    fetch_deadline: Option<Instant>,
    shutdown_deadline: Option<Instant>,
    pending_fetch_epoch: Option<u64>,
    pending_fallback: Option<String>,
    /// Last logged discovery summary (logged again only when it changes).
    /// Account of the latest open request; empty for a plain open.
    last_named_open: String,
    /// Message to open in that account.
    last_named_mail: Option<String>,
    /// Address asked for while the viewer was starting with another one.
    late_open: Option<String>,
    /// The user asked for the main window while a viewer was starting or
    /// stopping. Without that, a viewer started for a draft keeps it hidden.
    main_wanted: bool,
    /// Draft addresses for the viewer that is starting.
    drafts: Vec<String>,
    /// Named open waiting for a poll to confirm the account, and its limit.
    queued_open: Option<(String, Instant)>,
    last_discovery: String,
    _mock_server: Option<mock::MockFeedServer>,
    ipc_tx: ipc::EventSender,
    /// `None` only while an update hands over to the new daemon.
    ipc_server: Option<ipc::IpcServer>,
    updater: update::Updater,
    /// The new daemon after a successful update; this one exits then.
    successor: Option<update::Successor>,
    /// `--grace-secs`, passed on to the next version.
    grace_arg: Option<u64>,
    dirty: bool,
    quitting: bool,
}

async fn run(args: Args) -> Result<(), String> {
    let mut paths = AppPaths::from_env()?;
    if args.quit {
        // With a limit: the installer waits for this process.
        let asked = tokio::time::timeout(Duration::from_secs(6), ipc::stop_running(&paths.socket_path));
        let stopped = asked.await.map_err(|_| "the running daemon did not answer".to_string())??;
        println!("[daemon] quit_done was_running={stopped}");
        return Ok(());
    }
    if args.update {
        ipc::send_request(&paths.socket_path, IpcMessage::UpdateRequest).await?;
        println!("[daemon] update_request_sent");
        return Ok(());
    }
    if args.settings
        && args.after_update.is_none()
        && ipc::send_request(&paths.socket_path, IpcMessage::SettingsRequest).await.is_ok()
    {
        println!("[daemon] settings_request_sent");
        return Ok(());
    }
    paths.ensure_base_dirs()?;
    let install = InstallDir::new(viewer::install_dir()?);
    match args.after_update {
        Some(from) => install.expect_handover(from, update::current_version())?,
        None => {
            if let update::Startup::Exit = update::recover_at_start(&install).await {
                return Ok(());
            }
        }
    }

    // Single instance: bind the socket/pipe first; if another daemon owns it,
    // send Show to it and exit. A Unix socket file is removed and rebound only
    // when connect() is refused (no listener); other probe errors abort.
    let listener = if args.after_update.is_some() {
        ipc::bind_listener_waiting(&paths.socket_path, update::REBIND_WAIT).await?
    } else {
        let request = match &args.mailto {
            Some(link) => IpcMessage::ComposeRequest { mailto: link.clone() },
            // An empty name asks for Gmail, none at all for the list window.
            None => IpcMessage::Show {
                account_id: args.show_account.clone().or(args.gmail.then(String::new)),
                url: None,
            },
        };
        match ipc::bind_listener(&paths.socket_path, request).await? {
            ipc::BindResult::ExistingInstance => {
                println!("[daemon] existing_instance_show_sent");
                return Ok(());
            }
            ipc::BindResult::Listener(l) => l,
        }
    };
    // The registration is shared with the installed Hushbox: a test run would
    // point its icon into the test folder.
    #[cfg(windows)]
    if hushbox_core::paths::test_dir().is_none() {
        notify::register_app_id(&paths.data_dir);
    }

    let (config, mock_server) = if args.mock {
        let server = mock::MockFeedServer::start(&["acct-mock1", "acct-mock2"])?;
        // The settings screen works in mock mode too, on a file of its own.
        paths.config_file.set_file_name("config-mock.toml");
        let mut cfg = Config::load(&paths.config_file)?;
        cfg.poll_secs = 2;
        if let Some(g) = args.grace_secs {
            cfg.grace_secs = g;
        }
        (cfg, Some(server))
    } else {
        let mut cfg = Config::load(&paths.config_file)?;
        migrate_legacy_profiles(&paths, &mut cfg);
        if let Some(g) = args.grace_secs {
            cfg.grace_secs = g;
        }
        (cfg, None)
    };

    notify::set_enabled(config.notifications);

    paths.ensure_profile_dir(SESSION_PROFILE_ID)?;
    paths.ensure_profile_dir(hushbox_core::settings::SETTINGS_PROFILE_ID)?;
    let feed_base = match &mock_server {
        Some(server) => {
            let base = server.session_base();
            if !hushbox_core::service::is_loopback_http_url(&base) {
                return Err("mock feed URL must be loopback http".into());
            }
            Some(base)
        }
        None => None,
    };
    let mut session = SessionRuntime::new(config.poll_secs, feed_base);
    if mock_server.is_some() && !args.mock_nocookies {
        session.jar.replace(vec![CookieEntry {
            name: "SID".into(),
            value: SecretString::new("mock-session-token".into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        }]);
    }

    let ui_state: SharedUiState = Arc::new(Mutex::new(UiState {
        status: "절전 중".into(),
        ..Default::default()
    }));
    let door = inbox::Door::default();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let mut cmd_rx = door.guard(cmd_rx);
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

    let proxies = SystemProxies::default();
    let client = build_http_client(&proxies)?;
    let auth = ipc::AuthState::default();
    let (ipc_tx, ipc_rx) = mpsc::unbounded_channel::<ipc::IpcEvent>();
    let mut ipc_rx = door.guard(ipc_rx);
    let ipc_server = ipc::IpcServer::start(listener, ipc_tx.clone(), auth.clone());
    let (update_tx, mut update_rx) = mpsc::unbounded_channel::<update::UpdateMsg>();
    let updater = update::Updater::new(
        config.update_check,
        args.mock,
        install.clone(),
        paths.data_dir.join("update.json"),
        update_tx,
    );

    let mut daemon = Daemon {
        paths,
        config,
        session,
        ui_state,
        tray,
        cmd_tx,
        auth,
        client,
        proxies,
        proxy_lookup: None,
        viewer: None,
        slot: SlotState::Idle,
        settings: None,
        inbox: None,
        door: door.clone(),
        grace_deadline: None,
        spawn_deadline: None,
        fetch_deadline: None,
        shutdown_deadline: None,
        pending_fetch_epoch: None,
        pending_fallback: None,
        last_named_open: String::new(),
        last_named_mail: None,
        late_open: None,
        main_wanted: false,
        drafts: Vec::new(),
        queued_open: None,
        last_discovery: String::new(),
        _mock_server: mock_server,
        ipc_tx,
        ipc_server: Some(ipc_server),
        updater,
        successor: None,
        grace_arg: args.grace_secs,
        dirty: true,
        quitting: false,
    };

    let _ = std::io::stdout().flush();
    println!(
        "[daemon] ready pid={} session={} poll_secs={} grace_secs={} mock={} mock_nocookies={}",
        std::process::id(),
        SESSION_PROFILE_ID,
        daemon.config.poll_secs,
        daemon.config.grace_secs,
        args.mock,
        args.mock_nocookies
    );
    let _ = std::io::stdout().flush();

    // Only a daemon that got this far reports success to the old one.
    if let Some(from) = args.after_update {
        install.commit(from, update::current_version())?;
        println!("[daemon] update_commit from={from} to={}", update::current_version());
    }

    daemon.look_up_proxy();
    if let Some(link) = &args.mailto {
        daemon.compose(link).await;
    } else if args.gmail {
        daemon.open_account("").await;
    } else if args.show {
        daemon.open_inbox().await;
    }
    if args.settings {
        daemon.open_settings().await;
    }

    // One listener for the whole run: a signal that arrives while an arm below
    // is working stays queued.
    let (term_tx, mut term_rx) = mpsc::channel::<()>(1);
    tokio::spawn(async move {
        termination_signal().await;
        let _ = term_tx.send(()).await;
    });

    // No fixed beat: the loop sleeps until the next time limit or the next
    // event, and `tick` then does what is due.
    loop {
        let wake = daemon.next_wake(Instant::now());
        tokio::select! {
            _ = tokio::time::sleep_until(wake) => {}
            _ = daemon.window_exit() => {}
            Some(cmd) = cmd_rx.recv() => {
                daemon.handle_tray(cmd).await;
            }
            Some(ev) = ipc_rx.recv() => {
                daemon.handle_ipc(ev).await;
            }
            Some(msg) = update_rx.recv() => {
                daemon.handle_update(msg).await;
            }
            Some(()) = term_rx.recv() => {
                daemon.request_quit().await;
            }
        }
        if daemon.quitting {
            break;
        }
        daemon.tick().await;
    }

    if let Some(successor) = daemon.successor.take() {
        // The socket path belongs to the new daemon now: leave it alone.
        let quit = term_rx.try_recv().is_ok()
            || std::iter::from_fn(|| cmd_rx.try_recv().ok()).any(|c| matches!(c, TrayCommand::Quit));
        daemon.finish_hand_over(successor, quit);
    } else {
        daemon.shutdown_all().await;
    }
    println!("[daemon] exit");
    let _ = std::io::stdout().flush();
    Ok(())
}

impl Daemon {
    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// The next time `tick` has something to do without an event.
    fn next_wake(&self, now: Instant) -> Instant {
        let slot = match self.slot {
            SlotState::Spawning { .. } => self.spawn_deadline,
            SlotState::Fetching { .. } => self.fetch_deadline,
            SlotState::Grace { .. } => self.grace_deadline,
            SlotState::Stopping { .. } => self.shutdown_deadline,
            SlotState::Idle | SlotState::Visible { .. } => None,
        };
        let poll = (self.session.state != PollState::NeedLogin && self.may_poll())
            .then(|| Instant::from_std(self.session.next_poll));
        let queued = self.queued_open.as_ref().map(|(_, until)| *until);
        let windows = [self.settings_deadline(), self.inbox_deadline()];
        wake_at(now, [slot, poll, queued, self.updater.next_wake(now)].into_iter().chain(windows))
    }

    /// A starting window waits only a few seconds for its HelloAck; a poll on
    /// a slow network would hold up the loop for longer.
    fn may_poll(&self) -> bool {
        !matches!(self.slot, SlotState::Spawning { .. }) && !self.settings_starting() && !self.inbox_starting()
    }

    /// Resolves when a window process has ended; `tick` then deals with it.
    async fn window_exit(&mut self) {
        async fn exit(child: Option<&mut tokio::process::Child>) {
            if let Some(child) = child {
                if child.wait().await.is_ok() {
                    return;
                }
            }
            std::future::pending().await
        }
        tokio::select! {
            _ = exit(self.viewer.as_mut().map(|v| &mut v.child)) => {}
            _ = exit(self.settings.as_mut().map(|w| w.child())) => {}
            _ = exit(self.inbox.as_mut().map(|w| w.child())) => {}
        }
    }

    /// Opens the account with this email at its /mail/u/N/ in the one
    /// viewer. An empty email opens Gmail as it is (u/0 when the viewer
    /// starts). A named account opens only when the current session round
    /// confirms its index; unknown, signed-out or unverified accounts are
    /// denied instead of falling back to u/0. An account that is only
    /// unverified (each cookie sync resets that for a few seconds) opens as
    /// soon as a poll confirms it. Switching accounts navigates the open
    /// viewer.
    async fn open_account(&mut self, email: &str) {
        self.open_mail(email, None).await;
    }

    /// The same, at the message with this id if Gmail gave one.
    async fn open_mail(&mut self, email: &str, message: Option<String>) {
        self.queued_open = None;
        self.last_named_open = email.to_string();
        self.last_named_mail = message;
        let url = if email.is_empty() {
            None
        } else {
            match self.session.resolve_open_index(email) {
                Ok(index) => {
                    let mail = self.last_named_mail.as_deref().and_then(|id| message_url(index, id));
                    println!("[daemon] open_allowed index={index} mail={}", mail.is_some());
                    if self._mock_server.is_some() {
                        None
                    } else {
                        Some(mail.unwrap_or_else(|| mail_url_for(index)))
                    }
                }
                Err(reason) => {
                    println!("[daemon] open_denied reason={}", reason.label());
                    if reason == poller::OpenDenied::Unverified
                        && self.session.state != PollState::NeedLogin
                    {
                        self.queue_named_open();
                        self.session.next_poll = StdInstant::now();
                    }
                    return;
                }
            }
        };
        self.main_wanted = true;
        if matches!(self.slot, SlotState::Spawning { mode: ViewerMode::View, .. }) && url.is_some() {
            self.late_open = url.clone();
        }
        self.dispatch_slot_event(SlotEvent::OpenRequest {
            account_id: SESSION_PROFILE_ID.to_string(),
            url,
        })
        .await;
        if matches!(self.slot, SlotState::Idle | SlotState::Visible { .. }) {
            self.main_wanted = false;
        }
    }

    /// Opens a draft for a `mailto` link in a window of its own, in the first
    /// account like a plain open. The main window stays as it is: hidden, or
    /// on the page the user is reading.
    /// A draft to the sender of a mail, in the account that received it. The
    /// feed does not have what Gmail needs to add it to the conversation. A
    /// mail that is gone or names no address is opened instead.
    async fn reply(&mut self, account: &str, id: String) {
        let link = self
            .session
            .accounts
            .iter()
            .filter(|a| a.email == account)
            .flat_map(|a| &a.mails)
            .find(|mail| !id.is_empty() && mail.id == id && !mail.address.is_empty())
            .map(|mail| mailto::draft_link(&mail.address, &reply_subject(&mail.subject)));
        match (link, self.session.resolve_open_index(account)) {
            (Some(link), Ok(index)) => self.compose_at(&mail_url_for(index), &link).await,
            _ => self.open_mail(account, Some(id)).await,
        }
    }

    async fn compose(&mut self, link: &str) {
        self.compose_at(GMAIL_ENTRY_URL, link).await;
    }

    /// `base`: the page of the account that the draft is for.
    async fn compose_at(&mut self, base: &str, link: &str) {
        let url = match &self._mock_server {
            Some(server) => mailto::compose_url_at(&format!("{}/compose", server.session_base()), link),
            None => mailto::compose_url_at(base, link),
        };
        let Some(url) = url else {
            println!("[daemon] compose_refused");
            notify::notify_mail_link_refused();
            return;
        };
        if self.drafts.len() >= MAX_WAITING_DRAFTS {
            println!("[daemon] compose_refused reason=too_many");
            return;
        }
        println!("[daemon] compose");
        self.drafts.push(url);
        match self.slot {
            // A draft window counts as an open window. Said here already, so
            // the grace period cannot end before the viewer reports it.
            SlotState::Visible { .. } | SlotState::Grace { .. } => {
                self.dispatch_slot_event(SlotEvent::Shown).await;
                self.send_drafts().await;
            }
            _ => {
                self.dispatch_slot_event(SlotEvent::OpenRequest {
                    account_id: SESSION_PROFILE_ID.to_string(),
                    url: None,
                })
                .await;
            }
        }
    }

    async fn send_drafts(&mut self) {
        for url in std::mem::take(&mut self.drafts) {
            self.send_to_viewer(IpcMessage::Compose { url }).await;
        }
    }

    /// The mail of a clicked notification. If its account is signed out by
    /// now, the list instead, so that a click always shows something.
    async fn open_notified(&mut self, account: &str, id: String) {
        let openable = match self.session.resolve_open_index(account) {
            Ok(_) => true,
            // Waits for the next poll to confirm the account.
            Err(poller::OpenDenied::Unverified) => self.session.state != PollState::NeedLogin,
            Err(_) => false,
        };
        if openable {
            self.open_mail(account, Some(id)).await;
        } else {
            self.open_inbox().await;
        }
    }

    fn queue_named_open(&mut self) {
        if !self.last_named_open.is_empty() {
            let until = Instant::now() + Duration::from_secs(QUEUED_OPEN_SECS);
            self.queued_open = Some((self.last_named_open.clone(), until));
        }
    }

    /// Opens the queued account once the current round has confirmed it.
    async fn resume_queued_open(&mut self) {
        let Some((email, until)) = self.queued_open.clone() else {
            return;
        };
        if Instant::now() >= until {
            self.queued_open = None;
            println!("[daemon] queued_open_expired");
        } else if self.session.resolve_open_index(&email).is_ok() {
            let message = self.last_named_mail.take();
            self.open_mail(&email, message).await;
        }
    }

    async fn update_ui(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.push_inbox().await;
        {
            let Ok(mut ui) = self.ui_state.lock() else {
                return;
            };
            ui.accounts = self
                .session
                .accounts
                .iter()
                .map(|a| AccountUi {
                    email: a.email.clone(),
                    unread: a.unread,
                })
                .collect();
            ui.has_unread = self.session.accounts.iter().any(|a| a.unread > 0);
            ui.need_login = self.session.state == PollState::NeedLogin;
            ui.session_ok = self.session.state == PollState::Ok;
            ui.update = self.updater.ui();
            ui.offline = matches!(self.session.state, PollState::Offline { .. });
            ui.status = if ui.need_login {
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
                        Some(now + wait_secs(self.config.grace_secs));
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
                        if mode == ViewerMode::Fetch {
                            self.pending_fetch_epoch = Some(self.session.session_epoch);
                        }
                        let mock_base = self._mock_server.as_ref().map(|s| s.session_base());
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
                        let hidden = mode == ViewerMode::View
                            && !std::mem::take(&mut self.main_wanted)
                            && !self.drafts.is_empty();
                        match viewer::spawn_viewer(
                            &self.auth,
                            &account_id,
                            mode,
                            url.as_deref(),
                            hidden,
                            mock_base.as_deref(),
                        )
                        .await
                        {
                            Ok(proc) => {
                                println!(
                                    "[daemon] viewer_spawn account={account_id} mode={mode:?} pid={}",
                                    proc.pid
                                );
                                self.viewer = Some(proc);
                            }
                            Err(_) => {
                                self.auth.clear();
                                if mode == ViewerMode::Fetch {
                                    self.pending_fetch_epoch = None;
                                }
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
                }
            }
            self.sync_deadlines(Instant::now());
            self.mark_dirty();
            if matches!(self.slot, SlotState::Idle) {
                self.late_open = None;
                // The viewer they waited for did not start; that was reported.
                self.drafts.clear();
                if let Some(id) = self.pending_fallback.take() {
                    queue.push_back(SlotEvent::FallbackNeeded { account_id: id });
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

        if self.may_poll() {
            self.poll_session().await;
        }
        self.resume_queued_open().await;
        self.updater.tick();
        self.update_ui().await;
        self.tick_settings().await;
        self.tick_inbox().await;
        // Last: a successful install ends this daemon.
        self.apply_waiting_update().await;
    }

    /// Asks Windows which proxy leads to Gmail. Other systems have nothing to
    /// look up.
    fn look_up_proxy(&mut self) {
        if cfg!(windows) && self.proxy_lookup.as_ref().is_none_or(|t| t.is_finished()) {
            let proxies = self.proxies.clone();
            self.proxy_lookup =
                Some(tokio::spawn(async move { proxies.refresh(vec!["mail.google.com".into()]).await }));
        }
    }

    /// One poll round of the shared session: u/0 decides the session state
    /// (cookies, fallback, offline); u/1, u/2, ... are probed until Gmail
    /// has no more accounts. A complete round also drops accounts that were
    /// signed out in Gmail.
    async fn poll_session(&mut self) {
        let now_std = StdInstant::now();
        if self.session.state == PollState::NeedLogin || !self.session.is_due(now_std) {
            return;
        }
        if self.session.jar.is_empty() {
            if self.session.fallback_allowed(now_std) {
                self.session.begin_fallback(now_std);
                self.session.schedule_interval(now_std);
                println!(
                    "[daemon] session no_cookies_fallback=true next_fallback_secs={}",
                    self.session.fallback_interval().as_secs()
                );
                self.request_fallback().await;
            } else {
                self.session.schedule_next(now_std);
            }
            return;
        }
        if let Some(lookup) = self.proxy_lookup.take() {
            let _ = tokio::time::timeout(PROXY_WAIT, lookup).await;
        }
        let state_before = self.session.state.label();
        let accounts_before: Vec<String> =
            self.session.accounts.iter().map(|a| a.email.clone()).collect();
        let first = match fetch_http_feed(&self.client, &self.session.feed_url(0), &self.session.jar.header()).await {
            Ok(resp) => self.session.apply_session_response(
                resp.status,
                resp.location.as_deref(),
                &resp.body,
                &resp.set_cookies,
                now_std,
            ),
            Err(_) => {
                // Another network may need another proxy.
                self.look_up_proxy();
                Err(self.session.on_network_error())
            }
        };
        match first {
            Ok(action) => {
                self.handle_account_action(0, action).await;
                let mut complete = true;
                let mut end = "max";
                let mut index = 1;
                while index < MAX_ACCOUNTS {
                    let url = self.session.feed_url(index);
                    let step = match fetch_http_feed(&self.client, &url, &self.session.jar.header()).await {
                        Ok(resp) => self.session.apply_probe_response(
                            index,
                            resp.status,
                            resp.location.as_deref(),
                            &resp.body,
                            &resp.set_cookies,
                        ),
                        Err(_) => {
                            complete = false;
                            end = "network";
                            break;
                        }
                    };
                    match step {
                        ProbeStep::Account { action, .. } => {
                            self.handle_account_action(index, action).await;
                            index += 1;
                        }
                        ProbeStep::End(reason) => {
                            end = reason;
                            break;
                        }
                    }
                }
                if complete {
                    for _ in self.session.finish_discovery() {
                        println!("[daemon] account_signed_out");
                    }
                }
                let accounts_after: Vec<String> =
                    self.session.accounts.iter().map(|a| a.email.clone()).collect();
                let summary = format!(
                    "accounts={} probed_until=u/{index} end={end}",
                    accounts_after.len()
                );
                if accounts_after != accounts_before || summary != self.last_discovery {
                    println!("[daemon] {summary}");
                    self.last_discovery = summary;
                    self.mark_dirty();
                }
            }
            Err(action) => self.handle_session_action(action).await,
        }
        self.session.schedule_next(StdInstant::now());
        let state_after = self.session.state.label();
        if state_after != state_before {
            println!("[daemon] session http_poll_state={state_before}->{state_after}");
            self.mark_dirty();
        }
    }

    /// Notification for the account at u/<index>. Logs name the index only,
    /// never the email.
    async fn handle_account_action(&mut self, index: u32, action: PollAction) {
        let Some(email) = self.session.email_at(index).map(|e| e.to_string()) else {
            return;
        };
        match action {
            PollAction::Baseline { count } => {
                println!("[daemon] account=u/{index} baseline_entries={count}");
                self.mark_dirty();
            }
            PollAction::NewMail { mails } => {
                let several = self.session.accounts.len() > 1;
                let notified = notify::new_mail_notice(&self.config, &email, several, &mails)
                    .is_some_and(|notice| notify::notify_new_mail(notice, self.cmd_tx.clone()));
                println!("[daemon] account=u/{index} new_mail={} notified={notified}", mails.len());
                self.mark_dirty();
            }
            PollAction::None => {
                self.mark_dirty();
            }
            other => self.handle_session_action(other).await,
        }
    }

    async fn handle_session_action(&mut self, action: PollAction) {
        match action {
            PollAction::None | PollAction::Baseline { .. } | PollAction::NewMail { .. } => {}
            PollAction::NeedLogin => {
                let notified = notify::notify_need_login("", "Gmail", self.cmd_tx.clone());
                println!("[daemon] session need_login notified={notified}");
                self.mark_dirty();
            }
            PollAction::RequestFallback => {
                println!(
                    "[daemon] session fallback_requested=true next_fallback_secs={}",
                    self.session.fallback_interval().as_secs()
                );
                self.request_fallback().await;
            }
            PollAction::Offline => {
                println!("[daemon] session offline=true");
                self.mark_dirty();
            }
        }
    }

    async fn request_fallback(&mut self) {
        let account_id = SESSION_PROFILE_ID.to_string();
        match self.slot.clone() {
            SlotState::Idle => {
                self.dispatch_slot_event(SlotEvent::FallbackNeeded { account_id })
                    .await;
            }
            SlotState::Visible { account_id: active } | SlotState::Grace { account_id: active }
                if active == account_id =>
            {
                self.pending_fetch_epoch = Some(self.session.session_epoch);
                self.send_to_viewer(IpcMessage::FetchFeed).await;
                println!("[daemon] session fallback_via_visible_viewer=true");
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
                // A second start may name an account email (--account).
                match account_id {
                    Some(email) => self.open_account(&email).await,
                    None => self.open_inbox().await,
                }
            }
            ipc::IpcEvent::UpdateRequest => self.request_update().await,
            ipc::IpcEvent::SettingsRequest => self.open_settings().await,
            ipc::IpcEvent::StopRequest => {
                println!("[daemon] quit_requested source=command_line");
                self.request_quit().await;
            }
            ipc::IpcEvent::ComposeRequest { mailto } => self.compose(&mailto).await,
            ipc::IpcEvent::ViewerHello { conn_id, mode: ViewerMode::Settings, out, .. } => {
                self.settings_hello(conn_id, out).await;
            }
            ipc::IpcEvent::ViewerMessage { conn_id, msg } if self.is_settings_conn(conn_id) => {
                self.handle_settings_message(msg).await;
            }
            ipc::IpcEvent::ViewerDisconnected { conn_id } if self.is_settings_conn(conn_id) => {
                self.settings_disconnected();
            }
            ipc::IpcEvent::ViewerHello { conn_id, mode: ViewerMode::Inbox, out, .. } => {
                self.inbox_hello(conn_id, out).await;
            }
            ipc::IpcEvent::ViewerMessage { conn_id, msg } if self.is_inbox_conn(conn_id) => {
                self.handle_inbox_message(msg).await;
            }
            ipc::IpcEvent::ViewerDisconnected { conn_id } if self.is_inbox_conn(conn_id) => {
                self.inbox_disconnected();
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
                if mode == ViewerMode::View {
                    if std::mem::take(&mut self.main_wanted) {
                        let url = self.late_open.take();
                        self.send_to_viewer(IpcMessage::Show { account_id: None, url }).await;
                    }
                    self.send_drafts().await;
                }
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
                    IpcMessage::CookieSync { cookies, from_fetch } => {
                        self.handle_cookie_sync(&account_id, cookies, from_fetch);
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

    /// Cookies from the shared profile. Every sync also starts a poll round
    /// soon, so an account added in Gmail's own menu (the viewer syncs on
    /// each page load) shows in the tray within seconds.
    fn handle_cookie_sync(&mut self, account_id: &str, cookies: Vec<CookieEntry>, from_fetch: bool) {
        if account_id != SESSION_PROFILE_ID {
            return;
        }
        let non_empty = !cookies.is_empty();
        let preserved = self.session.replace_cookies_with_source(cookies, from_fetch);
        if !preserved && self.slot.discard_pending_open().is_some() {
            println!("[daemon] session pending_open_discarded");
            self.queue_named_open();
        }
        // fallback_failures is not reset here: a signed-out profile still
        // has Google cookies, so only a feed that parses counts as success.
        if non_empty {
            if matches!(
                self.session.state,
                PollState::NoCookies | PollState::Stale | PollState::NeedLogin
            ) {
                self.session.state = PollState::NoCookies;
            }
        }
        if !preserved {
            let soon = StdInstant::now() + Duration::from_secs(2);
            if self.session.next_poll > soon {
                self.session.next_poll = soon;
            }
        }
        println!(
            "[daemon] session cookie_sync count={} empty={} from_fetch={from_fetch} preserved={preserved}",
            self.session.jar.len(),
            !non_empty
        );
        self.mark_dirty();
    }

    async fn handle_feed_result(&mut self, account_id: &str, result: hushbox_core::ipc::FeedResult) {
        if account_id != SESSION_PROFILE_ID {
            return;
        }
        let Some(fetch_epoch) = self.pending_fetch_epoch.take() else {
            println!("[daemon] session fetch_result=discarded_without_request");
            return;
        };
        let log_line = match &result {
            hushbox_core::ipc::FeedResult::Ok { .. } => "fetch_result=ok".to_string(),
            hushbox_core::ipc::FeedResult::NeedLogin => "fetch_result=need_login".to_string(),
            hushbox_core::ipc::FeedResult::Error { kind } => format!("fetch_error={kind}"),
        };
        let Some(action) = self.session.apply_fetch_result(fetch_epoch, result) else {
            println!("[daemon] session fetch_result=discarded_stale_epoch");
            return;
        };
        println!("[daemon] session {log_line}");
        if self.slot.discard_pending_open().is_some() {
            println!("[daemon] session pending_open_discarded reason=fetch_result");
            self.queue_named_open();
        }
        self.session.schedule_next(StdInstant::now());
        match action {
            PollAction::Baseline { .. } | PollAction::NewMail { .. } | PollAction::None => {
                self.handle_account_action(0, action).await
            }
            other => self.handle_session_action(other).await,
        }
    }

    async fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::Quit => {
                self.request_quit().await;
            }
            TrayCommand::Inbox => self.open_inbox().await,
            TrayCommand::OpenMail { account, id } => self.open_notified(&account, id).await,
            TrayCommand::Open(email) => {
                self.open_account(&email).await;
            }
            TrayCommand::CheckNow => {
                if self.session.state != PollState::NeedLogin {
                    self.session.next_poll = StdInstant::now();
                }
                println!("[daemon] check_now");
            }
            TrayCommand::UpdateApply | TrayCommand::UpdateOpenPage => self.request_update().await,
            TrayCommand::ReleasePage => self.updater.open_release_page(),
            TrayCommand::Settings => self.open_settings().await,
        }
        self.update_ui().await;
    }

    async fn request_quit(&mut self) {
        if self.quitting || !self.updater.prepare_quit().await {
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

    async fn shutdown_all(&mut self) {
        self.stop_viewer().await;
        self.stop_settings().await;
        self.stop_inbox().await;
        if let Some(server) = self.ipc_server.take() {
            server.stop(&self.paths.socket_path).await;
        }
    }

    /// Forgets a viewer that `stop_viewer` has ended.
    fn reset_slot(&mut self) {
        self.slot = SlotState::Idle;
        self.pending_fallback = None;
        self.pending_fetch_epoch = None;
        self.sync_deadlines(Instant::now());
    }

    async fn stop_viewer(&mut self) {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loop_sleeps_until_the_earliest_time_limit() {
        let now = Instant::now();
        let after = |secs| Some(now + Duration::from_secs(secs));
        assert_eq!(wake_at(now, [None, None]), now + MAX_IDLE);
        assert_eq!(wake_at(now, [after(30), None, after(5)]), now + Duration::from_secs(5));
        assert_eq!(wake_at(now, [after(3600)]), now + MAX_IDLE);
        // Overdue: soon, but never in a tight loop.
        assert_eq!(wake_at(now, [after(5), Some(now)]), now + RETRY);
        assert_eq!(wake_at(now, [now.checked_sub(Duration::from_secs(1))]), now + RETRY);
    }

    fn parse(line: &str) -> Result<Command, String> {
        parse_args(line.split_whitespace().map(String::from))
    }

    fn run(line: &str) -> Args {
        match parse(line) {
            Ok(Command::Run(args)) => args,
            other => panic!("{line:?}: {other:?}"),
        }
    }

    #[test]
    fn accepts_every_command_line_in_use() {
        // Start at login on Windows, the desktop entry, the viewer, a user.
        let plain = run("");
        assert!(!plain.show && !plain.settings && !plain.update && !plain.mock);
        assert!(run("--show").show && !run("--show").gmail);
        assert!(run("--gmail").gmail);
        assert!(run("--update").update);
        assert!(run("--quit").quit);
        assert!(run("--settings").settings);
        assert!(run("--mock").mock);
        assert!(run("--mock-nocookies").mock_nocookies);
        for email in ["a@example.invalid", "first.last+tag-1@example.invalid"] {
            let args = run(&format!("--account {email} --show"));
            assert!(args.show);
            assert_eq!(args.show_account.as_deref(), Some(email));
        }
        for secs in [1, 180, MAX_GRACE_SECS] {
            assert_eq!(run(&format!("--grace-secs {secs}")).grace_secs, Some(secs));
        }
        for line in ["--version", "--mock --version", "--help", "-h"] {
            assert!(matches!(parse(line), Ok(Command::Print(_))), "{line}");
        }
    }

    #[test]
    fn a_mailto_link_adds_no_option() {
        let args = run("--show mailto:a@example.invalid?subject=x");
        assert_eq!(args.mailto.as_deref(), Some("mailto:a@example.invalid?subject=x"));
        assert!(run("--mock MAILTO:a@example.invalid").mailto.is_some());
        for line in [
            "mailto:a --update",
            "mailto:a --settings",
            "mailto:a --quit",
            "--account a@example.invalid mailto:a",
            "--after-update 0.3.0 mailto:a",
            "mailto:a mailto:b",
            "a@example.invalid",
            "https://example.com/",
        ] {
            let error = parse(line).unwrap_err();
            assert!(!error.contains("example.invalid"), "{error}");
        }
    }

    #[test]
    fn update_hand_over_takes_the_arguments_of_older_versions() {
        let args = run("--after-update 0.3.0 --show --settings --grace-secs 60");
        assert_eq!(args.after_update, Some(Version::new(0, 3, 0)));
        assert_eq!(update::current_version().to_string(), env!("CARGO_PKG_VERSION"));
        assert!(args.show && args.settings);
        assert_eq!(args.grace_secs, Some(60));
        // Older daemons took any number and pass it on in a hand-over.
        for secs in [0, MAX_GRACE_SECS + 1, u64::MAX] {
            let args = run(&format!("--after-update 0.3.0 --grace-secs {secs}"));
            assert_eq!(args.grace_secs, Some(secs));
        }
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        for (line, reason) in [
            ("--grace-secs 0", "--grace-secs"),
            ("--grace-secs abc", "--grace-secs"),
            ("--grace-secs -1", "--grace-secs"),
            ("--grace-secs 86401", "--grace-secs"),
            ("--grace-secs 99999999999999999999", "--grace-secs"),
            ("--grace-secs", "needs a value"),
            ("--account", "needs a value"),
            ("--after-update", "needs a value"),
            ("--after-update junk", "needs a version"),
            ("--no-such-option", "unknown option"),
            ("--mock extra", "unknown option (argument 2)"),
            ("--account --mock", "--account needs"),
            ("--account --mock --show", "--account needs"),
            ("--account -h", "--account needs"),
        ] {
            let error = parse(line).expect_err(line);
            assert!(error.contains(reason), "{line}: {error}");
        }
        for email in ["", " "] {
            let error = parse_args(["--account", email, "--mock"].map(String::from)).unwrap_err();
            assert!(error.contains("--account needs"), "{error}");
        }
    }

    #[test]
    fn mistakes_do_not_repeat_what_was_typed() {
        for line in [
            "secret@example.invalid",
            "--secret@example.invalid",
            "--account=secret@example.invalid",
            "--mock --account a@example.invalid secret@example.invalid",
            "--account -secret@example.invalid",
            "--grace-secs secret@example.invalid",
            "--grace-secs=secret",
            "--after-update secret",
        ] {
            let error = parse(line).expect_err(line);
            assert!(!error.contains("secret"), "{error}");
        }
    }
}
