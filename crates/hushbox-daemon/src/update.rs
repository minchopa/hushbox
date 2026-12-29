//! Connects the `hushbox-update` crate to the daemon: when to check, what the
//! tray and notifications show, and the order in which the running daemon
//! hands over to the new one. The decisions themselves are in the crate.

use crate::tray::{TrayHandle, UpdateUi};
use crate::{ipc, notify, Daemon};
use hushbox_core::ipc::ViewerMode;
use hushbox_core::settings::{UpdateStatus, UpdateView};
use hushbox_update::check::{check, CheckRecord, Outcome};
use hushbox_update::fetch::{latest_release_page_url, release_page_url, Endpoints};
use hushbox_update::install::{
    ApplyError, HandoverLimits, InstallDir, Launcher, Recovery, StageEvent, SwapMode, SystemFiles,
    SystemLauncher, SystemProbe, UpdateLock,
};
use hushbox_update::reason::explain;
use hushbox_update::sig::{TrustedKey, PRODUCTION_PUBKEY};
use hushbox_update::state::{UpdateAction, UpdateEvent, UpdateMachine, UpdateState};
use hushbox_update::version::Version;
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(120);
/// An explicit check asks GitHub, but not more often than this.
const MIN_REQUEST_GAP_SECS: u64 = 60;
/// How long a bind may be blocked by the other daemon of an update.
pub const REBIND_WAIT: Duration = Duration::from_secs(5);
/// How long a normal start waits for an update in progress.
const RECOVERY_WAIT: Duration = Duration::from_secs(80);
const CLEAN_UP_EVERY: Duration = Duration::from_secs(2);
const CLEAN_UP_TRIES: u32 = 30;

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the workspace version is X.Y.Z")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Test overrides (loopback server, throwaway key). A release build does not
/// even contain the variable names.
#[cfg(debug_assertions)]
fn overrides() -> (Option<String>, Option<String>) {
    (
        std::env::var("HUSHBOX_UPDATE_BASE_URL").ok(),
        std::env::var("HUSHBOX_UPDATE_PUBKEY").ok(),
    )
}

#[cfg(not(debug_assertions))]
fn overrides() -> (Option<String>, Option<String>) {
    (None, None)
}

pub enum UpdateMsg {
    Checked(Outcome),
    Stage(StageEvent),
    Staged(Result<(), String>),
}

pub struct Updater {
    /// `update_check` in the settings. Off: no request is ever made.
    enabled: bool,
    /// `--mock` or an unusable test server: off whatever the setting says.
    blocked: bool,
    install: InstallDir,
    current: Version,
    endpoints: Endpoints,
    key: Result<TrustedKey, String>,
    record_path: PathBuf,
    record: CheckRecord,
    machine: UpdateMachine,
    tx: mpsc::UnboundedSender<UpdateMsg>,
    first_check: Instant,
    checking: bool,
    /// Why the last check brought no answer.
    check_error: Option<String>,
    download: Option<JoinHandle<()>>,
    clean_up_tries: u32,
    next_clean_up: Instant,
}

impl Updater {
    pub fn new(
        enabled: bool,
        mock: bool,
        install: InstallDir,
        record_path: PathBuf,
        tx: mpsc::UnboundedSender<UpdateMsg>,
    ) -> Self {
        let (base, key) = overrides();
        let (endpoints, blocked) = match Endpoints::resolve(cfg!(debug_assertions), base.as_deref()) {
            Ok(endpoints) => (endpoints, mock),
            Err(e) => {
                println!("[daemon] update_disabled reason={e}");
                (Endpoints::production(), true)
            }
        };
        let key = TrustedKey::parse(key.as_deref().unwrap_or(PRODUCTION_PUBKEY));
        let enabled = enabled && !blocked;
        Self { blocked, ..Self::with(enabled, install, endpoints, key, record_path, tx) }
    }

    fn with(
        enabled: bool,
        install: InstallDir,
        endpoints: Endpoints,
        key: Result<TrustedKey, String>,
        record_path: PathBuf,
        tx: mpsc::UnboundedSender<UpdateMsg>,
    ) -> Self {
        let mut this = Self {
            enabled,
            blocked: false,
            install,
            current: current_version(),
            endpoints,
            key,
            record: CheckRecord::load(&record_path),
            record_path,
            machine: UpdateMachine::default(),
            tx,
            first_check: Instant::now() + FIRST_CHECK_DELAY,
            checking: false,
            check_error: None,
            download: None,
            clean_up_tries: CLEAN_UP_TRIES,
            next_clean_up: Instant::now(),
        };
        if this.enabled {
            // A release found before the last restart is offered right away.
            let _ = this.evaluate_record();
        }
        this
    }

    pub fn ui(&self) -> UpdateUi {
        UpdateUi::from(self.machine.state())
    }

    /// What the settings screen shows.
    pub fn view(&self) -> UpdateView {
        let record = &self.record;
        let status = match self.machine.state() {
            _ if self.blocked => UpdateStatus::Unavailable,
            UpdateState::Downloading { version, percent } => {
                UpdateStatus::Downloading { version: version.tag(), percent: *percent }
            }
            UpdateState::Verifying { version } | UpdateState::Applying { version } => {
                UpdateStatus::Installing { version: version.tag() }
            }
            UpdateState::Waiting { version } => {
                UpdateStatus::Waiting { version: version.tag() }
            }
            _ if !self.enabled => UpdateStatus::Off,
            UpdateState::Available { version, manual } => {
                UpdateStatus::Available { version: version.tag(), manual: *manual }
            }
            UpdateState::Failed { version, reason, rolled_back } => UpdateStatus::Failed {
                version: version.tag(),
                message: explain(reason).into(),
                reason: reason.clone(),
                rolled_back: *rolled_back,
            },
            UpdateState::Idle if self.checking => UpdateStatus::Checking,
            UpdateState::Idle => UpdateStatus::Idle,
        };
        let check_after = match record.may_check_now(unix_now()) {
            true if record.last_check == 0 => 0,
            true => record.last_check.saturating_add(MIN_REQUEST_GAP_SECS),
            false => record.next_check,
        };
        UpdateView {
            status,
            last_check: record.last_check,
            last_failed: record.failures > 0 || record.rate_limited,
            check_message: self.check_error.as_deref().map_or("", explain).into(),
            check_reason: self.check_error.clone().unwrap_or_default(),
            check_after,
        }
    }

    /// An update is offered, or failed and can be tried again.
    pub fn has_offer(&self) -> bool {
        matches!(self.machine.state(), UpdateState::Available { .. } | UpdateState::Failed { .. })
    }

    /// The way on when the updater cannot do it: the page of the release in
    /// question, or of the newest one.
    pub fn open_release_page(&self) {
        use UpdateState as S;
        open_page(&match self.machine.state() {
            S::Available { version, .. } | S::Waiting { version } | S::Failed { version, .. } => {
                release_page_url(*version)
            }
            _ => latest_release_page_url(),
        });
    }

    /// A verified update waits for the Gmail window to close.
    pub fn is_waiting(&self) -> bool {
        matches!(self.machine.state(), UpdateState::Waiting { .. })
    }

    /// The check button of the settings screen. It never installs anything.
    pub fn check_now(&mut self) {
        if self.machine.state() == &UpdateState::Idle {
            self.on_request();
        }
    }

    /// The daily check was switched on or off. Off also withdraws an offer;
    /// an update that is already being installed is not interrupted.
    fn set_enabled(&mut self, on: bool) -> UpdateAction {
        self.enabled = on && !self.blocked;
        if self.enabled {
            self.evaluate_record()
        } else {
            self.machine.handle(UpdateEvent::UpToDate)
        }
    }

    pub fn daemon_binary(&self) -> PathBuf {
        self.install.binary(hushbox_update::install::Binary::Daemon)
    }

    /// `Err(reason)`: only the release page can be offered.
    fn can_install(&self) -> Result<(), String> {
        self.key.as_ref().map_err(Clone::clone)?;
        self.install.can_self_install()
    }

    fn evaluate_record(&mut self) -> UpdateAction {
        let event = match self.record.newer_than(self.current) {
            Some(version) => UpdateEvent::Found { version, manual: self.can_install().is_err() },
            None => UpdateEvent::UpToDate,
        };
        self.machine.handle(event)
    }

    fn save_record(&self) {
        if let Err(e) = self.record.save(&self.record_path) {
            println!("[daemon] update_record_save_failed error={e}");
        }
    }

    /// When `tick` next has something to do; None: only after an event.
    pub fn next_wake(&self, now: Instant) -> Option<Instant> {
        if self.machine.is_busy() {
            return None;
        }
        let clean_up = (self.clean_up_tries > 0).then_some(self.next_clean_up);
        let check = (self.enabled && !self.checking).then(|| {
            let unix = unix_now();
            let wait = if self.record.is_due(unix) { 0 } else { self.record.next_check - unix };
            self.first_check.max(now + Duration::from_secs(wait))
        });
        clean_up.into_iter().chain(check).min()
    }

    pub fn tick(&mut self) {
        if self.clean_up_tries > 0 && !self.machine.is_busy() && Instant::now() >= self.next_clean_up {
            self.clean_up_tries -= 1;
            self.next_clean_up = Instant::now() + CLEAN_UP_EVERY;
            if self.install.clean_up(self.current) {
                self.clean_up_tries = 0;
            }
        }
        if self.enabled
            && !self.checking
            && !self.machine.is_busy()
            && Instant::now() >= self.first_check
            && self.record.is_due(unix_now())
        {
            self.start_check();
        }
    }

    fn start_check(&mut self) {
        self.checking = true;
        let endpoints = self.endpoints.clone();
        let etag = self.record.etag.clone();
        let current = self.current;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            // The client lives for this one request.
            let outcome = match endpoints.client(current).await {
                Ok(client) => check(&client, &endpoints, etag.as_deref(), unix_now()).await,
                Err(e) => Outcome::Failed(e),
            };
            let _ = tx.send(UpdateMsg::Checked(outcome));
        });
    }

    fn on_checked(&mut self, outcome: Outcome) -> UpdateAction {
        self.checking = false;
        self.check_error = match &outcome {
            Outcome::Failed(reason) => Some(reason.clone()),
            Outcome::RateLimited { .. } => Some("HTTP 429".into()),
            _ => None,
        };
        self.record.apply(&outcome, unix_now());
        self.save_record();
        let label = match &outcome {
            Outcome::NotModified => "not_modified".to_string(),
            Outcome::Latest { version: Some(v), .. } => format!("latest={v}"),
            Outcome::Latest { version: None, .. } => "no_release".into(),
            Outcome::RateLimited { .. } => "rate_limited".into(),
            Outcome::Failed(e) => format!("failed error={e}"),
        };
        println!(
            "[daemon] update_check result={label} next_check_secs={}",
            self.record.next_check.saturating_sub(unix_now())
        );
        if !self.enabled {
            // Switched off while the request was on its way.
            return UpdateAction::None;
        }
        match outcome {
            Outcome::NotModified | Outcome::Latest { .. } => self.evaluate_record(),
            _ => self.machine.handle(UpdateEvent::CheckFailed),
        }
    }

    /// Tray item, notification click or `--update`.
    fn on_request(&mut self) -> UpdateAction {
        if !self.enabled {
            println!("[daemon] update_request ignored=disabled");
            return UpdateAction::None;
        }
        if self.machine.state() == &UpdateState::Idle {
            let now = unix_now();
            let recent = now.saturating_sub(self.record.last_check) < MIN_REQUEST_GAP_SECS;
            if self.checking || recent || !self.record.may_check_now(now) {
                println!("[daemon] update_request ignored=checked_recently");
            } else {
                println!("[daemon] update_request check_now=true");
                self.start_check();
            }
            return UpdateAction::None;
        }
        // Before the manual-mode check: a half-undone update may be the reason
        // that this install looks unusable.
        let repaired = if self.machine.is_busy() {
            Ok(())
        } else {
            self.install.repair(self.current, &SystemFiles, SwapMode::NATIVE)
        };
        let manual = self.can_install();
        if let Err(reason) = repaired {
            println!("[daemon] update_repair_failed error={reason}");
            use UpdateState as S;
            if let (Ok(()), S::Available { version, .. } | S::Failed { version, .. }) =
                (&manual, self.machine.state())
            {
                // No new download on top of a mixed pair; the next click tries again.
                return UpdateAction::NotifyFailed { version: *version, reason, rolled_back: false };
            }
        }
        if let Err(reason) = &manual {
            println!("[daemon] update_manual reason={reason}");
        }
        self.machine.handle(UpdateEvent::Click { manual: manual.is_err() })
    }

    fn start_download(&mut self, version: Version) {
        let Ok(key) = self.key.clone() else {
            return; // Not reachable: without a key every click is manual.
        };
        println!("[daemon] update_download version={version}");
        let (install, endpoints, current, tx) =
            (self.install.clone(), self.endpoints.clone(), self.current, self.tx.clone());
        self.download = Some(tokio::spawn(async move {
            let report = |event| {
                let _ = tx.send(UpdateMsg::Stage(event));
            };
            let result = install
                .stage(&endpoints, &key, current, version, &SystemProbe::default(), report)
                .await;
            let _ = tx.send(UpdateMsg::Staged(result));
        }));
    }

    /// Returns `false` if quitting has to wait for the end of a swap.
    pub async fn prepare_quit(&mut self) -> bool {
        match self.machine.handle(UpdateEvent::Quit) {
            UpdateAction::Quit => true,
            UpdateAction::CancelAndQuit => {
                if let Some(task) = self.download.take() {
                    task.abort();
                    let _ = task.await;
                }
                let _ = self.install.clear_staged();
                println!("[daemon] update_cancelled");
                true
            }
            _ => false,
        }
    }
}

/// What a start does before it binds the socket.
pub enum Startup {
    Continue,
    Exit,
}

/// Repairs an update that was cut off. Not for a start with `--after-update`.
pub async fn recover_at_start(install: &InstallDir) -> Startup {
    let recovery = install
        .recover(
            current_version(),
            &SystemProbe::default(),
            &SystemFiles,
            SwapMode::NATIVE,
            RECOVERY_WAIT,
        )
        .await;
    match recovery {
        Ok(Recovery::Nothing) => Startup::Continue,
        Ok(Recovery::Busy) => {
            println!("[daemon] update_recovery result=busy");
            Startup::Exit
        }
        Ok(Recovery::Relaunch) => {
            println!("[daemon] update_recovery result=relaunch_previous_version");
            let args: Vec<String> = std::env::args().skip(1).collect();
            let daemon = install.binary(hushbox_update::install::Binary::Daemon);
            match SystemLauncher.launch(&daemon, &args) {
                Ok(_) => Startup::Exit,
                Err(e) => {
                    println!("[daemon] update_relaunch_failed error={e}");
                    Startup::Continue
                }
            }
        }
        Ok(other) => {
            println!("[daemon] update_recovery result={other:?}");
            Startup::Continue
        }
        Err(e) => {
            println!("[daemon] update_recovery_failed error={e}");
            Startup::Continue
        }
    }
}

/// The new daemon, and the lock that keeps it from deleting the old files
/// before this process is gone.
pub struct Successor {
    process: Child,
    _lock: UpdateLock,
}

impl Daemon {
    pub async fn set_update_check(&mut self, on: bool) {
        let action = self.updater.set_enabled(on);
        self.run_update_action(action).await;
    }

    pub async fn request_update(&mut self) {
        let action = self.updater.on_request();
        self.run_update_action(action).await;
    }

    pub async fn handle_update(&mut self, msg: UpdateMsg) {
        let action = match msg {
            UpdateMsg::Checked(outcome) => self.updater.on_checked(outcome),
            UpdateMsg::Stage(StageEvent::Progress(p)) => {
                self.updater.machine.handle(UpdateEvent::Progress(p))
            }
            UpdateMsg::Stage(StageEvent::Downloaded) => {
                self.updater.machine.handle(UpdateEvent::Downloaded)
            }
            UpdateMsg::Staged(result) => {
                self.updater.download = None;
                self.updater.machine.handle(match result {
                    // An install closes every window: not while one is in use.
                    Ok(()) if self.slot.gmail_in_use() => UpdateEvent::Deferred,
                    Ok(()) => UpdateEvent::Verified,
                    Err(reason) => UpdateEvent::Failed { reason, rolled_back: false },
                })
            }
        };
        self.run_update_action(action).await;
    }

    /// Installs the update that waited, once the viewer of the closed Gmail
    /// window has ended.
    pub async fn apply_waiting_update(&mut self) {
        // A queued open is Gmail on its way.
        let unused = self.slot == crate::SlotState::Idle && self.queued_open.is_none();
        if !self.quitting && self.updater.is_waiting() && unused {
            let action = self.updater.machine.handle(UpdateEvent::Free);
            self.run_update_action(action).await;
        }
    }

    async fn run_update_action(&mut self, action: UpdateAction) {
        let mut next = action;
        if let UpdateAction::Apply(version) = next {
            next = match self.apply_update(version).await {
                Ok(successor) => {
                    // The machine stays in `Applying` until `finish_hand_over`.
                    self.successor = Some(successor);
                    self.quitting = true;
                    return;
                }
                Err(e) => self.updater.machine.handle(UpdateEvent::Failed {
                    reason: e.reason,
                    rolled_back: e.rolled_back,
                }),
            };
            self.updater.clean_up_tries = CLEAN_UP_TRIES;
        }
        match next {
            UpdateAction::NotifyAvailable { version, manual } => {
                let tag = version.tag();
                println!("[daemon] update_available version={version} manual={manual}");
                if self.updater.record.notified.as_ref() != Some(&tag)
                    && notify::notify_update_available(&version.to_string(), manual, self.cmd_tx.clone())
                {
                    self.updater.record.notified = Some(tag);
                    self.updater.save_record();
                }
            }
            UpdateAction::StartDownload(version) => self.updater.start_download(version),
            UpdateAction::NotifyWaiting(version) => {
                println!("[daemon] update_waiting version={version} until=gmail_closed");
                notify::notify_update_waiting(&version.to_string());
            }
            UpdateAction::OpenReleasePage(version) => open_page(&release_page_url(version)),
            UpdateAction::NotifyFailed { version, reason, rolled_back } => {
                println!(
                    "[daemon] update_failed version={version} rolled_back={rolled_back} reason={reason}"
                );
                notify::notify_update_failed(&version.to_string(), &reason, self.cmd_tx.clone());
            }
            _ => {}
        }
        self.mark_dirty();
        self.update_ui().await;
    }

    /// Swaps the files and starts the new daemon. On error this daemon serves
    /// again as before.
    async fn apply_update(&mut self, version: Version) -> Result<Successor, ApplyError> {
        let untouched = |reason: String| ApplyError { reason, rolled_back: true };
        let from = self.updater.current;
        println!("[daemon] update_apply from={from} to={version}");
        self.mark_dirty();
        self.update_ui().await;
        let install = self.updater.install.clone();
        let lock = install
            .try_lock()
            .map_err(untouched)?
            .ok_or_else(|| untouched("another update is running".into()))?;

        let show = matches!(
            self.slot,
            crate::SlotState::Visible { .. } | crate::SlotState::Spawning { mode: ViewerMode::View, .. }
        );
        self.stop_viewer().await;
        self.reset_slot();
        let show = self.stop_inbox().await || show;
        let settings = self.stop_settings().await;
        if let Err(e) = install.swap(&lock, from, version, &SystemFiles, SwapMode::NATIVE) {
            self.reopen(show, settings).await;
            return Err(e);
        }
        println!("[daemon] update_swapped from={from} to={version}");
        if let Some(tray) = self.tray.take() {
            tray.close().await;
        }
        if let Some(server) = self.ipc_server.take() {
            server.stop(&self.paths.socket_path).await;
        }
        let mut args = vec!["--after-update".to_string(), from.to_string()];
        if show {
            args.push("--show".into());
        }
        if settings {
            // The update was started there: come back with the new version.
            args.push("--settings".into());
        }
        if let Some(secs) = self.grace_arg {
            args.extend(["--grace-secs".to_string(), secs.to_string()]);
        }
        let started = Instant::now();
        let result = install
            .hand_over(
                &lock,
                from,
                version,
                &SystemLauncher,
                &args,
                HandoverLimits::default(),
                &SystemFiles,
                SwapMode::NATIVE,
            )
            .await;
        let elapsed = started.elapsed().as_millis();
        match result {
            Ok(process) => {
                println!("[daemon] update_committed new_pid={} after_ms={elapsed}", process.id());
                Ok(Successor { process, _lock: lock })
            }
            Err(e) => {
                println!("[daemon] update_rollback restored={} after_ms={elapsed}", e.rolled_back);
                self.resume_service().await;
                self.reopen(show, settings).await;
                Err(e)
            }
        }
    }

    /// Listener and tray of this daemon after a rollback.
    async fn resume_service(&mut self) {
        match ipc::bind_listener_waiting(&self.paths.socket_path, REBIND_WAIT).await {
            Ok(listener) => {
                self.ipc_server =
                    Some(ipc::IpcServer::start(listener, self.ipc_tx.clone(), self.auth.clone()));
            }
            Err(e) => {
                // Another daemon was started in the meantime and serves now.
                println!("[daemon] update_rebind_failed error={e}");
                self.quitting = true;
                return;
            }
        }
        self.tray = TrayHandle::spawn(self.ui_state.clone(), self.cmd_tx.clone()).await.ok();
        println!("[daemon] update_service_resumed tray={}", self.tray.is_some());
    }

    async fn reopen(&mut self, show: bool, settings: bool) {
        if show && !self.quitting {
            self.open_inbox().await;
        }
        if settings && !self.quitting {
            self.open_settings().await;
        }
    }

    /// Last step of the old daemon. `quit`: the user asked to quit while the
    /// files were being swapped, so the new daemon stops too.
    pub fn finish_hand_over(&mut self, mut successor: Successor, quit: bool) {
        if quit {
            self.updater.machine.handle(UpdateEvent::Quit);
        }
        let action = self.updater.machine.handle(UpdateEvent::Committed);
        if action == (UpdateAction::HandOver { stop_new: true }) {
            println!("[daemon] update_quit_forwarded pid={}", successor.process.id());
            SystemLauncher.request_stop(&mut successor.process);
        }
    }
}

/// Opens one of our constant release page URLs in the default browser.
fn open_page(url: &str) {
    println!("[daemon] update_open_release_page");
    #[cfg(target_os = "linux")]
    {
        let _ = tokio::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn();
    }
    #[cfg(windows)]
    {
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let (operation, file) = (wide("open"), wide(url));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = url;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Setup {
        dir: PathBuf,
        updater: Updater,
        rx: mpsc::UnboundedReceiver<UpdateMsg>,
        requests: Arc<AtomicUsize>,
    }

    /// An updater whose "GitHub" always announces v99.0.0. The install
    /// directory is a valid one, so only the key can force manual mode.
    fn setup(tag: &str, enabled: bool, key: &str) -> Setup {
        let dir = std::env::temp_dir().join(format!("hbx-dupd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let install = InstallDir::new(&dir);
        for binary in hushbox_update::install::Binary::SWAP_ORDER {
            std::fs::write(install.binary(binary), b"x").unwrap();
        }
        install.can_self_install().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.read(&mut [0u8; 4096]);
                let body = r#"{"tag_name":"v99.0.0","draft":false,"prerelease":false}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let updater = Updater::with(
            enabled,
            install,
            Endpoints::loopback(&base).unwrap(),
            TrustedKey::parse(key),
            dir.join("update.json"),
            tx,
        );
        Setup { dir, updater, rx, requests }
    }

    async fn check_result(s: &mut Setup) -> UpdateAction {
        match s.rx.recv().await {
            Some(UpdateMsg::Checked(outcome)) => s.updater.on_checked(outcome),
            _ => panic!("no check result"),
        }
    }

    #[tokio::test]
    async fn disabled_updater_makes_no_request() {
        let mut s = setup("off", false, "");
        s.updater.first_check = Instant::now();
        for _ in 0..3 {
            s.updater.tick();
            assert_eq!(s.updater.on_request(), UpdateAction::None);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!s.updater.checking);
        assert_eq!(s.requests.load(Ordering::SeqCst), 0);
        assert!(!s.dir.join("update.json").exists());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    #[tokio::test]
    async fn checks_after_the_start_delay_and_once_a_day() {
        let mut s = setup("daily", true, "");
        s.updater.tick();
        assert!(!s.updater.checking, "no check in the first two minutes");
        s.updater.first_check = Instant::now();
        s.updater.tick();
        s.updater.tick();
        assert!(matches!(check_result(&mut s).await, UpdateAction::NotifyAvailable { .. }));
        s.updater.tick();
        assert!(!s.updater.checking);
        assert_eq!(s.requests.load(Ordering::SeqCst), 1);

        // A restart offers the known release again without asking GitHub.
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut again = Updater::with(
            true,
            s.updater.install.clone(),
            s.updater.endpoints.clone(),
            TrustedKey::parse(""),
            s.dir.join("update.json"),
            tx,
        );
        again.first_check = Instant::now();
        again.tick();
        assert!(!again.checking);
        assert!(matches!(again.machine.state(), UpdateState::Available { .. }));
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    /// A failure reaches the settings screen in words the user understands,
    /// with the exact reason beside it.
    #[tokio::test]
    async fn failures_are_explained() {
        let mut s = setup("why", true, "");
        // Nothing listens on port 9.
        s.updater.endpoints = Endpoints::loopback("http://127.0.0.1:9").unwrap();
        s.updater.check_now();
        check_result(&mut s).await;
        let view = s.updater.view();
        assert!(view.last_failed && view.status == UpdateStatus::Idle);
        assert!(view.check_message.contains("연결하지 못했습니다"), "{}", view.check_message);
        assert!(view.check_reason.contains("error sending request"), "{}", view.check_reason);

        let version = Version::parse_tag("v99.0.0").unwrap();
        s.updater.on_checked(Outcome::Latest { version: Some(version), etag: None });
        assert!(s.updater.view().check_message.is_empty());
        s.updater.machine.handle(UpdateEvent::Click { manual: false });
        let reason = "replace hushbox-daemon.exe: (os error 32)";
        s.updater.machine.handle(UpdateEvent::Failed { reason: reason.into(), rolled_back: true });
        match s.updater.view().status {
            UpdateStatus::Failed { message, reason: shown, rolled_back: true, .. } => {
                assert!(message.contains("V3"), "{message}");
                assert_eq!(shown, reason);
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    /// The settings screen: a check never installs, and switching the daily
    /// check off stops every request and withdraws the offer at once.
    #[tokio::test]
    async fn settings_check_and_switch() {
        let mut s = setup("view", true, "");
        let view = s.updater.view();
        assert_eq!((view.status, view.last_check, view.check_after), (UpdateStatus::Idle, 0, 0));
        s.updater.check_now();
        assert_eq!(s.updater.view().status, UpdateStatus::Checking);
        check_result(&mut s).await;
        let view = s.updater.view();
        assert_eq!(view.status, UpdateStatus::Available { version: "v99.0.0".into(), manual: true });
        assert!(!view.last_failed);
        assert_eq!(view.check_after, view.last_check + MIN_REQUEST_GAP_SECS);
        // A damaged update.json must not end the daemon.
        let good = std::mem::replace(&mut s.updater.record.last_check, u64::MAX);
        let _ = s.updater.view();
        s.updater.record.last_check = good;

        // With an update on offer another check click does nothing.
        assert!(s.updater.has_offer());
        s.updater.check_now();
        assert!(!s.updater.checking && s.updater.download.is_none());
        assert!(s.updater.has_offer());

        assert_eq!(s.updater.set_enabled(false), UpdateAction::None);
        assert_eq!(s.updater.view().status, UpdateStatus::Off);
        assert!(!s.updater.has_offer());
        s.updater.first_check = Instant::now();
        s.updater.record.last_check = 0;
        s.updater.record.next_check = 0;
        s.updater.tick();
        s.updater.check_now();
        assert!(!s.updater.checking);

        // Back on: the known release is offered again, without a request.
        assert!(matches!(s.updater.set_enabled(true), UpdateAction::NotifyAvailable { .. }));
        assert!(s.updater.has_offer());
        assert_eq!(s.requests.load(Ordering::SeqCst), 1);

        // Switched off while a request is on its way: its answer is not offered.
        s.updater.set_enabled(false);
        assert_eq!(s.updater.on_checked(Outcome::NotModified), UpdateAction::None);
        assert!(!s.updater.has_offer());

        // `--mock` stays off whatever the setting says.
        s.updater.blocked = true;
        s.updater.set_enabled(true);
        assert_eq!(s.updater.view().status, UpdateStatus::Unavailable);
        s.updater.tick();
        s.updater.check_now();
        assert!(!s.updater.checking);
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    /// No key or a broken one must end in manual mode, never in a download
    /// without a signature check.
    #[tokio::test]
    async fn unusable_key_means_manual_mode() {
        for (tag, key) in [("nokey", ""), ("badkey", "RWnot-a-key")] {
            let mut s = setup(tag, true, key);
            assert_eq!(s.updater.on_request(), UpdateAction::None);
            let version = Version::new(99, 0, 0);
            assert_eq!(
                check_result(&mut s).await,
                UpdateAction::NotifyAvailable { version, manual: true }
            );
            assert_eq!(s.updater.on_request(), UpdateAction::OpenReleasePage(version));
            assert!(s.updater.download.is_none());
            assert!(!s.dir.join(".hushbox-update").exists());
            assert_eq!(s.requests.load(Ordering::SeqCst), 1);
            std::fs::remove_dir_all(&s.dir).unwrap();
        }
    }

    /// A click after a half-failed rollback restores the pair before anything
    /// is downloaded, and downloads nothing while that is impossible.
    #[tokio::test]
    async fn retry_repairs_a_partial_rollback_first() {
        use hushbox_update::install::Binary;
        let mut s = setup("repair", true, "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3");
        s.updater.on_request();
        check_result(&mut s).await;
        let version = Version::new(99, 0, 0);

        // The daemon is back, the viewer is still the new one.
        let install = s.updater.install.clone();
        install.prepare_staging().unwrap();
        let staging = s.dir.join(".hushbox-update");
        let backup = staging.join("old").join(Binary::Viewer.file_name());
        std::fs::create_dir(staging.join("old")).unwrap();
        std::fs::write(&backup, b"x").unwrap();
        std::fs::write(install.binary(Binary::Viewer), b"new").unwrap();
        let journal = |from: Version| {
            let text = format!(r#"{{"from":"{from}","to":"99.0.0","phase":"rolling_back"}}"#);
            std::fs::write(staging.join("journal.json"), text).unwrap();
        };

        // Backups of another version: refused, kept.
        journal(Version::new(0, 0, 1));
        let action = s.updater.on_request();
        assert!(matches!(action, UpdateAction::NotifyFailed { rolled_back: false, .. }), "{action:?}");
        assert_eq!(std::fs::read(&backup).unwrap(), b"x");
        s.updater.tick();
        assert!(backup.exists(), "the clean-up keeps it too");

        journal(current_version());
        assert_eq!(s.updater.on_request(), UpdateAction::StartDownload(version));
        for binary in Binary::SWAP_ORDER {
            assert_eq!(std::fs::read(install.binary(binary)).unwrap(), b"x");
        }
        assert!(!install.read_journal().unwrap().is_open());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    #[tokio::test]
    async fn quitting_cancels_a_download() {
        // Any well-formed key: this server never gets as far as a signature.
        let mut s = setup("quit", true, "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3");
        s.updater.on_request();
        check_result(&mut s).await;
        let version = Version::new(99, 0, 0);
        assert_eq!(s.updater.on_request(), UpdateAction::StartDownload(version));
        s.updater.start_download(version);
        assert_eq!(s.updater.on_request(), UpdateAction::None, "second click");
        assert!(s.updater.prepare_quit().await);
        assert!(s.updater.download.is_none());
        assert!(!s.dir.join(".hushbox-update/new").exists());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }
}
