//! Company sign-in (SAML or OIDC) inside the viewer.
//!
//! Google sends a Workspace account to the sign-in page of its company, on any
//! host, and gets the user back later. `SignIn` decides when such a page may
//! stay in the app. Trust starts only with an address the app itself opened,
//! never with something a Gmail page did, because that may be a link in a mail.

use crate::navigation::{decide_navigation, NavDecision};
use crate::service::{is_allowed_host, COUNTRY_ACCOUNTS_HOSTS};
use std::time::{Duration, Instant};
use url::Url;

/// How long the app waits for the first page of an address it opened.
const START_LIMIT: Duration = Duration::from_secs(60);
/// How long company pages may stay in the app after Google sent the user there.
const COMPANY_LIMIT: Duration = Duration::from_secs(15 * 60);

/// Google's page to sign in to one more account, or to the first one.
/// The app opens this fixed address itself instead of one from a page, which
/// could name an account or a company.
pub const GOOGLE_SIGN_IN_URL: &str =
    "https://accounts.google.com/AddSession?continue=https%3A%2F%2Fmail.google.com%2Fmail%2F&service=mail";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Default. `google_page`: a Google sign-in page is shown that the app did
    /// not open itself.
    Untrusted { google_page: bool },
    /// The app opened an address and no page of it is shown yet.
    Starting(Instant),
    /// A Google sign-in page is shown that began with the app.
    Google,
    /// Google sent the user to the company.
    Company(Instant),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStep {
    Go(NavDecision),
    /// Do not go there. The app opens `GOOGLE_SIGN_IN_URL` instead, so the
    /// user can sign in on a way that no page chose.
    Restart,
}

#[derive(Debug)]
pub struct SignIn {
    state: State,
    /// The page from before `app_opens`, perhaps a mail, is still on screen.
    old_page: bool,
}

const UNTRUSTED: State = State::Untrusted { google_page: false };

impl Default for SignIn {
    fn default() -> Self {
        Self { state: UNTRUSTED, old_page: false }
    }
}

impl SignIn {
    /// The app itself is about to open an address (never one from a page).
    pub fn app_opens(&mut self, now: Instant) {
        *self = Self { state: State::Starting(now), old_page: true };
    }

    /// A page wants to load `url` in the main view, by link, script, form or
    /// redirect.
    pub fn navigate(&mut self, url: &Url, now: Instant) -> SignInStep {
        self.expire(now);
        let untrusted = matches!(self.state, State::Untrusted { .. });
        if untrusted && is_add_account(url) {
            return SignInStep::Restart;
        }
        let decision = decide_navigation(url.as_str());
        if !matches!(decision, NavDecision::External(_)) || !is_plain_https(url) {
            return SignInStep::Go(decision);
        }
        match self.state {
            State::Company(_) => SignInStep::Go(NavDecision::InApp),
            State::Starting(_) | State::Google if is_sign_in_request(url) => {
                self.state = State::Company(now);
                SignInStep::Go(NavDecision::InApp)
            }
            State::Untrusted { google_page: true } if is_sign_in_request(url) => SignInStep::Restart,
            _ => SignInStep::Go(decision),
        }
    }

    /// A page wants a new window. That never uses the exception.
    pub fn popup(&mut self, url: &Url, now: Instant) -> SignInStep {
        self.expire(now);
        // The click was on the old page, and what it opens replaces the
        // sign-in on its way.
        if self.old_page {
            self.state = UNTRUSTED;
        }
        if matches!(self.state, State::Untrusted { .. }) && is_add_account(url) {
            return SignInStep::Restart;
        }
        SignInStep::Go(decide_navigation(url.as_str()))
    }

    /// The main view now shows a page of `url`.
    pub fn page_shown(&mut self, url: &Url, now: Instant) {
        self.expire(now);
        if url.scheme() == "about" {
            return;
        }
        self.old_page = false;
        let trusted = !matches!(self.state, State::Untrusted { .. });
        self.state = match (is_google_sign_in_page(url), self.state) {
            (true, _) if trusted => State::Google,
            (true, _) => State::Untrusted { google_page: true },
            (false, State::Company(since)) if !is_allowed_page(url) => State::Company(since),
            (false, _) => UNTRUSTED,
        };
    }

    /// Whether company pages may load in the app right now.
    pub fn at_company(&self) -> bool {
        matches!(self.state, State::Company(_))
    }

    fn expire(&mut self, now: Instant) {
        let over = |since: Instant, limit| now.saturating_duration_since(since) >= limit;
        if match self.state {
            State::Starting(since) => over(since, START_LIMIT),
            State::Company(since) => over(since, COMPANY_LIMIT),
            _ => false,
        } {
            self.state = UNTRUSTED;
        }
    }
}

fn is_plain_https(url: &Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}

fn is_allowed_page(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(is_allowed_host)
}

/// Pages Google shows between the start of a sign-in and Gmail.
fn is_google_sign_in_page(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let path = url.path();
    match url.host_str().unwrap_or("") {
        "accounts.google.com" | "accounts.youtube.com" | "consent.google.com" | "gds.google.com" => true,
        "www.google.com" => path.starts_with("/a/") || path.starts_with("/accounts/"),
        host => COUNTRY_ACCOUNTS_HOSTS.contains(&host),
    }
}

fn is_add_account(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("accounts.google.com")
        && url.path().trim_end_matches('/').eq_ignore_ascii_case("/AddSession")
}

/// Whether Google asks a company to sign the user in with this address: a SAML
/// request, or an OIDC request that comes back to a Google host.
pub fn is_sign_in_request(url: &Url) -> bool {
    let value = |name: &str| {
        url.query_pairs().find(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.into_owned())
    };
    value("SAMLRequest").is_some()
        || (value("client_id").is_some()
            && value("redirect_uri")
                .and_then(|v| Url::parse(&v).ok())
                .is_some_and(|back| is_allowed_page(&back)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GMAIL: &str = "https://mail.google.com/mail/u/0/";
    const GOOGLE: &str = "https://accounts.google.com/v3/signin/identifier?x=1";
    const SAML: &str = "https://sso.company.test/saml?SAMLRequest=abc&RelayState=d";
    const NEXT: &str = "https://mfa.vendor.test/step";
    const IN_APP: SignInStep = SignInStep::Go(NavDecision::InApp);

    fn url(raw: &str) -> Url {
        Url::parse(raw).unwrap()
    }
    fn external(raw: &str) -> SignInStep {
        SignInStep::Go(NavDecision::External(url(raw).into()))
    }
    /// The app opened Gmail, and Google asked for a sign-in.
    fn at_google(now: Instant) -> SignIn {
        let mut s = SignIn::default();
        s.app_opens(now);
        assert_eq!(s.navigate(&url(GOOGLE), now), IN_APP);
        s.page_shown(&url(GOOGLE), now);
        s
    }
    fn at_company(now: Instant) -> SignIn {
        let mut s = at_google(now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
        s.page_shown(&url(SAML), now);
        assert!(s.at_company());
        s
    }

    #[test]
    fn a_company_sign_in_runs_to_gmail_and_then_the_exception_is_over() {
        let now = Instant::now();
        let mut s = at_company(now);
        for step in [NEXT, "https://10.1.2.3/adfs", "https://www.google.com/a/company.test/acs", GMAIL] {
            assert_eq!(s.navigate(&url(step), now), IN_APP, "{step}");
        }
        s.page_shown(&url(GMAIL), now);
        for link in [SAML, NEXT] {
            assert_eq!(s.navigate(&url(link), now), external(link));
            assert_eq!(s.popup(&url(link), now), external(link));
        }
    }

    #[test]
    fn oidc_must_come_back_to_google() {
        let now = Instant::now();
        let oidc = |back: &str| format!("https://login.company.test/authorize?client_id=g&redirect_uri={back}");
        let good = oidc("https%3A%2F%2Faccounts.google.com%2Fx");
        assert_eq!(at_google(now).navigate(&url(&good), now), IN_APP);
        for bad in [
            oidc("https%3A%2F%2Fevil.test%2F"),
            oidc("http%3A%2F%2Faccounts.google.com%2F"),
            oidc(""),
            "https://login.company.test/?SAMLRequest=".into(),
            "https://support.google.com/accounts".into(),
        ] {
            assert_eq!(at_google(now).navigate(&url(&bad), now), external(&bad), "{bad}");
        }
    }

    #[test]
    fn a_redirect_without_a_google_page_in_between_works_only_for_the_app() {
        let now = Instant::now();
        let mut s = SignIn::default();
        s.app_opens(now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
        // The same redirect chain started by a mail link.
        let mut s = SignIn::default();
        s.page_shown(&url(GMAIL), now);
        assert_eq!(s.navigate(&url("https://accounts.google.com/samlredirect?domain=evil.test"), now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), external(SAML));
    }

    #[test]
    fn a_google_page_opened_by_gmail_restarts_on_the_apps_own_address() {
        let now = Instant::now();
        let mut s = SignIn::default();
        s.page_shown(&url(GMAIL), now);
        s.page_shown(&url(GOOGLE), now);
        assert_eq!(s.navigate(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url(SAML), now), SignInStep::Restart);
        assert!(!s.at_company());
        // The app's own start is followed, not restarted again.
        s.app_opens(now);
        assert_eq!(s.navigate(&url(GOOGLE_SIGN_IN_URL), now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
    }

    #[test]
    fn adding_an_account_drops_what_the_page_put_in_the_address() {
        let now = Instant::now();
        let link = url("https://accounts.google.com/AddSession?Email=x%40evil.test");
        let mut s = SignIn::default();
        s.page_shown(&url(GMAIL), now);
        assert_eq!(s.popup(&link, now), SignInStep::Restart);
        assert_eq!(s.navigate(&link, now), SignInStep::Restart);
        // Not another host with the same path.
        let other = "https://accounts.google.com.evil.test/AddSession";
        assert_eq!(s.popup(&url(other), now), external(other));
    }

    #[test]
    fn a_click_before_the_apps_page_arrives_ends_the_trust() {
        let now = Instant::now();
        let mut s = SignIn::default();
        s.page_shown(&url(GMAIL), now);
        s.app_opens(now);
        let link = url("https://accounts.google.com/samlredirect?domain=evil.test");
        assert_eq!(s.popup(&link, now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), external(SAML));
        // Also when Google already sent the app on to the company.
        s.app_opens(now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
        assert_eq!(s.popup(&link, now), IN_APP);
        assert_eq!(s.navigate(&url(NEXT), now), external(NEXT));
        // A popup of the company page itself does not end the sign-in.
        let mut s = at_company(now);
        assert_eq!(s.popup(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url(NEXT), now), IN_APP);
    }

    #[test]
    fn plain_http_popups_and_other_schemes_never_use_the_exception() {
        let now = Instant::now();
        let mut s = at_company(now);
        let http = "http://sso.company.test/?SAMLRequest=x";
        let login = "https://user:pw@sso.company.test/";
        assert_eq!(s.navigate(&url(http), now), external(http));
        assert_eq!(s.navigate(&url(login), now), external(login));
        assert_eq!(s.popup(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url("file:///etc/passwd"), now), SignInStep::Go(NavDecision::Deny));
        assert_eq!(
            s.navigate(&url("https://www.google.com/url?q=https%3A%2F%2Fevil.test%2F"), now),
            SignInStep::Go(NavDecision::OpenExtracted("https://evil.test/".into()))
        );
        assert_eq!(at_google(now).navigate(&url(http), now), external(http));
    }

    #[test]
    fn limits_end_the_exception() {
        let start = Instant::now();
        let last = Duration::from_millis(1);
        assert_eq!(at_company(start).navigate(&url(NEXT), start + COMPANY_LIMIT - last), IN_APP);
        // Moving between company pages does not extend it.
        let mut s = at_company(start);
        s.page_shown(&url(NEXT), start + COMPANY_LIMIT / 2);
        assert_eq!(s.navigate(&url(NEXT), start + COMPANY_LIMIT), external(NEXT));
        let mut s = SignIn::default();
        s.app_opens(start);
        assert_eq!(s.navigate(&url(SAML), start + START_LIMIT), external(SAML));
    }

    #[test]
    fn other_google_pages_end_the_trust() {
        let now = Instant::now();
        for page in [GMAIL, "https://myaccount.google.com/", "https://www.google.com/search?q=x"] {
            for mut s in [at_google(now), at_company(now)] {
                s.page_shown(&url(page), now);
                assert_eq!(s.navigate(&url(SAML), now), external(SAML), "{page}");
            }
        }
        // The blank page of a new window says nothing.
        let mut s = SignIn::default();
        s.app_opens(now);
        s.page_shown(&url("about:blank"), now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
    }
}
