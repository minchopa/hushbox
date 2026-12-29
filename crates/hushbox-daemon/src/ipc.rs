use hushbox_core::cookie::{ct_eq, SecretBytes};
use hushbox_core::ipc::{
    decode_payload, encode_frame, frame_length, IpcError, IpcMessage, ViewerMode, PROTO_VERSION,
    TOKEN_LEN,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

pub type EventSender = mpsc::UnboundedSender<IpcEvent>;

#[derive(Clone, Default)]
pub struct AuthState {
    viewer: Arc<Mutex<ExpectedAuth>>,
    /// The settings window runs beside the Gmail viewer, with its own token.
    settings: Arc<Mutex<ExpectedAuth>>,
    /// So does the list window.
    inbox: Arc<Mutex<ExpectedAuth>>,
}

#[derive(Default)]
struct ExpectedAuth {
    token: Option<SecretBytes>,
    account_id: Option<String>,
    mode: Option<ViewerMode>,
}

impl AuthState {
    fn expected(&self, mode: ViewerMode) -> &Mutex<ExpectedAuth> {
        match mode {
            ViewerMode::View | ViewerMode::Fetch => &self.viewer,
            ViewerMode::Settings => &self.settings,
            ViewerMode::Inbox => &self.inbox,
        }
    }

    pub fn set(&self, token: SecretBytes, account_id: String, mode: ViewerMode) {
        if let Ok(mut inner) = self.expected(mode).lock() {
            inner.token = Some(token);
            inner.account_id = Some(account_id);
            inner.mode = Some(mode);
        }
    }

    /// Forgets the token of the Gmail viewer.
    pub fn clear(&self) {
        self.clear_for(ViewerMode::View);
    }

    pub fn clear_for(&self, mode: ViewerMode) {
        if let Ok(mut inner) = self.expected(mode).lock() {
            inner.token = None;
            inner.account_id = None;
            inner.mode = None;
        }
    }

    pub fn verify(
        &self,
        proto: u8,
        token: &[u8],
        account_id: &str,
        mode: ViewerMode,
    ) -> bool {
        if proto != PROTO_VERSION || token.len() != TOKEN_LEN {
            return false;
        }
        let Ok(inner) = self.expected(mode).lock() else {
            return false;
        };
        let Some(expected) = inner.token.as_ref() else {
            return false;
        };
        if expected.len() != TOKEN_LEN {
            return false;
        }
        let token_ok = ct_eq(token, expected.expose());
        let account_ok = inner.account_id.as_deref() == Some(account_id);
        let mode_ok = inner.mode == Some(mode);
        token_ok && account_ok && mode_ok
    }
}

#[derive(Debug)]
pub enum IpcEvent {
    ViewerHello {
        conn_id: u64,
        account_id: String,
        mode: ViewerMode,
        out: mpsc::Sender<IpcMessage>,
    },
    ViewerMessage {
        conn_id: u64,
        msg: IpcMessage,
    },
    ViewerDisconnected {
        conn_id: u64,
    },
    ClientShow {
        account_id: Option<String>,
    },
    UpdateRequest,
    SettingsRequest,
    StopRequest,
    ComposeRequest {
        mailto: String,
    },
}

pub async fn read_frame_async<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<IpcMessage, IpcError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match reader.read(&mut header[got..]).await {
            Ok(0) => {
                if got == 0 {
                    return Err(IpcError::Closed);
                }
                return Err(IpcError::Io("truncated header".into()));
            }
            Ok(n) => got += n,
            Err(e) => return Err(IpcError::Io(e.to_string())),
        }
    }
    let len = frame_length(header)?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|e| IpcError::Io(e.to_string()))?;
    decode_payload(&payload)
}

pub async fn write_frame_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &IpcMessage,
) -> Result<(), IpcError> {
    let bytes = encode_frame(msg)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| IpcError::Io(e.to_string()))?;
    writer.flush().await.map_err(|e| IpcError::Io(e.to_string()))
}

pub enum BindResult {
    ExistingInstance,
    Listener(PlatformListener),
}

#[cfg(unix)]
pub struct PlatformListener {
    inner: tokio::net::UnixListener,
}

#[cfg(not(unix))]
pub struct PlatformListener {
    inner: interprocess::local_socket::tokio::Listener,
}

/// Result of trying to become the one listener, without sending anything.
#[cfg(unix)]
enum Bound {
    Listener(PlatformListener),
    /// A live daemon answered on the socket.
    Live(tokio::net::UnixStream),
}

/// What to do with an existing socket path after `bind` reported AddrInUse,
/// decided from the error of a fresh `connect` probe.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleAction {
    /// Nobody listens (ECONNREFUSED): the socket file is stale; unlink + rebind.
    UnlinkAndRebind,
    /// The path vanished between bind and probe (ENOENT): just rebind.
    Rebind,
    /// Anything else (timeout, EAGAIN/backlog full, EACCES, ...): a live but
    /// slow daemon may own the socket. Never unlink; report an error.
    Refuse,
}

#[cfg(unix)]
fn stale_action(kind: std::io::ErrorKind) -> StaleAction {
    match kind {
        std::io::ErrorKind::ConnectionRefused => StaleAction::UnlinkAndRebind,
        std::io::ErrorKind::NotFound => StaleAction::Rebind,
        _ => StaleAction::Refuse,
    }
}

/// Creates the socket's parent directory as 0700 if missing; if it exists it
/// must be a real directory (not a symlink) owned by the current uid. Group or
/// other permission bits are stripped back to 0700. This closes the window
/// between `bind` (socket created with the process umask) and the later
/// chmod to 0600: no other user can traverse the directory in between.
#[cfg(unix)]
fn prepare_socket_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| format!("socket dir create: {e}"))?;
        }
        Err(e) => return Err(format!("socket dir stat: {e}")),
        Ok(_) => {}
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("socket dir stat: {e}"))?;
    if !meta.file_type().is_dir() {
        return Err("socket dir is not a directory (symlink or file)".into());
    }
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        return Err(format!("socket dir owned by uid {} (expected {uid})", meta.uid()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("socket dir perms: {e}"))?;
    }
    let mode = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("socket dir stat: {e}"))?
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!("socket dir mode {mode:o} is not 700"));
    }
    Ok(())
}

#[cfg(unix)]
fn bind_and_restrict(path: &Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("socket mode {mode:o} is not 600"),
        ));
    }
    Ok(listener)
}

#[cfg(unix)]
async fn probe_existing(path: &Path) -> Result<tokio::net::UnixStream, std::io::Error> {
    match tokio::time::timeout(Duration::from_secs(2), tokio::net::UnixStream::connect(path)).await
    {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "connect timeout",
        )),
    }
}

#[cfg(unix)]
/// `request` goes to the running daemon if there is one.
pub async fn bind_listener(path: &Path, request: IpcMessage) -> Result<BindResult, String> {
    match bind_or_connect(path).await? {
        Bound::Listener(listener) => Ok(BindResult::Listener(listener)),
        Bound::Live(mut stream) => {
            // A live daemon accepted the connection. Even if the write
            // fails, never unlink its socket.
            write_frame_async(&mut stream, &request)
                .await
                .map_err(|e| format!("existing instance did not take the request: {e}"))?;
            Ok(BindResult::ExistingInstance)
        }
    }
}

/// One attempt to bind during an update hand-over; it never sends Show.
#[cfg(unix)]
async fn try_bind(path: &Path) -> Result<PlatformListener, String> {
    match bind_or_connect(path).await? {
        Bound::Listener(listener) => Ok(listener),
        Bound::Live(_) => Err("another daemon is still listening".into()),
    }
}

/// Binds while the other daemon of an update may still be closing its
/// listener: retries for `wait`.
pub async fn bind_listener_waiting(path: &Path, wait: Duration) -> Result<PlatformListener, String> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match try_bind(path).await {
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            result => return result,
        }
    }
}

/// `hushbox-daemon --update` and `--settings`: hands the request to the running
/// daemon. It only connects, so it never becomes the daemon or touches the
/// socket file.
pub async fn send_request(path: &Path, request: IpcMessage) -> Result<(), String> {
    #[cfg(unix)]
    let mut stream = probe_existing(path).await.map_err(|e| format!("connect: {e}"))?;
    #[cfg(not(unix))]
    let mut stream = {
        let _ = path;
        win::connect().await?
    };
    write_frame_async(&mut stream, &request)
        .await
        .map_err(|e| format!("send: {e}"))
}

/// Asks the running daemon to quit and waits until its endpoint is closed.
/// `Ok(false)`: no daemon was running.
pub async fn stop_running(path: &Path) -> Result<bool, String> {
    if send_request(path, IpcMessage::StopRequest).await.is_err() {
        return Ok(false);
    }
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if !is_served(path).await {
            return Ok(true);
        }
    }
    Err("the running daemon did not quit".into())
}

async fn is_served(path: &Path) -> bool {
    #[cfg(unix)]
    return probe_existing(path).await.is_ok();
    #[cfg(not(unix))]
    {
        let _ = path;
        win::connect().await.is_ok()
    }
}

/// The running accept loop. An update has to stop it, because a new daemon
/// takes a live listener for an existing instance.
pub struct IpcServer {
    task: tokio::task::JoinHandle<()>,
}

impl IpcServer {
    pub fn start(listener: PlatformListener, events: EventSender, auth: AuthState) -> Self {
        let task = tokio::spawn(async move {
            if let Err(e) = run_server(listener, events, auth).await {
                println!("[daemon] ipc_server_error={e}");
            }
        });
        Self { task }
    }

    /// Returns once the listener is closed.
    pub async fn stop(self, path: &Path) {
        // Remove the file while we still own the listener: afterwards the path
        // may already belong to another daemon.
        let _ = std::fs::remove_file(path);
        self.task.abort();
        let _ = self.task.await;
    }
}

#[cfg(unix)]
async fn bind_or_connect(path: &Path) -> Result<Bound, String> {
    let dir = path
        .parent()
        .ok_or_else(|| "socket path has no parent directory".to_string())?;
    prepare_socket_dir(dir)?;
    match bind_and_restrict(path) {
        Ok(listener) => Ok(Bound::Listener(PlatformListener { inner: listener })),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let action = match probe_existing(path).await {
                Ok(stream) => return Ok(Bound::Live(stream)),
                Err(e) => match stale_action(e.kind()) {
                    StaleAction::Refuse => {
                        return Err(format!(
                            "socket in use but existing instance unreachable ({e}); not removing it"
                        ))
                    }
                    other => other,
                },
            };
            if action == StaleAction::UnlinkAndRebind {
                use std::os::unix::fs::FileTypeExt;
                let meta = std::fs::symlink_metadata(path)
                    .map_err(|e| format!("socket stat: {e}"))?;
                if !meta.file_type().is_socket() {
                    return Err("socket path exists but is not a socket; not removing it".into());
                }
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("remove stale socket: {e}")),
                }
            }
            let listener = bind_and_restrict(path).map_err(|e| format!("bind socket: {e}"))?;
            Ok(Bound::Listener(PlatformListener { inner: listener }))
        }
        Err(e) => Err(format!("bind socket: {e}")),
    }
}

#[cfg(unix)]
pub async fn run_server(
    listener: PlatformListener,
    events: EventSender,
    auth: AuthState,
) -> Result<(), String> {
    let conn_counter = AtomicU64::new(1);
    loop {
        let (stream, _addr) = match listener.inner.accept().await {
            Ok(v) => v,
            Err(e) => return Err(format!("accept: {e}")),
        };
        let uid_ok = match stream.peer_cred() {
            Ok(cred) => cred.uid() == unsafe { libc::getuid() },
            Err(_) => false,
        };
        if !uid_ok {
            println!("[daemon] ipc_rejected_peer_uid");
            drop(stream);
            continue;
        }
        let conn_id = conn_counter.fetch_add(1, Ordering::Relaxed);
        let events = events.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            handle_conn(conn_id, stream, events, auth).await;
        });
    }
}

#[cfg(not(unix))]
mod win {
    use super::*;
    use interprocess::local_socket::tokio::Stream as TokioStream;
    use interprocess::local_socket::{ConnectOptions, GenericNamespaced, ListenerOptions, ToNsName};
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;

    pub fn pipe_name() -> Result<String, String> {
        hushbox_core::winsec::pipe_name()
    }

    fn current_user_sid_string() -> Result<String, String> {
        hushbox_core::winsec::current_user_sid()
    }

    fn current_user_security_descriptor() -> Result<SecurityDescriptor, String> {
        let sddl = format!("D:P(A;;GA;;;{})", current_user_sid_string()?);
        let wide = widestring::U16CString::from_str(&sddl)
            .map_err(|e| format!("sddl encode: {e}"))?;
        SecurityDescriptor::deserialize(wide.as_ucstr())
            .map_err(|e| format!("security descriptor: {e}"))
    }

    pub fn bind() -> Result<PlatformListener, String> {
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        let name = pipe_name()?
            .to_ns_name::<GenericNamespaced>()
            .map_err(|e| format!("pipe name: {e}"))?;
        let sd = current_user_security_descriptor()?;
        let listener = ListenerOptions::new()
            .name(name)
            .security_descriptor(sd)
            .create_tokio()
            .map_err(|e| format!("pipe listener: {e}"))?;
        Ok(PlatformListener { inner: listener })
    }

    pub async fn connect() -> Result<TokioStream, String> {
        let name = pipe_name()?
            .to_ns_name::<GenericNamespaced>()
            .map_err(|e| format!("pipe name: {e}"))?;
        let stream = ConnectOptions::new()
            .name(name)
            .connect_tokio()
            .await
            .map_err(|e| format!("pipe connect: {e}"))?;
        verify_server_owner(&stream)?;
        Ok(stream)
    }

    /// The pipe name is predictable, so check that the process serving it
    /// runs as this same user before sending anything.
    fn verify_server_owner(stream: &TokioStream) -> Result<(), String> {
        use interprocess::local_socket::traits::StreamCommon as _;
        let pid = stream
            .peer_creds()
            .map_err(|e| format!("pipe server pid: {e}"))?
            .pid()
            .ok_or("pipe server pid unknown")?;
        if hushbox_core::winsec::process_user_sid(pid)? == current_user_sid_string()? {
            Ok(())
        } else {
            Err("pipe server runs as another user".into())
        }
    }
}

#[cfg(not(unix))]
pub async fn bind_listener(path: &Path, request: IpcMessage) -> Result<BindResult, String> {
    match win::bind() {
        Ok(listener) => Ok(BindResult::Listener(listener)),
        Err(_) => {
            if send_request(path, request).await.is_ok() {
                return Ok(BindResult::ExistingInstance);
            }
            win::bind().map(BindResult::Listener)
        }
    }
}

#[cfg(not(unix))]
async fn try_bind(_path: &Path) -> Result<PlatformListener, String> {
    win::bind()
}

#[cfg(not(unix))]
pub async fn run_server(
    listener: PlatformListener,
    events: EventSender,
    auth: AuthState,
) -> Result<(), String> {
    use interprocess::local_socket::tokio::prelude::*;
    let conn_counter = AtomicU64::new(1);
    loop {
        let stream = match listener.inner.accept().await {
            Ok(v) => v,
            Err(e) => return Err(format!("pipe accept: {e}")),
        };
        let conn_id = conn_counter.fetch_add(1, Ordering::Relaxed);
        let events = events.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            handle_conn(conn_id, stream, events, auth).await;
        });
    }
}

/// What an authenticated viewer process may send. Only the settings window can
/// change settings; the process that shows Gmail pages cannot, whatever
/// happens inside it.
fn viewer_may_send(mode: ViewerMode, msg: &IpcMessage) -> bool {
    use IpcMessage as M;
    match mode {
        ViewerMode::View | ViewerMode::Fetch => matches!(
            msg,
            M::Ready
                | M::CookieSync { .. }
                | M::WindowHidden
                | M::WindowShown
                | M::FeedResult { .. }
                | M::Exiting { .. }
        ),
        ViewerMode::Settings => matches!(
            msg,
            M::WindowHidden
                | M::WindowShown
                | M::SettingsLoad
                | M::SettingsChange { .. }
                | M::SettingsCheckUpdate
                | M::SettingsInstallUpdate
                | M::SettingsOpenReleasePage
                | M::SettingsTestNotification
        ),
        ViewerMode::Inbox => matches!(
            msg,
            M::InboxOpenMail { .. }
                | M::InboxReply { .. }
                | M::InboxOpenGmail
                | M::InboxCloseGmail
                | M::InboxRefresh
                | M::SettingsRequest
                | M::InboxMute { .. }
        ),
    }
}

async fn handle_conn<S>(
    conn_id: u64,
    stream: S,
    events: EventSender,
    auth: AuthState,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let first = tokio::time::timeout(Duration::from_secs(10), read_frame_async(&mut reader)).await;
    let first = match first {
        Ok(Ok(msg)) => msg,
        _ => return,
    };

    match first {
        IpcMessage::Show { account_id, .. } => {
            let _ = events.send(IpcEvent::ClientShow { account_id });
            return;
        }
        IpcMessage::UpdateRequest => {
            let _ = events.send(IpcEvent::UpdateRequest);
        }
        IpcMessage::SettingsRequest => {
            let _ = events.send(IpcEvent::SettingsRequest);
        }
        IpcMessage::ComposeRequest { mailto } => {
            let _ = events.send(IpcEvent::ComposeRequest { mailto });
        }
        IpcMessage::StopRequest => {
            let _ = events.send(IpcEvent::StopRequest);
        }
        IpcMessage::Hello {
            proto,
            token,
            account_id,
            mode,
        } => {
            if !auth.verify(proto, token.expose(), &account_id, mode) {
                println!("[daemon] ipc_auth_rejected");
                return;
            }
            let (out_tx, mut out_rx) = mpsc::channel::<IpcMessage>(64);
            if events
                .send(IpcEvent::ViewerHello {
                    conn_id,
                    account_id,
                    mode,
                    out: out_tx,
                })
                .is_err()
            {
                return;
            }
            let writer_task = tokio::spawn(async move {
                while let Some(msg) = out_rx.recv().await {
                    if write_frame_async(&mut writer, &msg).await.is_err() {
                        break;
                    }
                }
            });
            loop {
                match read_frame_async(&mut reader).await {
                    Ok(msg) => {
                        if !viewer_may_send(mode, &msg) {
                            break;
                        }
                        if events
                            .send(IpcEvent::ViewerMessage { conn_id, msg })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            writer_task.abort();
            let _ = events.send(IpcEvent::ViewerDisconnected { conn_id });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_state_accepts_only_expected_token() {
        let auth = AuthState::default();
        auth.set(
            SecretBytes::new(vec![9u8; TOKEN_LEN]),
            "acct-1".into(),
            ViewerMode::View,
        );
        assert!(auth.verify(PROTO_VERSION, &[9u8; TOKEN_LEN], "acct-1", ViewerMode::View));
        assert!(!auth.verify(PROTO_VERSION, &[8u8; TOKEN_LEN], "acct-1", ViewerMode::View));
        assert!(!auth.verify(PROTO_VERSION, &[9u8; 31], "acct-1", ViewerMode::View));
        assert!(!auth.verify(PROTO_VERSION, &[9u8; TOKEN_LEN], "acct-2", ViewerMode::View));
        assert!(!auth.verify(PROTO_VERSION, &[9u8; TOKEN_LEN], "acct-1", ViewerMode::Fetch));
        assert!(!auth.verify(2, &[9u8; TOKEN_LEN], "acct-1", ViewerMode::View));
        auth.clear();
        assert!(!auth.verify(PROTO_VERSION, &[9u8; TOKEN_LEN], "acct-1", ViewerMode::View));
    }

    #[test]
    fn settings_window_has_its_own_token() {
        let auth = AuthState::default();
        auth.set(SecretBytes::new(vec![1; TOKEN_LEN]), "main".into(), ViewerMode::View);
        auth.set(SecretBytes::new(vec![2; TOKEN_LEN]), "settings".into(), ViewerMode::Settings);
        let ok = |token: u8, id: &str, mode| auth.verify(PROTO_VERSION, &[token; TOKEN_LEN], id, mode);
        assert!(ok(1, "main", ViewerMode::View));
        assert!(ok(2, "settings", ViewerMode::Settings));
        // The token of the Gmail viewer does not open a settings connection.
        assert!(!ok(1, "main", ViewerMode::Settings));
        assert!(!ok(1, "settings", ViewerMode::Settings));
        assert!(!ok(2, "settings", ViewerMode::View));
        auth.clear();
        assert!(!ok(1, "main", ViewerMode::View));
        assert!(ok(2, "settings", ViewerMode::Settings));
        auth.clear_for(ViewerMode::Settings);
        assert!(!ok(2, "settings", ViewerMode::Settings));
    }

    /// Sends `msgs` over one connection and returns the events it caused.
    async fn events_of(hello: Option<ViewerMode>, msgs: Vec<IpcMessage>) -> Vec<IpcEvent> {
        let auth = AuthState::default();
        if let Some(mode) = hello {
            auth.set(SecretBytes::new(vec![7; TOKEN_LEN]), "id".into(), mode);
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let conn = tokio::spawn(handle_conn(1, server, tx, auth));
        if let Some(mode) = hello {
            let token = SecretBytes::new(vec![7; TOKEN_LEN]);
            let msg = IpcMessage::Hello { proto: PROTO_VERSION, token, account_id: "id".into(), mode };
            write_frame_async(&mut client, &msg).await.unwrap();
        }
        for msg in msgs {
            let _ = write_frame_async(&mut client, &msg).await;
        }
        drop(client);
        conn.await.unwrap();
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn only_the_list_window_may_open_mails() {
        let messages = [
            IpcMessage::InboxOpenMail { account: "a@example.invalid".into(), id: "1".into() },
            IpcMessage::InboxReply { account: "a@example.invalid".into(), id: "1".into() },
            IpcMessage::InboxOpenGmail,
            IpcMessage::InboxCloseGmail,
            IpcMessage::InboxRefresh,
            IpcMessage::InboxMute { account: "a@example.invalid".into(), id: "1".into(), domain: true },
        ];
        for msg in &messages {
            assert!(viewer_may_send(ViewerMode::Inbox, msg));
            for mode in [ViewerMode::View, ViewerMode::Fetch, ViewerMode::Settings] {
                assert!(!viewer_may_send(mode, msg), "{mode:?} {msg:?}");
            }
            assert!(!format!("{msg:?}").contains("example"));
        }
        for msg in [IpcMessage::Ready, IpcMessage::SettingsLoad, IpcMessage::CookieSync { cookies: Vec::new(), from_fetch: false }] {
            assert!(!viewer_may_send(ViewerMode::Inbox, &msg), "{msg:?}");
        }
    }

    fn settings_messages() -> Vec<IpcMessage> {
        use hushbox_core::settings::SettingChange;
        vec![
            IpcMessage::SettingsLoad,
            IpcMessage::SettingsChange { change: SettingChange::Autostart(true) },
            IpcMessage::SettingsCheckUpdate,
            IpcMessage::SettingsInstallUpdate,
            IpcMessage::SettingsOpenReleasePage,
            IpcMessage::SettingsTestNotification,
        ]
    }

    #[tokio::test]
    async fn only_the_settings_window_may_change_settings() {
        let forwarded = |events: &[IpcEvent]| {
            events.iter().filter(|e| matches!(e, IpcEvent::ViewerMessage { .. })).count()
        };
        let all = settings_messages();
        assert_eq!(forwarded(&events_of(Some(ViewerMode::Settings), all.clone()).await), all.len());
        for msg in all {
            // The Gmail viewer: refused, and the connection ends.
            for mode in [ViewerMode::View, ViewerMode::Fetch] {
                let events = events_of(Some(mode), vec![msg.clone(), IpcMessage::Ready]).await;
                assert_eq!(forwarded(&events), 0, "{mode:?} {msg:?}");
                assert!(matches!(events.last(), Some(IpcEvent::ViewerDisconnected { .. })));
            }
            // No Hello at all.
            assert!(events_of(None, vec![msg]).await.is_empty());
        }
        // The settings window in turn cannot deliver cookies or feeds.
        let cookies = IpcMessage::CookieSync { cookies: Vec::new(), from_fetch: false };
        assert_eq!(forwarded(&events_of(Some(ViewerMode::Settings), vec![cookies]).await), 0);
        // A second start may only ask for the window.
        let events = events_of(None, vec![IpcMessage::SettingsRequest]).await;
        assert!(matches!(events[..], [IpcEvent::SettingsRequest]));
    }

    #[tokio::test]
    async fn read_frame_async_rejects_oversized_header_before_alloc() {
        use hushbox_core::ipc::MAX_FRAME_LEN;
        // Header claims limit+1 and no body follows: must be TooLarge, not Io.
        let header = ((MAX_FRAME_LEN as u32) + 1).to_le_bytes();
        let mut cursor = std::io::Cursor::new(header.to_vec());
        assert!(matches!(
            read_frame_async(&mut cursor).await,
            Err(IpcError::TooLarge(_))
        ));
        let header = u32::MAX.to_le_bytes();
        let mut cursor = std::io::Cursor::new(header.to_vec());
        assert!(matches!(
            read_frame_async(&mut cursor).await,
            Err(IpcError::TooLarge(_))
        ));
    }

    #[cfg(unix)]
    mod unix_socket {
        use super::super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::path::PathBuf;

        /// Short per-test directory (sun_path is ~108 bytes).
        fn test_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("hbx-{}-{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            dir
        }

        #[test]
        fn stale_action_only_unlinks_on_refused() {
            use std::io::ErrorKind::*;
            assert_eq!(stale_action(ConnectionRefused), StaleAction::UnlinkAndRebind);
            assert_eq!(stale_action(NotFound), StaleAction::Rebind);
            for kind in [TimedOut, WouldBlock, PermissionDenied, Interrupted, Other] {
                assert_eq!(stale_action(kind), StaleAction::Refuse, "{kind:?}");
            }
        }

        #[tokio::test]
        async fn creates_missing_dir_0700_and_socket_0600() {
            let dir = test_dir("mk");
            let path = dir.join("d.sock");
            let res = bind_listener(&path, show(None)).await.unwrap();
            assert!(matches!(res, BindResult::Listener(_)));
            let dmode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dmode, 0o700);
            let smode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(smode, 0o600);
            drop(res);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn tightens_group_other_bits_on_existing_dir() {
            let dir = test_dir("perm");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = dir.join("d.sock");
            let res = bind_listener(&path, show(None)).await.unwrap();
            assert!(matches!(res, BindResult::Listener(_)));
            let dmode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dmode, 0o700);
            drop(res);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn rejects_symlinked_socket_dir() {
            let base = test_dir("sym");
            let real = base.join("real");
            std::fs::create_dir_all(&real).unwrap();
            let link = base.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let err = bind_listener(&link.join("d.sock"), show(None)).await;
            assert!(err.is_err());
            assert!(!real.join("d.sock").exists());
            let _ = std::fs::remove_dir_all(&base);
        }

        #[tokio::test]
        async fn dead_socket_is_unlinked_and_rebound() {
            let dir = test_dir("dead");
            prepare_socket_dir(&dir).unwrap();
            let path = dir.join("d.sock");
            {
                let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
                drop(l); // file remains, nobody listens -> ECONNREFUSED
            }
            assert!(path.exists());
            let res = bind_listener(&path, show(None)).await.unwrap();
            assert!(matches!(res, BindResult::Listener(_)));
            let smode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(smode, 0o600);
            drop(res);
            let _ = std::fs::remove_dir_all(&dir);
        }

        fn show(account_id: Option<String>) -> IpcMessage {
            IpcMessage::Show { account_id, url: None }
        }

        #[tokio::test]
        async fn live_listener_is_not_removed() {
            let dir = test_dir("live");
            prepare_socket_dir(&dir).unwrap();
            let path = dir.join("d.sock");
            // Live listener that never accepts (slow daemon): connect still
            // succeeds via the backlog, so we must report ExistingInstance.
            let live = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let ino = std::fs::metadata(&path).unwrap().ino();
            let res = bind_listener(&path, show(Some("acct-1".into()))).await.unwrap();
            assert!(matches!(res, BindResult::ExistingInstance));
            assert_eq!(std::fs::metadata(&path).unwrap().ino(), ino);
            // The original listener still owns the path and receives Show.
            let (mut s, _) = live.accept().unwrap();
            match hushbox_core::ipc::read_frame(&mut s).unwrap() {
                IpcMessage::Show { account_id, .. } => {
                    assert_eq!(account_id.as_deref(), Some("acct-1"))
                }
                other => panic!("unexpected {other:?}"),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn quit_waits_until_the_daemon_is_gone() {
            let dir = test_dir("stop");
            let path = dir.join("d.sock");
            assert_eq!(stop_running(&path).await, Ok(false));
            assert!(!path.exists());

            let listener = bind_listener_waiting(&path, Duration::ZERO).await.unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let server = IpcServer::start(listener, tx, AuthState::default());
            let socket = path.clone();
            let daemon = tokio::spawn(async move {
                assert!(matches!(rx.recv().await, Some(IpcEvent::StopRequest)));
                server.stop(&socket).await;
            });
            assert_eq!(stop_running(&path).await, Ok(true));
            daemon.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn update_request_only_reaches_a_running_daemon() {
            let dir = test_dir("upd");
            let path = dir.join("d.sock");
            // No daemon: an error, and nothing is created.
            assert!(send_request(&path, IpcMessage::UpdateRequest).await.is_err());
            assert!(!path.exists());

            let listener = bind_listener_waiting(&path, Duration::ZERO).await.unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let server = IpcServer::start(listener, tx, AuthState::default());
            send_request(&path, IpcMessage::UpdateRequest).await.unwrap();
            assert!(matches!(rx.recv().await, Some(IpcEvent::UpdateRequest)));
            server.stop(&path).await;
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn hand_over_waits_for_the_old_listener_without_show() {
            let dir = test_dir("hand");
            let path = dir.join("d.sock");
            let listener = bind_listener_waiting(&path, Duration::ZERO).await.unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let old = IpcServer::start(listener, tx, AuthState::default());

            // The old daemon still listens: no bind, and no window opens there.
            assert!(bind_listener_waiting(&path, Duration::from_millis(250)).await.is_err());
            assert!(path.exists());
            let waiting = bind_listener_waiting(&path, Duration::from_secs(5));
            let stop = async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                old.stop(&path).await;
            };
            let (new, ()) = tokio::join!(waiting, stop);
            new.unwrap();
            assert!(path.exists());
            assert!(rx.try_recv().is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn non_socket_file_is_not_removed() {
            let dir = test_dir("file");
            prepare_socket_dir(&dir).unwrap();
            let path = dir.join("d.sock");
            std::fs::write(&path, b"keep").unwrap();
            let res = bind_listener(&path, show(None)).await;
            assert!(res.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"keep");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
