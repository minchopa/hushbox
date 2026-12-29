use crate::cookie::{CookieEntry, SecretBytes};
use crate::inbox::InboxState;
use crate::settings::{SettingChange, SettingsState};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read, Write};

pub use crate::service::PROTO_VERSION;
/// Upper bound for one IPC frame payload, enforced on both encode and decode
/// (the length header is checked before any payload buffer is allocated).
/// Size budget (measured): the largest legitimate message is `FeedResult::Ok`
/// carrying one Gmail Atom feed (max 20 entries). A realistic feed with
/// 100-250 char multibyte subjects encodes to ~23-35 KiB; a pathological one
/// with 20 x 998-char Korean subjects and 300-char summaries is ~87 KiB, which
/// would not fit in 64 KiB. Because every `FeedResult::Error` is counted as a
/// fallback failure (and eventually NeedLogin) by the daemon, the cap is
/// 256 KiB: ~3x headroom over that worst case while still bounding memory.
/// `CookieSync` (feed URL cookies) is a few KiB; all other messages are tiny.
pub const MAX_FRAME_LEN: usize = 256 * 1024;
pub const TOKEN_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerMode {
    View,
    Fetch,
    /// The settings window: a process of its own that shows only the bundled
    /// settings page.
    Settings,
    /// The list window: a process of its own without a WebView.
    Inbox,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FeedResult {
    Ok { xml: String },
    NeedLogin,
    Error { kind: String },
}

impl fmt::Debug for FeedResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedResult::Ok { xml } => write!(f, "FeedResult::Ok {{ xml_len: {} }}", xml.len()),
            FeedResult::NeedLogin => write!(f, "FeedResult::NeedLogin"),
            FeedResult::Error { kind } => write!(f, "FeedResult::Error {{ kind: {kind:?} }}"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcMessage {
    Hello {
        proto: u8,
        token: SecretBytes,
        account_id: String,
        mode: ViewerMode,
    },
    HelloAck,
    Ready,
    CookieSync {
        cookies: Vec<CookieEntry>,
        #[serde(default)]
        from_fetch: bool,
    },
    WindowHidden,
    WindowShown,
    FeedResult {
        result: FeedResult,
    },
    Exiting {
        reason: String,
    },
    Show {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    SyncCookies,
    FetchFeed,
    Shutdown {
        deadline_ms: u64,
    },
    /// `hushbox-daemon --update`: start the update the tray item would start.
    /// It carries no data on purpose.
    UpdateRequest,
    /// `hushbox-daemon --settings`: open the settings window, as the tray item
    /// does. It carries no data either.
    SettingsRequest,
    /// `hushbox-daemon --quit`: end the running daemon as the tray item
    /// 「종료」 does. The installer asks this before it replaces the files.
    StopRequest,
    /// `hushbox-daemon mailto:...`: open a draft for this link. The daemon
    /// checks the link again; it never sends mail.
    ComposeRequest {
        mailto: String,
    },
    /// Daemon to Gmail viewer: open this Gmail draft address in a window of
    /// its own.
    Compose {
        url: String,
    },
    /// Daemon to Gmail viewer: hide the main window and close the drafts, as
    /// if the user had closed them.
    Hide,
    /// Settings window to daemon. Accepted only on a connection that was
    /// authenticated for `ViewerMode::Settings`; each one is answered with
    /// `SettingsState`.
    SettingsLoad,
    SettingsChange {
        change: SettingChange,
    },
    SettingsCheckUpdate,
    SettingsInstallUpdate,
    /// Opens the download page in the browser. The daemon chooses the address.
    SettingsOpenReleasePage,
    /// Show one sample notification. It carries no text on purpose.
    SettingsTestNotification,
    /// Daemon to settings window: the values as they are now.
    SettingsState {
        state: SettingsState,
    },
    /// List window to daemon. Accepted only on a connection that was
    /// authenticated for `ViewerMode::Inbox`. It names a mail by its id, never
    /// by an address; an empty id opens the account's inbox.
    InboxOpenMail {
        account: String,
        id: String,
    },
    /// Open a draft to the sender of a mail. Nothing is sent.
    InboxReply {
        account: String,
        id: String,
    },
    InboxOpenGmail,
    /// Close Gmail now and free its memory.
    InboxCloseGmail,
    InboxRefresh,
    /// No more notifications for the sender of this mail, or with `domain`
    /// for that whole domain. The daemon reads the address from its own list.
    InboxMute {
        account: String,
        id: String,
        domain: bool,
    },
    /// Daemon to list window: the list as it is now.
    InboxState {
        state: InboxState,
    },
}

impl fmt::Debug for IpcMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpcMessage::Hello {
                proto,
                token,
                account_id,
                mode,
            } => write!(
                f,
                "Hello {{ proto: {proto}, token: {:?}, account_id: {account_id:?}, mode: {mode:?} }}",
                token
            ),
            IpcMessage::HelloAck => write!(f, "HelloAck"),
            IpcMessage::Ready => write!(f, "Ready"),
            IpcMessage::CookieSync { cookies, from_fetch } => {
                write!(
                    f,
                    "CookieSync {{ count: {}, from_fetch: {from_fetch} }}",
                    cookies.len()
                )
            }
            IpcMessage::WindowHidden => write!(f, "WindowHidden"),
            IpcMessage::WindowShown => write!(f, "WindowShown"),
            IpcMessage::FeedResult { result } => write!(f, "FeedResult {{ result: {result:?} }}"),
            IpcMessage::Exiting { reason } => write!(f, "Exiting {{ reason: {reason:?} }}"),
            IpcMessage::Show { account_id, url } => {
                write!(f, "Show {{ account_id: {account_id:?}, url: {url:?} }}")
            }
            IpcMessage::SyncCookies => write!(f, "SyncCookies"),
            IpcMessage::FetchFeed => write!(f, "FetchFeed"),
            IpcMessage::Shutdown { deadline_ms } => {
                write!(f, "Shutdown {{ deadline_ms: {deadline_ms} }}")
            }
            IpcMessage::UpdateRequest => write!(f, "UpdateRequest"),
            IpcMessage::SettingsRequest => write!(f, "SettingsRequest"),
            IpcMessage::StopRequest => write!(f, "StopRequest"),
            // Addresses and text of a mail: never shown.
            IpcMessage::ComposeRequest { .. } => write!(f, "ComposeRequest"),
            IpcMessage::Compose { .. } => write!(f, "Compose"),
            IpcMessage::Hide => write!(f, "Hide"),
            IpcMessage::SettingsLoad => write!(f, "SettingsLoad"),
            IpcMessage::SettingsChange { change } => write!(f, "SettingsChange {{ {change:?} }}"),
            IpcMessage::SettingsCheckUpdate => write!(f, "SettingsCheckUpdate"),
            IpcMessage::SettingsInstallUpdate => write!(f, "SettingsInstallUpdate"),
            IpcMessage::SettingsOpenReleasePage => write!(f, "SettingsOpenReleasePage"),
            IpcMessage::SettingsTestNotification => write!(f, "SettingsTestNotification"),
            IpcMessage::SettingsState { .. } => write!(f, "SettingsState"),
            // An address and mail text: never shown.
            IpcMessage::InboxOpenMail { .. } => write!(f, "InboxOpenMail"),
            IpcMessage::InboxMute { .. } => write!(f, "InboxMute"),
            IpcMessage::InboxReply { .. } => write!(f, "InboxReply"),
            IpcMessage::InboxOpenGmail => write!(f, "InboxOpenGmail"),
            IpcMessage::InboxCloseGmail => write!(f, "InboxCloseGmail"),
            IpcMessage::InboxRefresh => write!(f, "InboxRefresh"),
            IpcMessage::InboxState { .. } => write!(f, "InboxState"),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Frame {
    pub v: u8,
    pub msg: IpcMessage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    Closed,
    TooLarge(usize),
    BadVersion(u8),
    Json(String),
    Io(String),
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpcError::Closed => write!(f, "connection closed"),
            IpcError::TooLarge(n) => write!(f, "frame too large: {n} bytes"),
            IpcError::BadVersion(v) => write!(f, "unsupported protocol version {v}"),
            IpcError::Json(e) => write!(f, "invalid frame: {e}"),
            IpcError::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for IpcError {}

pub fn encode_frame(msg: &IpcMessage) -> Result<Vec<u8>, IpcError> {
    let frame = Frame {
        v: PROTO_VERSION,
        msg: msg.clone(),
    };
    let payload = serde_json::to_vec(&frame).map_err(|e| IpcError::Json(e.to_string()))?;
    if payload.len() > MAX_FRAME_LEN {
        return Err(IpcError::TooLarge(payload.len()));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Returns `result` unchanged when its `FeedResult` frame fits within
/// `MAX_FRAME_LEN`, otherwise a small `FeedResult::Error { kind:
/// "feed_too_large" }` so an oversized feed is reported to the daemon instead
/// of the send failing silently.
pub fn bounded_feed_result(result: FeedResult) -> FeedResult {
    let msg = IpcMessage::FeedResult { result };
    match encode_frame(&msg) {
        Err(IpcError::TooLarge(_)) => FeedResult::Error {
            kind: "feed_too_large".into(),
        },
        _ => match msg {
            IpcMessage::FeedResult { result } => result,
            _ => unreachable!(),
        },
    }
}

pub fn decode_payload(payload: &[u8]) -> Result<IpcMessage, IpcError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(IpcError::TooLarge(payload.len()));
    }
    let frame: Frame = serde_json::from_slice(payload).map_err(|e| IpcError::Json(e.to_string()))?;
    if frame.v != PROTO_VERSION {
        return Err(IpcError::BadVersion(frame.v));
    }
    Ok(frame.msg)
}

pub fn decode_frame_bytes(bytes: &[u8]) -> Result<IpcMessage, IpcError> {
    if bytes.len() < 4 {
        return Err(IpcError::Json("short frame header".into()));
    }
    let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_FRAME_LEN {
        return Err(IpcError::TooLarge(len));
    }
    if bytes.len() < 4 + len {
        return Err(IpcError::Json("truncated frame".into()));
    }
    decode_payload(&bytes[4..4 + len])
}

pub fn frame_length(header: [u8; 4]) -> Result<usize, IpcError> {
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME_LEN {
        return Err(IpcError::TooLarge(len));
    }
    Ok(len)
}

pub fn write_frame<W: Write>(writer: &mut W, msg: &IpcMessage) -> Result<(), IpcError> {
    let bytes = encode_frame(msg)?;
    writer.write_all(&bytes).map_err(|e| IpcError::Io(e.to_string()))?;
    writer.flush().map_err(|e| IpcError::Io(e.to_string()))
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<IpcMessage, IpcError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match reader.read(&mut header[got..]) {
            Ok(0) => {
                if got == 0 {
                    return Err(IpcError::Closed);
                }
                return Err(IpcError::Io("truncated header".into()));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(IpcError::Io(e.to_string())),
        }
    }
    let len = frame_length(header)?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| IpcError::Io(e.to_string()))?;
    decode_payload(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookie::SecretString;

    #[test]
    fn frame_roundtrip_and_length() {
        let msg = IpcMessage::CookieSync {
            cookies: vec![CookieEntry {
                name: "SID".into(),
                value: SecretString::new("v".into()),
                domain: None,
                path: None,
                secure: true,
                http_only: true,
                expires: None,
            }],
            from_fetch: true,
        };
        let bytes = encode_frame(&msg).unwrap();
        let len = frame_length([bytes[0], bytes[1], bytes[2], bytes[3]]).unwrap();
        assert_eq!(len, bytes.len() - 4);
        let decoded = decode_frame_bytes(&bytes).unwrap();
        match decoded {
            IpcMessage::CookieSync { cookies, from_fetch } => {
                assert_eq!(cookies.len(), 1);
                assert_eq!(cookies[0].value.expose(), "v");
                assert!(from_fetch);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn rejects_oversized_length_header() {
        let mut header = ((MAX_FRAME_LEN as u32) + 1).to_le_bytes();
        header.copy_from_slice(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
        assert!(matches!(frame_length(header), Err(IpcError::TooLarge(_))));
    }

    #[test]
    fn read_frame_rejects_oversized_header_without_body() {
        // Header claims limit+1 and no payload follows: must fail with
        // TooLarge (checked before allocation), not an Io read error.
        let header = ((MAX_FRAME_LEN as u32) + 1).to_le_bytes();
        let mut cursor = std::io::Cursor::new(header.to_vec());
        assert_eq!(
            read_frame(&mut cursor),
            Err(IpcError::TooLarge(MAX_FRAME_LEN + 1))
        );
        let mut cursor = std::io::Cursor::new(u32::MAX.to_le_bytes().to_vec());
        assert!(matches!(read_frame(&mut cursor), Err(IpcError::TooLarge(_))));
        assert!(matches!(
            decode_frame_bytes(&u32::MAX.to_le_bytes()),
            Err(IpcError::TooLarge(_))
        ));
    }

    #[test]
    fn frame_exactly_at_limit_roundtrips() {
        let empty = encode_frame(&IpcMessage::FeedResult {
            result: FeedResult::Ok { xml: String::new() },
        })
        .unwrap();
        let overhead = empty.len() - 4;
        let msg = IpcMessage::FeedResult {
            result: FeedResult::Ok {
                xml: "x".repeat(MAX_FRAME_LEN - overhead),
            },
        };
        let bytes = encode_frame(&msg).unwrap();
        assert_eq!(bytes.len() - 4, MAX_FRAME_LEN);
        let mut cursor = std::io::Cursor::new(bytes);
        assert_eq!(read_frame(&mut cursor).unwrap(), msg);
    }

    #[test]
    fn rejects_oversized_payload_encode() {
        let big = "x".repeat(MAX_FRAME_LEN);
        let msg = IpcMessage::FeedResult {
            result: FeedResult::Ok { xml: big },
        };
        assert!(matches!(encode_frame(&msg), Err(IpcError::TooLarge(_))));
    }

    #[test]
    fn worst_case_gmail_feed_fits_in_frame() {
        // 20 entries (Gmail Atom max) with 998-char Korean subjects and
        // 300-char summaries: must still fit, with room to spare.
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><feed version=\"0.3\" \
             xmlns=\"http://purl.org/atom/ns#\"><title>Gmail - Inbox</title>\
             <fullcount>9999</fullcount>",
        );
        for i in 0..20 {
            xml.push_str(&format!(
                "<entry><title>{}</title><summary>{}</summary>\
                 <link rel=\"alternate\" href=\"https://mail.google.com/mail?account_id=a.long.name@example.com&amp;message_id=18c0123456789abc&amp;view=conv&amp;extsrc=atom\" type=\"text/html\" />\
                 <modified>2026-12-19T01:02:03Z</modified><issued>2026-12-19T01:02:03Z</issued>\
                 <id>tag:gmail.google.com,2004:{i:019}</id><author><name>{}</name>\
                 <email>very.long.sender.address@example-company.co.kr</email></author></entry>",
                "가".repeat(998),
                "나".repeat(300),
                "다".repeat(40),
            ));
        }
        xml.push_str("</feed>");
        let bytes = encode_frame(&IpcMessage::FeedResult {
            result: FeedResult::Ok { xml },
        })
        .unwrap();
        assert!(bytes.len() - 4 < MAX_FRAME_LEN / 2, "{}", bytes.len());
    }

    #[test]
    fn bounded_feed_result_replaces_oversized_feed() {
        let small = FeedResult::Ok { xml: "<feed/>".into() };
        assert_eq!(bounded_feed_result(small.clone()), small);
        let big = FeedResult::Ok {
            xml: "x".repeat(MAX_FRAME_LEN),
        };
        let bounded = bounded_feed_result(big);
        assert_eq!(
            bounded,
            FeedResult::Error {
                kind: "feed_too_large".into()
            }
        );
        assert!(encode_frame(&IpcMessage::FeedResult { result: bounded }).is_ok());
    }

    #[test]
    fn rejects_bad_protocol_version() {
        let payload = serde_json::to_vec(&serde_json::json!({
            "v": 99,
            "msg": {"type": "ready"}
        }))
        .unwrap();
        assert_eq!(decode_payload(&payload), Err(IpcError::BadVersion(99)));
    }

    #[test]
    fn stream_roundtrip_and_closed() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &IpcMessage::Ready).unwrap();
        write_frame(&mut buf, &IpcMessage::WindowHidden).unwrap();
        let mut cursor = std::io::Cursor::new(buf);
        assert!(matches!(read_frame(&mut cursor).unwrap(), IpcMessage::Ready));
        assert!(matches!(
            read_frame(&mut cursor).unwrap(),
            IpcMessage::WindowHidden
        ));
        assert_eq!(read_frame(&mut cursor), Err(IpcError::Closed));
    }

    #[test]
    fn debug_hides_secrets() {
        let msg = IpcMessage::Hello {
            proto: PROTO_VERSION,
            token: SecretBytes::new(vec![7; TOKEN_LEN]),
            account_id: "acct-1".into(),
            mode: ViewerMode::View,
        };
        let dbg = format!("{msg:?}");
        assert!(dbg.contains("acct-1"));
        assert!(!dbg.contains("[7, 7"));
        let msg = IpcMessage::FeedResult {
            result: FeedResult::Ok {
                xml: "<feed>secret-mail</feed>".into(),
            },
        };
        let dbg = format!("{msg:?}");
        assert!(!dbg.contains("secret-mail"));
    }

    #[test]
    fn rejects_truncated_stream() {
        let bytes = encode_frame(&IpcMessage::Ready).unwrap();
        let mut cursor = std::io::Cursor::new(&bytes[..bytes.len() - 1]);
        assert!(matches!(read_frame(&mut cursor), Err(IpcError::Io(_))));
    }
}
