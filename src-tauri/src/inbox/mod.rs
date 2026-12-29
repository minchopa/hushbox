//! The list window (`hushbox-viewer inbox`): plain toolkit widgets, no WebView
//! and no Tauri, so it can stay open at a small memory cost. It shows what the
//! daemon sends and names a mail by its id; it never sees an address, a cookie
//! or the network. Closing it minimizes it, so it stays in the dock or taskbar.

mod icon;
#[cfg(target_os = "linux")]
mod linux;
mod model;
#[cfg(target_os = "linux")]
use linux as window;
#[cfg(target_os = "linux")]
pub use linux::insist;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as window;

use crate::connect_daemon;
use hushbox_core::inbox::{long_time, short_time, status_line, InboxState, InboxStatus, INBOX_PROFILE_ID, TONES};
use icon::Icon;
use model::{Empty, Model};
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
const ALL: &str = "전체 받은편지함";
const ACCOUNTS: &str = "계정 필터";
const SEARCH: &str = "메일 검색...";
const OPEN_MAIL: &str = "Gmail에서 열기";
const REPLY: &str = "답장";
const REPLY_HELP: &str = "보낸 사람에게 보낼 새 초안을 Gmail에서 엽니다";
/// Gmail's feed has only the start of a mail.
const PART: &str = "메일의 앞부분입니다. 전체 내용은 Gmail에서 보세요.";
const NO_TEXT: &str = "미리 볼 내용이 없습니다. Gmail에서 열어 확인하세요.";
/// On a mail that came in while the window was open.
const NEW: &str = "새 메일";

/// The first size of the window, and the smallest one.
const SIZE: (i32, i32) = (1180, 760);
const MIN_SIZE: (i32, i32) = (440, 380);

/// Colours as 0xRRGGBB. `dist/settings.css` has the same ones.
#[derive(Clone, Copy)]
struct Look {
    side: u32,
    list: u32,
    preview: u32,
    /// Behind the text of the mail in the preview.
    card: u32,
    hover: u32,
    line: u32,
    control: u32,
    ink: u32,
    dim: u32,
    /// Dots, frames and the bar on the selected mail.
    mark: u32,
    /// Behind the text of the main button.
    fill: u32,
    on_fill: u32,
    /// The selected mail.
    chosen: u32,
    /// The selected account.
    here: u32,
    /// The numbers in the sidebar.
    badge: u32,
    on_badge: u32,
    /// "New" on a mail.
    tint: u32,
    on_tint: u32,
    /// Circles with the initial of a sender: ground and letter.
    tones: [(u32, u32); TONES],
}

const DARK: Look = Look {
    side: 0x16171a,
    list: 0x1d1f23,
    preview: 0x191b1f,
    card: 0x222429,
    hover: 0x26292f,
    line: 0x30333a,
    control: 0x282b31,
    ink: 0xf1f2f4,
    dim: 0xa3a8b2,
    mark: 0x3b82f6,
    fill: 0x2563eb,
    on_fill: 0xffffff,
    chosen: 0x22304a,
    here: 0x282a30,
    badge: 0x2563eb,
    on_badge: 0xffffff,
    tint: 0x1f3a68,
    on_tint: 0x9cc3ff,
    tones: [
        (0x3f5480, 0xe3ebff),
        (0x35606b, 0xdaf3f8),
        (0x57507f, 0xe9e5ff),
        (0x3f6350, 0xdcf5e6),
        (0x6e5148, 0xffe8df),
        (0x4d5563, 0xeceff4),
    ],
};

const LIGHT: Look = Look {
    side: 0xf5f6f8,
    list: 0xffffff,
    preview: 0xffffff,
    card: 0xffffff,
    hover: 0xf5f7fa,
    line: 0xe3e6ea,
    control: 0xffffff,
    ink: 0x15181d,
    dim: 0x5d6470,
    mark: 0x2563eb,
    fill: 0x2563eb,
    on_fill: 0xffffff,
    chosen: 0xebf3fe,
    here: 0xe4e8ee,
    badge: 0xd9dee6,
    on_badge: 0x384150,
    tint: 0xd8e6fd,
    on_tint: 0x1d4ed8,
    tones: [
        (0xd9e5fd, 0x1e429f),
        (0xd3eef3, 0x0f5663),
        (0xe5e0fb, 0x4c3699),
        (0xd7f0e0, 0x1c5c37),
        (0xfbe3d9, 0x8a3b1c),
        (0xe3e6eb, 0x3b4452),
    ],
};

/// The time of a mail as shown; empty if unknown.
fn mail_time(time: i64) -> String {
    match (window::local_time(time), window::local_time(now())) {
        (Some(time), Some(now)) => short_time(time, now),
        _ => String::new(),
    }
}

/// The date and time of a mail; empty if unknown.
fn full_time(time: i64) -> String {
    match (window::local_time(time), window::local_time(now())) {
        (Some(time), Some(now)) => long_time(time, now),
        _ => String::new(),
    }
}

/// Beside the title of the list. It also says when the feed leaves mails out.
fn list_status(model: &Model) -> String {
    let Some(state) = model.state() else { return String::new() };
    let status = status_line(state, Some(mail_time(state.synced_at)).filter(|t| !t.is_empty()));
    match model.mails().len() {
        shown if model.leaves_out() => format!("최근 {shown}통 · {status}"),
        _ => status,
    }
}

/// The sign in the circle above the text of an empty list.
fn empty_icon(kind: Empty, state: Option<&InboxState>) -> Icon {
    match state.map(|state| (state.opening, state.status)) {
        _ if kind == Empty::Search => Icon::Search,
        Some((false, InboxStatus::Ok)) => Icon::Check,
        Some((false, InboxStatus::Offline)) => Icon::Alert,
        Some((false, InboxStatus::NeedLogin)) => Icon::Person,
        _ => Icon::Wait,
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
        assert!(mail_time(now()).starts_with("오"));
        assert!(full_time(now()).starts_with("오늘 오"));
        assert_eq!(mail_time(i64::MAX), "");
        assert_eq!(mail_time(i64::MIN), "");
    }
}
