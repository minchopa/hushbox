use hushbox_core::ipc::{read_frame, write_frame, IpcError, IpcMessage};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(unix)]
type Conn = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type Conn = interprocess::local_socket::Stream;

pub struct IpcClient {
    writer: Arc<Mutex<Conn>>,
    account_id: String,
    mode: hushbox_core::ipc::ViewerMode,
    _local_only: (),
}

#[cfg(unix)]
fn connect_conn(socket_path: &std::path::Path) -> Result<Conn, String> {
    Conn::connect(socket_path).map_err(|e| format!("ipc connect: {e}"))
}

#[cfg(not(unix))]
fn connect_conn(_socket_path: &std::path::Path) -> Result<Conn, String> {
    win_connect()
}

fn clone_conn(conn: &Conn) -> Result<Conn, String> {
    #[cfg(unix)]
    {
        conn.try_clone().map_err(|e| format!("ipc clone: {e}"))
    }
    #[cfg(not(unix))]
    {
        interprocess::TryClone::try_clone(conn).map_err(|e| format!("ipc clone: {e}"))
    }
}

impl IpcClient {
    pub fn connect(socket_path: &std::path::Path) -> Result<Self, String> {
        let conn = connect_conn(socket_path)?;
        Ok(Self {
            writer: Arc::new(Mutex::new(conn)),
            account_id: String::new(),
            mode: hushbox_core::ipc::ViewerMode::View,
            _local_only: (),
        })
    }

    pub fn with_context(mut self, account_id: String, mode: hushbox_core::ipc::ViewerMode) -> Self {
        self.account_id = account_id;
        self.mode = mode;
        self
    }

    #[allow(dead_code)]
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    #[allow(dead_code)]
    pub fn mode(&self) -> hushbox_core::ipc::ViewerMode {
        self.mode
    }

    pub fn send(&self, msg: &IpcMessage) -> Result<(), String> {
        let mut guard = self.writer.lock().map_err(|_| "ipc lock".to_string())?;
        write_frame(&mut *guard, msg).map_err(|e| format!("ipc send: {e}"))
    }

    /// Waits for the daemon HelloAck on this same authenticated connection.
    /// Reads the first frame on a reader thread over a duplicate handle (the
    /// same authenticated pipe/socket) and applies the deadline with
    /// `mpsc::recv_timeout`, because interprocess named pipes on Windows do
    /// not support socket-style receive timeouts.
    /// Used before any WebView2/Tauri initialization so an invalid token can
    /// never start a WebView child process.
    pub fn wait_for_hello_ack(&self, timeout: Duration) -> Result<(), String> {
        let mut reader = {
            let guard = self.writer.lock().map_err(|_| "ipc lock".to_string())?;
            clone_conn(&guard)?
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let res = match read_frame(&mut reader) {
                Ok(IpcMessage::HelloAck) => Ok(()),
                Ok(_) => Err("unexpected IPC handshake message".to_string()),
                Err(IpcError::Closed) => {
                    Err("daemon rejected viewer authentication".to_string())
                }
                Err(e) => Err(format!("ipc handshake: {e}")),
            };
            let _ = tx.send(res);
        });
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("ipc handshake timed out".to_string())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("ipc handshake reader ended".to_string())
            }
        }
    }

    /// Starts the blocking reader loop in a background thread on a duplicate
    /// handle of the SAME authenticated connection. `on_message` runs on that
    /// thread; `on_closed` runs when the daemon connection closes.
    pub fn start_reader<F, G>(&self, on_message: F, on_closed: G) -> Result<(), String>
    where
        F: Fn(IpcMessage) + Send + 'static,
        G: FnOnce() + Send + 'static,
    {
        let mut reader = {
            let guard = self.writer.lock().map_err(|_| "ipc lock".to_string())?;
            clone_conn(&guard)?
        };
        thread::spawn(move || loop {
            match read_frame(&mut reader) {
                Ok(msg) => on_message(msg),
                // Closed/Io, and also protocol violations (oversized frame,
                // bad JSON/version): the stream can no longer be trusted or
                // re-synchronized, so treat it as a closed daemon connection.
                Err(_) => {
                    on_closed();
                    break;
                }
            }
        });
        Ok(())
    }
}

pub fn send_show_direct(
    socket_path: &std::path::Path,
    account_id: Option<String>,
    url: Option<String>,
) -> Result<(), String> {
    let mut stream = connect_conn(socket_path)?;
    #[cfg(unix)]
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    write_frame(&mut stream, &IpcMessage::Show { account_id, url })
        .map_err(|e| format!("ipc send: {e}"))
}

#[cfg(not(unix))]
fn win_connect() -> Result<Conn, String> {
    use interprocess::local_socket::{ConnectOptions, GenericNamespaced, ToNsName};
    use interprocess::local_socket::traits::StreamCommon as _;
    use hushbox_core::winsec;
    let name = winsec::pipe_name()?
        .to_ns_name::<GenericNamespaced>()
        .map_err(|e| format!("pipe name: {e}"))?;
    let conn = ConnectOptions::new()
        .name(name)
        .connect_sync()
        .map_err(|e| format!("pipe connect: {e}"))?;
    // The pipe name is predictable: before any cookie or token is sent, check
    // that the process serving it runs as this same user.
    let pid = conn
        .peer_creds()
        .map_err(|e| format!("pipe server pid: {e}"))?
        .pid()
        .ok_or("pipe server pid unknown")?;
    if winsec::process_user_sid(pid)? != winsec::current_user_sid()? {
        return Err("pipe server runs as another user".into());
    }
    Ok(conn)
}

pub const HELLO_ACK_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use hushbox_core::cookie::SecretBytes;
    use hushbox_core::ipc::{read_frame, write_frame, IpcMessage, ViewerMode, PROTO_VERSION};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    fn temp_socket(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hushbox-ipc-{}-{}.sock",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn spawn_server<F>(path: &PathBuf, f: F) -> std::thread::JoinHandle<()>
    where
        F: FnOnce(UnixStream) + Send + 'static,
    {
        let listener = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            f(stream);
        })
    }

    fn hello_client(path: &PathBuf) -> IpcClient {
        let client = IpcClient::connect(path)
            .unwrap()
            .with_context("acct-1".to_string(), ViewerMode::View);
        client
            .send(&IpcMessage::Hello {
                proto: PROTO_VERSION,
                token: SecretBytes::new(vec![1u8; 32]),
                account_id: "acct-1".into(),
                mode: ViewerMode::View,
            })
            .unwrap();
        client
    }

    #[test]
    fn hello_ack_normal() {
        let path = temp_socket("ack");
        let server = spawn_server(&path, |mut stream| {
            let msg = read_frame(&mut stream).unwrap();
            assert!(matches!(msg, IpcMessage::Hello { .. }));
            write_frame(&mut stream, &IpcMessage::HelloAck).unwrap();
            std::thread::sleep(Duration::from_millis(80));
        });
        let client = hello_client(&path);
        assert!(client.wait_for_hello_ack(HELLO_ACK_TIMEOUT).is_ok());
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hello_ack_timeout_no_response() {
        let path = temp_socket("timeout");
        let server = spawn_server(&path, |mut stream| {
            let _ = read_frame(&mut stream);
            std::thread::sleep(Duration::from_millis(500));
        });
        let client = hello_client(&path);
        let err = client
            .wait_for_hello_ack(Duration::from_millis(100))
            .unwrap_err();
        assert!(err.contains("timed out"));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hello_ack_timeout_incomplete_frame() {
        let path = temp_socket("partial");
        let server = spawn_server(&path, |mut stream| {
            use std::io::Write;
            let _ = read_frame(&mut stream);
            let _ = stream.write_all(&[10, 0]);
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(500));
        });
        let client = hello_client(&path);
        let err = client
            .wait_for_hello_ack(Duration::from_millis(100))
            .unwrap_err();
        assert!(err.contains("timed out"));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn oversized_frame_is_rejected_before_alloc() {
        use hushbox_core::ipc::MAX_FRAME_LEN;
        let path = temp_socket("big");
        let server = spawn_server(&path, |mut stream| {
            use std::io::Write;
            let _ = read_frame(&mut stream);
            // Only a header claiming limit+1; no body is ever sent.
            let _ = stream.write_all(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(500));
        });
        let client = hello_client(&path);
        let err = client.wait_for_hello_ack(HELLO_ACK_TIMEOUT).unwrap_err();
        assert!(err.contains("too large"), "{err}");
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reader_reports_closed_on_oversized_frame() {
        use hushbox_core::ipc::MAX_FRAME_LEN;
        let path = temp_socket("bigr");
        let server = spawn_server(&path, |mut stream| {
            use std::io::Write;
            let _ = stream.write_all(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(500));
        });
        let client = IpcClient::connect(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        client
            .start_reader(|_| panic!("no message expected"), move || {
                let _ = tx.send(());
            })
            .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hello_ack_rejected_when_connection_closed() {
        let path = temp_socket("reject");
        let server = spawn_server(&path, |mut stream| {
            let _ = read_frame(&mut stream);
        });
        let client = hello_client(&path);
        let err = client.wait_for_hello_ack(HELLO_ACK_TIMEOUT).unwrap_err();
        assert!(err.contains("rejected") || err.contains("closed"));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
