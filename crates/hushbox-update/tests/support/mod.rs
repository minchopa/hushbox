//! Loopback release server, throwaway signing keys and a fake install dir.
#![allow(dead_code)]

use hushbox_update::fetch::Endpoints;
use hushbox_update::install::{Binary, InstallDir, Probe, TARGET};
use hushbox_update::sig::TrustedKey;
use hushbox_update::version::Version;
use minisign::KeyPair;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub const OLD: Version = Version::new(0, 1, 0);
pub const NEW: Version = Version::new(0, 2, 0);

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Send no Content-Length (the body ends with the connection).
    pub no_length: bool,
    /// Announce this length instead of the real one.
    pub claimed_length: Option<u64>,
}

impl Reply {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self::status(200, body)
    }

    pub fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: Vec::new(), body: body.into(), no_length: false, claimed_length: None }
    }

    pub fn redirect(to: impl Into<String>) -> Self {
        Self::status(302, "").header("Location", to)
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

#[derive(Default)]
struct Shared {
    routes: HashMap<String, Reply>,
    requests: Vec<String>,
}

pub struct Server {
    pub port: u16,
    shared: Arc<Mutex<Shared>>,
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let state = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = state.clone();
                std::thread::spawn(move || serve(stream, &state));
            }
        });
        Self { port, shared }
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn endpoints(&self) -> Endpoints {
        Endpoints::loopback(&self.base()).unwrap()
    }

    pub fn route(&self, path: &str, reply: Reply) {
        self.shared.lock().unwrap().routes.insert(path.into(), reply);
    }

    /// Raw request heads received so far.
    pub fn requests(&self) -> Vec<String> {
        self.shared.lock().unwrap().requests.clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|r| r.split(' ').nth(1).unwrap().to_string())
            .collect()
    }
}

fn serve(mut stream: TcpStream, shared: &Mutex<Shared>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let path = head.split(' ').nth(1).unwrap_or("/").to_string();
    let reply = {
        let mut state = shared.lock().unwrap();
        state.requests.push(head);
        state.routes.get(&path).cloned().unwrap_or_else(|| Reply::status(404, "none"))
    };
    let mut out = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", reply.status);
    if !reply.no_length {
        let length = reply.claimed_length.unwrap_or(reply.body.len() as u64);
        out += &format!("Content-Length: {length}\r\n");
    }
    for (name, value) in &reply.headers {
        out += &format!("{name}: {value}\r\n");
    }
    out += "\r\n";
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.write_all(&reply.body);
}

pub const LATEST: &str = "/repos/minchopa/hushbox/releases/latest";

pub fn asset_path(version: Version, name: &str) -> String {
    format!("/minchopa/hushbox/releases/download/v{version}/{name}")
}

pub fn asset(binary: Binary, version: Version) -> String {
    asset_path(version, &asset_name(binary, version))
}

pub fn asset_name(binary: Binary, version: Version) -> String {
    binary.asset_name(version, TARGET.expect("tests need a supported platform"))
}

/// A "binary": a shell script on Unix, and text `TextProbe` can read anywhere.
pub fn program(binary: Binary, version: Version) -> Vec<u8> {
    format!("#!/bin/sh\necho {} {version}\n", binary.program()).into_bytes()
}

pub fn hash(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Release {
    pub pair: KeyPair,
}

impl Release {
    pub fn new() -> Self {
        Self { pair: KeyPair::generate_unencrypted_keypair().unwrap() }
    }

    pub fn key(&self) -> TrustedKey {
        TrustedKey::parse(&self.pair.pk.to_base64()).unwrap()
    }

    pub fn sign(&self, data: &[u8]) -> Vec<u8> {
        minisign::sign(None, &self.pair.sk, data, None, None).unwrap().into_string().into_bytes()
    }

    /// Serves a correct, signed release.
    pub fn publish(&self, server: &Server, version: Version) {
        let mut sums = String::new();
        for binary in Binary::SWAP_ORDER {
            let body = program(binary, version);
            sums += &format!("{}  {}\n", hash(&body), asset_name(binary, version));
            server.route(&asset(binary, version), Reply::ok(body));
        }
        self.publish_sums(server, version, sums);
        server.route(LATEST, release_json(&format!("v{version}"), false, false));
    }

    pub fn publish_sums(&self, server: &Server, version: Version, sums: String) {
        let signature = self.sign(sums.as_bytes());
        server.route(&asset_path(version, "SHA256SUMS"), Reply::ok(sums));
        server.route(&asset_path(version, "SHA256SUMS.minisig"), Reply::ok(signature));
    }
}

pub fn release_json(tag: &str, draft: bool, prerelease: bool) -> Reply {
    let json = format!(
        r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":{prerelease},"assets":[{{"browser_download_url":"https://evil.example/x"}}]}}"#
    );
    Reply::ok(json).header("ETag", "\"abc\"")
}

/// Temporary install directory holding version `OLD` of both files.
pub struct TestInstall {
    pub dir: PathBuf,
    pub install: InstallDir,
}

impl TestInstall {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("hbx-upd-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        set_mode(&dir, 0o755);
        let this = Self { install: InstallDir::new(&dir), dir };
        for binary in Binary::SWAP_ORDER {
            this.write(&this.install.binary(binary), &program(binary, OLD));
        }
        this
    }

    pub fn write(&self, path: &Path, data: &[u8]) {
        std::fs::write(path, data).unwrap();
        #[cfg(unix)]
        set_mode(path, 0o755);
    }

    pub fn staging(&self) -> PathBuf {
        self.dir.join(".hushbox-update")
    }

    /// Puts version `NEW` into `new/` without a server.
    pub fn stage_new(&self) {
        self.install.prepare_staging().unwrap();
        for binary in Binary::SWAP_ORDER {
            self.write(&self.staging().join("new").join(binary.file_name()), &program(binary, NEW));
        }
    }

    /// Both installed files are exactly the ones of `version`.
    pub fn is_pair(&self, version: Version) -> bool {
        Binary::SWAP_ORDER.iter().all(|b| {
            std::fs::read(self.install.binary(*b)).is_ok_and(|d| d == program(*b, version))
        })
    }
}

impl Drop for TestInstall {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Reads the version out of a fake binary instead of running it.
pub struct TextProbe;

impl Probe for TextProbe {
    async fn version_line(&self, binary: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(binary).map_err(|e| e.to_string())?;
        text.lines()
            .find_map(|l| l.strip_prefix("echo "))
            .map(String::from)
            .ok_or_else(|| "not a program".into())
    }
}
