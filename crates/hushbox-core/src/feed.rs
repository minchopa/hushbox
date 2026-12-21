use crate::atom::{parse_atom, AtomFeed};

#[derive(Debug, Clone)]
pub enum FeedClassification {
    Feed(AtomFeed),
    NeedLogin,
    Error(String),
}

pub fn looks_like_login_location(location: &str) -> bool {
    let lower = location.to_ascii_lowercase();
    lower.contains("accounts.google.com")
        || lower.contains("workspace.google.com")
        || lower.contains("servicelogin")
        || lower.contains("/signin")
        || lower.contains("accountchooser")
}

pub fn looks_like_login_body(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("accounts.google.com")
        || lower.contains("servicelogin")
        || lower.contains("sign in")
        || lower.contains("couldn&#39;t sign you in")
        || lower.contains("couldn't sign you in")
}

pub fn classify_feed_body(status: u16, location: Option<&str>, body: &str) -> FeedClassification {
    if status == 401 || status == 403 {
        return FeedClassification::NeedLogin;
    }
    if (300..400).contains(&status) {
        if location.map(looks_like_login_location).unwrap_or(true) {
            return FeedClassification::NeedLogin;
        }
        return FeedClassification::Error(format!("unexpected redirect http {status}"));
    }
    if status >= 400 {
        return FeedClassification::Error(format!("http {status}"));
    }
    classify_fetched_body(status, body)
}

pub fn classify_fetched_body(status: u16, body: &str) -> FeedClassification {
    if status == 401 || status == 403 {
        return FeedClassification::NeedLogin;
    }
    if status >= 400 {
        return FeedClassification::Error(format!("http {status}"));
    }
    match parse_atom(body) {
        Ok(feed) => FeedClassification::Feed(feed),
        Err(e) => {
            if looks_like_login_body(body) {
                FeedClassification::NeedLogin
            } else {
                FeedClassification::Error(format!("unexpected body: {e}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>x</id><title>T</title></entry></feed>"#;

    #[test]
    fn classifies_feed_and_login() {
        assert!(matches!(
            classify_feed_body(200, None, FEED),
            FeedClassification::Feed(_)
        ));
        assert!(matches!(
            classify_feed_body(401, None, "Unauthorized"),
            FeedClassification::NeedLogin
        ));
        assert!(matches!(
            classify_feed_body(
                302,
                Some("https://accounts.google.com/ServiceLogin"),
                ""
            ),
            FeedClassification::NeedLogin
        ));
        assert!(matches!(
            classify_feed_body(200, None, "<!doctype html><html><body>Sign in</body></html>"),
            FeedClassification::NeedLogin
        ));
        assert!(matches!(
            classify_feed_body(500, None, ""),
            FeedClassification::Error(_)
        ));
    }
}
