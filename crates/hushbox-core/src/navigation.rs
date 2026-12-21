use crate::service::is_allowed_host;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavDecision {
    InApp,
    OpenExtracted(String),
    External(String),
    Deny,
}

fn has_control(raw: &str) -> bool {
    raw.chars().any(|c| c.is_control())
}

/// Accepts only absolute http/https URLs with a host, rejecting control
/// characters, missing hosts, and every other scheme.
pub fn validate_external_http(raw: &str) -> Option<String> {
    if raw.is_empty() || has_control(raw) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(url.to_string())
}

pub fn decide_navigation(raw_url: &str) -> NavDecision {
    if raw_url.is_empty() || has_control(raw_url) {
        return NavDecision::Deny;
    }
    let Ok(url) = Url::parse(raw_url) else {
        return NavDecision::Deny;
    };
    match url.scheme() {
        "about" => {
            if url.path() == "blank" {
                NavDecision::InApp
            } else {
                NavDecision::Deny
            }
        }
        "http" | "https" => decide_http(&url),
        "mailto" | "tel" => NavDecision::External(url.to_string()),
        _ => NavDecision::Deny,
    }
}

fn decide_http(url: &Url) -> NavDecision {
    let host = url.host_str().unwrap_or("");
    if (host.eq_ignore_ascii_case("google.com") || host.eq_ignore_ascii_case("www.google.com"))
        && url.path() == "/url"
    {
        for (k, v) in url.query_pairs() {
            if k == "q" {
                return match validate_external_http(&v) {
                    Some(target) => NavDecision::OpenExtracted(target),
                    None => NavDecision::Deny,
                };
            }
        }
    }
    // Only HTTPS stays inside the app; a plain-HTTP URL, even to an allowed
    // host, goes to the system browser.
    if url.scheme() == "https" && is_allowed_host(host) {
        NavDecision::InApp
    } else if url.host_str().map(|h| !h.is_empty()).unwrap_or(false) {
        NavDecision::External(url.to_string())
    } else {
        NavDecision::Deny
    }
}

/// New window requests from Gmail itself stay in a related app window; all
/// other targets go to the system browser.
pub fn decide_new_window(raw_url: &str) -> NavDecision {
    match decide_navigation(raw_url) {
        NavDecision::InApp | NavDecision::OpenExtracted(_) => decide_navigation(raw_url),
        other => other,
    }
}

/// Whether a completed navigation should be opened inside the app WebView.
pub fn is_in_app(raw_url: &str) -> bool {
    matches!(decide_navigation(raw_url), NavDecision::InApp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_gmail_and_google_login_hosts() {
        assert_eq!(
            decide_navigation("https://mail.google.com/mail/u/0/"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_navigation("https://accounts.google.com/v3/signin/identifier?x=1"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_navigation("https://accounts.youtube.com/accounts/SetSID"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_navigation("https://accounts.google.co.kr/accounts/SetSID?ssdc=1"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_navigation("https://www.google.com/accounts/CheckCookie?continue=x"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_navigation("https://accounts.google.co.kr.attacker.test/"),
            NavDecision::External("https://accounts.google.co.kr.attacker.test/".into())
        );
        assert_eq!(
            decide_navigation("https://accounts.google.evil.test/"),
            NavDecision::External("https://accounts.google.evil.test/".into())
        );
    }

    #[test]
    fn extracts_google_redirect_target_after_reparse() {
        assert_eq!(
            decide_navigation("https://www.google.com/url?q=https%3A%2F%2Fexample.com%2Fa&sa=D"),
            NavDecision::OpenExtracted("https://example.com/a".into())
        );
        assert_eq!(
            decide_navigation("https://www.google.com/url?q=javascript%3Aalert(1)"),
            NavDecision::Deny
        );
        assert_eq!(
            decide_navigation("https://www.google.com/url?q=file%3A%2F%2F%2Fetc%2Fpasswd"),
            NavDecision::Deny
        );
        assert_eq!(
            decide_navigation("https://www.google.com/url?q=data%3Atext%2Fhtml%2C%3Cscript%3E"),
            NavDecision::Deny
        );
        assert_eq!(
            decide_navigation("https://www.google.com/url?q=https%3A%2F%2Fexample.com%2F%0d%0aInjected%3A%201"),
            NavDecision::Deny
        );
    }

    #[test]
    fn external_hosts_and_schemes_leave_the_app() {
        assert_eq!(
            decide_navigation("https://example.com/page"),
            NavDecision::External("https://example.com/page".into())
        );
        assert_eq!(
            decide_navigation("https://evil.google.com.attacker.test/"),
            NavDecision::External("https://evil.google.com.attacker.test/".into())
        );
        assert_eq!(
            decide_navigation("mailto:someone@example.com"),
            NavDecision::External("mailto:someone@example.com".into())
        );
        assert_eq!(decide_navigation("javascript:alert(1)"), NavDecision::Deny);
        assert_eq!(decide_navigation("file:///etc/passwd"), NavDecision::Deny);
        assert_eq!(decide_navigation("data:text/html,<script>alert(1)</script>"), NavDecision::Deny);
        assert_eq!(decide_navigation("https://example.com/a\r\nInjected"), NavDecision::Deny);
        assert_eq!(decide_navigation("https://example.com/%00evil"), NavDecision::External("https://example.com/%00evil".into()));
        assert_eq!(decide_navigation("not a url"), NavDecision::Deny);
        assert_eq!(decide_navigation("https://example.com/\u{0000}"), NavDecision::Deny);
    }

    #[test]
    fn new_window_rules_follow_allowlist() {
        assert_eq!(
            decide_new_window("https://mail.google.com/mail/u/0/?ui=2&view=btop"),
            NavDecision::InApp
        );
        assert_eq!(
            decide_new_window("https://example.com/doc"),
            NavDecision::External("https://example.com/doc".into())
        );
    }

    #[test]
    fn country_hosts_are_an_explicit_list() {
        assert_eq!(
            decide_navigation("https://accounts.google.de/accounts/SetSID"),
            NavDecision::InApp
        );
        // Two-letter labels that are not Google country domains stay outside.
        assert_eq!(
            decide_navigation("https://accounts.google.zz/"),
            NavDecision::External("https://accounts.google.zz/".into())
        );
        assert_eq!(
            decide_navigation("https://accounts.google.co.zz/"),
            NavDecision::External("https://accounts.google.co.zz/".into())
        );
    }

    #[test]
    fn plain_http_never_stays_in_app() {
        assert_eq!(
            decide_navigation("http://mail.google.com/mail/u/0/"),
            NavDecision::External("http://mail.google.com/mail/u/0/".into())
        );
    }

}
