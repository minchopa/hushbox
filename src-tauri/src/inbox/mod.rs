//! The list window (`hushbox-viewer inbox`): plain toolkit widgets, no WebView
//! and no Tauri, so it can stay open at a small memory cost. It shows what the
//! daemon sends and names a mail by its id; it never sees an address, a cookie
//! or the network. Closing it minimizes it, so it stays in the dock or taskbar.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as window;
#[cfg(target_os = "linux")]
pub use linux::insist;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as window;

use crate::connect_daemon;
use hushbox_core::inbox::{short_time, status_line, InboxState, INBOX_PROFILE_ID};
use hushbox_core::ipc::ViewerMode;
use hushbox_core::paths::AppPaths;

pub fn run() -> Result<(), String> {
    let paths = AppPaths::from_env()?;
    // No window before the daemon has accepted the token.
    let client = connect_daemon(&paths, INBOX_PROFILE_ID, ViewerMode::Inbox)?;
    window::run(client)
}

const REFRESH: &str = "새로고침";
const OPEN_GMAIL: &str = "Gmail 열기";
const CLOSE_GMAIL: &str = "Gmail 닫기";
const SETTINGS: &str = "설정";
const REFRESHING: &str = "메일을 확인하는 중입니다";

/// The time of a mail as shown; empty if unknown.
fn mail_time(time: i64) -> String {
    match (window::local_time(time), window::local_time(now())) {
        (Some(time), Some(now)) => short_time(time, now),
        _ => String::new(),
    }
}

fn status_text(state: &InboxState) -> String {
    status_line(state, Some(mail_time(state.synced_at)).filter(|t| !t.is_empty()))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_becomes_local_text() {
        assert_eq!(mail_time(0), "");
        assert_eq!(mail_time(now()).len(), "00:00".len());
        assert_eq!(mail_time(i64::MAX), "");
        assert_eq!(mail_time(i64::MIN), "");
    }
}
