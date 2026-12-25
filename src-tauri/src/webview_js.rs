use std::time::Duration;
use tauri::WebviewWindow;

pub fn eval_js(window: &WebviewWindow, script: &str) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        use std::sync::mpsc;
        use webkit2gtk::WebViewExt;
        let (tx, rx) = mpsc::channel();
        let script = script.to_string();
        window
            .with_webview(move |wv| {
                let w = wv.inner();
                w.evaluate_javascript(
                    &script,
                    None,
                    None,
                    None::<&webkit2gtk::gio::Cancellable>,
                    move |res| {
                        let out = match res {
                            Ok(v) => Ok(decode_js_result(&v.to_string())),
                            Err(e) => Err(format!("js error: {e}")),
                        };
                        let _ = tx.send(out);
                    },
                );
            })
            .map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "js evaluation timed out".to_string())?
    }
    #[cfg(target_os = "windows")]
    {
        use std::sync::mpsc;
        use webview2_com::ExecuteScriptCompletedHandler;
        use windows::core::PCWSTR;
        let (tx, rx) = mpsc::channel();
        let script = script.to_string();
        window
            .with_webview(move |wv| {
                let controller = wv.controller();
                let webview = unsafe { controller.CoreWebView2() };
                match webview {
                    Ok(webview) => {
                        let mut wide: Vec<u16> = script.encode_utf16().collect();
                        wide.push(0);
                        let tx_err = tx.clone();
                        let handler = ExecuteScriptCompletedHandler::create(Box::new(
                            move |hr, result| {
                                let out = match hr {
                                    Ok(()) => Ok(decode_js_result(&result)),
                                    Err(e) => Err(format!("js error: {e}")),
                                };
                                let _ = tx.send(out);
                                Ok(())
                            },
                        ));
                        unsafe {
                            if let Err(e) =
                                webview.ExecuteScript(PCWSTR(wide.as_ptr()), &handler)
                            {
                                let _ = tx_err.send(Err(format!("js execute: {e}")));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("webview2: {e}")));
                    }
                }
            })
            .map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "js evaluation timed out".to_string())?
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (window, script);
        Err("js evaluation is not implemented on this platform yet".into())
    }
}

fn feed_fetch_start_js(feed_url: &str) -> String {
    let url_literal = serde_json::to_string(feed_url).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  window.__gdFeedDone = false;
  window.__gdFeedStatus = 0;
  window.__gdFeedText = '';
  window.__gdFeedErr = '';
  try {{
    fetch({url_literal}, {{ credentials: 'include', cache: 'no-store' }})
      .then((r) => r.text().then((t) => {{
        window.__gdFeedStatus = r.status;
        window.__gdFeedText = t;
        window.__gdFeedDone = true;
      }}))
      .catch((e) => {{
        window.__gdFeedErr = String(e);
        window.__gdFeedDone = true;
      }});
    return 'started';
  }} catch (e) {{
    window.__gdFeedErr = String(e);
    window.__gdFeedDone = true;
    return 'start-failed';
  }}
}})()"#
    )
}

/// How long one feed fetch may take.
pub const FEED_TIMEOUT: Duration = Duration::from_secs(12);

const FEED_FETCH_POLL_JS: &str = r#"(() => {
  if (!window.__gdFeedDone) return '';
  return JSON.stringify({
    status: window.__gdFeedStatus,
    text: window.__gdFeedText,
    err: window.__gdFeedErr
  });
})()"#;

/// Fetches the Atom feed from the page context with the WebView's own cookie
/// jar and returns (http_status, raw_xml_text). Never logs cookies or body.
pub fn fetch_feed_via_webview(
    window: &WebviewWindow,
    feed_url: &str,
) -> Result<(u16, String), String> {
    let start_js = feed_fetch_start_js(feed_url);
    let _ = eval_js(window, &start_js);
    let deadline = std::time::Instant::now() + FEED_TIMEOUT;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        if let Ok(raw) = eval_js(window, FEED_FETCH_POLL_JS) {
            match parse_feed_poll_result(&raw)? {
                Some(pair) => return Ok(pair),
                None => continue,
            }
        }
    }
    Err("feed fetch timed out".to_string())
}

/// WebView2 ExecuteScript JSON-encodes the script return value, so a script
/// returning a JS string (like JSON.stringify(...)) arrives as a JSON string
/// literal containing the inner JSON text. Unwrap one outer JSON string layer
/// when present; a single-encoded result from WebKitGTK/other platforms is
/// returned unchanged. Also handles pending `""` -> empty string.
pub fn decode_js_result(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<String>(trimmed) {
        Ok(unwrapped) => unwrapped,
        Err(_) => trimmed.to_string(),
    }
}

/// Parses one poll result from `FEED_FETCH_POLL_JS` after normalizing the
/// platform encoding. Returns `Ok(None)` while the fetch is still pending.
pub fn parse_feed_poll_result(raw: &str) -> Result<Option<(u16, String)>, String> {
    let decoded = decode_js_result(raw);
    if decoded.trim().is_empty() {
        return Ok(None);
    }
    let v: serde_json::Value =
        serde_json::from_str(decoded.trim()).map_err(|e| format!("poll json: {e}"))?;
    let err = v.get("err").and_then(|x| x.as_str()).unwrap_or("");
    if !err.is_empty() {
        return Err("feed fetch failed".to_string());
    }
    let status = v.get("status").and_then(|x| x.as_u64()).unwrap_or(0) as u16;
    let text = v
        .get("text")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Some((status, text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_double_encoded_windows() {
        let raw = serde_json::to_string("").unwrap();
        assert_eq!(raw, "\"\"");
        assert_eq!(decode_js_result(&raw), "");
        assert_eq!(parse_feed_poll_result(&raw).unwrap(), None);
    }

    #[test]
    fn pending_single_encoded_other_platforms() {
        assert_eq!(parse_feed_poll_result("").unwrap(), None);
        assert_eq!(parse_feed_poll_result("   ").unwrap(), None);
    }

    #[test]
    fn done_double_encoded_http200_xml_windows() {
        let xml = "<?xml version=\"1.0\"?><feed><entry><id>tag:1</id></entry></feed>";
        let inner = serde_json::json!({"status": 200, "text": xml, "err": ""}).to_string();
        let outer = serde_json::to_string(&inner).unwrap();
        assert_eq!(decode_js_result(&outer), inner);
        let parsed = parse_feed_poll_result(&outer).unwrap().unwrap();
        assert_eq!(parsed.0, 200);
        assert_eq!(parsed.1, xml);
    }

    #[test]
    fn done_single_encoded_linux() {
        let xml = "<feed><entry><id>tag:2</id></entry></feed>";
        let inner = serde_json::json!({"status": 200, "text": xml, "err": ""}).to_string();
        let parsed = parse_feed_poll_result(&inner).unwrap().unwrap();
        assert_eq!(parsed.0, 200);
        assert_eq!(parsed.1, xml);
    }

    #[test]
    fn error_double_encoded_windows() {
        let inner = serde_json::json!({"status": 0, "text": "", "err": "TypeError: Failed to fetch"}).to_string();
        let outer = serde_json::to_string(&inner).unwrap();
        assert!(parse_feed_poll_result(&outer).is_err());
        let plain = serde_json::to_string("FETCH_ERROR:x").unwrap();
        assert_eq!(decode_js_result(&plain), "FETCH_ERROR:x");
    }
}
