//! The list window (`hushbox-viewer inbox`): plain toolkit widgets, no WebView
//! and no Tauri, so it can stay open at a small memory cost. It shows what the
//! daemon sends and names a mail by its id; it never sees an address, a cookie
//! or the network. Closing it minimizes it, so it stays in the dock or taskbar.

#[cfg(windows)]
mod canvas;
mod icon;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, test))]
mod mark;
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
use hushbox_core::inbox::{long_time, short_time, status_line, InboxState, InboxStatus, INBOX_PROFILE_ID};
use icon::Icon;
use model::{badge, Empty, Model};
use hushbox_core::ipc::ViewerMode;
use hushbox_core::paths::AppPaths;

pub fn run() -> Result<(), String> {
    let paths = AppPaths::from_env()?;
    // No window before the daemon has accepted the token.
    let client = connect_daemon(&paths, INBOX_PROFILE_ID, ViewerMode::Inbox)?;
    window::run(client, paths.window_file())
}

const REFRESH: &str = "새로고침";
const OPEN_GMAIL: &str = "Gmail 열기";
const CLOSE_GMAIL: &str = "Gmail 닫기";
const SETTINGS: &str = "설정";
const REFRESHING: &str = "확인 중";
const TITLE: &str = "받은편지함";
const ALL: &str = "전체 받은편지함";
const ACCOUNTS: &str = "계정";
const SEARCH: &str = "메일 검색";
const SEARCH_HELP: &str = "from:보낸 사람, account:계정 이름으로 좁힐 수 있습니다";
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

/// Colours as 0xRRGGBB. They follow the neutral theme of Astryx, Meta's design
/// system: greys without a tint, and one blue for what is new, marked or has
/// the keyboard. `dist/settings.css` has the same ones.
#[derive(Clone, Copy)]
struct Look {
    /// The ground of the window and the sidebar.
    side: u32,
    side_hover: u32,
    /// The selected account.
    side_here: u32,
    /// The panel with the list and the preview.
    panel: u32,
    hover: u32,
    /// The selected mail.
    chosen: u32,
    line: u32,
    /// The search field and the buttons beside the main one.
    field: u32,
    field_hover: u32,
    ink: u32,
    dim: u32,
    /// The main button.
    fill: u32,
    fill_hover: u32,
    on_fill: u32,
    /// The one accent.
    mark: u32,
    /// Behind marked words.
    tint: u32,
    /// The thumb of a scroll bar.
    thumb: u32,
    thumb_hover: u32,
}

const DARK: Look = Look {
    side: 0x1b1b1b,
    side_hover: 0x262626,
    side_here: 0x303030,
    panel: 0x262626,
    hover: 0x2d2d2d,
    chosen: 0x373737,
    line: 0x3c3c3c,
    field: 0x303030,
    field_hover: 0x3c3c3c,
    ink: 0xf1f1f1,
    dim: 0xababab,
    fill: 0xf1f1f1,
    fill_hover: 0xd4d4d4,
    on_fill: 0x111111,
    mark: 0x88bcff,
    tint: 0x2b486c,
    thumb: 0x5e5e5e,
    thumb_hover: 0x848484,
};

const LIGHT: Look = Look {
    side: 0xf1f1f1,
    side_hover: 0xeaeaea,
    side_here: 0xe2e2e2,
    panel: 0xffffff,
    hover: 0xf8f8f8,
    chosen: 0xf1f1f1,
    line: 0xe2e2e2,
    field: 0xf1f1f1,
    field_hover: 0xe2e2e2,
    ink: 0x111111,
    dim: 0x5e5e5e,
    fill: 0x1b1b1b,
    fill_hover: 0x474747,
    on_fill: 0xffffff,
    mark: 0x0067ce,
    tint: 0xb9d7ff,
    thumb: 0xb9b9b9,
    thumb_hover: 0x848484,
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

/// Below the title of the list: how many mails there are and how it stands.
fn list_status(model: &Model) -> String {
    let Some(state) = model.state() else { return String::new() };
    let status = status_line(state, Some(mail_time(state.synced_at)).filter(|t| !t.is_empty()));
    let Some(count) = badge(model.count()) else { return status };
    match model.mails().len() {
        _ if model.searching() => format!("{count}통 찾음"),
        shown if model.leaves_out() => format!("읽지 않음 {count} 중 최근 {shown} · {status}"),
        _ => format!("읽지 않음 {count} · {status}"),
    }
}

/// The sign above the text of an empty list.
fn empty_icon(kind: Empty, state: Option<&InboxState>) -> Icon {
    match state.map(|state| (state.opening, state.status)) {
        _ if kind == Empty::Search => Icon::Search,
        Some((false, InboxStatus::Ok)) => Icon::Check,
        Some((false, InboxStatus::Offline)) => Icon::Offline,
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

    /// Contrast of two colours as in WCAG.
    fn contrast(a: u32, b: u32) -> f64 {
        let light = |color: u32| {
            let part = |shift: u32| {
                let part = f64::from(color >> shift & 0xff) / 255.0;
                if part <= 0.04045 { part / 12.92 } else { ((part + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0) + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn text_can_be_read_on_every_ground() {
        for look in [LIGHT, DARK] {
            let sides = [look.side, look.side_hover, look.side_here];
            let panels = [look.panel, look.hover, look.chosen, look.field];
            for ground in sides.into_iter().chain(panels) {
                for text in [look.ink, look.dim] {
                    assert!(contrast(text, ground) >= 4.5, "{text:06x} on {ground:06x}");
                }
            }
            let more = panels.map(|ground| (look.mark, ground));
            let fills = [look.fill, look.fill_hover].map(|ground| (look.on_fill, ground));
            for (text, ground) in more.into_iter().chain(fills).chain([(look.ink, look.tint), (look.ink, look.field_hover)]) {
                assert!(contrast(text, ground) >= 4.5, "{text:06x} on {ground:06x}");
            }
        }
    }

    #[test]
    fn a_time_becomes_local_text() {
        assert_eq!(mail_time(0), "");
        assert!(mail_time(now()).starts_with("오"));
        assert!(full_time(now()).starts_with("오늘 오"));
        assert_eq!(mail_time(i64::MAX), "");
        assert_eq!(mail_time(i64::MIN), "");
    }
}
