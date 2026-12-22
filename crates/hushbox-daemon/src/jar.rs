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

    /// Applies a Set-Cookie header from a feed response to the in-memory jar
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
        let mut max_age = None;
        let mut expires_date = None;
        for attr in parts {
            let attr = attr.trim();
            if let Some((k, v)) = attr.split_once('=') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "domain" => domain = Some(v.trim().to_string()),
                    "path" => path = Some(v.trim().to_string()),
                    "max-age" => {
                        if let Ok(secs) = v.trim().parse::<i64>() {
                            max_age = Some(now_unix().saturating_add(secs));
                        }
                    }
                    "expires" => expires_date = parse_http_date(v),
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
        // Max-Age wins over Expires (RFC 6265).
        let expires = max_age.or(expires_date);
        // The viewer reports domains without the leading dot, and a missing Domain means the
        // feed host; without this the old value would be sent next to the new one.
        if let Some(existing) = self.cookies.iter_mut().find(|c| {
            c.name == name && domain_key(&c.domain) == domain_key(&domain) && c.path == path
        }) {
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

fn domain_key(domain: &Option<String>) -> String {
    let d = domain.as_deref().unwrap_or("").trim_start_matches('.');
    if d.is_empty() { "mail.google.com".into() } else { d.to_ascii_lowercase() }
}

/// Unix time of a cookie date: `Wed, 21 Oct 2026 07:28:00 GMT`, also with dashes.
fn parse_http_date(raw: &str) -> Option<i64> {
    const MONTHS: [&str; 12] =
        ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let rest = raw.split_once(',').map_or(raw, |(_, r)| r);
    let mut parts = rest.split([' ', '-']).filter(|p| !p.is_empty());
    let day: i64 = parts.next()?.parse().ok()?;
    let name = parts.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == name)? as i64 + 1;
    let mut year: i64 = parts.next()?.parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    let mut time = parts.next()?.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (time.next()??, time.next()??, time.next()??);
    if !(1..=31).contains(&day) || !(1601..=9999).contains(&year) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    // Days since 1970-01-01 in the proleptic Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + h * 3_600 + m * 60 + s)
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
    fn set_cookie_replaces_the_viewer_copy() {
        let mut jar = CookieJar::new();
        let viewer = |name: &str, domain: &str| CookieEntry {
            domain: Some(domain.into()),
            ..entry(name, "old", None)
        };
        jar.replace(vec![viewer("SIDTS", "google.com"), viewer("OSID", "mail.google.com")]);
        jar.apply_set_cookie("SIDTS=new; Domain=.google.com; Path=/; Secure");
        jar.apply_set_cookie("OSID=new; Path=/; Secure");
        assert_eq!(jar.header(), "SIDTS=new; OSID=new");
        jar.apply_set_cookie("OSID=x; Expires=Mon, 01-Jan-1990 00:00:00 GMT; Path=/");
        assert_eq!(jar.header(), "SIDTS=new");
    }

    #[test]
    fn parses_cookie_dates() {
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("Tue, 29-Feb-2028 12:34:56 GMT"), Some(1_835_440_496));
        assert_eq!(parse_http_date("garbage"), None);
        assert_eq!(parse_http_date("Thu, 01 Foo 2026 00:00:00 GMT"), None);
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
