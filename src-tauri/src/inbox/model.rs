//! What the list window shows, without any toolkit: the account and the words
//! the list is narrowed to, the selected mail, and the marks on new mail.

use hushbox_core::inbox::{arrived, empty_text, InboxMail, InboxState};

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

impl Panes {
    pub fn new(width: i32) -> Self {
        let sidebar = if width >= 700 { SIDEBAR } else { 0 };
        let rest = (width - sidebar).max(0);
        if width < 960 {
            return Self { sidebar, list: rest, preview: 0 };
        }
        let list = (rest * 2 / 5).clamp(340, 420);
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
        self.shown = mails
            .filter(|mail| self.account.as_ref().is_none_or(|account| mail.account == *account))
            .filter(|mail| matches(mail, &self.query))
            .cloned()
            .collect();
        // The same mail stays selected. If it is gone, the next one is.
        if self.selected_index().is_none() {
            self.select(place.min(self.shown.len().saturating_sub(1)));
        }
    }

    pub fn state(&self) -> Option<&InboxState> {
        self.state.as_ref()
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

/// Whether every word of `query`, which is in lower case, is somewhere in the mail.
fn matches(mail: &InboxMail, query: &str) -> bool {
    let text = [&mail.sender, &mail.address, &mail.subject, &mail.snippet, &mail.account]
        .map(|part| part.to_lowercase())
        .join("\n");
    query.split_whitespace().all(|word| text.contains(word))
}

/// The part of an address that tells the accounts apart in little room.
pub fn short_name<'a>(email: &'a str, all: &[(String, usize)]) -> &'a str {
    let name = |email: &'a str| email.split_once('@').map_or(email, |(name, _)| name);
    let short = name(email);
    let same = all.iter().filter(|(other, _)| other.split_once('@').is_some_and(|(name, _)| name == short)).count();
    if same > 1 { email } else { short }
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
        }
    }

    fn state(mails: Vec<InboxMail>) -> InboxState {
        let account = |email: &str, unread| InboxAccount { email: email.into(), unread };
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
            let p = Panes::new(width);
            assert_eq!(p.sidebar + p.list + p.preview, width);
            assert!(p.preview == 0 || p.preview >= 400 && p.sidebar > 0, "{width} {p:?}");
        }
        assert_eq!(Panes::new(500), Panes { sidebar: 0, list: 500, preview: 0 });
        assert_eq!(Panes::new(800).preview, 0);
        assert_eq!(Panes::new(1180).list, 385);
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

    #[test]
    fn accounts_have_short_names_that_differ() {
        let all = ["kim@a.example", "kim@b.example", "lee@a.example"].map(|a| (a.to_string(), 0));
        assert_eq!(short_name("kim@a.example", &all), "kim@a.example");
        assert_eq!(short_name("lee@a.example", &all), "lee");
        assert_eq!(short_name("odd", &all), "odd");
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
