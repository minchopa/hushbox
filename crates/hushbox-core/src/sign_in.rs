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
    /// The same, but an untrusted page, perhaps a mail, was on screen. Until
    /// it is gone nothing tells its links from redirects of the app's address.
    StartingOver(Instant),
    /// A Google sign-in page is shown that began with the app.
    Google,
    /// Google sent the user to the company.
    Company(Instant),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStep {
    Go(NavDecision),
    /// Do not go there. The app loads `about:blank` and then, when
    /// `page_shown` says so, `GOOGLE_SIGN_IN_URL`. So the user can sign in on
    /// a way that no page chose, and no old page can interfere.
    Restart,
}

#[derive(Debug)]
pub struct SignIn {
    state: State,
    /// A page is on screen, not the blank one.
    page: bool,
    /// A `Restart` is not finished yet.
    restarting: bool,
    gate: Gate,
    /// Google sent the app away from the sign-in, and no page came since. The
    /// app asks again only once, or the two would send each other on for ever.
    sent_away: bool,
}

/// Notices when Google shows its page about Gmail instead of a sign-in. It
/// does so to a signed-out browser that was there before: the address of an
/// inbox goes to `ServiceLogin` and from there straight to the other site. A
/// link to that site in a mail does not come from there.
#[derive(Debug, Default)]
pub struct Gate {
    open: bool,
}

impl Gate {
    /// Call it for every address the view wants to load, in their order.
    pub fn sends_away(&mut self, url: &Url) -> bool {
        let asked = std::mem::replace(&mut self.open, is_gmail_sign_in(url));
        asked && is_plain_https(url) && url.host_str() == Some("workspace.google.com")
    }
}

const UNTRUSTED: State = State::Untrusted { google_page: false };

impl Default for SignIn {
    fn default() -> Self {
        Self { state: UNTRUSTED, page: false, restarting: false, gate: Gate::default(), sent_away: false }
    }
}

impl SignIn {
    /// The app itself is about to open an address (never one from a page).
    pub fn app_opens(&mut self, now: Instant) {
        self.expire(now);
        let untrusted_page = self.page && !matches!(self.state, State::Google | State::Company(_));
        self.state = if untrusted_page { State::StartingOver(now) } else { State::Starting(now) };
    }

    /// A page wants to load `url` in the main view, by link, script, form or
    /// redirect.
    pub fn navigate(&mut self, url: &Url, now: Instant) -> SignInStep {
        self.expire(now);
        if self.gate.sends_away(url) && !self.sent_away {
            self.sent_away = true;
            return self.restart();
        }
        if !self.trusted() && is_add_account(url) {
            return self.restart();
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
            State::Untrusted { google_page: true } | State::StartingOver(_) if is_sign_in_request(url) => {
                self.restart()
            }
            _ => SignInStep::Go(decision),
        }
    }

    /// A page wants a new window. That never uses the exception.
    pub fn popup(&mut self, url: &Url, now: Instant) -> SignInStep {
        self.expire(now);
        // The click was on the page from before `app_opens`, and what it opens
        // replaces the sign-in on its way.
        if self.page && matches!(self.state, State::Starting(_) | State::StartingOver(_)) {
            self.state = UNTRUSTED;
        }
        if !self.trusted() && is_add_account(url) {
            return self.restart();
        }
        SignInStep::Go(decide_navigation(url.as_str()))
    }

    /// The main view now shows a page of `url`. True if the app must open
    /// `GOOGLE_SIGN_IN_URL` now, because a `Restart` has cleared the view.
    #[must_use]
    pub fn page_shown(&mut self, url: &Url, now: Instant) -> bool {
        self.expire(now);
        if url.scheme() == "about" {
            self.page = false;
            return self.restarting;
        }
        // A page that arrives before the blank one does not end a restart.
        self.restarting &= self.page;
        self.page = true;
        self.sent_away = false;
        self.state = match (is_google_sign_in_page(url), self.state) {
            (true, _) if self.trusted() => State::Google,
            (true, _) => State::Untrusted { google_page: true },
            (false, State::Company(since)) if !is_allowed_page(url) => State::Company(since),
            (false, _) => UNTRUSTED,
        };
        false
    }

    /// Whether company pages may load in the app right now.
    pub fn at_company(&self) -> bool {
        matches!(self.state, State::Company(_))
    }

    fn trusted(&self) -> bool {
        matches!(self.state, State::Starting(_) | State::Google | State::Company(_))
    }

    fn restart(&mut self) -> SignInStep {
        self.restarting = true;
        SignInStep::Restart
    }

    fn expire(&mut self, now: Instant) {
        let over = |since: Instant, limit| now.saturating_duration_since(since) >= limit;
        if match self.state {
            State::Starting(since) | State::StartingOver(since) => over(since, START_LIMIT),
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

/// Google's first address of a sign-in that is to end in Gmail.
fn is_gmail_sign_in(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("accounts.google.com")
        && url.path() == "/ServiceLogin"
        && url
            .query_pairs()
            .find(|(k, _)| k == "continue")
            .and_then(|(_, v)| Url::parse(&v).ok())
            .is_some_and(|to| to.scheme() == "https" && to.host_str() == Some("mail.google.com"))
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
    const BLANK: &str = "about:blank";
    const IN_APP: SignInStep = SignInStep::Go(NavDecision::InApp);

    fn url(raw: &str) -> Url {
        Url::parse(raw).unwrap()
    }
    fn external(raw: &str) -> SignInStep {
        SignInStep::Go(NavDecision::External(url(raw).into()))
    }
    /// A page appears and the app has nothing to open.
    fn shown(s: &mut SignIn, raw: &str, now: Instant) {
        assert!(!s.page_shown(&url(raw), now), "{raw}");
    }
    /// The app opened Gmail, and Google asked for a sign-in.
    fn at_google(now: Instant) -> SignIn {
        let mut s = SignIn::default();
        s.app_opens(now);
        assert_eq!(s.navigate(&url(GOOGLE), now), IN_APP);
        shown(&mut s, GOOGLE, now);
        s
    }
    fn at_company(now: Instant) -> SignIn {
        let mut s = at_google(now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
        shown(&mut s, SAML, now);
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
        shown(&mut s, GMAIL, now);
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
        shown(&mut s, GMAIL, now);
        assert_eq!(s.navigate(&url("https://accounts.google.com/samlredirect?domain=evil.test"), now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), external(SAML));
    }

    #[test]
    fn a_google_page_opened_by_gmail_restarts_on_the_apps_own_address() {
        let now = Instant::now();
        let mut s = SignIn::default();
        shown(&mut s, GMAIL, now);
        shown(&mut s, GOOGLE, now);
        assert_eq!(s.navigate(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url(SAML), now), SignInStep::Restart);
        assert!(!s.at_company());
        // The app's own start is followed, not restarted again.
        assert!(s.page_shown(&url(BLANK), now));
        s.app_opens(now);
        assert_eq!(s.navigate(&url(GOOGLE_SIGN_IN_URL), now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
    }

    const GATE: &str = "https://accounts.google.com/ServiceLogin?service=mail&passive=1209600&osid=1\
                        &continue=https://mail.google.com/mail/u/0/&followup=https://mail.google.com/mail/u/0/&emr=1";
    const ABOUT_GMAIL: &str = "https://workspace.google.com/intl/ko/gmail/";

    #[test]
    fn a_signed_out_start_goes_to_the_sign_in_and_not_to_the_page_about_gmail() {
        let now = Instant::now();
        // At the start, over an inbox whose session has ended, and from it.
        let mut start = SignIn::default();
        start.app_opens(now);
        let mut over = SignIn::default();
        shown(&mut over, GMAIL, now);
        over.app_opens(now);
        let mut from = SignIn::default();
        shown(&mut from, GMAIL, now);
        for mut s in [start, over, from] {
            for step in [GMAIL, GATE] {
                assert_eq!(s.navigate(&url(step), now), IN_APP);
            }
            assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), SignInStep::Restart);
            assert!(s.page_shown(&url(BLANK), now));
            s.app_opens(now);
            for step in [GOOGLE_SIGN_IN_URL, GATE, GOOGLE] {
                assert_eq!(s.navigate(&url(step), now), IN_APP);
            }
            shown(&mut s, GOOGLE, now);
            assert_eq!(s.navigate(&url(SAML), now), IN_APP);
            assert!(s.at_company());
        }
    }

    #[test]
    fn google_that_always_sends_the_app_away_is_asked_twice_and_not_for_ever() {
        let now = Instant::now();
        let mut s = SignIn::default();
        s.app_opens(now);
        assert_eq!(s.navigate(&url(GATE), now), IN_APP);
        assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), SignInStep::Restart);
        assert!(s.page_shown(&url(BLANK), now));
        for _ in 0..3 {
            s.app_opens(now);
            assert_eq!(s.navigate(&url(GATE), now), IN_APP);
            assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), external(ABOUT_GMAIL));
        }
        // Another session may end later.
        shown(&mut s, GMAIL, now);
        assert_eq!(s.navigate(&url(GATE), now), IN_APP);
        assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), SignInStep::Restart);
    }

    #[test]
    fn a_link_to_the_page_about_gmail_stays_a_link() {
        let now = Instant::now();
        let mut s = SignIn::default();
        shown(&mut s, GMAIL, now);
        assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), external(ABOUT_GMAIL));
        assert_eq!(s.popup(&url(ABOUT_GMAIL), now), external(ABOUT_GMAIL));
        s.app_opens(now);
        assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), external(ABOUT_GMAIL));
        // Only right after the sign-in for Gmail, and only to that host.
        for (before, to) in [
            (GATE, "https://evil.test/gmail/"),
            (GATE, "https://workspace.google.com.evil.test/gmail/"),
            (GATE, "http://workspace.google.com/gmail/"),
            (GATE, "https://user:pw@workspace.google.com/gmail/"),
            ("https://accounts.google.com/ServiceLogin?continue=https://workspace.google.com/", ABOUT_GMAIL),
            ("https://accounts.google.com/ServiceLogin?continue=https://mail.google.com.evil.test/", ABOUT_GMAIL),
            ("https://accounts.google.com/ServiceLogin?continue=x", ABOUT_GMAIL),
            ("https://accounts.google.com/ServiceLogin", ABOUT_GMAIL),
            (GOOGLE, ABOUT_GMAIL),
        ] {
            assert_eq!(s.navigate(&url(before), now), IN_APP);
            assert_eq!(s.navigate(&url(to), now), external(to), "{before} {to}");
        }
        assert_eq!(s.navigate(&url(GATE), now), IN_APP);
        assert_eq!(s.navigate(&url(GMAIL), now), IN_APP);
        assert_eq!(s.navigate(&url(ABOUT_GMAIL), now), external(ABOUT_GMAIL));
    }

    #[test]
    fn adding_an_account_drops_what_the_page_put_in_the_address() {
        let now = Instant::now();
        let link = url("https://accounts.google.com/AddSession?Email=x%40evil.test");
        let mut s = SignIn::default();
        shown(&mut s, GMAIL, now);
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
        shown(&mut s, GMAIL, now);
        s.app_opens(now);
        let link = url("https://accounts.google.com/samlredirect?domain=evil.test");
        assert_eq!(s.popup(&link, now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), external(SAML));
        // Also on a sign-in page of the app that is about to be replaced.
        let mut s = at_google(now);
        s.app_opens(now);
        assert_eq!(s.popup(&link, now), IN_APP);
        assert_eq!(s.navigate(&url(SAML), now), external(SAML));
        // A popup of the company page itself does not end the sign-in.
        let mut s = at_company(now);
        assert_eq!(s.popup(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url(NEXT), now), IN_APP);
    }

    #[test]
    fn a_page_still_on_screen_cannot_use_the_apps_start() {
        let now = Instant::now();
        let bad_google = "https://accounts.google.com/signin?to=evil";
        // The app opens an address over a mail, but its page is slow or fails.
        let over_mail = || {
            let mut s = SignIn::default();
            shown(&mut s, GMAIL, now);
            s.app_opens(now);
            assert_eq!(s.navigate(&url(GMAIL), now), IN_APP);
            s
        };
        // A link of the mail in the same window, to the company or by Google.
        let mut s = over_mail();
        assert_eq!(s.navigate(&url(SAML), now), SignInStep::Restart);
        let mut s = over_mail();
        assert_eq!(s.navigate(&url(NEXT), now), external(NEXT));
        assert_eq!(s.navigate(&url(bad_google), now), IN_APP);
        shown(&mut s, bad_google, now);
        assert_eq!(s.navigate(&url(SAML), now), SignInStep::Restart);
        assert!(!s.at_company());
        assert_eq!(over_mail().navigate(&url(SAML), now + START_LIMIT), external(SAML));
        // The mail is still there until the blank page comes, and may try again.
        assert_eq!(s.navigate(&url(SAML), now), SignInStep::Restart);
        shown(&mut s, bad_google, now);
        for _ in 0..2 {
            assert!(s.page_shown(&url(BLANK), now));
            s.app_opens(now);
            assert_eq!(s.navigate(&url(GOOGLE_SIGN_IN_URL), now), IN_APP);
        }
        shown(&mut s, GOOGLE, now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
        assert!(s.at_company());
        // The restart is over.
        assert!(!s.page_shown(&url(BLANK), now));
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
        shown(&mut s, NEXT, start + COMPANY_LIMIT / 2);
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
                shown(&mut s, page, now);
                assert_eq!(s.navigate(&url(SAML), now), external(SAML), "{page}");
            }
        }
        // The blank page of a new window says nothing.
        let mut s = SignIn::default();
        s.app_opens(now);
        shown(&mut s, "about:blank", now);
        assert_eq!(s.navigate(&url(SAML), now), IN_APP);
    }
}
