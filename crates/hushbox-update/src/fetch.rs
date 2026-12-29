//! HTTP side of the updater: its own client (the mail poller's client forbids
//! redirects and has short timeouts), pinned hosts and size limits.

use crate::proxy::SystemProxies;
use crate::sig::TrustedKey;
use crate::sums::{Sha256Hash, Sums};
use crate::version::Version;
use crate::REPOSITORY;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

pub const MAX_API_BYTES: u64 = 1 << 20;
pub const MAX_SUMS_BYTES: u64 = 64 << 10;
pub const MAX_SIG_BYTES: u64 = 4 << 10;
pub const MAX_BINARY_BYTES: u64 = 100 << 20;
const MAX_REDIRECTS: usize = 3;

/// Where releases are fetched from. Release builds only ever use
/// `production()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    api_base: String,
    download_base: String,
    allowed_hosts: Vec<String>,
    https_only: bool,
}

impl Endpoints {
    pub fn production() -> Self {
        Self {
            api_base: "https://api.github.com".into(),
            download_base: "https://github.com".into(),
            allowed_hosts: [
                "api.github.com",
                "github.com",
                "release-assets.githubusercontent.com",
                "objects.githubusercontent.com",
            ]
            .map(String::from)
            .to_vec(),
            https_only: true,
        }
    }

    /// Endpoints for a test server. Only loopback http(s) URLs are accepted,
    /// and redirects may only stay on that host.
    pub fn loopback(base: &str) -> Result<Self, String> {
        if !hushbox_core::service::is_loopback_http_url(base) {
            return Err("update endpoint override must be a loopback http(s) URL".into());
        }
        let host = Url::parse(base)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .ok_or("update endpoint override has no host")?;
        let base = base.trim_end_matches('/').to_string();
        Ok(Self {
            api_base: base.clone(),
            download_base: base,
            allowed_hosts: vec![host],
            https_only: false,
        })
    }

    /// The override is honoured in debug builds only. An unusable override is
    /// an error there, not a silent switch to GitHub.
    pub fn resolve(debug_build: bool, override_base: Option<&str>) -> Result<Self, String> {
        match override_base {
            Some(base) if debug_build => Self::loopback(base),
            _ => Ok(Self::production()),
        }
    }

    pub fn latest_release_url(&self) -> String {
        format!("{}/repos/{REPOSITORY}/releases/latest", self.api_base)
    }

    /// The same question to the website. It has no limit on how many requests an
    /// address may send, which an office shares, and answers with a redirect.
    pub fn latest_page_url(&self) -> String {
        format!("{}/{REPOSITORY}/releases/latest", self.download_base)
    }

    /// The version in the address the page above leads to.
    pub fn version_of_page(&self, url: &Url) -> Option<Version> {
        let tag = url.as_str().strip_prefix(&format!("{}/{REPOSITORY}/releases/tag/", self.download_base))?;
        Version::parse_tag(tag)
    }

    pub fn asset_url(&self, version: Version, name: &str) -> String {
        format!(
            "{}/{REPOSITORY}/releases/download/{}/{name}",
            self.download_base,
            version.tag()
        )
    }

    fn allows(&self, url: &Url) -> bool {
        let scheme_ok = if self.https_only {
            url.scheme() == "https" && url.port().is_none()
        } else {
            matches!(url.scheme(), "http" | "https")
        };
        scheme_ok
            && url.username().is_empty()
            && url.password().is_none()
            && url
                .host_str()
                .is_some_and(|h| self.allowed_hosts.iter().any(|a| a == h))
    }

    /// A client for one check or one download; drop it afterwards. It sends
    /// no credentials, cookies or referer.
    pub async fn client(&self, current: Version) -> Result<Client, String> {
        let proxies = SystemProxies::default();
        if self.https_only {
            proxies.refresh(self.allowed_hosts.clone()).await;
        }
        self.client_with(current, &proxies)
    }

    pub fn client_with(&self, current: Version, proxies: &SystemProxies) -> Result<Client, String> {
        let endpoints = self.clone();
        let policy = Policy::custom(move |attempt| {
            // `previous` starts with the original URL.
            if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if !endpoints.allows(attempt.url()) {
                attempt.error("redirect to a host that is not allowed")
            } else {
                attempt.follow()
            }
        });
        proxies
            .apply(Client::builder())
            .user_agent(format!("hushbox/{current}"))
            .https_only(self.https_only)
            .redirect(policy)
            .referer(false)
            .connect_timeout(Duration::from_secs(15))
            // A company proxy may scan a whole file before it passes it on.
            .read_timeout(Duration::from_secs(120))
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| format!("update http client: {e}"))
    }
}

/// Page of the newest release, whatever its version is.
pub fn latest_release_page_url() -> String {
    format!("https://github.com/{REPOSITORY}/releases/latest")
}

/// Page the user is sent to in manual mode.
pub fn release_page_url(version: Version) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/{}", version.tag())
}

/// Error text without the URL: a redirect target carries a signed query.
pub(crate) fn http_error(e: reqwest::Error) -> String {
    use std::error::Error;
    let e = e.without_url();
    let mut text = e.to_string();
    let mut source = e.source();
    // The real cause (proxy, certificate, time) is often the last one.
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.ends_with(&cause_text) {
            text = format!("{text}: {cause_text}");
        }
        source = cause.source();
    }
    text
}

/// Reads a body of at most `limit` bytes.
pub(crate) async fn read_limited(mut response: Response, limit: u64) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(format!("response is larger than {limit} bytes"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(format!("response is larger than {limit} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn get(client: &Client, url: &str) -> Result<Response, String> {
    let response = client.get(url).send().await.map_err(http_error)?;
    if response.status() != StatusCode::OK {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    Ok(response)
}

/// Downloads `SHA256SUMS`, checks its signature and only then parses it.
pub async fn fetch_sums(
    client: &Client,
    endpoints: &Endpoints,
    key: &TrustedKey,
    version: Version,
) -> Result<Sums, String> {
    let fetch = |name: &'static str, limit| async move {
        let response = get(client, &endpoints.asset_url(version, name))
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        read_limited(response, limit)
            .await
            .map_err(|e| format!("{name}: {e}"))
    };
    let sums = fetch("SHA256SUMS", MAX_SUMS_BYTES).await?;
    let signature = fetch("SHA256SUMS.minisig", MAX_SIG_BYTES).await?;
    key.verify(&sums, &signature)?;
    Sums::parse(std::str::from_utf8(&sums).map_err(|_| "SHA256SUMS is not text")?)
}

/// Streams `url` into `dest`, a file that must not exist yet, and checks size
/// and hash. `progress` gets 0..=100. A failed download removes the file.
pub async fn download(
    client: &Client,
    url: &str,
    dest: &Path,
    expected: &Sha256Hash,
    limit: u64,
    progress: impl FnMut(u8),
) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| format!("create staged file: {e}"))?;
    let result = stream_into(client, url, &mut file, expected, limit, progress).await;
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

async fn stream_into(
    client: &Client,
    url: &str,
    file: &mut std::fs::File,
    expected: &Sha256Hash,
    limit: u64,
    mut progress: impl FnMut(u8),
) -> Result<(), String> {
    let mut response = get(client, url).await?;
    let total = response.content_length();
    if total.is_some_and(|n| n > limit) {
        return Err(format!("file is larger than {limit} bytes"));
    }
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut last_percent = 0;
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        done += chunk.len() as u64;
        if done > limit {
            return Err(format!("file is larger than {limit} bytes"));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| format!("write staged file: {e}"))?;
        let percent = total.map_or(0, |t| (done * 100 / t.max(1)).min(100) as u8);
        if percent != last_percent {
            last_percent = percent;
            progress(percent);
        }
    }
    if hasher.finalize()[..] != expected[..] {
        return Err("checksum mismatch".into());
    }
    // The rename that puts this file in place must never outlive its data.
    file.sync_all().map_err(|e| format!("sync staged file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_is_ignored_in_release_builds() {
        let base = "http://127.0.0.1:9/";
        assert_eq!(Endpoints::resolve(false, Some(base)).unwrap(), Endpoints::production());
        assert_eq!(Endpoints::resolve(false, None).unwrap(), Endpoints::production());
        assert_eq!(Endpoints::resolve(true, None).unwrap(), Endpoints::production());
        let e = Endpoints::resolve(true, Some(base)).unwrap();
        assert_eq!(
            e.latest_release_url(),
            "http://127.0.0.1:9/repos/minchopa/hushbox/releases/latest"
        );
        for bad in ["https://example.com", "http://127.0.0.1.evil.example", "file:///tmp", ""] {
            assert!(Endpoints::resolve(true, Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn production_urls_are_built_from_constants() {
        let e = Endpoints::production();
        assert_eq!(
            e.latest_release_url(),
            "https://api.github.com/repos/minchopa/hushbox/releases/latest"
        );
        assert_eq!(
            e.asset_url(Version::new(0, 2, 0), "SHA256SUMS"),
            "https://github.com/minchopa/hushbox/releases/download/v0.2.0/SHA256SUMS"
        );
        assert_eq!(
            release_page_url(Version::new(0, 2, 0)),
            "https://github.com/minchopa/hushbox/releases/tag/v0.2.0"
        );
    }

    #[test]
    fn production_redirects_are_pinned() {
        let e = Endpoints::production();
        let ok = |u: &str| e.allows(&Url::parse(u).unwrap());
        assert!(ok("https://release-assets.githubusercontent.com/x?sig=1"));
        assert!(ok("https://objects.githubusercontent.com/x"));
        assert!(ok("https://github.com/x"));
        assert!(ok("https://api.github.com/x"));
        for bad in [
            "http://github.com/x",
            "https://github.com:8443/x",
            "https://user@github.com/x",
            "https://evil.example/x",
            "https://github.com.evil.example/x",
            "https://raw.githubusercontent.com/x",
            "https://127.0.0.1/x",
        ] {
            assert!(!ok(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn production_client_refuses_plain_http() {
        let client = Endpoints::production().client(Version::new(0, 1, 0)).await.unwrap();
        assert!(client.get("http://127.0.0.1:9/").send().await.is_err());
    }
}
