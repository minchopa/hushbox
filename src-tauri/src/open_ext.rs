use std::path::PathBuf;
use url::Url;

/// Validates a URL before handing it to the OS browser. Only absolute http(s)
/// URLs with a host, or mailto:/tel: links, are accepted; control characters
/// and all other schemes are rejected.
pub fn validate_external_url(raw: &str) -> Option<Url> {
    if raw.is_empty()
        || raw.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '^')
        })
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    match url.scheme() {
        "http" | "https" => {
            if url.host_str().map(|h| !h.is_empty()).unwrap_or(false) {
                Some(url)
            } else {
                None
            }
        }
        "mailto" | "tel" => Some(url),
        _ => None,
    }
}

pub fn open_external(raw: &str) {
    let Some(url) = validate_external_url(raw) else {
        return;
    };
    let target = url.to_string();
    // Host and path only: query strings can carry sign-in tokens.
    eprintln!(
        "[viewer] open_external scheme={} host={} path={}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        url.path()
    );
    #[cfg(target_os = "linux")]
    {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg(&target);
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        // Own process group: the daemon may kill the viewer's group, and a
        // browser started here must survive that.
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::process::CommandExt;
        // The daemon's job object kills everything the viewer started, so a
        // browser first started by ShellExecuteW would die with the window.
        // Start the URL handler outside the job; the URL has no spaces or
        // quotes (see validate_external_url).
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        if let Some(root) = std::env::var_os("SystemRoot") {
            let rundll = PathBuf::from(root).join("System32").join("rundll32.exe");
            let started = std::process::Command::new(rundll)
                .arg("url.dll,FileProtocolHandler")
                .arg(&target)
                .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
                .spawn();
            if started.is_ok() {
                return;
            }
        }
        let operation: Vec<u16> = std::ffi::OsStr::new("open")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let file: Vec<u16> = std::ffi::OsStr::new(&target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = target;
    }
}

pub fn download_dir() -> PathBuf {
    if let Some(base) = directories::UserDirs::new() {
        if let Some(downloads) = base.download_dir() {
            return downloads.to_path_buf();
        }
        return base.home_dir().join("Downloads");
    }
    std::env::temp_dir()
}

/// Where a download is saved: the WebView's suggested name (it already
/// reflects Content-Disposition) or else the last URL path segment, cleaned
/// by `sanitize_file_name`, inside the Downloads folder. An existing file is
/// never overwritten: `name (1).ext`, `name (2).ext`, ... is used instead.
pub fn download_destination(url: &Url, suggested: &std::path::Path) -> PathBuf {
    let dir = download_dir();
    let _ = std::fs::create_dir_all(&dir);
    let raw = suggested
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            url.path_segments()
                .and_then(|mut segs| segs.next_back())
                .map(|s| {
                    url::form_urlencoded::parse(format!("n={s}").as_bytes())
                        .next()
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default()
                })
        })
        .unwrap_or_default();
    unique_path(&dir, &sanitize_file_name(&raw))
}

const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "CONIN$",
    "CONOUT$",
];

/// Makes a single, safe file name on every platform: no path separators,
/// no drive or stream colon, no Windows-forbidden or control characters,
/// no trailing dots or spaces, no reserved device names, at most 150 chars.
pub fn sanitize_file_name(raw: &str) -> String {
    let mut name: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    name = name.trim().trim_end_matches(['.', ' ']).to_string();
    if name.chars().count() > 150 {
        let ext = std::path::Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.chars().count() <= 16)
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let keep = 150 - ext.chars().count();
        name = name.chars().take(keep).collect::<String>() + &ext;
    }
    if name.is_empty() || name.chars().all(|c| c == '.') {
        return "download".into();
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if RESERVED_NAMES.contains(&stem.as_str()) {
        name.insert(0, '_');
    }
    name
}

/// First of `name`, `stem (1).ext`, `stem (2).ext`, ... that does not exist.
fn unique_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = std::path::Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", std::process::id()))
}

pub fn notify_download_done(path: Option<&std::path::Path>) {
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let body = match path.and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        Some(name) => format!("다운로드 완료: {name}"),
        None => "다운로드 완료".to_string(),
    };
    let mut n = notify_rust::Notification::new();
    n.appname("hushbox").summary("Hushbox").body(&body);
    #[cfg(windows)]
    n.app_id(hushbox_core::service::WINDOWS_APP_ID);
    let _ = n.show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_download_names() {
        assert_eq!(sanitize_file_name("report.pdf"), "report.pdf");
        assert_eq!(sanitize_file_name("..\\..\\evil.exe"), ".._.._evil.exe");
        assert_eq!(sanitize_file_name("a/b"), "a_b");
        assert_eq!(sanitize_file_name("C:x"), "C_x");
        assert_eq!(sanitize_file_name("a:stream"), "a_stream");
        assert_eq!(sanitize_file_name("x\u{0}y\r\n"), "x_y__");
        assert_eq!(sanitize_file_name("name. . "), "name");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("Com1 .log"), "_Com1 .log");
        assert_eq!(sanitize_file_name(""), "download");
        assert_eq!(sanitize_file_name(".."), "download");
        assert_eq!(sanitize_file_name(&"a".repeat(300)).chars().count(), 150);
        assert!(sanitize_file_name(&format!("{}.pdf", "b".repeat(300))).ends_with(".pdf"));
    }

    #[test]
    fn never_overwrites_existing_files() {
        let dir = std::env::temp_dir().join(format!("hbx-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::write(dir.join("a (1).txt"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.txt"), dir.join("a (2).txt"));
        assert_eq!(unique_path(&dir, "b.txt"), dir.join("b.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn accepts_only_web_and_mail_links() {
        assert!(validate_external_url("https://example.com/a?b=1").is_some());
        assert!(validate_external_url("http://example.com/").is_some());
        assert!(validate_external_url("mailto:user@example.invalid").is_some());
        assert!(validate_external_url("tel:+123456").is_some());
    }

    #[test]
    fn rejects_dangerous_schemes_and_controls() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "cmd.exe /c calc",
            "https://",
            "//example.com/path",
            "https://example.com/a\r\nInjected: 1",
            "https://example.com/a\nInjected",
            "https://example.com/\u{0000}",
            "https://example.com/\" --calc",
            "https://example.com/a\tb",
        ] {
            assert!(validate_external_url(bad).is_none(), "should reject {bad:?}");
        }
    }
}
