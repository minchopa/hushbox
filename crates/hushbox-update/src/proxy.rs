//! The proxy that Windows is set to use. A company network may allow nothing
//! else, and the WebView follows it by itself; our own requests have to ask.
//! Elsewhere, and if a proxy variable is set, reqwest's own rules hold.

use reqwest::{ClientBuilder, Proxy, Url};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// The proxy for each host that was looked up. A copy shares the answers.
#[derive(Clone, Default)]
pub struct SystemProxies(Arc<RwLock<HashMap<String, Url>>>);

impl SystemProxies {
    /// Asks Windows again. It can take some seconds: a proxy script may have to
    /// be found and loaded first.
    pub async fn refresh(&self, hosts: Vec<String>) {
        if let Ok(found) = tokio::task::spawn_blocking(move || system_proxies(&hosts)).await {
            self.set(found);
        }
    }

    pub fn set(&self, found: HashMap<String, Url>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = found;
    }

    /// Clients made from `builder` follow every later `refresh` as well.
    pub fn apply(&self, builder: ClientBuilder) -> ClientBuilder {
        if !cfg!(windows) && self.is_empty() || has_proxy_variable() {
            return builder;
        }
        let this = self.clone();
        builder.proxy(Proxy::custom(move |url| this.get(url.host_str()?)))
    }

    fn get(&self, host: &str) -> Option<Url> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(host).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).is_empty()
    }
}

fn has_proxy_variable() -> bool {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

#[cfg(not(windows))]
fn system_proxies(_hosts: &[String]) -> HashMap<String, Url> {
    HashMap::new()
}

/// The proxy for HTTPS in a Windows setting: `proxy:8080`, or one for each
/// protocol as in `http=a:80;https=b:443`.
#[cfg_attr(not(windows), allow(dead_code))]
fn https_proxy(setting: &str) -> Option<Url> {
    let entries = || setting.split(|c: char| c == ';' || c.is_whitespace()).filter(|e| !e.is_empty());
    let address = entries()
        .find_map(|e| e.strip_prefix("https="))
        .or_else(|| entries().find(|e| !e.contains('=')))?;
    let address = address.strip_prefix("http://").unwrap_or(address);
    if address.contains("://") {
        return None;
    }
    Url::parse(&format!("http://{address}")).ok().filter(|url| url.has_host())
}

/// Whether the exceptions of the setting (`*.corp.example;10.*;<local>`) name
/// this host.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_exception(host: &str, exceptions: &str) -> bool {
    exceptions.split(|c: char| c == ';' || c.is_whitespace()).any(|entry| {
        if entry == "<local>" {
            return !host.contains('.');
        }
        let entry = entry.split_once("://").map_or(entry, |(_, rest)| rest).to_ascii_lowercase();
        !entry.is_empty() && matches_pattern(host, &entry)
    })
}

/// `*` stands for any text.
#[cfg_attr(not(windows), allow(dead_code))]
fn matches_pattern(text: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        None => text == pattern,
        Some((start, rest)) => text.strip_prefix(start).is_some_and(|text| {
            (0..=text.len()).any(|i| text.is_char_boundary(i) && matches_pattern(&text[i..], rest))
        }),
    }
}

#[cfg(windows)]
fn system_proxies(hosts: &[String]) -> HashMap<String, Url> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::Networking::WinHttp::*;

    /// Copies a string that WinHTTP allocated and frees it.
    unsafe fn take(text: *mut u16) -> Option<String> {
        if text.is_null() {
            return None;
        }
        let length = (0..).take_while(|i| *text.add(*i) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        GlobalFree(text.cast());
        Some(copy).filter(|t| !t.is_empty())
    }
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };

    let mut found = HashMap::new();
    // SAFETY: the structures are plain data for which zero is valid, every
    // string outlives its call, and each returned string is freed once.
    unsafe {
        let mut config: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = std::mem::zeroed();
        if WinHttpGetIEProxyConfigForCurrentUser(&mut config) == 0 {
            return found;
        }
        let script = take(config.lpszAutoConfigUrl).map(|url| wide(&url));
        let fixed = take(config.lpszProxy).and_then(|setting| https_proxy(&setting));
        let exceptions = take(config.lpszProxyBypass).unwrap_or_default();
        let mut automatic = config.fAutoDetect != 0 || script.is_some();
        let session = if automatic {
            WinHttpOpen(null(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), 0)
        } else {
            null_mut()
        };
        if !session.is_null() {
            WinHttpSetTimeouts(session, 5000, 5000, 5000, 5000);
        }
        for host in hosts {
            if automatic && !session.is_null() {
                let mut options: WINHTTP_AUTOPROXY_OPTIONS = std::mem::zeroed();
                if config.fAutoDetect != 0 {
                    options.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
                    options.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
                }
                if let Some(script) = &script {
                    options.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
                    options.lpszAutoConfigUrl = script.as_ptr();
                }
                options.fAutoLogonIfChallenged = 1;
                let mut info: WINHTTP_PROXY_INFO = std::mem::zeroed();
                if WinHttpGetProxyForUrl(session, wide(&format!("https://{host}/")).as_ptr(), &mut options, &mut info) != 0 {
                    let proxy = take(info.lpszProxy).and_then(|setting| https_proxy(&setting));
                    take(info.lpszProxyBypass);
                    if let Some(proxy) = proxy {
                        found.insert(host.clone(), proxy);
                    }
                    continue;
                }
                // There is no script, or it cannot be loaded: that will not
                // change for the next host.
                automatic = false;
            }
            if let Some(proxy) = fixed.as_ref().filter(|_| !is_exception(host, &exceptions)) {
                found.insert(host.clone(), proxy.clone());
            }
        }
        if !session.is_null() {
            WinHttpCloseHandle(session);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_proxy_settings() {
        let proxy = |setting: &str| https_proxy(setting).map(|url| url.to_string());
        for setting in [
            "proxy.corp.example:8080",
            "http=other:80;https=proxy.corp.example:8080;ftp=x:1",
            "https=http://proxy.corp.example:8080",
            "proxy.corp.example:8080;second.corp.example:8080",
            "  proxy.corp.example:8080 ",
        ] {
            assert_eq!(proxy(setting).as_deref(), Some("http://proxy.corp.example:8080/"), "{setting:?}");
        }
        for setting in ["", ";", "http=only:80", "socks=s:1080", "socks5://s:1080", "https="] {
            assert_eq!(proxy(setting), None, "{setting:?}");
        }
    }

    #[test]
    fn exceptions_of_the_proxy() {
        let list = "*.corp.example;10.*; https://Direct.example <local>";
        for host in ["a.corp.example", "10.1.2.3", "direct.example", "intranet"] {
            assert!(is_exception(host, list), "{host}");
        }
        for host in ["github.com", "corp.example", "110.1.2.3", "x.direct.example"] {
            assert!(!is_exception(host, list), "{host}");
        }
        assert!(!is_exception("github.com", ""));
        assert!(is_exception("github.com", "*"));
    }
}
