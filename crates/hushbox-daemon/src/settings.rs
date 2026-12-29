//! The settings window. It is a viewer process of its own (`hushbox-viewer
//! settings`), outside the slot of the Gmail viewer, so an open settings
//! screen neither keeps Gmail alive nor is closed with it. Closing the window
//! ends the process; a minimized one stays.

use crate::autostart::Autostart;
use crate::{notify, slot, viewer, Daemon};
use hushbox_core::config::Config;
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
    /// Told to stop, but still running.
    Kill,
}

/// Timers of the window process. An open or minimized window has none.
#[derive(Debug)]
enum Phase {
    Starting { since: Instant },
    Open,
    Stopping { since: Instant, reopen: bool },
}

impl Phase {
    /// When the time limit of this phase ends.
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Starting { since } => Some(*since + Duration::from_millis(slot::SPAWN_TIMEOUT_MS)),
            Self::Stopping { since, .. } => Some(*since + STOP_WAIT),
            Self::Open => None,
        }
    }

    fn due(&self, now: Instant) -> Due {
        match self {
            _ if self.deadline().is_none_or(|limit| now < limit) => Due::Nothing,
            Self::Starting { .. } => Due::StartFailed,
            _ => Due::Kill,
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
    pub fn child(&mut self) -> &mut tokio::process::Child {
        &mut self.proc.child
    }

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
                Phase::Open => {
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

    /// When the window process has to be looked at without an event.
    pub fn settings_deadline(&self) -> Option<Instant> {
        self.settings.as_ref()?.phase.deadline()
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
        let mut error = None;
        let mut test_sent = None;
        match msg {
            IpcMessage::SettingsLoad => {}
            IpcMessage::SettingsChange { change } => {
                // Its Debug form names the setting, never a sender.
                let name = format!("{change:?}");
                error = self.change_setting(change).await.err();
                println!("[daemon] setting_changed {name} saved={}", error.is_none());
            }
            // Two messages on purpose: a check can never turn into an install.
            IpcMessage::SettingsCheckUpdate => self.updater.check_now(),
            IpcMessage::SettingsInstallUpdate => {
                if self.updater.has_offer() {
                    self.request_update().await;
                }
            }
            IpcMessage::SettingsOpenReleasePage => self.updater.open_release_page(),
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
    pub(crate) async fn change_setting(&mut self, change: SettingChange) -> Result<(), String> {
        change.validate()?;
        if let SettingChange::Autostart(on) = change {
            return self.autostart().set(on);
        }
        let saved = Config::change_file(&self.paths.config_file, &change)?;
        self.config.apply(&change);
        // Lists edited by hand since the start are taken over, so the
        // settings screen shows what the file holds.
        self.config.mute = saved.mute;
        self.config.labels = saved.labels;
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
            SettingChange::NotificationPreview(_)
            | SettingChange::Autostart(_)
            | SettingChange::Mute(_)
            | SettingChange::Unmute(_) => {}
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
            mute: self.config.mute.clone(),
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
        match window.phase.due(Instant::now()) {
            Due::Nothing => {}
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

    fn after(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    #[test]
    fn open_window_is_never_retired() {
        assert_eq!(Phase::Open.due(after(10 * 24 * 3600)), Due::Nothing);
    }

    #[test]
    fn only_a_start_or_a_stop_wakes_the_daemon() {
        let since = Instant::now();
        assert_eq!(Phase::Open.deadline(), None);
        assert!(Phase::Starting { since }.deadline().is_some_and(|d| d > since));
        assert_eq!(Phase::Stopping { since, reopen: false }.deadline(), Some(since + STOP_WAIT));
    }

    #[test]
    fn start_and_stop_have_a_time_limit() {
        let since = Instant::now();
        let starting = Phase::Starting { since };
        assert_eq!(starting.due(since), Due::Nothing);
        assert_eq!(starting.due(after(16)), Due::StartFailed);
        let stopping = Phase::Stopping { since, reopen: false };
        assert_eq!(stopping.due(since), Due::Nothing);
        assert_eq!(stopping.due(after(4)), Due::Kill);
    }
}
