//! The settings window. It is a viewer process of its own (`hushbox-viewer
//! settings`), outside the slot of the Gmail viewer, so an open settings
//! screen neither keeps Gmail alive nor is closed with it. Closing the window
//! ends the process; a minimized one ends after the same grace period.

use crate::autostart::Autostart;
use crate::{notify, slot, viewer, Daemon};
use hushbox_core::config::{wait_secs, Config};
use hushbox_core::ipc::{IpcMessage, ViewerMode};
use hushbox_core::preview::{new_mail_text, MailPreview};
use hushbox_core::settings::{
    AutostartState, SettingChange, SettingsState, SETTINGS_PROFILE_ID,
};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const STOP_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
enum Due {
    Nothing,
    /// It never said Hello.
    StartFailed,
    /// Minimized for the whole grace period.
    Retire,
    /// Told to stop, but still running.
    Kill,
}

/// Timers of the window process. An open window has none.
#[derive(Debug)]
enum Phase {
    Starting { since: Instant },
    Open,
    Minimized { since: Instant },
    Stopping { since: Instant, reopen: bool },
}

impl Phase {
    fn due(&self, now: Instant, grace_secs: u64) -> Due {
        match self {
            Self::Starting { since } if now >= *since + Duration::from_millis(slot::SPAWN_TIMEOUT_MS) => {
                Due::StartFailed
            }
            Self::Minimized { since } if now >= *since + wait_secs(grace_secs) => Due::Retire,
            Self::Stopping { since, .. } if now >= *since + STOP_WAIT => Due::Kill,
            _ => Due::Nothing,
        }
    }

    /// The window repeats its state now and then; a repeat changes nothing.
    fn window_state(&mut self, hidden: bool, now: Instant) {
        match self {
            Self::Open if hidden => *self = Self::Minimized { since: now },
            Self::Minimized { .. } if !hidden => *self = Self::Open,
            _ => {}
        }
    }
}

pub struct SettingsWindow {
    proc: viewer::ViewerProc,
    phase: Phase,
    /// Read when the page loads or changes it, not on every tick.
    autostart: AutostartState,
    error: Option<String>,
    test_sent: Option<bool>,
    last_sent: Option<SettingsState>,
}

impl SettingsWindow {
    async fn send(&self, msg: IpcMessage) {
        if let Some(tx) = &self.proc.out_tx {
            let _ = tx.send(msg).await;
        }
    }

    fn stopping(&self) -> bool {
        matches!(self.phase, Phase::Stopping { .. })
    }

    /// The window is on screen or about to be.
    fn is_showing(&self) -> bool {
        matches!(self.phase, Phase::Starting { .. } | Phase::Open)
    }
}

impl Daemon {
    pub async fn open_settings(&mut self) {
        if let Some(window) = self.settings.as_mut() {
            match &mut window.phase {
                Phase::Starting { .. } => {}
                Phase::Stopping { reopen, .. } => *reopen = true,
                Phase::Open | Phase::Minimized { .. } => {
                    window.phase = Phase::Open;
                    window.send(IpcMessage::Show { account_id: None, url: None }).await;
                }
            }
            return;
        }
        match viewer::spawn_viewer(&self.auth, SETTINGS_PROFILE_ID, ViewerMode::Settings, None, false, None).await {
            Ok(proc) => {
                println!("[daemon] settings_open pid={}", proc.pid);
                self.settings = Some(SettingsWindow {
                    proc,
                    phase: Phase::Starting { since: Instant::now() },
                    autostart: AutostartState::Off,
                    error: None,
                    test_sent: None,
                    last_sent: None,
                });
            }
            Err(e) => {
                println!("[daemon] settings_open_failed error={e}");
                notify::notify_viewer_error(self.cmd_tx.clone());
            }
        }
    }

    /// The window waits only a few seconds for its HelloAck.
    pub fn settings_starting(&self) -> bool {
        matches!(&self.settings, Some(SettingsWindow { phase: Phase::Starting { .. }, .. }))
    }

    pub fn is_settings_conn(&self, conn_id: u64) -> bool {
        self.settings.as_ref().is_some_and(|w| w.proc.conn_id == Some(conn_id))
    }

    pub async fn settings_hello(&mut self, conn_id: u64, out: mpsc::Sender<IpcMessage>) {
        let Some(window) = self.settings.as_mut() else {
            return;
        };
        if !matches!(window.phase, Phase::Starting { .. }) {
            return;
        }
        window.proc.conn_id = Some(conn_id);
        window.proc.out_tx = Some(out);
        window.phase = Phase::Open;
        window.send(IpcMessage::HelloAck).await;
    }

    /// The process ends on its own when its connection is gone.
    pub fn settings_disconnected(&mut self) {
        if let Some(window) = self.settings.as_mut() {
            window.proc.conn_id = None;
            window.proc.out_tx = None;
            if !window.stopping() {
                window.phase = Phase::Stopping { since: Instant::now(), reopen: false };
            }
        }
    }

    pub async fn handle_settings_message(&mut self, msg: IpcMessage) {
        let hidden = match msg {
            IpcMessage::WindowHidden => Some(true),
            IpcMessage::WindowShown => Some(false),
            _ => None,
        };
        if let Some(hidden) = hidden {
            if let Some(window) = self.settings.as_mut() {
                window.phase.window_state(hidden, Instant::now());
            }
            return;
        }
        let mut error = None;
        let mut test_sent = None;
        match msg {
            IpcMessage::SettingsLoad => {}
            IpcMessage::SettingsChange { change } => {
                error = self.change_setting(change).await.err();
                println!("[daemon] setting_changed {change:?} saved={}", error.is_none());
            }
            // Two messages on purpose: a check can never turn into an install.
            IpcMessage::SettingsCheckUpdate => self.updater.check_now(),
            IpcMessage::SettingsInstallUpdate => {
                if self.updater.has_offer() {
                    self.request_update().await;
                }
            }
            IpcMessage::SettingsTestNotification => {
                let mode = self.config.notification_preview;
                let (title, body) = new_mail_text(mode, None, 1, &[MailPreview::sample()]);
                let sent = notify::notify_test(&title, &body);
                println!("[daemon] test_notification sent={sent}");
                test_sent = Some(sent);
            }
            _ => return,
        }
        let autostart = self.autostart().state();
        if let Some(window) = self.settings.as_mut() {
            window.autostart = autostart;
            window.error = error;
            window.test_sent = test_sent;
            // Answer even if nothing changed: the page waits for it.
            window.last_sent = None;
        }
        self.push_settings().await;
    }

    fn autostart(&self) -> Autostart {
        Autostart::new(self.updater.daemon_binary())
    }

    /// Saves first, so a value that is in effect is also on disk.
    async fn change_setting(&mut self, change: SettingChange) -> Result<(), String> {
        change.validate()?;
        if let SettingChange::Autostart(on) = change {
            return self.autostart().set(on);
        }
        Config::change_file(&self.paths.config_file, change)?;
        self.config.apply(change);
        match change {
            SettingChange::UpdateCheck(on) => self.set_update_check(on).await,
            SettingChange::Notifications(on) => notify::set_enabled(on),
            SettingChange::GraceSecs(_) => {
                // The newer choice wins over `--grace-secs`, also after an update.
                self.grace_arg = None;
                // A hidden Gmail window starts its wait again with the new time.
                self.grace_deadline = None;
                self.sync_deadlines(Instant::now());
            }
            // Read when the next notification is made.
            SettingChange::NotificationPreview(_) | SettingChange::Autostart(_) => {}
        }
        self.mark_dirty();
        Ok(())
    }

    fn settings_state(&self, window: &SettingsWindow) -> SettingsState {
        SettingsState {
            version: env!("CARGO_PKG_VERSION").into(),
            update_check: self.config.update_check,
            notifications: self.config.notifications,
            notification_preview: self.config.notification_preview,
            grace_secs: self.config.grace_secs,
            autostart: window.autostart,
            update: self.updater.view(),
            error: window.error.clone(),
            test_sent: window.test_sent,
        }
    }

    /// Sends the values to the page when they differ from what it shows.
    pub async fn push_settings(&mut self) {
        let Some(window) = &self.settings else {
            return;
        };
        if window.proc.out_tx.is_none() {
            return;
        }
        let state = self.settings_state(window);
        if window.last_sent.as_ref() == Some(&state) {
            return;
        }
        window.send(IpcMessage::SettingsState { state: state.clone() }).await;
        if let Some(window) = self.settings.as_mut() {
            window.last_sent = Some(state);
        }
    }

    pub async fn tick_settings(&mut self) {
        let grace_secs = self.config.grace_secs;
        let Some(window) = self.settings.as_mut() else {
            return;
        };
        if let Ok(Some(status)) = window.proc.child.try_wait() {
            println!("[daemon] settings_closed pid={} code={:?}", window.proc.pid, status.code());
            let failed = matches!(window.phase, Phase::Starting { .. });
            let reopen = matches!(window.phase, Phase::Stopping { reopen: true, .. });
            self.settings = None;
            self.auth.clear_for(ViewerMode::Settings);
            if failed {
                notify::notify_viewer_error(self.cmd_tx.clone());
            }
            if reopen {
                self.open_settings().await;
            }
            return;
        }
        match window.phase.due(Instant::now(), grace_secs) {
            Due::Nothing => {}
            Due::Retire => {
                println!("[daemon] settings_retired reason=minimized");
                window.phase = Phase::Stopping { since: Instant::now(), reopen: false };
                window
                    .send(IpcMessage::Shutdown { deadline_ms: STOP_WAIT.as_millis() as u64 })
                    .await;
            }
            due @ (Due::StartFailed | Due::Kill) => {
                println!("[daemon] settings_killed reason={due:?}");
                viewer::kill_proc(&mut window.proc);
                if due == Due::StartFailed {
                    // The exit is seen, and reported, on the next tick.
                    return;
                }
            }
        }
        self.push_settings().await;
    }

    /// Ends the window process before a quit or an update. Returns whether
    /// the window was on screen.
    pub async fn stop_settings(&mut self) -> bool {
        let Some(mut window) = self.settings.take() else {
            return false;
        };
        window
            .send(IpcMessage::Shutdown { deadline_ms: STOP_WAIT.as_millis() as u64 })
            .await;
        if tokio::time::timeout(STOP_WAIT, window.proc.child.wait()).await.is_err() {
            viewer::kill_proc(&mut window.proc);
            let _ = tokio::time::timeout(Duration::from_secs(1), window.proc.child.wait()).await;
        }
        self.auth.clear_for(ViewerMode::Settings);
        window.is_showing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: u64 = 60;

    fn after(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    #[test]
    fn open_window_is_never_retired() {
        let mut phase = Phase::Open;
        phase.window_state(false, Instant::now());
        assert_eq!(phase.due(after(10 * 24 * 3600), GRACE), Due::Nothing);
    }

    #[test]
    fn minimized_window_is_retired_after_the_grace_period() {
        let start = Instant::now();
        let mut phase = Phase::Open;
        phase.window_state(true, start);
        // The repeated report must not start the wait again.
        phase.window_state(true, start + Duration::from_secs(45));
        assert_eq!(phase.due(start + Duration::from_secs(59), GRACE), Due::Nothing);
        assert_eq!(phase.due(start + Duration::from_secs(GRACE), GRACE), Due::Retire);
        // A shorter period takes effect while the window is minimized.
        assert_eq!(phase.due(start + Duration::from_secs(10), 10), Due::Retire);
        phase.window_state(false, start + Duration::from_secs(50));
        assert_eq!(phase.due(start + Duration::from_secs(2 * GRACE), GRACE), Due::Nothing);
    }

    #[test]
    fn huge_grace_period_never_ends_and_never_panics() {
        let mut phase = Phase::Open;
        phase.window_state(true, Instant::now());
        assert_eq!(phase.due(after(10 * 24 * 3600), u64::MAX), Due::Nothing);
    }

    #[test]
    fn start_and_stop_have_a_time_limit() {
        let since = Instant::now();
        let starting = Phase::Starting { since };
        assert_eq!(starting.due(since, GRACE), Due::Nothing);
        assert_eq!(starting.due(after(16), GRACE), Due::StartFailed);
        let mut stopping = Phase::Stopping { since, reopen: false };
        stopping.window_state(false, since);
        assert_eq!(stopping.due(since, GRACE), Due::Nothing);
        assert_eq!(stopping.due(after(4), GRACE), Due::Kill);
    }
}
