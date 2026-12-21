use hushbox_core::atom::parse_atom;
use hushbox_core::newmail::{NewMailTracker, Notification as MailNotification};
use hushbox_core::feed::{classify_feed_body, FeedClassification};
use hushbox_core::service::GNOME_WEB_UA;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollState {
    NoCookies,
    Ok { unread: usize },
    Offline { failures: u32 },
    Stale,
    NeedLogin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollAction {
    None,
    Baseline { count: usize },
    NewMail { count: usize, preview_count: usize },
    NeedLogin,
    RequestFallback,
    Offline,
}

pub struct AccountRuntime {
    pub id: String,
    pub name: String,
    pub poll_secs: u64,
    pub feed_url: String,
    pub jar: CookieJar,
    pub tracker: NewMailTracker,
    pub state: PollState,
    pub unread: usize,
    pub email: Option<String>,
    pub offline_failures: u32,
    pub fallback_failures: u32,
    pub last_fallback: Option<Instant>,
    /// Fallbacks started since the last successful plain HTTP poll.
    pub fallback_streak: u32,
    pub next_poll: Instant,
}

impl PollState {
    /// Short name for the log (no counts, no mail data).
    pub fn label(&self) -> &'static str {
        match self {
            PollState::NoCookies => "no_cookies",
            PollState::Ok { .. } => "ok",
            PollState::Offline { .. } => "offline",
            PollState::Stale => "stale",
            PollState::NeedLogin => "need_login",
        }
    }
}

impl AccountRuntime {
    pub fn new(id: String, name: String, poll_secs: u64, feed_url: String) -> Self {
        Self {
            id,
            name,
            poll_secs,
            feed_url,
            jar: CookieJar::new(),
            tracker: NewMailTracker::new(20),
            state: PollState::NoCookies,
            unread: 0,
            email: None,
            offline_failures: 0,
            fallback_failures: 0,
            last_fallback: None,
            fallback_streak: 0,
            next_poll: Instant::now(),
        }
    }

    pub fn schedule_next(&mut self, now: Instant) {
        let delay = match &self.state {
            PollState::Offline { failures } => {
                let exp = failures.saturating_sub(1).min(6);
                let backoff = (self.poll_secs.saturating_mul(1 << exp)).min(MAX_BACKOFF_SECS);
                Duration::from_secs(backoff.max(self.poll_secs))
            }
            PollState::NeedLogin => Duration::from_secs(3600),
            _ => Duration::from_secs(self.poll_secs.max(1)),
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

    pub fn on_fallback_success(&mut self, xml: &str) -> PollAction {
        match parse_atom(xml) {
            Ok(feed) => {
                self.fallback_failures = 0;
                self.on_feed_ok(feed)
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
            PollAction::NeedLogin
        } else {
            self.state = PollState::Stale;
            PollAction::None
        }
    }

    pub fn on_feed_ok(&mut self, feed: hushbox_core::atom::AtomFeed) -> PollAction {
        self.offline_failures = 0;
        self.fallback_failures = 0;
        self.unread = feed.entries.len();
        self.state = PollState::Ok { unread: self.unread };
        if let Some(title) = &feed.title {
            if let Some(email) = hushbox_core::service::feed_title_email(title) {
                self.email = Some(email);
            }
        }
        match self.tracker.observe(&feed.entries) {
            MailNotification::Baseline { count } => PollAction::Baseline { count },
            MailNotification::None => PollAction::None,
            MailNotification::New(titles) => PollAction::NewMail {
                count: titles.len(),
                preview_count: titles.len().min(3),
            },
            MailNotification::NewAtLeast { count, .. } => PollAction::NewMail {
                count,
                preview_count: 3,
            },
        }
    }

    pub fn apply_http_response(&mut self, status: u16, location: Option<&str>, body: &str, set_cookies: &[String], now: Instant) -> PollAction {
        let mut action = PollAction::None;
        let classification = classify_feed_body(status, location, body);
        match classification {
            FeedClassification::Feed(feed) => {
                self.fallback_streak = 0;
                for header in set_cookies {
                    self.jar.apply_set_cookie(header);
                }
                self.jar.remove_expired();
                action = self.on_feed_ok(feed);
            }
            FeedClassification::NeedLogin => {
                // Do not reset fallback_failures here: a signed-out account
                // gets NeedLogin on every HTTP poll, and a reset would keep
                // it from ever reaching PollState::NeedLogin.
                self.state = PollState::Stale;
                if self.fallback_allowed(now) {
                    self.begin_fallback(now);
                    return PollAction::RequestFallback;
                }
                return PollAction::None;
            }
            FeedClassification::Error(_) => {
                self.offline_failures = self.offline_failures.saturating_add(1);
                self.state = PollState::Offline {
                    failures: self.offline_failures,
                };
                return PollAction::Offline;
            }
        }
        action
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
    let body = resp.text().await.map_err(|e| format!("body: {e}"))?;
    Ok(HttpFeedResponse {
        status,
        location,
        body,
        set_cookies,
    })
}

pub fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("http client: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> AccountRuntime {
        AccountRuntime::new(
            "acct-1".into(),
            "Personal".into(),
            60,
            "https://mail.google.com/mail/u/0/feed/atom".into(),
        )
    }

    const FEED_ONE: &str = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Gmail - Inbox for test@example.invalid</title><entry><id>tag:1</id><title>One</title></entry></feed>"#;
    const FEED_TWO: &str = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Gmail - Inbox for test@example.invalid</title><entry><id>tag:1</id><title>One</title></entry><entry><id>tag:2</id><title>Two</title></entry></feed>"#;

    #[test]
    fn first_poll_baseline_then_new_mail() {
        let mut rt = rt();
        let now = Instant::now();
        assert_eq!(
            rt.apply_http_response(200, None, FEED_ONE, &[], now),
            PollAction::Baseline { count: 1 }
        );
        assert_eq!(rt.state, PollState::Ok { unread: 1 });
        assert_eq!(rt.email.as_deref(), Some("test@example.invalid"));
        assert_eq!(
            rt.apply_http_response(200, None, FEED_TWO, &[], now),
            PollAction::NewMail { count: 1, preview_count: 1 }
        );
        assert_eq!(rt.unread, 2);
        assert_eq!(
            rt.apply_http_response(200, None, FEED_TWO, &[], now),
            PollAction::None
        );
    }

    #[test]
    fn login_redirect_requests_fallback_at_most_every_15_min() {
        let mut rt = rt();
        let now = Instant::now();
        assert_eq!(
            rt.apply_http_response(302, Some("https://accounts.google.com/ServiceLogin"), "", &[], now),
            PollAction::RequestFallback
        );
        assert_eq!(rt.state, PollState::Stale);
        assert_eq!(
            rt.apply_http_response(302, Some("https://accounts.google.com/ServiceLogin"), "", &[], now),
            PollAction::None
        );
        let later = now + Duration::from_secs(15 * 60);
        assert_eq!(
            rt.apply_http_response(401, None, "Unauthorized", &[], later),
            PollAction::RequestFallback
        );
    }

    #[test]
    fn fallback_gap_doubles_until_http_works() {
        let mut rt = rt();
        let t0 = Instant::now();
        let login = Some("https://accounts.google.com/ServiceLogin");
        assert_eq!(rt.apply_http_response(302, login, "", &[], t0), PollAction::RequestFallback);
        let t1 = t0 + Duration::from_secs(15 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], t1), PollAction::RequestFallback);
        // Third one waits 30 min, the fourth 60 min, and the gap stays at 60.
        let early = t1 + Duration::from_secs(29 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], early), PollAction::None);
        let t2 = t1 + Duration::from_secs(30 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], t2), PollAction::RequestFallback);
        let early = t2 + Duration::from_secs(59 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], early), PollAction::None);
        let t3 = t2 + Duration::from_secs(60 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], t3), PollAction::RequestFallback);
        assert_eq!(rt.fallback_interval(), Duration::from_secs(60 * 60));
        // A working HTTP poll resets the gap to 15 min.
        rt.apply_http_response(200, None, FEED_ONE, &[], t3);
        assert_eq!(rt.fallback_streak, 0);
        let t4 = t3 + Duration::from_secs(15 * 60);
        assert_eq!(rt.apply_http_response(302, login, "", &[], t4), PollAction::RequestFallback);
    }

    #[test]
    fn signed_out_account_reaches_need_login() {
        // HTTP NeedLogin between fallbacks must not reset the failure count.
        let mut rt = rt();
        let mut now = Instant::now();
        let login = Some("https://accounts.google.com/ServiceLogin");
        let mut last = PollAction::None;
        for _ in 0..3 {
            assert_eq!(rt.apply_http_response(302, login, "", &[], now), PollAction::RequestFallback);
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
        assert_eq!(rt.on_fallback_success(FEED_ONE), PollAction::Baseline { count: 1 });
        assert_eq!(rt.fallback_failures, 0);
        assert_eq!(rt.on_fallback_success(FEED_TWO), PollAction::NewMail { count: 1, preview_count: 1 });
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

    #[tokio::test]
    async fn mock_server_http_poll_and_cookie_fallback() {
        use crate::mock::MockFeedServer;
        use hushbox_core::cookie::{CookieEntry, SecretString};
        let server = MockFeedServer::start(&["acct-test"]).unwrap();
        let client = build_http_client().unwrap();
        let mut rt = AccountRuntime::new(
            "acct-test".into(),
            "Test".into(),
            60,
            server.feed_url("acct-test"),
        );
        let resp = fetch_http_feed(&client, &rt.feed_url, "").await.unwrap();
        assert_eq!(resp.status, 401);
        let action = rt.apply_http_response(
            resp.status,
            resp.location.as_deref(),
            &resp.body,
            &resp.set_cookies,
            Instant::now(),
        );
        assert_eq!(action, PollAction::RequestFallback);

        rt.jar.replace(vec![CookieEntry {
            name: "SID".into(),
            value: SecretString::new("mock-session-token".into()),
            domain: Some("127.0.0.1".into()),
            path: Some("/".into()),
            secure: false,
            http_only: true,
            expires: None,
        }]);
        let resp = fetch_http_feed(&client, &rt.feed_url, &rt.jar.header())
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(
            rt.apply_http_response(
                resp.status,
                resp.location.as_deref(),
                &resp.body,
                &resp.set_cookies,
                Instant::now(),
            ),
            PollAction::Baseline { count: 1 }
        );
        let resp = fetch_http_feed(&client, &rt.feed_url, &rt.jar.header())
            .await
            .unwrap();
        assert_eq!(
            rt.apply_http_response(
                resp.status,
                resp.location.as_deref(),
                &resp.body,
                &resp.set_cookies,
                Instant::now(),
            ),
            PollAction::NewMail { count: 1, preview_count: 1 }
        );
    }

    #[test]
    fn set_cookie_updates_in_memory_jar() {
        let mut rt = rt();
        let action = rt.apply_http_response(
            200,
            None,
            FEED_ONE,
            &["SID=rotated; Domain=.google.com; Path=/; Secure".to_string()],
            Instant::now(),
        );
        assert_eq!(action, PollAction::Baseline { count: 1 });
        assert_eq!(rt.jar.header(), "SID=rotated");
    }
}
