use hushbox_core::cookie::{cookie_header, CookieEntry, SecretString};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default, Clone)]
pub struct CookieJar {
    cookies: Vec<CookieEntry>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    pub fn replace(&mut self, cookies: Vec<CookieEntry>) {
        self.cookies = cookies;
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    pub fn header(&self) -> String {
        let now = now_unix();
        let live: Vec<CookieEntry> = self
            .cookies
            .iter()
            .filter(|c| !c.is_expired(now) && !c.name.is_empty() && !c.value.is_empty())
            .cloned()
            .collect();
        cookie_header(&live)
    }

    pub fn names(&self) -> Vec<String> {
        self.cookies.iter().map(|c| c.name.clone()).collect()
    }

    /// Applies Set-Cookie headers from a feed response to the in-memory jar
    /// only (never written back to the viewer profile).
    pub fn apply_set_cookie(&mut self, header: &str) {
        let mut parts = header.split(';');
        let Some(first) = parts.next() else { return };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let value = value.trim().to_string();
        let mut domain = None;
        let mut path = None;
        let mut secure = false;
        let mut http_only = false;
        let mut expires = None;
        for attr in parts {
            let attr = attr.trim();
            if let Some((k, v)) = attr.split_once('=') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "domain" => domain = Some(v.trim().to_string()),
                    "path" => path = Some(v.trim().to_string()),
                    "max-age" => {
                        if let Ok(secs) = v.trim().parse::<i64>() {
                            expires = Some(now_unix() + secs);
                        }
                    }
                    _ => {}
                }
            } else {
                match attr.to_ascii_lowercase().as_str() {
                    "secure" => secure = true,
                    "httponly" => http_only = true,
                    _ => {}
                }
            }
        }
        if let Some(existing) = self
            .cookies
            .iter_mut()
            .find(|c| c.name == name && c.domain == domain && c.path == path)
        {
            existing.value = SecretString::new(value);
            existing.secure = secure;
            existing.http_only = http_only;
            existing.expires = expires;
        } else {
            self.cookies.push(CookieEntry {
                name,
                value: SecretString::new(value),
                domain,
                path,
                secure,
                http_only,
                expires,
            });
        }
    }

    pub fn remove_expired(&mut self) {
        let now = now_unix();
        self.cookies.retain(|c| !c.is_expired(now));
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, value: &str, expires: Option<i64>) -> CookieEntry {
        CookieEntry {
            name: name.into(),
            value: SecretString::new(value.into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires,
        }
    }

    #[test]
    fn header_excludes_expired() {
        let mut jar = CookieJar::new();
        jar.replace(vec![
            entry("SID", "a", None),
            entry("OLD", "b", Some(now_unix() - 10)),
        ]);
        assert_eq!(jar.header(), "SID=a");
    }

    #[test]
    fn set_cookie_replaces_same_cookie() {
        let mut jar = CookieJar::new();
        jar.replace(vec![entry("SID", "old", None)]);
        jar.apply_set_cookie("SID=new; Domain=.google.com; Path=/; Secure; HttpOnly");
        assert_eq!(jar.header(), "SID=new");
        assert_eq!(jar.len(), 1);
    }

    #[test]
    fn clear_drops_everything() {
        let mut jar = CookieJar::new();
        jar.replace(vec![entry("SID", "a", None)]);
        jar.clear();
        assert!(jar.is_empty());
        assert_eq!(jar.header(), "");
    }
}
