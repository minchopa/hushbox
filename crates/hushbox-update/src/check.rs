//! Asks GitHub for the latest release, at most once a day.

use crate::fetch::{http_error, read_limited, Endpoints, MAX_API_BYTES};
use crate::version::Version;
use reqwest::header::{HeaderMap, ACCEPT, ETAG, IF_NONE_MATCH, RETRY_AFTER};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const FIRST_BACKOFF_SECS: u64 = 60 * 60;

/// Contents of `update.json`. Times are Unix seconds. No secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckRecord {
    /// Time of the last completed request, successful or not.
    pub last_check: u64,
    /// No request before this time.
    pub next_check: u64,
    /// Failed checks in a row.
    pub failures: u32,
    /// `next_check` was set by a GitHub rate limit; an explicit request by the
    /// user does not skip it.
    pub rate_limited: bool,
    pub etag: Option<String>,
    /// Tag of the latest usable release, the answer a 304 refers to.
    pub latest: Option<String>,
    /// Tag the user was already notified about.
    pub notified: Option<String>,
}

impl CheckRecord {
    /// A missing or damaged file counts as "never checked".
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| format!("update.json: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&tmp)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &data))
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(|e| format!("update.json: {e}"))
    }

    /// A `next_check` further away than one interval comes from a clock that
    /// was wrong; it does not block checks.
    pub fn is_due(&self, now: u64) -> bool {
        now >= self.next_check || self.next_check - now > CHECK_INTERVAL_SECS
    }

    /// Whether an explicit request may ask GitHub right now.
    pub fn may_check_now(&self, now: u64) -> bool {
        !self.rate_limited || self.is_due(now)
    }

    /// The newest known release if it is newer than `current`.
    pub fn newer_than(&self, current: Version) -> Option<Version> {
        self.latest
            .as_deref()
            .and_then(Version::parse_tag)
            .filter(|v| *v > current)
    }

    /// Stores what a check brought and when the next one is due.
    pub fn apply(&mut self, outcome: &Outcome, now: u64) {
        self.last_check = now;
        self.rate_limited = false;
        let wait = match outcome {
            Outcome::NotModified => {
                self.failures = 0;
                CHECK_INTERVAL_SECS
            }
            Outcome::Latest { version, etag } => {
                self.failures = 0;
                self.latest = version.map(|v| v.tag());
                self.etag = etag.clone();
                CHECK_INTERVAL_SECS
            }
            Outcome::RateLimited { until } => {
                self.rate_limited = true;
                until.saturating_sub(now).clamp(60, CHECK_INTERVAL_SECS)
            }
            Outcome::Failed(_) => {
                self.failures = self.failures.saturating_add(1);
                backoff_secs(self.failures)
            }
        };
        self.next_check = now + wait;
    }
}

/// 1 h, 2 h, 4 h, ... up to 24 h.
pub fn backoff_secs(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(16);
    (FIRST_BACKOFF_SECS << doublings).min(CHECK_INTERVAL_SECS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 304: the stored answer still holds.
    NotModified,
    /// `None`: there is no release that may be offered.
    Latest { version: Option<Version>, etag: Option<String> },
    RateLimited { until: u64 },
    Failed(String),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    // Missing flags count as "do not offer".
    #[serde(default = "yes")]
    draft: bool,
    #[serde(default = "yes")]
    prerelease: bool,
}

fn yes() -> bool {
    true
}

/// Asks GitHub's API and, if that gives no answer, the website. Never fails:
/// every problem is an `Outcome`.
pub async fn check(
    client: &Client,
    endpoints: &Endpoints,
    etag: Option<&str>,
    now: u64,
) -> Outcome {
    let outcome = check_api(client, endpoints, etag, now).await;
    if !matches!(outcome, Outcome::RateLimited { .. } | Outcome::Failed(_)) {
        return outcome;
    }
    // The website leads to the newest release that is no draft or pre-release.
    // Its body is not read.
    let page = client.get(endpoints.latest_page_url()).send().await;
    match page.ok().filter(|p| p.status().is_success()).and_then(|p| endpoints.version_of_page(p.url())) {
        Some(version) => Outcome::Latest { version: Some(version), etag: None },
        None => outcome,
    }
}

async fn check_api(
    client: &Client,
    endpoints: &Endpoints,
    etag: Option<&str>,
    now: u64,
) -> Outcome {
    let mut request = client
        .get(endpoints.latest_release_url())
        .header(ACCEPT, "application/vnd.github+json");
    if let Some(etag) = etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let response = match request.send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Failed(http_error(e)),
    };
    let headers = response.headers().clone();
    match response.status().as_u16() {
        200 => {}
        304 if etag.is_some() => return Outcome::NotModified,
        // The repository has no published release (yet, or any more).
        404 => return Outcome::Latest { version: None, etag: None },
        status => {
            if matches!(status, 403 | 429) {
                if let Some(until) = rate_limited_until(&headers, now) {
                    return Outcome::RateLimited { until };
                }
            }
            return Outcome::Failed(format!("HTTP {status}"));
        }
    }
    let body = match read_limited(response, MAX_API_BYTES).await {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(e),
    };
    match serde_json::from_slice::<Release>(&body) {
        Ok(release) => Outcome::Latest {
            version: Version::parse_tag(&release.tag_name)
                .filter(|_| !release.draft && !release.prerelease),
            etag: headers
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.len() <= 256)
                .map(String::from),
        },
        Err(_) => Outcome::Failed("release JSON was not understood".into()),
    }
}

fn rate_limited_until(headers: &HeaderMap, now: u64) -> Option<u64> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    if let Some(secs) = number(RETRY_AFTER.as_str()) {
        return Some(now.saturating_add(secs));
    }
    if number("x-ratelimit-remaining") == Some(0) {
        return Some(number("x-ratelimit-reset").unwrap_or(now + FIRST_BACKOFF_SECS));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const HOUR: u64 = 3600;

    fn latest(v: Option<Version>) -> Outcome {
        Outcome::Latest { version: v, etag: Some("\"e\"".into()) }
    }

    #[test]
    fn backoff_doubles_up_to_a_day() {
        let hours: Vec<u64> = (1..=8).map(|n| backoff_secs(n) / HOUR).collect();
        assert_eq!(hours, [1, 2, 4, 8, 16, 24, 24, 24]);
        assert_eq!(backoff_secs(u32::MAX), 24 * HOUR);
    }

    #[test]
    fn failures_back_off_and_success_resets() {
        let mut r = CheckRecord::default();
        for hours in [1, 2, 4] {
            r.apply(&Outcome::Failed("x".into()), NOW);
            assert_eq!(r.next_check, NOW + hours * HOUR);
        }
        r.apply(&latest(None), NOW);
        assert_eq!((r.failures, r.next_check), (0, NOW + 24 * HOUR));
        r.apply(&Outcome::Failed("x".into()), NOW);
        assert_eq!(r.next_check, NOW + HOUR);
        r.apply(&Outcome::NotModified, NOW);
        assert_eq!((r.failures, r.next_check), (0, NOW + 24 * HOUR));
    }

    #[test]
    fn no_second_check_within_a_day() {
        let mut r = CheckRecord::default();
        assert!(r.is_due(NOW));
        r.apply(&latest(None), NOW);
        assert!(!r.is_due(NOW));
        assert!(!r.is_due(NOW + 24 * HOUR - 1));
        assert!(r.is_due(NOW + 24 * HOUR));
        // The clock was in the future once: do not wait for that date.
        assert!(r.is_due(NOW - 365 * 24 * HOUR));
    }

    #[test]
    fn rate_limit_sets_the_next_check() {
        let mut r = CheckRecord::default();
        r.apply(&Outcome::RateLimited { until: NOW + 1800 }, NOW);
        assert_eq!((r.next_check, r.failures), (NOW + 1800, 0));
        assert!(!r.may_check_now(NOW + 10));
        assert!(r.may_check_now(NOW + 1800));
        r.apply(&Outcome::RateLimited { until: NOW + 90 * 24 * HOUR }, NOW);
        assert_eq!(r.next_check, NOW + 24 * HOUR);
        r.apply(&Outcome::RateLimited { until: 0 }, NOW);
        assert_eq!(r.next_check, NOW + 60);
        r.apply(&latest(None), NOW);
        assert!(r.may_check_now(NOW + 10));
    }

    #[test]
    fn rate_limit_headers() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.insert(*k, v.parse().unwrap());
            }
            h
        };
        let until = |pairs: &[_]| rate_limited_until(&headers(pairs), NOW);
        assert_eq!(until(&[]), None);
        assert_eq!(until(&[("x-ratelimit-remaining", "5"), ("x-ratelimit-reset", "9")]), None);
        assert_eq!(until(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "77")]), Some(77));
        assert_eq!(until(&[("x-ratelimit-remaining", "0")]), Some(NOW + HOUR));
        assert_eq!(until(&[("retry-after", "120")]), Some(NOW + 120));
        assert_eq!(until(&[("retry-after", "junk")]), None);
    }

    #[test]
    fn only_newer_versions_are_offered() {
        let current = Version::new(0, 2, 0);
        let mut r = CheckRecord::default();
        assert_eq!(r.newer_than(current), None);
        for (tag, newer) in [
            ("v0.1.9", false),
            ("v0.2.0", false),
            ("v0.2.1", true),
            ("v0.3.0-rc1", false),
            ("0.3.0", false),
        ] {
            r.latest = Some(tag.into());
            assert_eq!(r.newer_than(current).is_some(), newer, "{tag}");
        }
    }

    #[test]
    fn record_round_trip_is_private() {
        let dir = std::env::temp_dir().join(format!("hbx-rec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("update.json");
        assert_eq!(CheckRecord::load(&path), CheckRecord::default());
        let mut r = CheckRecord::default();
        r.apply(&latest(Some(Version::new(1, 2, 3))), NOW);
        r.notified = Some("v1.2.3".into());
        r.save(&path).unwrap();
        r.save(&path).unwrap();
        assert_eq!(CheckRecord::load(&path), r);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::write(&path, b"{broken").unwrap();
        assert_eq!(CheckRecord::load(&path), CheckRecord::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
