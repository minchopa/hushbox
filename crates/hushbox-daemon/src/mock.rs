use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Local HTTP mock used by `hushbox-daemon --mock` (M0) and integration tests.
/// It plays one multi-login session: account N of the list is served at
/// `/mock/session/u/N/feed/atom`, and an index past the last account gets a
/// login redirect. Each feed has 1 entry on its first request and 2 entries
/// (one unseen id) after that, so the second poll exercises the new-mail
/// notification path without any real account.
pub struct MockFeedServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

/// A mail text as a hostile sender would write it.
const MOCK_SUMMARY: &str = "&lt;script&gt;alert(1)&lt;/script&gt;&lt;b&gt;Mock&lt;/b&gt; text &amp;amp; more\u{202e}";

struct MockState {
    accounts: Vec<String>,
    counts: HashMap<String, usize>,
}

impl MockFeedServer {
    pub fn start(accounts: &[&str]) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("mock bind: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("mock nonblocking: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("mock addr: {e}"))?
            .port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let state = Arc::new(Mutex::new(MockState {
            accounts: accounts.iter().map(|a| a.to_string()).collect(),
            counts: accounts
                .iter()
                .map(|a| (a.to_string(), 0usize))
                .collect(),
        }));
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(24 * 60 * 60);
            while !stop2.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => handle_conn(stream, &state),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { port, stop })
    }

    /// Base of the mock session: `<base>/entry`, `<base>/u/<n>/feed/atom`.
    pub fn session_base(&self) -> String {
        format!("http://127.0.0.1:{}/mock/session", self.port)
    }
}

impl Drop for MockFeedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn handle_conn(mut stream: TcpStream, state: &Arc<Mutex<MockState>>) {
    // On Windows an accepted socket is non-blocking like its listener. Reading
    // would then end before the request arrives, and closing the connection
    // with the request unread resets it.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 8192];
    let mut req = Vec::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") || req.len() > 32 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&req);
    let first = text.lines().next().unwrap_or("");
    let path = first.split_whitespace().nth(1).unwrap_or("/");
    let cookie = text
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("cookie") {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();
    let has_valid_cookie = cookie
        .split(';')
        .any(|p| p.trim() == "SID=mock-session-token");
    // /mock/session/entry or /mock/session/u/<n>/feed/atom
    let segments: Vec<&str> = path.split('/').collect();
    let kind = match segments.get(3).copied() {
        Some("u") => segments.get(5).copied().unwrap_or(""),
        other => other.unwrap_or(""),
    };
    let index: Option<usize> = segments.get(4).and_then(|s| s.parse().ok());
    let account = {
        let st = state.lock().unwrap();
        index.and_then(|i| st.accounts.get(i).cloned())
    };
    let (kind, query) = kind.split_once('?').unwrap_or((kind, ""));
    if matches!(kind, "entry" | "compose") {
        // The query of a draft is shown as it came: it is percent-encoded.
        let name = if kind == "entry" { "Mock Gmail" } else { "Mock draft" };
        let query = query.replace('&', "&amp;").replace('<', "&lt;");
        let html = format!("<!doctype html><html><head><title>{name}</title></head><body><h1>{name}</h1><p>{query}</p></body></html>");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: SID=mock-session-token; Path=/; HttpOnly; SameSite=Lax\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            html.len(),
            html
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        return;
    }
    if kind != "feed" {
        let body = "not found";
        let response = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        return;
    }
    if !has_valid_cookie {
        let body = "Unauthorized";
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        return;
    }
    let Some(account) = account else {
        let response = "HTTP/1.1 302 Found\r\nLocation: https://accounts.google.com/ServiceLogin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        return;
    };
    let account = account.as_str();
    let count = {
        let mut st = state.lock().unwrap();
        let entry = st.counts.entry(account.to_string()).or_insert(0);
        *entry += 1;
        *entry
    };
    let entries = if count <= 1 { 1 } else { 2 };
    let title_email = format!("{}@example.invalid", account);
    let mut entries_xml = String::new();
    for i in 1..=entries {
        entries_xml.push_str(&format!(
            "<entry><id>tag:mock,{account},{i}</id><title>Mock message {i}</title><link rel=\"alternate\" href=\"https://mail.google.com/mail/u/0?message_id={i:x}&amp;view=conv\"/><modified>2026-12-17T00:00:00Z</modified><author><name>Mock &lt;i&gt;sender&lt;/i&gt;</name></author><summary>{MOCK_SUMMARY}</summary></entry>"
        ));
    }
    if let Some(entries) = index.and_then(own_entries) {
        entries_xml = entries;
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Gmail - Inbox for {title_email}</title>{entries_xml}</feed>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/atom+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        xml.len(),
        xml
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Debug builds only: the entries of account N from `N.xml` in the folder that
/// `HUSHBOX_MOCK_FEED` names, read again for each poll.
fn own_entries(index: usize) -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let folder = std::env::var_os("HUSHBOX_MOCK_FEED")?;
    std::fs::read_to_string(std::path::Path::new(&folder).join(format!("{index}.xml"))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_a_request_that_comes_late() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (stream, _) = listener.accept().unwrap();
        // What Windows does by itself, because the server's listener is
        // non-blocking.
        stream.set_nonblocking(true).unwrap();
        let state = Arc::new(Mutex::new(MockState { accounts: Vec::new(), counts: HashMap::new() }));
        let server = thread::spawn(move || handle_conn(stream, &state));
        // The request comes late and in two parts.
        for part in ["GET /mock/session/entry HTTP/1.1\r\n", "Host: x\r\n\r\n"] {
            thread::sleep(Duration::from_millis(100));
            client.write_all(part.as_bytes()).unwrap();
        }
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        server.join().unwrap();
    }
}
