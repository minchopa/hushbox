//! Release check used by `.github/workflows/release.yml`: verifies a directory
//! of release files with the same code and the same built-in key as the updater.
//!
//! verify_release --check-key              the built-in public key is usable
//! verify_release <dir> <version> [key]    signature, file list and hashes; a
//!                                         key is only given in trial runs

use hushbox_update::install::Binary;
use hushbox_update::sig::TrustedKey;
use hushbox_update::sums::Sums;
use hushbox_update::version::Version;
use sha2::{Digest, Sha256};
use std::path::Path;

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";

fn run() -> Result<String, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (dir, version, key) = match args[..] {
        ["--check-key"] => {
            TrustedKey::production()?;
            return Ok("the built-in public key is usable".into());
        }
        [dir, version] => (dir, version, TrustedKey::production()?),
        [dir, version, key] => (dir, version, TrustedKey::parse(key)?),
        _ => return Err("usage: verify_release --check-key | <dir> <version> [key]".into()),
    };
    let version = Version::parse(version).ok_or("bad version")?;
    let read = |name: &str| std::fs::read(Path::new(dir).join(name)).map_err(|e| format!("{name}: {e}"));

    let text = read("SHA256SUMS")?;
    key.verify(&text, &read("SHA256SUMS.minisig")?)?;
    let sums = Sums::parse(&String::from_utf8(text).map_err(|_| "SHA256SUMS is not text")?)?;

    let mut expected = vec![
        format!("hushbox-{version}-{LINUX}.tar.gz"),
        format!("hushbox-{version}-{WINDOWS}.zip"),
        format!("hushbox-{version}-amd64.deb"),
        format!("hushbox-{version}-setup.exe"),
    ];
    for target in [LINUX, WINDOWS] {
        expected.extend(Binary::SWAP_ORDER.map(|b| b.asset_name(version, target)));
    }
    expected.sort();
    if !sums.names().eq(expected.iter().map(String::as_str)) {
        return Err("SHA256SUMS does not list exactly the eight release files".into());
    }
    for name in &expected {
        if Sha256::digest(read(name)?)[..] != sums.get(name)?[..] {
            return Err(format!("{name}: checksum mismatch"));
        }
    }
    let files = std::fs::read_dir(dir).map_err(|e| e.to_string())?.count();
    if files != expected.len() + 2 {
        return Err(format!("{files} files in the release directory, expected 10"));
    }
    Ok(format!("release {version}: signature, 10 files and 8 checksums are correct"))
}

fn main() {
    match run() {
        Ok(message) => println!("{message}"),
        Err(e) => {
            eprintln!("verify_release: {e}");
            std::process::exit(1);
        }
    }
}
