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
use hushbox_core::inbox::{arrived, short_time, status_line, InboxMail, InboxState, InboxStatus, INBOX_PROFILE_ID, TONES};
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
const REFRESHING: &str = "확인 중";
const TITLE: &str = "받은편지함";
/// On a mail that came in while the window was open.
const NEW: &str = "새 메일";

/// The mails keep to a column of this width in the middle of a wide window.
const COLUMN: i32 = 760;

/// Colours as 0xRRGGBB. `dist/settings.css` has the same ones.
#[derive(Clone, Copy)]
struct Look {
    ground: u32,
    panel: u32,
    hover: u32,
    line: u32,
    control: u32,
    ink: u32,
    dim: u32,
    /// Dots and frames.
    mark: u32,
    /// Behind the text of the main button and of the "new" badge.
    fill: u32,
    on_fill: u32,
    /// Behind a mail that is new.
    tint: u32,
}

const DARK: Look = Look {
    ground: 0x1c1c1e,
    panel: 0x242528,
    hover: 0x2c2e33,
    line: 0x3c3f44,
    control: 0x323438,
    ink: 0xf0f0f0,
    dim: 0xa0a4ac,
    mark: 0x4285f4,
    fill: 0x2f6be0,
    on_fill: 0xffffff,
    tint: 0x2d374b,
};

const LIGHT: Look = Look {
    ground: 0xf4f5f7,
    panel: 0xffffff,
    hover: 0xf0f3f9,
    line: 0xdfe2e7,
    control: 0xe4e6eb,
    ink: 0x1c1c1e,
    dim: 0x5f636b,
    mark: 0x2f6be0,
    fill: 0x2f6be0,
    on_fill: 0xffffff,
    tint: 0xe3ecfd,
};

/// Behind the white initial of a sender.
const TONE_COLORS: [u32; TONES] = [0x3367d6, 0xc5431a, 0x0b8043, 0x8e24aa, 0xb3405a, 0x00727a];

/// Which mails to mark as new: those that came in since the user last left
/// the window.
#[derive(Default)]
struct Fresh(Vec<InboxMail>);

impl Fresh {
    fn update(&mut self, before: Option<&InboxState>, after: &InboxState) {
        if let Some(before) = before {
            self.0.extend(arrived(before, after));
        }
        self.0.retain(|mail| after.mails.contains(mail));
    }

    fn has(&self, mail: &InboxMail) -> bool {
        self.0.contains(mail)
    }
}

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

/// The sign in the circle above the text of an empty list.
fn empty_mark(state: &InboxState) -> &'static str {
    match state.status {
        _ if state.opening => "…",
        InboxStatus::Ok => "✓",
        InboxStatus::Checking => "…",
        InboxStatus::Offline => "!",
        InboxStatus::NeedLogin => "→",
    }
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
