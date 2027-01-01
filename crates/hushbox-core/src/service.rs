pub const PROTO_VERSION: u8 = 1;
pub const FEED_URL: &str = "https://mail.google.com/mail/u/0/feed/atom";
pub const GMAIL_ENTRY_URL: &str = "https://mail.google.com/mail/u/0/";
pub const COOKIE_SCOPE_URL: &str = FEED_URL;
/// Profile id of the one shared WebView profile. It holds a Google
/// multi-login session: every signed-in account is /mail/u/<index>/ in it.
pub const SESSION_PROFILE_ID: &str = "main";
/// Most signed-in accounts the daemon probes (u/0 .. u/MAX_ACCOUNTS-1).
pub const MAX_ACCOUNTS: u32 = 10;

/// Atom feed of the account at multi-login index `index`.
pub fn feed_url_for(index: u32) -> String {
    format!("https://mail.google.com/mail/u/{index}/feed/atom")
}

/// Gmail inbox of the account at multi-login index `index`.
pub fn mail_url_for(index: u32) -> String {
    format!("https://mail.google.com/mail/u/{index}/")
}
/// Windows AppUserModelID that toasts from the daemon and the viewer carry.
/// The daemon registers it under HKCU with the app name and icon.
pub const WINDOWS_APP_ID: &str = "Hushbox.Daemon";
/// What the daemon calls itself when it reads the feed. Not for windows: a
/// fixed version gets old, and Gmail then shows a warning.
pub const GNOME_WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";

/// Google hosts allowed to stay inside the app WebView. Everything else opens
/// in the system browser.
pub const ALLOWED_HOSTS: &[&str] = &[
    "mail.google.com",
    "accounts.google.com",
    "accounts.youtube.com",
    "myaccount.google.com",
    "consent.google.com",
    "gmail.com",
    "www.gmail.com",
    // Sign-in completion (SetSID, CheckCookie) and 2-step verification pages.
    // `www.google.com/url?q=` is handled before this list (link extraction).
    "www.google.com",
    "google.com",
    "gds.google.com",
];

pub fn is_allowed_host(host: &str) -> bool {
    ALLOWED_HOSTS
        .iter()
        .chain(COUNTRY_ACCOUNTS_HOSTS)
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
}

/// `accounts.google.<country TLD>` hosts that sign-in may pass through to set the
/// session cookie for a country domain. Explicit list, no pattern: one entry for
/// each Google country domain in https://www.google.com/supported_domains
/// (fetched 2026-12-21).
pub(crate) const COUNTRY_ACCOUNTS_HOSTS: &[&str] = &[
    "accounts.google.ad", "accounts.google.ae", "accounts.google.al", "accounts.google.am",
    "accounts.google.as", "accounts.google.at", "accounts.google.az", "accounts.google.ba",
    "accounts.google.be", "accounts.google.bf", "accounts.google.bg", "accounts.google.bi",
    "accounts.google.bj", "accounts.google.bs", "accounts.google.bt", "accounts.google.by",
    "accounts.google.ca", "accounts.google.cat", "accounts.google.cd", "accounts.google.cf",
    "accounts.google.cg", "accounts.google.ch", "accounts.google.ci", "accounts.google.cl",
    "accounts.google.cm", "accounts.google.cn", "accounts.google.co.ao",
    "accounts.google.co.bw", "accounts.google.co.ck", "accounts.google.co.cr",
    "accounts.google.co.id", "accounts.google.co.il", "accounts.google.co.in",
    "accounts.google.co.jp", "accounts.google.co.ke", "accounts.google.co.kr",
    "accounts.google.co.ls", "accounts.google.co.ma", "accounts.google.co.mz",
    "accounts.google.co.nz", "accounts.google.co.th", "accounts.google.co.tz",
    "accounts.google.co.ug", "accounts.google.co.uk", "accounts.google.co.uz",
    "accounts.google.co.ve", "accounts.google.co.vi", "accounts.google.co.za",
    "accounts.google.co.zm", "accounts.google.co.zw", "accounts.google.com.af",
    "accounts.google.com.ag", "accounts.google.com.ar", "accounts.google.com.au",
    "accounts.google.com.bd", "accounts.google.com.bh", "accounts.google.com.bn",
    "accounts.google.com.bo", "accounts.google.com.br", "accounts.google.com.bz",
    "accounts.google.com.co", "accounts.google.com.cu", "accounts.google.com.cy",
    "accounts.google.com.do", "accounts.google.com.ec", "accounts.google.com.eg",
    "accounts.google.com.et", "accounts.google.com.fj", "accounts.google.com.gh",
    "accounts.google.com.gi", "accounts.google.com.gt", "accounts.google.com.hk",
    "accounts.google.com.jm", "accounts.google.com.kh", "accounts.google.com.kw",
    "accounts.google.com.lb", "accounts.google.com.ly", "accounts.google.com.mm",
    "accounts.google.com.mt", "accounts.google.com.mx", "accounts.google.com.my",
    "accounts.google.com.na", "accounts.google.com.ng", "accounts.google.com.ni",
    "accounts.google.com.np", "accounts.google.com.om", "accounts.google.com.pa",
    "accounts.google.com.pe", "accounts.google.com.pg", "accounts.google.com.ph",
    "accounts.google.com.pk", "accounts.google.com.pr", "accounts.google.com.py",
    "accounts.google.com.qa", "accounts.google.com.sa", "accounts.google.com.sb",
    "accounts.google.com.sg", "accounts.google.com.sl", "accounts.google.com.sv",
    "accounts.google.com.tj", "accounts.google.com.tr", "accounts.google.com.tw",
    "accounts.google.com.ua", "accounts.google.com.uy", "accounts.google.com.vc",
    "accounts.google.com.vn", "accounts.google.cv", "accounts.google.cz", "accounts.google.de",
    "accounts.google.dj", "accounts.google.dk", "accounts.google.dm", "accounts.google.dz",
    "accounts.google.ee", "accounts.google.es", "accounts.google.fi", "accounts.google.fm",
    "accounts.google.fr", "accounts.google.ga", "accounts.google.ge", "accounts.google.gg",
    "accounts.google.gl", "accounts.google.gm", "accounts.google.gr", "accounts.google.gy",
    "accounts.google.hn", "accounts.google.hr", "accounts.google.ht", "accounts.google.hu",
    "accounts.google.ie", "accounts.google.im", "accounts.google.iq", "accounts.google.is",
    "accounts.google.it", "accounts.google.je", "accounts.google.jo", "accounts.google.kg",
    "accounts.google.ki", "accounts.google.kz", "accounts.google.la", "accounts.google.li",
    "accounts.google.lk", "accounts.google.lt", "accounts.google.lu", "accounts.google.lv",
    "accounts.google.md", "accounts.google.me", "accounts.google.mg", "accounts.google.mk",
    "accounts.google.ml", "accounts.google.mn", "accounts.google.mu", "accounts.google.mv",
    "accounts.google.mw", "accounts.google.ne", "accounts.google.nl", "accounts.google.no",
    "accounts.google.nr", "accounts.google.nu", "accounts.google.pl", "accounts.google.pn",
    "accounts.google.ps", "accounts.google.pt", "accounts.google.ro", "accounts.google.rs",
    "accounts.google.ru", "accounts.google.rw", "accounts.google.sc", "accounts.google.se",
    "accounts.google.sh", "accounts.google.si", "accounts.google.sk", "accounts.google.sm",
    "accounts.google.sn", "accounts.google.so", "accounts.google.sr", "accounts.google.st",
    "accounts.google.td", "accounts.google.tg", "accounts.google.tl", "accounts.google.tm",
    "accounts.google.tn", "accounts.google.to", "accounts.google.tt", "accounts.google.vu",
    "accounts.google.ws",
];


pub fn feed_title_email(title: &str) -> Option<String> {
    let rest = title.strip_prefix("Gmail - Inbox for ")?;
    let email = rest.trim();
    if email.contains('@') && !email.contains(char::is_whitespace) {
        Some(email.to_string())
    } else {
        None
    }
}

use url::Url;

/// True only for http(s) URLs whose host is localhost or a loopback IP.
pub fn is_loopback_http_url(raw: &str) -> bool {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Resolves viewer entry/feed endpoints. Mock overrides are only accepted in
/// debug builds and only for loopback http(s) URLs; release builds reject any
/// mock environment override instead of silently falling back to real Google.
pub fn resolve_viewer_endpoints(
    debug_build: bool,
    entry_env: Option<&str>,
    feed_env: Option<&str>,
) -> Result<(String, String), String> {
    let has_any = entry_env.is_some() || feed_env.is_some();
    if !debug_build && has_any {
        return Err("mock endpoints are not allowed in release builds".into());
    }
    match (entry_env, feed_env) {
        (None, None) => Ok((GMAIL_ENTRY_URL.to_string(), FEED_URL.to_string())),
        (Some(entry), Some(feed)) => {
            if !is_loopback_http_url(entry) || !is_loopback_http_url(feed) {
                return Err("mock endpoints must be loopback http(s) URLs".into());
            }
            Ok((entry.to_string(), feed.to_string()))
        }
        _ => Err("both entry and feed mock endpoints are required".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_validation() {
        assert!(is_loopback_http_url("http://127.0.0.1:1234/mock/a/entry"));
        assert!(is_loopback_http_url("http://localhost:1234/entry"));
        assert!(is_loopback_http_url("http://[::1]:1234/entry"));
        assert!(!is_loopback_http_url("https://mail.google.com/"));
        assert!(!is_loopback_http_url("http://127.0.0.1.evil.example/"));
        assert!(!is_loopback_http_url("javascript:alert(1)"));
        assert!(!is_loopback_http_url("file:///etc/passwd"));
        assert!(!is_loopback_http_url("http://user@127.0.0.1/"));
        assert!(!is_loopback_http_url("http://127.0.0.1/a\r\nb"));
    }

    #[test]
    fn mock_endpoints_release_rejected() {
        let err = resolve_viewer_endpoints(
            false,
            Some("http://127.0.0.1:1/entry"),
            Some("http://127.0.0.1:1/feed"),
        );
        assert!(err.is_err());
        assert_eq!(
            resolve_viewer_endpoints(false, None, None).unwrap(),
            (GMAIL_ENTRY_URL.to_string(), FEED_URL.to_string())
        );
    }

    #[test]
    fn mock_endpoints_debug_loopback_only() {
        let ok = resolve_viewer_endpoints(
            true,
            Some("http://127.0.0.1:9999/mock/a/entry"),
            Some("http://127.0.0.1:9999/mock/a/feed/atom"),
        );
        assert!(ok.is_ok());
        assert!(resolve_viewer_endpoints(
            true,
            Some("https://mail.google.com/"),
            Some("https://mail.google.com/mail/u/0/feed/atom"),
        )
        .is_err());
        assert!(resolve_viewer_endpoints(true, Some("http://127.0.0.1:1/entry"), None).is_err());
    }
}
