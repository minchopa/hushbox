//! The list window: the newest unread mails of every account, as the Atom
//! feed of the regular poll brings them. The daemon keeps them in memory only
//! and drops them with the account or the sign-in.
//!
//! The feed holds unread mails of the inbox, 20 at most. A mail that was read
//! leaves the list with the next poll.

use crate::atom::AtomEntry;
use crate::preview::MailPreview;
use crate::service::{is_allowed_host, mail_url_for};
use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

/// Id of the list window for the daemon's sign-in of its processes. The window
/// has no WebView and so no profile folder.
pub const INBOX_PROFILE_ID: &str = "inbox";

/// Mails kept for each account.
pub const MAX_ACCOUNT_MAILS: usize = 20;
/// Mails shown, the newest of all accounts. It also keeps one state far below
/// the size limit of an IPC frame.
pub const MAX_SHOWN_MAILS: usize = 100;

/// One mail as the list shows it. All text is one line of plain text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxMail {
    /// Email address of the account.
    pub account: String,
    /// Gmail's id of the message in hexadecimal; empty if the feed had none.
    pub id: String,
    pub sender: String,
    /// Address of the sender; empty if the feed had none that can be used.
    pub address: String,
    pub subject: String,
    pub snippet: String,
    /// Unix seconds; 0: unknown.
    pub time: i64,
}

/// Keeps mail out of logs.
impl fmt::Debug for InboxMail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InboxMail")
    }
}

impl InboxMail {
    pub fn new(account: &str, entry: &AtomEntry) -> Self {
        let text = MailPreview::long(entry);
        Self {
            account: account.into(),
            id: entry.link.as_deref().and_then(message_id).unwrap_or_default(),
            sender: text.sender,
            address: entry.email.as_deref().filter(|a| is_address(a)).unwrap_or_default().into(),
            subject: text.subject,
            snippet: text.snippet,
            time: entry.modified.as_deref().and_then(unix_time).unwrap_or(0),
        }
    }
}

/// One plain address. Anything that could name a second one is refused.
fn is_address(text: &str) -> bool {
    text.len() <= 254
        && text.split_once('@').is_some_and(|(name, host)| !name.is_empty() && !host.is_empty() && !host.contains('@'))
        && text.chars().all(|c| c.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.@".contains(c))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxAccount {
    pub email: String,
    /// All unread mails of the inbox, also those that are not on the list.
    pub unread: usize,
}

/// Keeps addresses out of logs.
impl fmt::Debug for InboxAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InboxAccount")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxStatus {
    /// No answer from Gmail yet, or the sign-in is being checked.
    Checking,
    Ok,
    Offline,
    NeedLogin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxState {
    pub status: InboxStatus,
    /// Unix seconds of the last answer from Gmail; 0: none yet.
    pub synced_at: i64,
    pub accounts: Vec<InboxAccount>,
    /// Newest first.
    pub mails: Vec<InboxMail>,
    /// Gmail is starting, or waits for the account to be confirmed.
    pub opening: bool,
    /// A Gmail process runs, on screen or not.
    pub gmail_open: bool,
}

/// Sorts newest first and keeps what the window shows.
pub fn newest(mut mails: Vec<InboxMail>) -> Vec<InboxMail> {
    mails.sort_by_key(|m| std::cmp::Reverse(m.time));
    mails.truncate(MAX_SHOWN_MAILS);
    mails
}

/// The id in a link of the feed. Only the id is used: the address that is
/// opened is made by `message_url`, never taken from the feed.
pub fn message_id(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    let gmail = matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some_and(|h| h == "mail.google.com" && is_allowed_host(h))
        && url.username().is_empty()
        && (url.path() == "/mail" || url.path().starts_with("/mail/"));
    let id = url.query_pairs().find(|(k, _)| k == "message_id")?.1.into_owned();
    (gmail && is_message_id(&id)).then_some(id)
}

pub fn is_message_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Gmail's address of one message of the account at `index`.
pub fn message_url(index: u32, id: &str) -> Option<String> {
    is_message_id(id).then(|| format!("{}#all/{id}", mail_url_for(index)))
}

/// Reads `2026-12-28T05:30:00Z`, with an optional fraction or offset.
pub fn unix_time(text: &str) -> Option<i64> {
    let number = |at: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(at)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let bytes = text.as_bytes();
    let marks = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if !marks.iter().all(|(at, mark)| bytes.get(*at) == Some(mark)) {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let rest = text.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.as_bytes() {
        [] | [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] if [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) => {
            let two = |a: &u8, b: &u8| i64::from(a - b'0') * 10 + i64::from(b - b'0');
            let secs = two(h1, h2) * 3600 + two(m1, m2) * 60;
            if *sign == b'-' { -secs } else { secs }
        }
        _ => return None,
    };
    Some(days(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Days since 1970-01-01 in the Gregorian calendar, with years that start in
/// March so that the leap day comes last.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day - 1 - 719_468
}

/// A local date and time, as the operating system converts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl LocalTime {
    fn days_before(self, now: Self) -> i64 {
        let days = |t: Self| days(t.year.into(), t.month.into(), t.day.into());
        days(now) - days(self)
    }

    fn clock(self) -> String {
        let half = if self.hour < 12 { "오전" } else { "오후" };
        format!("{half} {}:{:02}", (self.hour + 11) % 12 + 1, self.minute)
    }

    fn date(self, now: Self) -> String {
        match self.days_before(now) {
            0 => "오늘".into(),
            1 => "어제".into(),
            _ if self.year == now.year => format!("{}월 {}일", self.month, self.day),
            _ => format!("{}. {}. {}.", self.year, self.month, self.day),
        }
    }
}

/// The time today, else the date.
pub fn short_time(time: LocalTime, now: LocalTime) -> String {
    if time.days_before(now) == 0 { time.clock() } else { time.date(now) }
}

/// The date and the time.
pub fn long_time(time: LocalTime, now: LocalTime) -> String {
    format!("{} {}", time.date(now), time.clock())
}

/// What an empty list says instead of nothing: a title and what to do.
pub fn empty_text(state: &InboxState) -> Option<(&'static str, &'static str)> {
    if !state.mails.is_empty() {
        return None;
    }
    Some(match state.status {
        _ if state.opening => ("Gmail을 여는 중입니다", "잠시만 기다리세요."),
        InboxStatus::NeedLogin => ("Gmail에 로그인하세요", "로그인하면 새 메일이 여기에 나타납니다."),
        InboxStatus::Checking => ("메일을 확인하는 중입니다", "처음이라면 Gmail을 열어 로그인하세요."),
        InboxStatus::Offline => {
            ("메일을 확인하지 못했습니다", "인터넷 연결을 살펴보세요.\nGmail을 열어 볼 수도 있습니다.")
        }
        InboxStatus::Ok => ("읽지 않은 메일이 없습니다", "새 메일이 오면 여기에 나타납니다.\n지난 메일은 Gmail에서 보세요."),
    })
}

/// Colours for the circle with a sender's initial.
pub const TONES: usize = 6;

/// The letter in the circle of a sender.
pub fn initial(sender: &str) -> String {
    let letter = sender.chars().find(|c| c.is_alphanumeric());
    letter.map_or_else(|| "?".into(), |c| c.to_uppercase().take(1).collect())
}

/// The same sender always has the same colour.
pub fn tone(sender: &str) -> usize {
    // FNV-1a. Its high bits are the well-mixed ones.
    let hash = sender.bytes().fold(0x811c_9dc5u32, |hash, b| (hash ^ u32::from(b)).wrapping_mul(0x0100_0193));
    (hash >> 16) as usize % TONES
}

/// Mails that came in between two states, for a mark on them. A mail that is
/// only back on the list (an account that signed in again) is not new.
pub fn arrived(before: &InboxState, after: &InboxState) -> Vec<InboxMail> {
    /// Gmail's feed may show a mail some time after it was received.
    const LATE_SECS: i64 = 600;
    if before.status != InboxStatus::Ok || after.status != InboxStatus::Ok {
        return Vec::new();
    }
    let known = |mail: &InboxMail| before.mails.iter().any(|m| m.id == mail.id && m.account == mail.account);
    let since = before.synced_at.saturating_sub(LATE_SECS);
    after.mails.iter().filter(|m| m.time >= since && !known(m)).cloned().collect()
}

/// Beside the title of the list. `synced`: the time of the last answer.
pub fn status_line(state: &InboxState, synced: Option<String>) -> String {
    let what = match state.status {
        _ if state.opening => return "Gmail을 여는 중".into(),
        InboxStatus::NeedLogin => return "로그인 필요".into(),
        InboxStatus::Checking => return "확인 중".into(),
        InboxStatus::Offline => "연결 안 됨",
        InboxStatus::Ok => "",
    };
    match synced {
        Some(time) if what.is_empty() => format!("{time} 확인"),
        Some(time) => format!("{what} · {time} 확인"),
        None => what.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(link: &str, modified: &str) -> AtomEntry {
        AtomEntry {
            id: "tag:1".into(),
            title: "제목 <b>\u{202e}\n둘".into(),
            author: Some("Kim\u{7}".into()),
            email: Some("kim@example.invalid".into()),
            link: Some(link.into()),
            modified: Some(modified.into()),
            summary: Some("<script>x()</script><p>본문 &amp; 끝</p>".into()),
        }
    }

    #[test]
    fn a_mail_is_plain_text_with_a_checked_id() {
        let link = "https://mail.google.com/mail/u/0?account_id=a@example.invalid&message_id=19b2f&view=conv";
        let mail = InboxMail::new("a@example.invalid", &entry(link, "1970-01-02T00:00:01Z"));
        assert_eq!((mail.id.as_str(), mail.time), ("19b2f", 86_401));
        assert_eq!((mail.sender.as_str(), mail.subject.as_str()), ("Kim", "제목 <b> 둘"));
        assert_eq!(mail.snippet, "본문 & 끝");
        assert_eq!(format!("{mail:?}"), "InboxMail");
        assert_eq!(mail.address, "kim@example.invalid");
        for bad in ["", "kim", "@b", "a@", "a@b@c", "a@b,c@d", "a@b c", "<a@b>", "a@b\n", "a@b;c"] {
            assert!(!is_address(bad), "{bad}");
        }
    }

    #[test]
    fn only_a_gmail_link_with_a_plain_id_counts() {
        assert_eq!(message_id("http://mail.google.com/mail?message_id=1aF").as_deref(), Some("1aF"));
        for bad in [
            "https://mail.google.com.example.com/mail?message_id=1a",
            "https://evil@mail.google.com/mail?message_id=1a",
            "https://accounts.google.com/mail?message_id=1a",
            "https://mail.google.com/other?message_id=1a",
            "https://mail.google.com/mailx?message_id=1a",
            "https://mail.google.com/mail?message_id=1a%2F..%2Fx",
            "https://mail.google.com/mail?message_id=",
            "https://mail.google.com/mail",
            "javascript:alert(1)?message_id=1a",
            "",
        ] {
            assert_eq!(message_id(bad), None, "{bad}");
        }
        assert_eq!(message_id(&format!("https://mail.google.com/mail?message_id={}", "a".repeat(33))), None);
    }

    #[test]
    fn the_address_stays_inside_the_app() {
        use crate::navigation::{decide_navigation, NavDecision};
        let url = message_url(3, "19b2f").unwrap();
        assert_eq!(url, "https://mail.google.com/mail/u/3/#all/19b2f");
        assert_eq!(decide_navigation(&url), NavDecision::InApp);
        assert_eq!(message_url(0, "x/../y"), None);
        assert_eq!(message_url(0, ""), None);
    }

    #[test]
    fn reads_feed_times() {
        for (text, secs) in [
            ("1970-01-01T00:00:00Z", 0),
            ("2000-02-29T12:00:00Z", 951_825_600),
            ("2026-12-28T05:30:00Z", 1_798_435_800),
            ("2026-12-28T05:30:00.123Z", 1_798_435_800),
            ("2026-12-28T14:30:00+09:00", 1_798_435_800),
        ] {
            assert_eq!(unix_time(text), Some(secs), "{text}");
        }
        for bad in ["", "yesterday", "2026-13-01T00:00:00Z", "2026-12-28", "2026-12-28T05:30:00+9", "２０２６-12-28T05:30:00Z", "+026-12-28T05:30:00Z"] {
            assert_eq!(unix_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn keeps_the_newest_of_all_accounts() {
        let mail = |time| InboxMail { time, ..InboxMail::new("a", &entry("", "")) };
        let list = newest((0..150).map(mail).collect());
        assert_eq!((list.len(), list[0].time, list[99].time), (MAX_SHOWN_MAILS, 149, 50));
    }

    #[test]
    fn the_largest_state_fits_a_frame() {
        let long = |n: usize| "🙂".chars().cycle().take(n).collect::<String>();
        let mail = InboxMail {
            account: "a".repeat(320),
            id: "f".repeat(32),
            sender: long(40),
            address: "a".repeat(254),
            subject: long(150),
            snippet: long(250),
            time: i64::MIN,
        };
        let state = InboxState {
            status: InboxStatus::Ok,
            synced_at: 0,
            accounts: vec![InboxAccount { email: "a".repeat(320), unread: usize::MAX }; 10],
            mails: vec![mail; MAX_SHOWN_MAILS],
            opening: false,
            gmail_open: false,
        };
        assert!(crate::ipc::encode_frame(&crate::ipc::IpcMessage::InboxState { state }).is_ok());
    }

    #[test]
    fn a_sender_has_a_letter_and_a_colour() {
        for (sender, letter) in [("김하늘", "김"), ("\"kim\"", "K"), ("  (주)한빛", "주"), ("ßeta", "S"), ("🙂", "?"), ("", "?")] {
            assert_eq!(initial(sender), letter, "{sender}");
            assert!(tone(sender) < TONES);
        }
    }

    #[test]
    fn only_mail_that_came_in_is_new() {
        let mail = |id: &str, time| InboxMail { id: id.into(), time, ..InboxMail::new("a", &entry("", "")) };
        let state = |status, synced_at, mails| InboxState { status, synced_at, accounts: Vec::new(), mails, opening: false, gmail_open: false };
        let ids = |before: &InboxState, after: &InboxState| arrived(before, after).into_iter().map(|m| m.id).collect::<Vec<_>>();
        let before = state(InboxStatus::Ok, 10_000, vec![mail("1", 9_000)]);
        let after = state(InboxStatus::Ok, 10_060, vec![mail("3", 10_050), mail("2", 9_500), mail("4", 5_000), mail("1", 9_000)]);
        assert_eq!(ids(&before, &after), ["3", "2"]);
        assert!(ids(&after, &after).is_empty());
        assert!(ids(&state(InboxStatus::Checking, 0, vec![]), &after).is_empty(), "the first list is not new");
        let early = state(InboxStatus::Ok, i64::MIN, vec![]);
        assert_eq!(ids(&early, &after).len(), 4);
    }

    #[test]
    fn times_and_status_are_short() {
        let now = LocalTime { year: 2026, month: 12, day: 28, hour: 9, minute: 5 };
        assert_eq!(short_time(now, now), "오전 9:05");
        assert_eq!(long_time(LocalTime { hour: 0, ..now }, now), "오늘 오전 12:05");
        assert_eq!(long_time(LocalTime { day: 27, hour: 12, ..now }, now), "어제 오후 12:05");
        assert_eq!(short_time(LocalTime { day: 26, ..now }, now), "12월 26일");
        assert_eq!(short_time(LocalTime { year: 2026, month: 12, day: 31, ..now }, LocalTime { year: 2027, month: 1, day: 1, ..now }), "어제");
        assert_eq!(short_time(LocalTime { day: 29, ..now }, now), "12월 29일", "a clock that is behind");
        assert_eq!(short_time(LocalTime { year: 2025, ..now }, now), "2025. 12. 28.");
        let mut state = InboxState {
            status: InboxStatus::Ok, synced_at: 1, accounts: Vec::new(), mails: Vec::new(), opening: false, gmail_open: false,
        };
        assert!(empty_text(&state).unwrap().1.contains("새 메일이 오면"));
        assert_eq!(status_line(&state, Some("09:05".into())), "09:05 확인");
        state.status = InboxStatus::NeedLogin;
        assert!(status_line(&state, None).contains("로그인"));
        assert!(empty_text(&state).unwrap().0.contains("로그인"));
        state.opening = true;
        assert!(status_line(&state, None).contains("여는 중"));
    }
}
