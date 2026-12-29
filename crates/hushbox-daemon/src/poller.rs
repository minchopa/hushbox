use hushbox_core::config::wait_secs;
use hushbox_core::atom::{parse_atom, AtomFeed};
use hushbox_core::inbox::{InboxMail, MAX_ACCOUNT_MAILS};
use hushbox_update::proxy::SystemProxies;
use hushbox_core::newmail::{NewMail, NewMailTracker, Notification as MailNotification};
use hushbox_core::feed::{classify_feed_body, FeedClassification};
use hushbox_core::ipc::FeedResult;
use hushbox_core::service::{GNOME_WEB_UA, MAX_ACCOUNTS};
use std::time::{Duration, Instant};

use crate::jar::CookieJar;

pub const HTTP_TIMEOUT_SECS: u64 = 15;
pub const MAX_BACKOFF_SECS: u64 = 600;
/// A WebView fallback (a hidden fetch viewer, or a fetch in the open viewer)
/// costs a WebView2 process tree, so it starts at most this often, and the
/// gap doubles after each fallback that did not bring plain HTTP polling
/// back: 15 min, 30 min, then every 60 min.
pub const FALLBACK_MIN_INTERVAL_SECS: u64 = 15 * 60;
pub const FALLBACK_MAX_INTERVAL_SECS: u64 = 60 * 60;

/// State of the shared Google session (one cookie jar for every account).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollState {
    NoCookies,
    Ok,
    Offline { failures: u32 },
    Stale,
    NeedLogin,
}

impl PollState {
    /// Short name for the log (no counts, no mail data).
    pub fn label(&self) -> &'static str {
        match self {
            PollState::NoCookies => "no_cookies",
            PollState::Ok => "ok",
            PollState::Offline { .. } => "offline",
            PollState::Stale => "stale",
            PollState::NeedLogin => "need_login",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollAction {
    None,
    Baseline { count: usize },
    NewMail { mails: Vec<NewMail> },
    NeedLogin,
    RequestFallback,
    Offline,
}

/// One signed-in Google account: /mail/u/<index>/ in the shared session.
/// The email (from the feed title) is the stable key; the index can change
/// when another account signs out.
pub struct MailAccount {
    pub email: String,
    pub index: u32,
    pub tracker: NewMailTracker,
    pub unread: usize,
    /// The mails of the last feed, for the list window. Memory only.
    pub mails: Vec<InboxMail>,
    /// Seen in the current discovery round.
    seen: bool,
}

impl MailAccount {
    pub fn new(email: String, index: u32) -> Self {
        Self {
            email,
            index,
            tracker: NewMailTracker::new(20),
            unread: 0,
            mails: Vec::new(),
            seen: true,
        }
    }

    fn observe(&mut self, feed: &AtomFeed) -> PollAction {
        self.unread = feed.full_count.unwrap_or(0).max(feed.entries.len());
        self.mails =
            feed.entries.iter().take(MAX_ACCOUNT_MAILS).map(|e| InboxMail::new(&self.email, e)).collect();
        match self.tracker.observe(&feed.entries) {
            MailNotification::Baseline { count } => PollAction::Baseline { count },
            MailNotification::None => PollAction::None,
            MailNotification::New { mails } => PollAction::NewMail { mails },
        }
    }
}

/// Result of polling one /mail/u/<index>/feed/atom during discovery.
/// Why opening a named account was refused. Never fall back to u/0 when a
/// named account cannot be matched to its currently verified index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenDenied {
    UnknownAccount,
    Unverified,
    IndexMismatch,
}

impl OpenDenied {
    pub fn label(&self) -> &'static str {
        match self {
            OpenDenied::UnknownAccount => "unknown_account",
            OpenDenied::Unverified => "unverified",
            OpenDenied::IndexMismatch => "index_mismatch",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeStep {
    /// A feed for an account not seen yet in this round.
    Account { index: u32, action: PollAction },
    /// No more accounts: login page, an HTTP error, or an email already
    /// seen (Gmail sends an index past the last account back to u/0).
    /// A network failure is not an End: the caller then skips
    /// `finish_discovery`, so no account is removed. The reason is for the
    /// log: "repeat", "login" or "http_error".
    End(&'static str),
}

/// The shared multi-login session: one cookie jar, one fallback and
/// back-off state, and the accounts found at /mail/u/0, /mail/u/1, ...
pub struct SessionRuntime {
    pub poll_secs: u64,
    /// Mock feed base for tests (`<base>/u/<n>/feed/atom`); None is Gmail.
    pub feed_base: Option<String>,
    pub jar: CookieJar,
    pub state: PollState,
    pub accounts: Vec<MailAccount>,
    pub offline_failures: u32,
    pub fallback_failures: u32,
    pub last_fallback: Option<Instant>,
    /// Fallbacks started since the last successful plain HTTP poll.
    pub fallback_streak: u32,
    /// Increments whenever the shared session cookies are replaced.
    pub session_epoch: u64,
    /// Epoch of the last parsed fallback feed whose cookies a fetch viewer
    /// may sync back as the same session.
    verified_fetch_epoch: Option<u64>,
    pub next_poll: Instant,
    /// Unix seconds of the last feed from Gmail; 0: none yet.
    pub synced_at: i64,
}

impl SessionRuntime {
    pub fn new(poll_secs: u64, feed_base: Option<String>) -> Self {
        Self {
            poll_secs,
            feed_base,
            jar: CookieJar::new(),
            state: PollState::NoCookies,
            accounts: Vec::new(),
            offline_failures: 0,
            fallback_failures: 0,
            last_fallback: None,
            fallback_streak: 0,
            session_epoch: 0,
            verified_fetch_epoch: None,
            next_poll: Instant::now(),
            synced_at: 0,
        }
    }

    pub fn feed_url(&self, index: u32) -> String {
        match &self.feed_base {
            Some(base) => format!("{base}/u/{index}/feed/atom"),
            None => hushbox_core::service::feed_url_for(index),
        }
    }

    /// Email of the account found at u/<index> in the current round.
    pub fn email_at(&self, index: u32) -> Option<&str> {
        self.accounts
            .iter()
            .find(|a| a.seen && a.index == index)
            .map(|a| a.email.as_str())
    }

    pub fn account_by_email(&self, email: &str) -> Option<&MailAccount> {
        self.accounts.iter().find(|a| a.email == email)
    }

    /// Replaces the cookie jar. A sync marked as coming from the viewer fetch
    /// that just verified the feed keeps the mapping established by that
    /// feed valid for the newly stored cookies; every other replacement
    /// invalidates it until a poll re-verifies the account indexes.
    pub fn replace_cookies_with_source(
        &mut self,
        cookies: Vec<hushbox_core::cookie::CookieEntry>,
        from_fetch: bool,
    ) -> bool {
        let preserve = from_fetch
            && !cookies.is_empty()
            && self.verified_fetch_epoch == Some(self.session_epoch);
        self.session_epoch = self.session_epoch.saturating_add(1);
        self.verified_fetch_epoch = None;
        if cookies.is_empty() {
            self.forget_mails();
        }
        self.jar.replace(cookies);
        if !preserve {
            for account in self.accounts.iter_mut() {
                account.seen = false;
            }
        }
        preserve
    }

    /// Resolves the current /mail/u/<index>/ of a named account, but only
    /// when the shared session still maps that email to the index verified in
    /// the current round. A stale (unseen), unknown or mismatched account is
    /// refused instead of falling back to u/0.
    pub fn resolve_open_index(&self, email: &str) -> Result<u32, OpenDenied> {
        let Some(account) = self.account_by_email(email) else {
            return Err(OpenDenied::UnknownAccount);
        };
        if !matches!(self.state, PollState::Ok) || !account.seen || account.index >= MAX_ACCOUNTS {
            return Err(OpenDenied::Unverified);
        }
        match self.email_at(account.index) {
            Some(current) if current == email => Ok(account.index),
            Some(_) => Err(OpenDenied::IndexMismatch),
            None => Err(OpenDenied::Unverified),
        }
    }

    /// The next poll after one plain interval, whatever the state is.
    pub fn schedule_interval(&mut self, now: Instant) {
        self.next_poll = now + wait_secs(self.poll_secs.max(1));
    }

    pub fn schedule_next(&mut self, now: Instant) {
        let delay = match &self.state {
            PollState::Offline { failures } => {
                let exp = failures.saturating_sub(1).min(6);
                let backoff = (self.poll_secs.saturating_mul(1 << exp)).min(MAX_BACKOFF_SECS);
                wait_secs(backoff.max(self.poll_secs))
            }
            PollState::NeedLogin => Duration::from_secs(3600),
            _ => return self.schedule_interval(now),
        };
        self.next_poll = now + delay;
    }

    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.next_poll
    }

    /// Minimum gap after the last fallback before the next one may start.
    pub fn fallback_interval(&self) -> Duration {
        let exp = self.fallback_streak.saturating_sub(1).min(6);
        let secs = FALLBACK_MIN_INTERVAL_SECS
            .saturating_mul(1 << exp)
            .min(FALLBACK_MAX_INTERVAL_SECS);
        Duration::from_secs(secs)
    }

    pub fn fallback_allowed(&self, now: Instant) -> bool {
        match self.last_fallback {
            None => true,
            Some(t) => now.duration_since(t) >= self.fallback_interval(),
        }
    }

    pub fn begin_fallback(&mut self, now: Instant) {
        self.last_fallback = Some(now);
        self.fallback_streak = self.fallback_streak.saturating_add(1);
    }

    /// Applies a fetch result only when it belongs to the current cookie
    /// session epoch; a delayed result from an older session is discarded
    /// without touching the account mapping or poll state.
    pub fn apply_fetch_result(
        &mut self,
        fetch_epoch: u64,
        result: FeedResult,
    ) -> Option<PollAction> {
        self.verified_fetch_epoch = None;
        if fetch_epoch != self.session_epoch {
            return None;
        }
        Some(match result {
            FeedResult::Ok { xml } => {
                let action = self.on_fallback_success(&xml);
                if matches!(self.state, PollState::Ok) {
                    self.verified_fetch_epoch = Some(self.session_epoch);
                }
                action
            }
            FeedResult::NeedLogin => {
                self.forget_mails();
                self.on_fallback_need_login()
            }
            FeedResult::Error { .. } => self.on_fallback_need_login(),
        })
    }

    /// The fetch viewer reads only u/0, the first account of the session.
    pub fn on_fallback_success(&mut self, xml: &str) -> PollAction {
        match parse_atom(xml) {
            Ok(feed) => {
                self.mark_session_ok();
                self.start_round();
                match self.observe(0, &feed) {
                    Some(action) => action,
                    None => PollAction::None,
                }
            }
            Err(_) => self.on_fallback_failure(),
        }
    }

    pub fn on_fallback_need_login(&mut self) -> PollAction {
        self.on_fallback_failure()
    }

    fn on_fallback_failure(&mut self) -> PollAction {
        self.fallback_failures = self.fallback_failures.saturating_add(1);
        if self.fallback_failures >= 3 {
            self.state = PollState::NeedLogin;
            self.forget_mails();
            PollAction::NeedLogin
        } else {
            self.state = PollState::Stale;
            PollAction::None
        }
    }

    /// The sign-in is gone: nothing of its mail stays in memory.
    fn forget_mails(&mut self) {
        for account in self.accounts.iter_mut() {
            account.mails = Vec::new();
        }
    }

    fn mark_session_ok(&mut self) {
        self.synced_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        self.offline_failures = 0;
        self.fallback_failures = 0;
        self.state = PollState::Ok;
    }

    /// Records the feed of the account at `index`. Returns None when the
    /// feed has no account email or its email was already seen at a lower
    /// index in this round (see `ProbeStep::End`).
    fn observe(&mut self, index: u32, feed: &AtomFeed) -> Option<PollAction> {
        let email = feed
            .title
            .as_deref()
            .and_then(hushbox_core::service::feed_title_email)?;
        // Another account has this place now. Until a feed confirms the one
        // that had it, its mails are not shown: it may be signed out.
        for other in self.accounts.iter_mut().filter(|a| a.index == index && !a.seen && a.email != email) {
            other.mails = Vec::new();
            other.unread = 0;
        }
        match self.accounts.iter_mut().find(|a| a.email == email) {
            Some(account) => {
                if account.seen {
                    return None;
                }
                account.seen = true;
                account.index = index;
                Some(account.observe(feed))
            }
            None => {
                let mut account = MailAccount::new(email, index);
                let action = account.observe(feed);
                self.accounts.push(account);
                Some(action)
            }
        }
    }

    /// Applies the HTTP response for u/0, which decides the session state.
    /// Returns the account's notification action, or the session action
    /// (fallback, offline) when u/0 gave no feed.
    pub fn apply_session_response(
        &mut self,
        status: u16,
        location: Option<&str>,
        body: &str,
        set_cookies: &[String],
        now: Instant,
    ) -> Result<PollAction, PollAction> {
        match classify_feed_body(status, location, body) {
            FeedClassification::Feed(feed) => {
                self.fallback_streak = 0;
                self.apply_cookies(set_cookies);
                self.mark_session_ok();
                self.start_round();
                Ok(self.observe(0, &feed).unwrap_or(PollAction::None))
            }
            FeedClassification::NeedLogin => {
                // Do not reset fallback_failures here: a signed-out session
                // gets NeedLogin on every HTTP poll, and a reset would keep
                // it from ever reaching PollState::NeedLogin.
                self.state = PollState::Stale;
                self.forget_mails();
                if self.fallback_allowed(now) {
                    self.begin_fallback(now);
                    return Err(PollAction::RequestFallback);
                }
                Err(PollAction::None)
            }
            FeedClassification::Error(_) => Err(self.on_network_error()),
        }
    }

    /// Applies the HTTP response for u/<index>, index > 0.
    pub fn apply_probe_response(
        &mut self,
        index: u32,
        status: u16,
        location: Option<&str>,
        body: &str,
        set_cookies: &[String],
    ) -> ProbeStep {
        match classify_feed_body(status, location, body) {
            FeedClassification::Feed(feed) => {
                self.apply_cookies(set_cookies);
                match self.observe(index, &feed) {
                    Some(action) => ProbeStep::Account { index, action },
                    None => ProbeStep::End("repeat"),
                }
            }
            FeedClassification::NeedLogin => ProbeStep::End("login"),
            FeedClassification::Error(_) => ProbeStep::End("http_error"),
        }
    }

    /// Ends a complete discovery round. An account not seen at u/0 ..
    /// u/<n> was signed out in Gmail and is removed. Returns the removed
    /// emails. After an incomplete round, do not call this: nothing is
    /// removed and unseen accounts keep their last index.
    pub fn finish_discovery(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        self.accounts.retain(|a| {
            let keep = a.seen;
            if !keep {
                removed.push(a.email.clone());
            }
            keep
        });
        self.accounts.sort_by_key(|a| a.index);
        removed
    }

    fn start_round(&mut self) {
        for a in self.accounts.iter_mut() {
            a.seen = false;
        }
    }

    fn apply_cookies(&mut self, set_cookies: &[String]) {
        for header in set_cookies {
            self.jar.apply_set_cookie(header);
        }
        self.jar.remove_expired();
    }

    pub fn on_network_error(&mut self) -> PollAction {
        self.offline_failures = self.offline_failures.saturating_add(1);
        self.state = PollState::Offline {
            failures: self.offline_failures,
        };
        PollAction::Offline
    }
}

#[derive(Debug)]
pub struct HttpFeedResponse {
    pub status: u16,
    pub location: Option<String>,
    pub body: String,
    pub set_cookies: Vec<String>,
}

pub async fn fetch_http_feed(
    client: &reqwest::Client,
    url: &str,
    cookie_header: &str,
) -> Result<HttpFeedResponse, String> {
    let mut req = client
        .get(url)
        .header(reqwest::header::USER_AGENT, GNOME_WEB_UA)
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS));
    if !cookie_header.is_empty() {
        req = req.header(reqwest::header::COOKIE, cookie_header);
    }
    let resp = req.send().await.map_err(|e| format!("request: {e}"))?;
    let status = resp.status().as_u16();
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let set_cookies: Vec<String> = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
        .collect();
    let body = read_body(resp).await?;
    Ok(HttpFeedResponse {
        status,
        location,
        body,
        set_cookies,
    })
}

/// A feed of 20 messages is a few tens of KB. A far bigger answer is not one,
/// and is not held in memory.
const MAX_BODY_BYTES: usize = 1024 * 1024;

async fn read_body(mut resp: reqwest::Response) -> Result<String, String> {
    let too_big = || "body: larger than 1 MiB".to_string();
    if resp.content_length().is_some_and(|len| len > MAX_BODY_BYTES as u64) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("body: {e}"))? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub fn build_http_client(proxies: &SystemProxies) -> Result<reqwest::Client, String> {
    proxies
        .apply(reqwest::Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("http client: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer of a server that sends `length` bytes, with or without
    /// saying how many in advance.
    async fn fetch_body(length: usize, announced: bool) -> Result<HttpFeedResponse, String> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/feed/atom", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 4096]);
            let header = if announced { format!("Content-Length: {length}\r\n") } else { String::new() };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\n{header}Connection: close\r\n\r\n");
            let _ = stream.write_all(&vec![b'a'; length]);
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        fetch_http_feed(&client, &url, "").await
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused() {
        for announced in [true, false] {
            let fits = fetch_body(MAX_BODY_BYTES, announced).await.unwrap();
            assert_eq!(fits.body.len(), MAX_BODY_BYTES);
            let error = fetch_body(MAX_BODY_BYTES + 1, announced).await.unwrap_err();
            assert_eq!(error, "body: larger than 1 MiB");
        }
    }

    fn rt() -> SessionRuntime {
        SessionRuntime::new(60, None)
    }

    fn feed(email: &str, ids: &[u32]) -> String {
        let mut entries = String::new();
        for id in ids {
            entries.push_str(&format!("<entry><id>tag:{id}</id><title>M{id}</title></entry>"));
        }
        format!(r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Gmail - Inbox for {email}</title>{entries}</feed>"#)
    }

    fn new_mail(id: u32) -> PollAction {
        let preview = hushbox_core::preview::MailPreview::new("", &format!("M{id}"), "");
        PollAction::NewMail { mails: vec![NewMail { id: String::new(), address: String::new(), preview }] }
    }

    const A: &str = "a@example.invalid";
    const B: &str = "b@example.invalid";
    const C: &str = "c@example.invalid";
    const LOGIN: Option<&str> = Some("https://accounts.google.com/ServiceLogin");

    /// One discovery round over the given feeds for u/0, u/1, ...; None is
    /// a login redirect. Returns the actions per index and whether the
    /// round was complete.
    fn round(rt: &mut SessionRuntime, feeds: &[Option<String>], now: Instant) -> Vec<PollAction> {
        let mut out = Vec::new();
        match &feeds[0] {
            Some(body) => out.push(rt.apply_session_response(200, None, body, &[], now).unwrap()),
            None => {
                out.push(rt.apply_session_response(302, LOGIN, "", &[], now).unwrap_err());
                return out;
            }
        }
        for (i, f) in feeds.iter().enumerate().skip(1) {
            let step = match f {
                Some(body) => rt.apply_probe_response(i as u32, 200, None, body, &[]),
                None => rt.apply_probe_response(i as u32, 302, LOGIN, "", &[]),
            };
            match step {
                ProbeStep::Account { action, .. } => out.push(action),
                _ => break,
            }
        }
        rt.finish_discovery();
        out
    }

    #[test]
    fn discovers_accounts_and_notifies_each() {
        let mut rt = rt();
        let now = Instant::now();
        // Gmail sends an index past the last account back to u/0's feed.
        let acts = round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[7])), Some(feed(A, &[1]))], now);
        assert_eq!(acts, vec![PollAction::Baseline { count: 1 }, PollAction::Baseline { count: 1 }]);
        assert_eq!(rt.state, PollState::Ok);
        assert_eq!(rt.accounts.len(), 2);
        assert_eq!(rt.account_by_email(B).unwrap().index, 1);
        let acts = round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[7, 8])), None], now);
        assert_eq!(acts, vec![PollAction::None, new_mail(8)]);
        assert_eq!(rt.account_by_email(B).unwrap().unread, 2);
    }

    fn shown(rt: &SessionRuntime) -> Vec<(String, usize)> {
        rt.accounts.iter().map(|a| (a.email.clone(), a.mails.len())).collect()
    }

    #[test]
    fn the_list_follows_the_feeds() {
        let mut rt = rt();
        let now = Instant::now();
        let many: Vec<u32> = (0..25).collect();
        round(&mut rt, &[Some(feed(A, &many)), Some(feed(B, &[7])), None], now);
        assert_eq!(shown(&rt), [(A.to_string(), MAX_ACCOUNT_MAILS), (B.to_string(), 1)]);
        assert!(rt.synced_at > 0);
        // Everything was read; then the first account signs out.
        round(&mut rt, &[Some(feed(A, &[])), Some(feed(B, &[7])), None], now);
        assert_eq!(shown(&rt), [(A.to_string(), 0), (B.to_string(), 1)]);
        round(&mut rt, &[Some(feed(B, &[7])), None], now);
        assert_eq!(shown(&rt), [(B.to_string(), 1)]);
        assert_eq!(rt.accounts[0].mails[0].account, B);
    }

    #[test]
    fn an_account_that_lost_its_place_shows_no_mails() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), None], now);
        // B signed in instead; the network fails before the round ends.
        rt.apply_session_response(200, None, &feed(B, &[7]), &[], now).unwrap();
        assert_eq!(shown(&rt), [(A.to_string(), 0), (B.to_string(), 1)]);
    }

    #[test]
    fn the_list_is_dropped_with_the_sign_in_only() {
        let now = Instant::now();
        let ready = || {
            let mut rt = rt();
            round(&mut rt, &[Some(feed(A, &[1, 2])), None], now);
            rt
        };
        let mut rt = ready();
        rt.on_network_error();
        assert_eq!(shown(&rt), [(A.to_string(), 2)]);
        round(&mut rt, &[None], now);
        assert_eq!(shown(&rt), [(A.to_string(), 0)]);
        let mut rt = ready();
        rt.replace_cookies_with_source(Vec::new(), false);
        assert_eq!(shown(&rt), [(A.to_string(), 0)]);
        let mut rt = ready();
        rt.apply_fetch_result(0, FeedResult::Error { kind: "x".into() });
        assert_eq!(shown(&rt), [(A.to_string(), 2)]);
        rt.apply_fetch_result(0, FeedResult::NeedLogin);
        assert_eq!(shown(&rt), [(A.to_string(), 0)]);
    }

    #[test]
    fn signed_out_account_is_removed_and_indexes_follow() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), Some(feed(C, &[3])), None], now);
        assert_eq!(rt.accounts.len(), 3);
        // A signs out: B and C move down one index.
        round(&mut rt, &[Some(feed(B, &[2])), Some(feed(C, &[3])), Some(feed(B, &[2]))], now);
        let emails: Vec<_> = rt.accounts.iter().map(|a| (a.email.as_str(), a.index)).collect();
        assert_eq!(emails, vec![(B, 0), (C, 1)]);
    }

    #[test]
    fn incomplete_round_removes_nothing() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        rt.apply_session_response(200, None, &feed(A, &[1]), &[], now).unwrap();
        // u/1 failed on the network: no finish_discovery call.
        assert_eq!(rt.accounts.len(), 2);
        assert_eq!(rt.account_by_email(B).unwrap().index, 1);
    }

    #[test]
    fn login_redirect_requests_fallback_at_most_every_15_min() {
        let mut rt = rt();
        let now = Instant::now();
        assert_eq!(
            rt.apply_session_response(302, LOGIN, "", &[], now),
            Err(PollAction::RequestFallback)
        );
        assert_eq!(rt.state, PollState::Stale);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], now), Err(PollAction::None));
        let later = now + Duration::from_secs(15 * 60);
        assert_eq!(
            rt.apply_session_response(401, None, "Unauthorized", &[], later),
            Err(PollAction::RequestFallback)
        );
    }

    #[test]
    fn fallback_gap_doubles_until_http_works() {
        let mut rt = rt();
        let t0 = Instant::now();
        let fb = Err(PollAction::RequestFallback);
        let wait = Err(PollAction::None);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], t0), fb);
        let t1 = t0 + Duration::from_secs(15 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], t1), fb);
        // Third one waits 30 min, the fourth 60 min, and the gap stays at 60.
        let early = t1 + Duration::from_secs(29 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], early), wait);
        let t2 = t1 + Duration::from_secs(30 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], t2), fb);
        let early = t2 + Duration::from_secs(59 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], early), wait);
        let t3 = t2 + Duration::from_secs(60 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], t3), fb);
        assert_eq!(rt.fallback_interval(), Duration::from_secs(60 * 60));
        // A working HTTP poll resets the gap to 15 min.
        rt.apply_session_response(200, None, &feed(A, &[1]), &[], t3).unwrap();
        assert_eq!(rt.fallback_streak, 0);
        let t4 = t3 + Duration::from_secs(15 * 60);
        assert_eq!(rt.apply_session_response(302, LOGIN, "", &[], t4), fb);
    }

    #[test]
    fn signed_out_session_reaches_need_login() {
        // HTTP NeedLogin between fallbacks must not reset the failure count.
        let mut rt = rt();
        let mut now = Instant::now();
        let mut last = PollAction::None;
        for _ in 0..3 {
            assert_eq!(
                rt.apply_session_response(302, LOGIN, "", &[], now),
                Err(PollAction::RequestFallback)
            );
            last = rt.on_fallback_need_login();
            now += rt.fallback_interval();
        }
        assert_eq!(last, PollAction::NeedLogin);
        assert_eq!(rt.state, PollState::NeedLogin);
    }

    #[test]
    fn three_fallback_failures_need_login() {
        let mut rt = rt();
        assert_eq!(rt.on_fallback_need_login(), PollAction::None);
        assert_eq!(rt.on_fallback_need_login(), PollAction::None);
        assert_eq!(rt.on_fallback_need_login(), PollAction::NeedLogin);
        assert_eq!(rt.state, PollState::NeedLogin);
    }

    #[test]
    fn fallback_success_resets_failures_and_notifies() {
        let mut rt = rt();
        assert_eq!(rt.on_fallback_success(&feed(A, &[1])), PollAction::Baseline { count: 1 });
        assert_eq!(rt.fallback_failures, 0);
        assert_eq!(
            rt.on_fallback_success(&feed(A, &[1, 2])),
            new_mail(2)
        );
    }

    #[test]
    fn network_error_backs_off_exponentially() {
        let mut rt = rt();
        assert_eq!(rt.on_network_error(), PollAction::Offline);
        assert_eq!(rt.state, PollState::Offline { failures: 1 });
        let now = Instant::now();
        rt.schedule_next(now);
        assert!(rt.next_poll >= now + Duration::from_secs(60));
        rt.on_network_error();
        rt.on_network_error();
        assert_eq!(rt.state, PollState::Offline { failures: 3 });
        rt.schedule_next(now);
        assert!(rt.next_poll >= now + Duration::from_secs(240));
    }

    #[test]
    fn huge_poll_interval_never_panics() {
        let now = Instant::now();
        for secs in [i64::MAX as u64, u64::MAX] {
            let mut rt = SessionRuntime::new(secs, None);
            for state in [PollState::Ok, PollState::Stale, PollState::Offline { failures: 9 }] {
                rt.state = state;
                rt.schedule_next(now);
                assert!(!rt.is_due(now + Duration::from_secs(24 * 3600)));
            }
            rt.schedule_interval(now);
            assert!(!rt.is_due(now + Duration::from_secs(24 * 3600)));
        }
    }

    #[tokio::test]
    async fn mock_server_discovers_accounts_with_cookie() {
        use crate::mock::MockFeedServer;
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let server = MockFeedServer::start(&["acct-a", "acct-b"]).unwrap();
        let client = build_http_client(&SystemProxies::default()).unwrap();
        let mut rt = SessionRuntime::new(60, Some(server.session_base()));
        let resp = fetch_http_feed(&client, &rt.feed_url(0), "").await.unwrap();
        assert_eq!(resp.status, 401);
        assert_eq!(
            rt.apply_session_response(resp.status, resp.location.as_deref(), &resp.body, &resp.set_cookies, Instant::now()),
            Err(PollAction::RequestFallback)
        );

        rt.jar.replace(vec![CookieEntry {
            name: "SID".into(),
            value: SecretString::new("mock-session-token".into()),
            domain: Some("127.0.0.1".into()),
            path: Some("/".into()),
            secure: false,
            http_only: true,
            expires: None,
        }]);
        let resp = fetch_http_feed(&client, &rt.feed_url(0), &rt.jar.header()).await.unwrap();
        assert_eq!(
            rt.apply_session_response(resp.status, resp.location.as_deref(), &resp.body, &resp.set_cookies, Instant::now()),
            Ok(PollAction::Baseline { count: 1 })
        );
        let mut index = 1;
        loop {
            let resp = fetch_http_feed(&client, &rt.feed_url(index), &rt.jar.header()).await.unwrap();
            match rt.apply_probe_response(index, resp.status, resp.location.as_deref(), &resp.body, &resp.set_cookies) {
                ProbeStep::Account { .. } => index += 1,
                _ => break,
            }
        }
        assert_eq!(index, 2);
        assert!(rt.finish_discovery().is_empty());
        assert_eq!(rt.accounts.len(), 2);
    }

    #[test]
    fn set_cookie_updates_in_memory_jar() {
        let mut rt = rt();
        let action = rt.apply_session_response(
            200,
            None,
            &feed(A, &[1]),
            &["SID=rotated; Domain=.google.com; Path=/; Secure".to_string()],
            Instant::now(),
        );
        assert_eq!(action, Ok(PollAction::Baseline { count: 1 }));
        assert_eq!(rt.jar.header(), "SID=rotated");
    }

    fn resolved_url(rt: &SessionRuntime, email: &str) -> Option<String> {
        rt.resolve_open_index(email)
            .ok()
            .map(|index| rt.feed_url(index).replace("/feed/atom", "/"))
    }

    #[test]
    fn reordered_accounts_never_open_another_inbox() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        // A signs out: B moves to u/0.
        round(&mut rt, &[Some(feed(B, &[2])), None], now);
        assert_eq!(rt.resolve_open_index(B), Ok(0));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::UnknownAccount));
        assert_eq!(
            resolved_url(&rt, B),
            Some("https://mail.google.com/mail/u/0/".to_string())
        );
        assert_eq!(resolved_url(&rt, A), None);
    }

    #[test]
    fn partial_probe_failure_keeps_stale_account_closed() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        // Next round: B is now u/0, then u/1 fails on the network so
        // finish_discovery is not called. A keeps its old index 0 unseen.
        assert!(rt
            .apply_session_response(200, None, &feed(B, &[2]), &[], now)
            .is_ok());
        assert_eq!(rt.resolve_open_index(B), Ok(0));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(
            resolved_url(&rt, B),
            Some("https://mail.google.com/mail/u/0/".to_string())
        );
    }

    #[test]
    fn deleted_account_past_notification_does_not_open_default() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        round(&mut rt, &[Some(feed(B, &[2])), None], now);
        let remaining: Vec<_> = rt.accounts.iter().map(|a| a.email.clone()).collect();
        assert_eq!(remaining, vec![B.to_string()]);
        // A notification for the removed account still carries A's email.
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::UnknownAccount));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(resolved_url(&rt, B), Some("https://mail.google.com/mail/u/0/".to_string()));
    }

    #[test]
    fn failed_session_poll_denies_named_open() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        assert_eq!(rt.on_network_error(), PollAction::Offline);
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(resolved_url(&rt, B), None);
    }

    #[test]
    fn replaced_cookies_invalidate_mapping_until_reverified() {
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        assert_eq!(rt.resolve_open_index(A), Ok(0));
        assert_eq!(rt.resolve_open_index(B), Ok(1));

        // A cookie sync swaps the shared session; before the next poll no
        // old account mapping may open a mailbox.
        rt.replace_cookies_with_source(vec![CookieEntry {
            name: "SID".into(),
            value: SecretString::new("new-session".into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        }], false);
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(resolved_url(&rt, B), None);

        // The next verified round re-establishes only the real mapping.
        round(&mut rt, &[Some(feed(B, &[2])), None], now);
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::UnknownAccount));
        assert_eq!(rt.resolve_open_index(B), Ok(0));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(
            resolved_url(&rt, B),
            Some("https://mail.google.com/mail/u/0/".to_string())
        );
    }

    #[test]
    fn stale_epoch_fetch_result_is_discarded_without_restoring_mapping() {
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        let old_epoch = rt.session_epoch;
        assert_eq!(rt.resolve_open_index(A), Ok(0));
        assert_eq!(rt.resolve_open_index(B), Ok(1));

        rt.replace_cookies_with_source(vec![CookieEntry {
            name: "SID".into(),
            value: SecretString::new("new-session".into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        }], false);
        assert_ne!(rt.session_epoch, old_epoch);

        // A FeedResult from before the cookie replacement arrives late.
        assert_eq!(
            rt.apply_fetch_result(
                old_epoch,
                FeedResult::Ok {
                    xml: feed(B, &[2])
                }
            ),
            None
        );
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(resolved_url(&rt, B), None);

        // Only a result for the current epoch may establish a fresh mapping.
        let current_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                current_epoch,
                FeedResult::Ok {
                    xml: feed(B, &[2])
                }
            )
            .is_some());
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Ok(0));
    }

    #[test]
    fn notification_click_mapping_survives_post_fetch_cookie_sync() {
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        let fetch_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                fetch_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            )
            .is_some());
        assert_eq!(rt.resolve_open_index(A), Ok(0));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));

        let cookie = || CookieEntry {
            name: "SID".into(),
            value: SecretString::new("fetched-session".into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        };
        let before_sync = rt.session_epoch;
        assert!(rt.replace_cookies_with_source(vec![cookie()], true));
        assert_ne!(rt.session_epoch, before_sync);
        assert_eq!(rt.resolve_open_index(A), Ok(0));
        assert_eq!(
            resolved_url(&rt, A),
            Some("https://mail.google.com/mail/u/0/".to_string())
        );
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));

        assert_eq!(
            rt.apply_fetch_result(
                before_sync,
                FeedResult::Ok {
                    xml: feed(B, &[2])
                }
            ),
            None
        );

        let next_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                next_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            )
            .is_some());
        assert!(!rt.replace_cookies_with_source(vec![cookie()], false));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
    }

    #[test]
    fn post_fetch_cookie_sync_without_verified_fetch_stays_closed() {
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        assert!(!rt.replace_cookies_with_source(
            vec![CookieEntry {
                name: "SID".into(),
                value: SecretString::new("other-session".into()),
                domain: Some(".google.com".into()),
                path: Some("/".into()),
                secure: true,
                http_only: true,
                expires: None,
            }],
            true
        ));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));
    }

    fn test_cookie(value: &str) -> hushbox_core::cookie::CookieEntry {
        use hushbox_core::cookie::{CookieEntry, SecretString};
        CookieEntry {
            name: "SID".into(),
            value: SecretString::new(value.into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        }
    }

    #[test]
    fn session_switch_before_post_fetch_cookie_sync_never_opens_account() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        let fetch_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                fetch_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            )
            .is_some());
        assert_eq!(rt.resolve_open_index(A), Ok(0));

        // The session moved to B and its normal sync arrived first.
        assert!(!rt.replace_cookies_with_source(vec![test_cookie("session-b")], false));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));

        // The delayed post-fetch sync from A may not preserve an old mapping.
        assert!(!rt.replace_cookies_with_source(vec![test_cookie("session-a")], true));
        assert_eq!(resolved_url(&rt, A), None);
        assert_eq!(resolved_url(&rt, B), None);

        // A delayed feed result from the old epoch is also discarded.
        assert_eq!(
            rt.apply_fetch_result(
                fetch_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            ),
            None
        );
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(rt.resolve_open_index(B), Err(OpenDenied::Unverified));
    }

    #[test]
    fn empty_post_fetch_cookie_sync_invalidates_mapping() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        let fetch_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                fetch_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            )
            .is_some());
        assert_eq!(rt.resolve_open_index(A), Ok(0));
        assert!(!rt.replace_cookies_with_source(vec![], true));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
        assert_eq!(resolved_url(&rt, A), None);
    }

    #[test]
    fn new_fetch_result_clears_previous_verified_epoch() {
        let mut rt = rt();
        let now = Instant::now();
        round(&mut rt, &[Some(feed(A, &[1])), Some(feed(B, &[2])), None], now);
        let fetch_epoch = rt.session_epoch;
        assert!(rt
            .apply_fetch_result(
                fetch_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            )
            .is_some());
        assert_eq!(rt.resolve_open_index(A), Ok(0));

        let stale_epoch = fetch_epoch.wrapping_sub(1);
        assert_eq!(
            rt.apply_fetch_result(
                stale_epoch,
                FeedResult::Ok {
                    xml: feed(A, &[1])
                }
            ),
            None
        );
        assert!(!rt.replace_cookies_with_source(vec![test_cookie("session-a")], true));
        assert_eq!(rt.resolve_open_index(A), Err(OpenDenied::Unverified));
    }
}
