use std::sync::{Arc, Mutex};

pub type TrayCommandSender = tokio::sync::mpsc::UnboundedSender<TrayCommand>;

#[derive(Debug, Clone)]
pub enum TrayCommand {
    /// Opens the account with this email (its /mail/u/N/ in the one
    /// viewer). An empty or unknown email opens Gmail as it is.
    Open(String),
    CheckNow,
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct AccountUi {
    /// The account email: the label in the tray and the id of its item.
    pub email: String,
    pub unread: usize,
}

#[derive(Debug, Clone, Default)]
pub struct UiState {
    /// Accounts signed in to the shared Google session, in u/N order.
    pub accounts: Vec<AccountUi>,
    pub status: String,
    pub has_unread: bool,
    /// The shared session needs a new sign-in.
    pub need_login: bool,
    pub offline: bool,
    /// The last poll succeeded, so opening a named account can work.
    pub session_ok: bool,
}

pub type SharedUiState = Arc<Mutex<UiState>>;

/// Tray icon state. Order matches the frames in `src-tauri/icons/tray.rgba`
/// (see scripts/icons.py).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Normal,
    Unread,
    Login,
    Offline,
}

impl Badge {
    /// Straight RGBA pixels of the given badge at 16, 20, 24 or 32 px.
    pub fn rgba(self, size: usize) -> &'static [u8] {
        const DATA: &[u8; 36096] = include_bytes!("../../../../src-tauri/icons/tray.rgba");
        let offset = match size {
            16 => 0,
            20 => 16 * 16,
            24 => 16 * 16 + 20 * 20,
            32 => 16 * 16 + 20 * 20 + 24 * 24,
            _ => unreachable!("unsupported tray size"),
        };
        let len = size * size * 4;
        let start = offset * 4 * 4 + self as usize * len;
        &DATA[start..start + len]
    }
}

impl UiState {
    /// Shows a plain "Gmail 열기" item: named accounts cannot open right now.
    pub fn needs_plain_open(&self) -> bool {
        self.accounts.is_empty() || !self.session_ok
    }

    pub fn badge(&self) -> Badge {
        if self.need_login {
            Badge::Login
        } else if self.offline {
            Badge::Offline
        } else if self.has_unread {
            Badge::Unread
        } else {
            Badge::Normal
        }
    }
}

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "linux")]
pub struct TrayHandle {
    handle: ksni::Handle<linux::LinuxTray>,
    state: SharedUiState,
}

#[cfg(target_os = "linux")]
impl TrayHandle {
    pub async fn spawn(
        state: SharedUiState,
        cmd_tx: TrayCommandSender,
    ) -> Result<Self, String> {
        use ksni::TrayMethods;
        let tray = linux::LinuxTray::new(state.clone(), cmd_tx);
        // Keep watching D-Bus for org.kde.StatusNotifierWatcher if it is not
        // yet running at daemon startup (e.g. desktop login race or GNOME
        // AppIndicators enabled later). Headless sessions without a D-Bus
        // session bus still fail immediately and run without a tray.
        let handle = tray
            .assume_sni_available(true)
            .spawn()
            .await
            .map_err(|e| format!("tray: {e}"))?;
        Ok(Self { handle, state })
    }

    pub async fn refresh(&self) {
        let _ = self.handle.update(|_tray| ()).await;
    }

    pub fn state(&self) -> &SharedUiState {
        &self.state
    }
}

#[cfg(windows)]
pub struct TrayHandle {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    state: SharedUiState,
}

#[cfg(windows)]
impl TrayHandle {
    pub async fn spawn(
        state: SharedUiState,
        cmd_tx: TrayCommandSender,
    ) -> Result<Self, String> {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let state_clone = state.clone();
        let stop_clone = stop.clone();
        let thread = std::thread::spawn(move || {
            windows::run_tray_thread(state_clone, cmd_tx, stop_clone, ready_tx)
        });
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                thread: Some(thread),
                state,
            }),
            Ok(Err(e)) => {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = thread.join();
                Err("tray init timeout".into())
            }
        }
    }

    pub async fn refresh(&self) {}

    pub fn state(&self) -> &SharedUiState {
        &self.state
    }
}

#[cfg(windows)]
impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub struct TrayHandle;

#[cfg(not(any(target_os = "linux", windows)))]
impl TrayHandle {
    pub async fn spawn(
        _state: SharedUiState,
        cmd_tx: TrayCommandSender,
    ) -> Result<Self, String> {
        let _keep = cmd_tx;
        Ok(Self)
    }

    pub async fn refresh(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_frames_cover_the_asset() {
        for size in [16, 20, 24, 32] {
            for badge in [Badge::Normal, Badge::Unread, Badge::Login, Badge::Offline] {
                assert_eq!(badge.rgba(size).len(), size * size * 4);
            }
        }
        // The last frame ends exactly at the end of the file.
        let end = (16 * 16 + 20 * 20 + 24 * 24) * 16 + 4 * 32 * 32 * 4;
        assert_eq!(end, 36096);
    }

    #[test]
    fn badge_priority() {
        let mut ui = UiState::default();
        assert_eq!(ui.badge(), Badge::Normal);
        ui.has_unread = true;
        assert_eq!(ui.badge(), Badge::Unread);
        ui.offline = true;
        assert_eq!(ui.badge(), Badge::Offline);
        ui.need_login = true;
        assert_eq!(ui.badge(), Badge::Login);
    }
}
