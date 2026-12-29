//! What the list window shows, without any toolkit: the account and the words
//! the list is narrowed to, the selected mail, and the marks on new mail.

use hushbox_core::inbox::{arrived, empty_text, InboxAccount, InboxMail, InboxState};
use hushbox_core::mute::domain_of;

/// Which parts fit into a window. Sizes are for a screen at 100 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panes {
    /// 0: hidden; a menu above the list names the accounts then.
    pub sidebar: i32,
    pub list: i32,
    /// 0: hidden; a click on a mail opens it in Gmail then.
    pub preview: i32,
}

const SIDEBAR: i32 = 216;
/// The least room a drag of the split leaves for the list and the preview.
pub const LIST_MIN: i32 = 300;
pub const PREVIEW_MIN: i32 = 340;

impl Panes {
    /// `wanted`: the width the user gave the list, if they moved the split.
    pub fn new(width: i32, wanted: Option<i32>) -> Self {
        let sidebar = if width >= 700 { SIDEBAR } else { 0 };
        let rest = (width - sidebar).max(0);
        if width < 960 {
            return Self { sidebar, list: rest, preview: 0 };
        }
        let list = match wanted {
            // Kept as asked, and narrowed only while the window is too small.
            Some(wanted) => wanted.clamp(LIST_MIN, (rest - PREVIEW_MIN).max(LIST_MIN)),
            None => (rest * 2 / 5).clamp(340, 420),
        };
        Self { sidebar, list, preview: rest - list }
    }
}

/// A key of the window, as both toolkits can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A letter in lower case, a digit or '/', the last two typed without Shift.
    Char(char),
    Down,
    Escape,
    F5,
}

/// What a key does. The arrows in the list, Enter and Tab belong to the
/// toolkit and are not listed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Next,
    Previous,
    Open,
    Reply,
    Search,
    /// Empties the search and goes back to the list.
    ClearSearch,
    /// From the search to the list, keeping the words.
    FocusList,
    /// 0: all accounts; n: the n-th account.
    Account(usize),
    Refresh,
    Minimize,
}

/// `in_search`: the keyboard is in the search field, where letters are typed.
/// `searching`: the list is narrowed to some words.
pub fn shortcut(key: Key, control: bool, alt: bool, in_search: bool, searching: bool) -> Option<Shortcut> {
    use Shortcut as S;
    // AltGr arrives as Ctrl+Alt and types a character; Alt belongs to the system.
    if alt {
        return None;
    }
    if control {
        return match key {
            // Ctrl+Q only puts the window away too: quitting would take the
            // notifications and any open draft with it.
            Key::Char('w' | 'q') => Some(S::Minimize),
            Key::Char('r') => Some(S::Refresh),
            Key::Char('f') => Some(S::Search),
            _ => None,
        };
    }
    match key {
        Key::F5 => Some(S::Refresh),
        Key::Escape if in_search || searching => Some(S::ClearSearch),
        Key::Escape => Some(S::Minimize),
        Key::Down => in_search.then_some(S::FocusList),
        Key::Char(_) if in_search => None,
        Key::Char('j') => Some(S::Next),
        Key::Char('k') => Some(S::Previous),
        Key::Char('o') => Some(S::Open),
        Key::Char('r') => Some(S::Reply),
        Key::Char('/') => Some(S::Search),
        Key::Char(digit) => digit.to_digit(10).map(|n| S::Account(n as usize)),
    }
}

/// Names a mail. Gmail's id may be missing.
type MailKey = (String, String);

fn key(mail: &InboxMail) -> MailKey {
    let id = if mail.id.is_empty() { format!("{} {} {}", mail.time, mail.sender, mail.subject) } else { mail.id.clone() };
    (mail.account.clone(), id)
}

/// The sign above the text of an empty list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Empty {
    Mailbox,
    Search,
}

#[derive(Default)]
pub struct Model {
    state: Option<InboxState>,
    /// None: all accounts.
    account: Option<String>,
    query: String,
    selected: Option<MailKey>,
    /// Mails that came in since the user last left the window.
    fresh: Vec<MailKey>,
    shown: Vec<InboxMail>,
}

impl Model {
    pub fn update(&mut self, state: InboxState) {
        if let Some(before) = &self.state {
            self.fresh.extend(arrived(before, &state).iter().map(key));
        }
        self.fresh.retain(|fresh| state.mails.iter().any(|m| key(m) == *fresh));
        if self.account.as_ref().is_some_and(|name| state.accounts.iter().all(|a| a.email != *name)) {
            self.account = None;
        }
        self.state = Some(state);
        self.narrow();
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.trim().to_lowercase();
        self.narrow();
    }

    pub fn set_account(&mut self, account: Option<String>) {
        self.account = account;
        self.narrow();
    }

    /// The user has seen what was new. Returns whether a mark is gone.
    pub fn seen(&mut self) -> bool {
        !std::mem::take(&mut self.fresh).is_empty()
    }

    fn narrow(&mut self) {
        let place = self.selected_index().unwrap_or(0);
        let mails = self.state.iter().flat_map(|state| &state.mails);
        let shown = mails
            .filter(|mail| self.account.as_ref().is_none_or(|account| mail.account == *account))
            .filter(|mail| matches(mail, self.label(&mail.account), &self.query))
            .cloned()
            .collect();
        self.shown = shown;
        // The same mail stays selected. If it is gone, the next one is.
        if self.selected_index().is_none() {
            self.select(place.min(self.shown.len().saturating_sub(1)));
        }
    }

    pub fn state(&self) -> Option<&InboxState> {
        self.state.as_ref()
    }

    pub fn accounts(&self) -> &[InboxAccount] {
        self.state.as_ref().map_or(&[], |state| &state.accounts)
    }

    /// The short name the user gave the account with this address.
    pub fn label(&self, email: &str) -> Option<&str> {
        self.accounts().iter().find(|a| a.email == email)?.label.as_deref()
    }

    /// The account as a title names it: its short name, else its address.
    pub fn title_of<'a>(&'a self, email: &'a str) -> &'a str {
        self.label(email).unwrap_or(email)
    }

    /// Which account a row of the list is from: only where it is not clear
    /// already, and the user has named the accounts.
    pub fn row_tag(&self, mail: &InboxMail) -> Option<&str> {
        let mixed = self.account.is_none() && self.accounts().len() > 1;
        self.label(&mail.account).filter(|_| mixed)
    }

    /// The line of the preview that names the account.
    pub fn account_line(&self, mail: &InboxMail) -> String {
        let name = match self.label(&mail.account) {
            Some(label) => format!("{label} ({})", mail.account),
            None => mail.account.clone(),
        };
        let muted = if mail.muted { "  ·  이 발신자 알림 꺼짐" } else { "" };
        format!("받은 계정  {name}{muted}")
    }

    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    pub fn mails(&self) -> &[InboxMail] {
        &self.shown
    }

    pub fn select(&mut self, index: usize) {
        self.selected = self.shown.get(index).map(key);
    }

    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.shown.iter().position(|mail| key(mail) == *selected)
    }

    pub fn selected(&self) -> Option<&InboxMail> {
        self.shown.get(self.selected_index()?)
    }

    /// The row one step down or up from the selected one, stopping at the ends.
    pub fn neighbour(&self, down: bool) -> Option<usize> {
        let last = self.shown.len().checked_sub(1)?;
        Some(match self.selected_index() {
            Some(at) if down => (at + 1).min(last),
            Some(at) => at.saturating_sub(1),
            None => 0,
        })
    }

    pub fn is_fresh(&self, mail: &InboxMail) -> bool {
        self.fresh.contains(&key(mail))
    }

    pub fn gmail_open(&self) -> bool {
        self.state.as_ref().is_some_and(|state| state.gmail_open)
    }

    /// Unread mails of one account or of all.
    pub fn unread(&self, account: Option<&str>) -> usize {
        let accounts = self.state.iter().flat_map(|state| &state.accounts);
        accounts.filter(|a| account.is_none_or(|name| a.email == name)).fold(0, |sum, a| sum.saturating_add(a.unread))
    }

    pub fn searching(&self) -> bool {
        !self.query.is_empty()
    }

    /// The number of mails that the list is about.
    pub fn count(&self) -> usize {
        if self.query.is_empty() { self.unread(self.account()) } else { self.shown.len() }
    }

    /// Whether there is unread mail that the list does not have.
    pub fn leaves_out(&self) -> bool {
        self.query.is_empty() && !self.shown.is_empty() && self.shown.len() < self.count()
    }

    /// Instead of an empty list: a title and one line of help.
    pub fn empty(&self) -> Option<(Empty, &'static str, &'static str)> {
        let state = self.state.as_ref().filter(|_| self.shown.is_empty())?;
        if !state.mails.is_empty() && !self.query.is_empty() {
            return Some((Empty::Search, "찾는 메일이 없습니다", "읽지 않은 최근 메일에서만 찾습니다.\n지난 메일은 Gmail에서 찾으세요."));
        }
        let (title, help) = empty_text(&InboxState { mails: Vec::new(), ..state.clone() })?;
        Some((Empty::Mailbox, title, help))
    }
}

/// Whether every word of `query`, which is in lower case, is somewhere in the
/// mail. `from:` looks only at the sender, `account:` only at the address and
/// the short name (`label`) of the account.
fn matches(mail: &InboxMail, label: Option<&str>, query: &str) -> bool {
    let label = label.unwrap_or_default();
    let holds = |parts: &[&str], wanted: &str| parts.iter().any(|part| part.to_lowercase().contains(wanted));
    query.split_whitespace().all(|word| match word.split_once(':') {
        Some(("from", wanted)) => holds(&[&mail.sender, &mail.address], wanted),
        Some(("account", wanted)) => holds(&[&mail.account, label], wanted),
        _ => holds(&[&mail.sender, &mail.address, &mail.subject, &mail.snippet, &mail.account, label], word),
    })
}

/// How the sidebar names an account in little room: its short name if the
/// user gave it one, else the part of the address that tells it apart.
pub fn account_name<'a>(account: &'a InboxAccount, all: &[InboxAccount]) -> &'a str {
    if let Some(label) = &account.label {
        return label;
    }
    let name = |email: &'a str| email.split_once('@').map_or(email, |(name, _)| name);
    let short = name(&account.email);
    let same = all.iter().filter(|other| other.email.split_once('@').is_some_and(|(name, _)| name == short)).count();
    if same > 1 { &account.email } else { short }
}

/// What the menu of a mail offers about notifications: the text of each item
/// and, if it can be chosen, whether it is for the whole domain.
pub fn mute_menu(mail: &InboxMail) -> Vec<(String, Option<bool>)> {
    if mail.muted {
        return vec![("알림을 끈 발신자 (설정에서 다시 켜기)".into(), None)];
    }
    // The daemon finds the address by the id of the mail.
    let known = !mail.id.is_empty() && !mail.address.is_empty();
    let mut items = vec![("이 발신자 알림 끄기".to_string(), known.then_some(false))];
    if let Some(domain) = domain_of(&mail.address).filter(|_| known) {
        items.push((format!("{domain} 전체 알림 끄기"), Some(true)));
    }
    items
}

/// The number of unread mails as a badge shows it; None for no badge.
pub fn badge(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=999 => Some(count.to_string()),
        _ => Some("999+".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hushbox_core::inbox::{InboxAccount, InboxStatus};

    fn mail(account: &str, id: &str, subject: &str) -> InboxMail {
        InboxMail {
            account: account.into(),
            id: id.into(),
            sender: "Kim Haneul".into(),
            address: "kim@example.invalid".into(),
            subject: subject.into(),
            snippet: "본문".into(),
            time: 10_000,
            muted: false,
        }
    }

    fn state(mails: Vec<InboxMail>) -> InboxState {
        let account = |email: &str, unread| InboxAccount { email: email.into(), unread, label: None };
        InboxState {
            status: InboxStatus::Ok,
            synced_at: 10_000,
            accounts: vec![account("a", 40), account("b", 1)],
            mails,
            opening: false,
            gmail_open: false,
        }
    }

    fn ids(model: &Model) -> Vec<&str> {
        model.mails().iter().map(|m| m.id.as_str()).collect()
    }

    fn model() -> Model {
        let mut model = Model::default();
        model.update(state(vec![mail("a", "1", "회의 자료"), mail("b", "2", "Invoice 12"), mail("a", "3", "점심")]));
        model
    }

    #[test]
    fn panes_fill_the_window() {
        for width in 0..3000 {
            let p = Panes::new(width, None);
            assert_eq!(p.sidebar + p.list + p.preview, width);
            assert!(p.preview == 0 || p.preview >= 400 && p.sidebar > 0, "{width} {p:?}");
            for wanted in [i32::MIN, -1, 0, 350, 600, 5000, i32::MAX] {
                let p = Panes::new(width, Some(wanted));
                assert_eq!(p.sidebar + p.list + p.preview, width);
                assert!(p.preview == 0 || p.preview >= PREVIEW_MIN && p.list >= LIST_MIN, "{width} {wanted} {p:?}");
            }
        }
        assert_eq!(Panes::new(500, None), Panes { sidebar: 0, list: 500, preview: 0 });
        assert_eq!(Panes::new(800, Some(400)).preview, 0);
        assert_eq!(Panes::new(1180, None).list, 385);
        assert_eq!(Panes::new(1180, Some(500)).list, 500);
        // A narrower window makes it give way; the wish itself is kept.
        assert_eq!(Panes::new(980, Some(600)).list, 980 - 216 - PREVIEW_MIN);
        assert_eq!(Panes::new(1600, Some(600)).list, 600);
    }

    #[test]
    fn account_and_words_narrow_the_list() {
        let mut m = model();
        assert_eq!((ids(&m), m.count()), (vec!["1", "2", "3"], 41));
        m.set_account(Some("a".into()));
        assert_eq!((ids(&m), m.count()), (vec!["1", "3"], 40));
        assert!(m.leaves_out());
        m.set_query("  HANEUL 회의 ");
        assert_eq!((ids(&m), m.count()), (vec!["1"], 1));
        assert!(!m.leaves_out());
        m.set_query("invoice");
        assert!(ids(&m).is_empty());
        assert_eq!(m.empty().unwrap().0, Empty::Search);
        assert!(m.selected().is_none());
        m.set_account(None);
        assert_eq!(m.selected().unwrap().id, "2");
        m.set_query("");
        assert_eq!((ids(&m).len(), m.empty()), (3, None));
    }

    #[test]
    fn an_account_that_is_gone_shows_all() {
        let mut m = model();
        m.set_account(Some("b".into()));
        let mut next = state(vec![mail("a", "1", "")]);
        next.accounts.pop();
        m.update(next);
        assert_eq!((m.account(), ids(&m)), (None, vec!["1"]));
    }

    #[test]
    fn an_account_without_mail_says_so() {
        let mut m = Model::default();
        m.update(state(vec![mail("a", "1", "")]));
        m.set_account(Some("b".into()));
        assert_eq!(m.empty().unwrap().1, "읽지 않은 메일이 없습니다");
    }

    #[test]
    fn the_selection_follows_its_mail() {
        let mut m = model();
        assert_eq!(m.selected().unwrap().id, "1");
        m.select(1);
        m.update(state(vec![mail("a", "9", ""), mail("a", "1", ""), mail("b", "2", ""), mail("a", "3", "")]));
        assert_eq!((m.selected_index(), m.selected().unwrap().id.as_str()), (Some(2), "2"));
        // Read in Gmail: the one in its place.
        m.update(state(vec![mail("a", "9", ""), mail("a", "1", ""), mail("a", "3", "")]));
        assert_eq!(m.selected().unwrap().id, "3");
        m.update(state(vec![mail("a", "9", "")]));
        assert_eq!(m.selected().unwrap().id, "9");
        m.update(state(vec![]));
        assert!(m.selected().is_none());
        m.select(7);
        assert!(m.selected().is_none());
    }

    #[test]
    fn a_new_mail_keeps_its_mark_when_its_text_changes() {
        let mut m = model();
        let with = |subject| state(vec![mail("a", "5", subject), mail("a", "1", "")]);
        m.update(with("x"));
        assert!(m.is_fresh(&m.mails()[0]) && !m.is_fresh(&m.mails()[1]));
        m.update(with("y"));
        assert!(m.is_fresh(&m.mails()[0]));
        assert!(m.seen() && !m.seen() && !m.is_fresh(&m.mails()[0]));
    }

    fn named(email: &str, label: Option<&str>) -> InboxAccount {
        InboxAccount { email: email.into(), unread: 1, label: label.map(String::from) }
    }

    #[test]
    fn accounts_have_short_names_that_differ() {
        let all = ["kim@a.example", "kim@b.example", "lee@a.example", "odd"].map(|a| named(a, None));
        let names: Vec<_> = all.iter().map(|a| account_name(a, &all)).collect();
        assert_eq!(names, ["kim@a.example", "kim@b.example", "lee", "odd"]);
        assert_eq!(account_name(&named("kim@a.example", Some("회사")), &all), "회사");
    }

    fn labelled() -> Model {
        let mut model = Model::default();
        let mut state = state(vec![mail("kim@work.example", "1", "견적"), mail("me@home.example", "2", "Invoice")]);
        state.accounts = vec![named("kim@work.example", Some("회사")), named("me@home.example", Some("Home"))];
        state.mails[1].sender = "Shop".into();
        state.mails[1].address = "news@shop.example".into();
        model.update(state);
        model
    }

    #[test]
    fn from_and_account_narrow_the_search_to_one_field() {
        let mut m = labelled();
        for (query, found) in [
            ("from:haneul", vec!["1"]),
            ("FROM:shop.example", vec!["2"]),
            ("from:news", vec!["2"]),
            // Only the sender, not the subject or the account.
            ("from:invoice", vec![]),
            ("from:work", vec![]),
            ("account:회사", vec!["1"]),
            ("account:home", vec!["2"]),
            ("account:work.example", vec!["1"]),
            ("account:shop", vec![]),
            ("account:회사 from:kim 견적", vec!["1"]),
            ("account:회사 from:shop", vec![]),
            // Still being typed.
            ("from:", vec!["1", "2"]),
            // A label is found by a plain word too, and other colons are words.
            ("회사", vec!["1"]),
            ("to:kim", vec![]),
        ] {
            m.set_query(query);
            assert_eq!(ids(&m), found, "{query}");
        }
    }

    #[test]
    fn labels_show_where_the_account_is_not_clear() {
        let mut m = labelled();
        let first = m.mails()[0].clone();
        assert_eq!(m.row_tag(&first), Some("회사"));
        assert_eq!(m.account_line(&first), "받은 계정  회사 (kim@work.example)");
        m.set_account(Some("kim@work.example".into()));
        assert_eq!(m.row_tag(&first), None);
        assert_eq!(m.title_of("kim@work.example"), "회사");
        assert_eq!(model().row_tag(&mail("a", "1", "")), None);
        assert_eq!(model().account_line(&mail("a", "1", "")), "받은 계정  a");
    }

    #[test]
    fn the_menu_of_a_mail_mutes_its_sender_or_domain() {
        let texts = |mail: &InboxMail| mute_menu(mail);
        let mut m = mail("a", "1", "");
        assert_eq!(
            texts(&m),
            [("이 발신자 알림 끄기".to_string(), Some(false)), ("@example.invalid 전체 알림 끄기".to_string(), Some(true))]
        );
        m.muted = true;
        assert_eq!(texts(&m).len(), 1);
        assert_eq!(texts(&m)[0].1, None);
        assert!(labelled().account_line(&m).ends_with("알림 꺼짐"));
        // Nothing to name the sender by.
        for (id, address) in [("", "kim@example.invalid"), ("1", "")] {
            let mut m = mail("a", id, "");
            m.address = address.into();
            assert_eq!(texts(&m), [("이 발신자 알림 끄기".to_string(), None)]);
        }
    }

    #[test]
    fn badges_are_short() {
        assert_eq!([0, 7, 999, 1000].map(badge), [None, Some("7".into()), Some("999".into()), Some("999+".into())]);
    }

    #[test]
    fn letters_work_in_the_list_and_are_typed_in_the_search() {
        use Shortcut as S;
        let plain = |key, in_search| shortcut(key, false, false, in_search, false);
        let letters = [('j', S::Next), ('k', S::Previous), ('o', S::Open), ('r', S::Reply), ('/', S::Search)];
        for (letter, does) in letters {
            assert_eq!(plain(Key::Char(letter), false), Some(does));
            assert_eq!(plain(Key::Char(letter), true), None, "{letter} is typed");
        }
        assert_eq!(plain(Key::Char('0'), false), Some(S::Account(0)));
        assert_eq!(plain(Key::Char('9'), false), Some(S::Account(9)));
        assert_eq!(plain(Key::Char('1'), true), None);
        assert_eq!(plain(Key::Char('x'), false), None);
        assert_eq!(plain(Key::Down, true), Some(S::FocusList));
        assert_eq!(plain(Key::Down, false), None, "the list moves by itself");
        assert_eq!(plain(Key::F5, true), Some(S::Refresh));
    }

    #[test]
    fn escape_empties_the_search_before_it_puts_the_window_away() {
        let escape = |in_search, searching| shortcut(Key::Escape, false, false, in_search, searching);
        assert_eq!(escape(true, true), Some(Shortcut::ClearSearch));
        assert_eq!(escape(true, false), Some(Shortcut::ClearSearch));
        assert_eq!(escape(false, true), Some(Shortcut::ClearSearch));
        assert_eq!(escape(false, false), Some(Shortcut::Minimize));
    }

    #[test]
    fn control_shortcuts_never_quit_and_altgr_is_left_alone() {
        use Shortcut as S;
        let control = |letter| shortcut(Key::Char(letter), true, false, false, false);
        assert_eq!(control('w'), Some(S::Minimize));
        assert_eq!(control('q'), Some(S::Minimize));
        assert_eq!(control('r'), Some(S::Refresh));
        assert_eq!(control('f'), Some(S::Search));
        assert_eq!(control('j'), None);
        for key in [Key::Char('q'), Key::Char('w'), Key::Char('r'), Key::Char('j'), Key::Escape] {
            assert_eq!(shortcut(key, true, true, false, false), None, "AltGr {key:?}");
            assert_eq!(shortcut(key, false, true, false, false), None, "Alt {key:?}");
        }
    }

    #[test]
    fn next_and_previous_stop_at_the_ends() {
        let mut model = Model::default();
        assert_eq!(model.neighbour(true), None);
        model.update(state(vec![mail("a", "1", "one"), mail("a", "2", "two")]));
        assert_eq!(model.neighbour(true), Some(1));
        assert_eq!(model.neighbour(false), Some(0));
        model.select(1);
        assert_eq!(model.neighbour(true), Some(1));
        assert_eq!(model.neighbour(false), Some(0));
    }
}
