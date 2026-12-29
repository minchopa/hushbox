//! What a new-mail notification says. The text comes from the Atom feed that
//! is read anyway, so a preview costs no extra request.
//!
//! A mail is written by strangers: everything is reduced to one line of plain
//! text of limited length before it reaches the desktop, and never logged.

use crate::atom::AtomEntry;
use serde::{Deserialize, Serialize};
use std::fmt;

/// The `notification_preview` setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    /// Sender, subject and the start of the text.
    #[default]
    Full,
    /// Sender and subject.
    Subject,
    /// Only that there is new mail, without the account.
    Hidden,
}

/// Most mails one notification lists. It is also all that is kept of a poll.
pub const MAX_PREVIEWS: usize = 3;

const SENDER_CHARS: usize = 40;
const SUBJECT_CHARS: usize = 80;
const NO_SUBJECT: &str = "제목 없음";
/// For one of several mails in a list.
const LISTED_SUBJECT_CHARS: usize = 40;
const SNIPPET_CHARS: usize = 120;
/// For the list window, which has more room. Gmail's feed has about 200.
const LONG_SUBJECT_CHARS: usize = 150;
const LONG_SNIPPET_CHARS: usize = 250;
/// No more than this much of one field is looked at.
const INPUT_CHARS: usize = 4000;

#[derive(Clone, PartialEq, Eq)]
pub struct MailPreview {
    pub sender: String,
    pub subject: String,
    pub snippet: String,
}

/// Keeps mail out of logs.
impl fmt::Debug for MailPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MailPreview")
    }
}

impl MailPreview {
    pub fn new(sender: &str, subject: &str, snippet: &str) -> Self {
        Self::sized(sender, subject, snippet, SUBJECT_CHARS, SNIPPET_CHARS)
    }

    /// As the list window shows it.
    pub fn long(entry: &AtomEntry) -> Self {
        let text = |text: &Option<String>| text.clone().unwrap_or_default();
        Self::sized(&text(&entry.author), &entry.title, &text(&entry.summary), LONG_SUBJECT_CHARS, LONG_SNIPPET_CHARS)
    }

    fn sized(sender: &str, subject: &str, snippet: &str, subject_chars: usize, snippet_chars: usize) -> Self {
        let or = |text: String, empty: &str| if text.is_empty() { empty.into() } else { text };
        Self {
            sender: or(one_line(sender, SENDER_CHARS), "보낸 사람 없음"),
            subject: or(one_line(subject, subject_chars), NO_SUBJECT),
            snippet: one_line(&strip_html(snippet), snippet_chars),
        }
    }

    /// Shown by the button on the settings screen.
    pub fn sample() -> Self {
        Self::new("홍길동", "이번 주 회의 일정", "안녕하세요. 회의를 목요일 오후 3시로 옮기려고 합니다. 괜찮으신가요?")
    }
}

impl From<&AtomEntry> for MailPreview {
    fn from(entry: &AtomEntry) -> Self {
        Self::new(
            entry.author.as_deref().unwrap_or(""),
            &entry.title,
            entry.summary.as_deref().unwrap_or(""),
        )
    }
}

/// The subject of an answer.
pub fn reply_subject(subject: &str) -> String {
    match subject {
        NO_SUBJECT => "Re:".into(),
        _ if subject.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("re:")) => subject.into(),
        _ => format!("Re: {subject}"),
    }
}

/// Title and body for `count` new mails, of which `mails` are the newest.
/// `account` names the mailbox; None if there is only one.
pub fn new_mail_text(
    mode: PreviewMode,
    account: Option<&str>,
    count: usize,
    mails: &[MailPreview],
) -> (String, String) {
    let number = match count {
        1 => "새 메일".to_string(),
        2..=20 => format!("새 메일 {count}건"),
        _ => "새 메일 20건 이상".to_string(),
    };
    let first = match mails.first() {
        Some(mail) if mode != PreviewMode::Hidden => mail,
        _ => return ("Hushbox".into(), format!("{number}이 도착했습니다")),
    };
    let named = |title: &str| match account {
        Some(account) => format!("{title} · {account}"),
        None => title.to_string(),
    };
    if count == 1 {
        let mut body = first.subject.clone();
        if mode == PreviewMode::Full && !first.snippet.is_empty() {
            body = format!("{body}\n{}", first.snippet);
        }
        return (named(&first.sender), body);
    }
    let shown = &mails[..mails.len().min(MAX_PREVIEWS)];
    let mut lines: Vec<String> = shown
        .iter()
        .map(|m| format!("{}: {}", m.sender, cut(&m.subject, LISTED_SUBJECT_CHARS)))
        .collect();
    if count > shown.len() {
        lines.push(match count {
            ..=20 => format!("외 {}건", count - shown.len()),
            _ => "그 밖의 메일".into(),
        });
    }
    (named(&number), lines.join("\n"))
}

/// Escapes text for a notification server that reads `<b>` and `&amp;`.
pub fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// One line without control, layout and invisible characters.
pub(crate) fn one_line(raw: &str, max: usize) -> String {
    let mut out = String::new();
    let mut last = ' ';
    for c in raw.chars().take(INPUT_CHARS) {
        let c = match c {
            c if c.is_whitespace() => ' ',
            // Joins the parts of an emoji or of some scripts, but senders
            // also fill the start of a mail with it after a space.
            '\u{200c}' | '\u{200d}' if last != ' ' && !last.is_ascii() => c,
            c if is_invisible(c) => continue,
            c => c,
        };
        if c != ' ' || last != ' ' {
            out.push(c);
            last = c;
        }
    }
    cut(&out, max)
}

fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
            | '\u{fffe}' | '\u{ffff}' | '\u{e0000}'..='\u{e0fff}')
}

/// At most `max` characters, the last of them `…` if something is missing.
fn cut(text: &str, max: usize) -> String {
    let joiner = |c: char| c == ' ' || matches!(c, '\u{200c}' | '\u{200d}');
    let text = text.trim_matches(joiner);
    if text.chars().count() <= max {
        return text.to_string();
    }
    let short: String = text.chars().take(max - 1).collect();
    format!("{}…", short.trim_end_matches(joiner))
}

/// Tags that a preview text may contain. Anything else between `<` and `>`
/// is what somebody wrote, as in "a < b" or "<kim@example.com>".
const TAGS: &[&str] = &[
    "a", "abbr", "article", "audio", "b", "base", "blockquote", "body", "br", "button", "center", "code",
    "col", "dd", "details", "div", "dl", "dt", "em", "embed", "font", "footer", "form", "h1", "h2", "h3",
    "h4", "h5", "h6", "head", "header", "hr", "html", "i", "iframe", "img", "input", "label", "li", "link",
    "main", "meta", "nav", "object", "ol", "p", "pre", "s", "script", "section", "select", "small", "span",
    "strong", "style", "sub", "sup", "svg", "table", "tbody", "td", "textarea", "tfoot", "th", "thead",
    "title", "tr", "u", "ul", "video",
];

/// Removes HTML tags, comments, scripts and styles, and then reads entities
/// once. What an entity spelled, such as `&lt;b&gt;`, stays as text.
fn strip_html(raw: &str) -> String {
    let raw: String = raw.chars().take(INPUT_CHARS).collect();
    let mut out = String::new();
    let mut rest = raw.as_str();
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let inner = rest[1..].trim_start_matches(['/', '!', '?']);
        let name: String = inner.chars().take_while(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        let after_name = inner[name.len()..].chars().next();
        let ends_name = after_name.is_none_or(|c| c.is_whitespace() || matches!(c, '>' | '/'));
        if !(ends_name && (TAGS.contains(&name.as_str()) || name == "doctype")) {
            out.push('<');
            rest = &rest[1..];
            continue;
        }
        let closing = rest.starts_with("</");
        // A tag cut off at the end of the text is dropped with it.
        rest = rest.split_once('>').map_or("", |(_, after)| after);
        if !closing && matches!(name.as_str(), "script" | "style") {
            let end = rest.to_ascii_lowercase().find(&format!("</{name}"));
            rest = end.map_or("", |end| &rest[end..]);
        }
        out.push(' ');
    }
    out.push_str(rest);
    read_entities(&out)
}

fn read_entities(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        // The longest one read here is `&#x10ffff;`.
        let end = rest.bytes().take(10).position(|b| b == b';');
        match end.and_then(|end| Some((entity(&rest[..end])?, end))) {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return char::from_u32(code.ok()?);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "zwnj" => '\u{200c}',
        "hellip" => '…',
        "middot" => '·',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(sender: &str, subject: &str, snippet: &str) -> [MailPreview; 1] {
        [MailPreview::new(sender, subject, snippet)]
    }
    fn text(mode: PreviewMode, mails: &[MailPreview]) -> (String, String) {
        new_mail_text(mode, None, mails.len(), mails)
    }
    fn pair(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    #[test]
    fn each_mode_shows_its_part() {
        let one = mail("김철수", "견적서", "첨부를 확인해 주세요.");
        assert_eq!(text(PreviewMode::Full, &one), pair("김철수", "견적서\n첨부를 확인해 주세요."));
        assert_eq!(text(PreviewMode::Subject, &one), pair("김철수", "견적서"));
        assert_eq!(text(PreviewMode::Hidden, &one), pair("Hushbox", "새 메일이 도착했습니다"));
        // Several accounts: which one, except when hidden.
        let named = |mode| new_mail_text(mode, Some("me@example.invalid"), 1, &one).0;
        assert_eq!(named(PreviewMode::Full), "김철수 · me@example.invalid");
        assert_eq!(named(PreviewMode::Hidden), "Hushbox");
    }

    #[test]
    fn several_mails_become_a_short_list() {
        let mails: Vec<_> = (1..=3).map(|i| MailPreview::new(&format!("S{i}"), &format!("T{i}"), "본문")).collect();
        let body = "S1: T1\nS2: T2\nS3: T3";
        assert_eq!(text(PreviewMode::Full, &mails), pair("새 메일 3건", body));
        assert_eq!(new_mail_text(PreviewMode::Full, None, 5, &mails).1, format!("{body}\n외 2건"));
        let (title, body) = new_mail_text(PreviewMode::Subject, None, 25, &mails);
        assert_eq!((title.as_str(), body.ends_with("\n그 밖의 메일")), ("새 메일 20건 이상", true));
        assert_eq!(new_mail_text(PreviewMode::Hidden, None, 5, &mails).1, "새 메일 5건이 도착했습니다");
        assert_eq!(new_mail_text(PreviewMode::Full, None, 2, &[]).1, "새 메일 2건이 도착했습니다");
    }

    #[test]
    fn empty_fields_have_a_name_or_no_line() {
        for blank in ["", " \n\t", "\u{200b}\u{feff}", "\u{202e}"] {
            assert_eq!(text(PreviewMode::Full, &mail(blank, blank, blank)), pair("보낸 사람 없음", "제목 없음"));
        }
        assert_eq!(MailPreview::new("a", "b", "<div><br></div>").snippet, "");
    }

    #[test]
    fn long_text_is_cut_by_characters() {
        let long = "가나다 ".repeat(5000);
        let m = MailPreview::new(&long, &long, &long);
        for (text, max) in [(&m.sender, SENDER_CHARS), (&m.subject, SUBJECT_CHARS), (&m.snippet, SNIPPET_CHARS)] {
            let count = text.chars().count();
            assert!(count <= max && count >= max - 1 && text.ends_with('…'), "{count} {text}");
        }
        assert_eq!(cut("12345", 5), "12345");
        assert_eq!(cut("123456", 5), "1234…");
        assert_eq!(cut("123 56", 5), "123…");
        // No half emoji family is left with a joiner at its end.
        assert_eq!(cut("👨\u{200d}👩\u{200d}👧", 3), "👨…");
    }

    #[test]
    fn html_in_the_text_becomes_plain() {
        for (raw, plain) in [
            ("<p>Hello <b>you</b></p>\r\n<p>Bye</p>", "Hello you Bye"),
            ("<script>alert(1)</script>ok<STYLE>p{}</style >!", "ok !"),
            ("a<script>alert(1)", "a"),
            ("a<!-- hidden -->b<!-- open", "ab"),
            ("x <img src=x onerror=alert(1)", "x"),
            ("<a href=\"https://evil.test/\">click</a>", "click"),
            ("<<b>script>alert(1)<</b>/script>", "< script>alert(1)< /script>"),
            ("1 < 2 && 3 > 2, List<String>, <kim@example.com>", "1 < 2 && 3 > 2, List<String>, <kim@example.com>"),
            ("It&#39;s &amp;lt; &quot;q&quot;&nbsp;&#x41; &bogus; &#xD800; &", "It's &lt; \"q\" A &bogus; &#xD800; &"),
            // Written as text by the sender: it stays text.
            ("&lt;b&gt;bold&lt;/b&gt;", "<b>bold</b>"),
            ("&#0;&#27;[31mred&#x202e;", "[31mred"),
            ("<", "<"),
            ("</", "</"),
        ] {
            assert_eq!(MailPreview::new("", "", raw).snippet, plain, "{raw}");
        }
        // Worst cases end quickly.
        for bad in ["<", "&", "<b", "<!--", "<script>", "&#"] {
            let _ = MailPreview::new(bad, bad, &bad.repeat(100_000));
        }
    }

    #[test]
    fn control_and_invisible_characters_are_gone() {
        let m = MailPreview::new("Bank\u{202e}gro.live\u{202c}", "a\0b\x1b[1m\r\nc\u{2028}d", "\u{34f} \u{200c} \u{200d}\u{ad} 시작 \u{3164}끝");
        assert_eq!((m.sender.as_str(), m.subject.as_str(), m.snippet.as_str()), ("Bankgro.live", "ab[1m c d", "시작 끝"));
        // An emoji family and a tag in a subject stay as they are.
        assert_eq!(MailPreview::new("", "👨\u{200d}👩 <b>", "").subject, "👨\u{200d}👩 <b>");
    }

    #[test]
    fn markup_is_escaped_and_never_logged() {
        assert_eq!(escape_markup("<b>&amp;</b>"), "&lt;b&gt;&amp;amp;&lt;/b&gt;");
        assert_eq!(format!("{:?}", mail("secret", "secret", "secret")), "[MailPreview]");
    }

    #[test]
    fn modes_have_fixed_names() {
        for (mode, name) in [(PreviewMode::Full, "full"), (PreviewMode::Subject, "subject"), (PreviewMode::Hidden, "hidden")] {
            assert_eq!(serde_json::to_value(mode).unwrap(), name);
        }
        assert!(serde_json::from_str::<PreviewMode>("\"all\"").is_err());
    }
}
