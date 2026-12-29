//! Staging, the two-file swap, hand-over to the new daemon and rollback.
//!
//! Everything lives in `<install dir>/.hushbox-update/` (same file system, so
//! renames are atomic): `new/` holds downloaded files, `old/` the replaced
//! ones, `journal.json` how far a swap got, `lock` is held while a swap runs.
//! OS-dependent steps are behind the `Probe`, `FileOps` and `Launcher` traits.

use crate::fetch::{download, fetch_sums, Endpoints, MAX_BINARY_BYTES};
use crate::sig::TrustedKey;
use crate::version::Version;
use serde::{Deserialize, Serialize};
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const STAGING_DIR: &str = ".hushbox-update";
/// Windows virus scanners hold a new file for seconds, not moments.
const PATIENT_TRIES: u32 = 50;
const PATIENT_DELAY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binary {
    Viewer,
    Daemon,
}

impl Binary {
    /// Swap order. The daemon comes last, so an interrupted swap leaves the
    /// old daemon in place as long as possible.
    pub const SWAP_ORDER: [Binary; 2] = [Binary::Viewer, Binary::Daemon];

    /// Program name, as printed by `--version`.
    pub fn program(self) -> &'static str {
        match self {
            Binary::Viewer => "hushbox-viewer",
            Binary::Daemon => "hushbox-daemon",
        }
    }

    pub fn file_name(self) -> String {
        format!("{}{}", self.program(), std::env::consts::EXE_SUFFIX)
    }

    /// Name of the raw binary asset of a release.
    pub fn asset_name(self, version: Version, target: &str) -> String {
        let suffix = if target.contains("windows") { ".exe" } else { "" };
        format!("{}-{version}-{target}{suffix}", self.program())
    }
}

/// Release target this build can replace itself with.
pub const TARGET: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")) {
    Some("x86_64-unknown-linux-gnu")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("x86_64-pc-windows-msvc")
} else {
    None
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Files are being replaced.
    Swapping,
    /// Both files are replaced; the new daemon has not reported yet.
    Swapped,
    /// The new daemon reached `ready`.
    Committed,
    /// The update failed and the old files are being put back. Stays until
    /// both are.
    RollingBack,
    /// The old files are back in place.
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub from: String,
    pub to: String,
    pub phase: Phase,
    /// Process that wrote the phase.
    #[serde(default)]
    pub pid: u32,
}

impl Journal {
    /// A swap was started and neither finished nor undone.
    pub fn is_open(&self) -> bool {
        matches!(self.phase, Phase::Swapping | Phase::Swapped | Phase::RollingBack)
    }
}

// ---------------------------------------------------------------- OS access

pub trait Probe {
    /// First output line of `<binary> --version`.
    fn version_line(&self, binary: &Path) -> impl Future<Output = Result<String, String>> + Send;
}

pub struct SystemProbe {
    pub timeout: Duration,
}

impl Default for SystemProbe {
    fn default() -> Self {
        // A scanner may look at the whole file before its first start.
        Self { timeout: Duration::from_secs(60) }
    }
}

impl Probe for SystemProbe {
    async fn version_line(&self, binary: &Path) -> Result<String, String> {
        use tokio::io::AsyncReadExt;
        let mut command = tokio::process::Command::new(binary);
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let run = async {
            let mut tries = 0;
            let mut child = loop {
                match command.spawn() {
                    Ok(child) => break child,
                    // On Unix another thread forked while the file was still
                    // open for writing: that copy closes within moments.
                    Err(e) if is_held(&e) && tries < PATIENT_TRIES => {
                        tries += 1;
                        tokio::time::sleep(PATIENT_DELAY).await;
                    }
                    Err(e) => return Err(format!("start: {e}")),
                }
            };
            let mut out = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                stdout
                    .take(4096)
                    .read_to_end(&mut out)
                    .await
                    .map_err(|e| format!("read: {e}"))?;
            }
            let status = child.wait().await.map_err(|e| format!("wait: {e}"))?;
            if !status.success() {
                return Err(format!("--version failed: {status}"));
            }
            Ok(String::from_utf8_lossy(&out).lines().next().unwrap_or("").to_string())
        };
        tokio::time::timeout(self.timeout, run)
            .await
            .map_err(|_| "--version timed out".to_string())?
    }
}

/// Version printed by one of our binaries, `None` if it is not one of ours.
async fn probe_version(probe: &impl Probe, path: &Path, binary: Binary) -> Result<Option<Version>, String> {
    let line = probe.version_line(path).await?;
    Ok(line
        .strip_prefix(binary.program())
        .and_then(|rest| rest.strip_prefix(' '))
        .and_then(Version::parse))
}

pub trait FileOps {
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }
    /// Virus scanners and indexers hold files open for a while.
    fn retry_delay(&self) -> Duration {
        PATIENT_DELAY
    }
    fn rename_tries(&self) -> u32 {
        if cfg!(windows) { PATIENT_TRIES } else { 5 }
    }
}

pub struct SystemFiles;
impl FileOps for SystemFiles {}

fn rename_with_retry(ops: &impl FileOps, from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 1;
    loop {
        match ops.rename(from, to) {
            // A scanner has taken the file away: it will not come back.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) if tries < ops.rename_tries() => {
                tries += 1;
                std::thread::sleep(ops.retry_delay());
            }
            result => return result,
        }
    }
}

/// The file is there, but something else has it open or looks at it first.
fn is_held(e: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    e.kind() == io::ErrorKind::ExecutableFileBusy
        || cfg!(windows)
            && matches!(e.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION))
}

/// Repeats a step on files that a scanner may hold. For async callers.
async fn patiently<T>(mut step: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut tries = 1;
    loop {
        match step() {
            Err(_) if cfg!(windows) && tries < PATIENT_TRIES => {
                tries += 1;
                tokio::time::sleep(PATIENT_DELAY).await;
            }
            result => return result,
        }
    }
}

/// How one file is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapMode {
    /// Unix: keep a second link in `old/`, then rename over the original. The
    /// original path exists at every moment.
    LinkOver,
    /// Windows: a running exe can be renamed but not replaced, so move it to
    /// `old/` first.
    MoveAside,
}

impl SwapMode {
    pub const NATIVE: SwapMode = if cfg!(windows) { SwapMode::MoveAside } else { SwapMode::LinkOver };
}

pub trait Launcher {
    type Process;
    fn launch(&self, daemon: &Path, args: &[String]) -> io::Result<Self::Process>;
    fn has_exited(&self, process: &mut Self::Process) -> bool;
    /// Ends the process and waits until it is gone.
    fn kill(&self, process: &mut Self::Process);
}

pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    type Process = std::process::Child;

    /// Starts the daemon detached from this process. It keeps our stdout and
    /// stderr, so its log goes where ours went.
    fn launch(&self, daemon: &Path, args: &[String]) -> io::Result<Self::Process> {
        let mut command = std::process::Command::new(daemon);
        command.args(args).stdin(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid is async-signal-safe and touches no memory.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        command.spawn()
    }

    fn has_exited(&self, process: &mut Self::Process) -> bool {
        !matches!(process.try_wait(), Ok(None))
    }

    fn kill(&self, process: &mut Self::Process) {
        let _ = process.kill();
        let _ = process.wait();
    }
}

impl SystemLauncher {
    /// Asks the daemon to quit the normal way (Windows has no such signal for
    /// a detached process, so it is ended there).
    pub fn request_stop(&self, process: &mut std::process::Child) {
        #[cfg(unix)]
        // SAFETY: the child has not been waited for, so its pid is still ours.
        unsafe {
            libc::kill(process.id() as i32, libc::SIGTERM);
        }
        #[cfg(not(unix))]
        self.kill(process);
    }
}

// ------------------------------------------------------------- install dir

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyError {
    pub reason: String,
    /// The old pair is in place again. `false` means the rollback failed or
    /// could not begin: `old/` is kept for the next attempt or start.
    pub rolled_back: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageEvent {
    Progress(u8),
    Downloaded,
}

#[derive(Debug, Clone, Copy)]
pub struct HandoverLimits {
    /// Time the new daemon has to reach `ready`.
    pub ready: Duration,
    /// Extra time when it has claimed the hand-over but not written it yet.
    pub claimed: Duration,
    pub poll: Duration,
}

impl Default for HandoverLimits {
    fn default() -> Self {
        Self {
            ready: Duration::from_secs(60),
            claimed: Duration::from_secs(5),
            poll: Duration::from_millis(100),
        }
    }
}

/// Exclusive right to change the installed files; released on drop, also when
/// the process dies.
#[derive(Debug)]
pub struct UpdateLock(#[allow(dead_code)] fs::File);

/// Directory that holds both binaries. Determine it once at start-up: on Linux
/// `current_exe()` follows renames.
#[derive(Debug, Clone)]
pub struct InstallDir {
    dir: PathBuf,
}

impl InstallDir {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn binary(&self, binary: Binary) -> PathBuf {
        self.dir.join(binary.file_name())
    }

    fn staging(&self) -> PathBuf {
        self.dir.join(STAGING_DIR)
    }

    fn new_dir(&self) -> PathBuf {
        self.staging().join("new")
    }

    fn old_dir(&self) -> PathBuf {
        self.staging().join("old")
    }

    fn staged(&self, binary: Binary) -> PathBuf {
        self.new_dir().join(binary.file_name())
    }

    fn backup(&self, binary: Binary) -> PathBuf {
        self.old_dir().join(binary.file_name())
    }

    fn journal_path(&self) -> PathBuf {
        self.staging().join("journal.json")
    }

    /// Exists while the hand-over is undecided. Both daemons try to rename it
    /// to their own name; exactly one succeeds.
    fn pending_marker(&self) -> PathBuf {
        self.staging().join("handover.pending")
    }

    fn claimed_marker(&self) -> PathBuf {
        self.staging().join("handover.claimed")
    }

    fn aborted_marker(&self) -> PathBuf {
        self.staging().join("handover.aborted")
    }

    /// `Err(reason)`: this install must be updated by hand.
    pub fn can_self_install(&self) -> Result<(), String> {
        if TARGET.is_none() {
            return Err("no release binaries for this platform".into());
        }
        if self.dir.join(".cargo-lock").exists() {
            return Err("cargo build directory".into());
        }
        for binary in Binary::SWAP_ORDER {
            let path = self.binary(binary);
            let meta = fs::symlink_metadata(&path)
                .map_err(|_| format!("{} is missing", binary.file_name()))?;
            if !meta.is_file() {
                return Err(format!("{} is not a regular file", binary.file_name()));
            }
            #[cfg(unix)]
            if !owned_by_me(&meta) {
                return Err(format!("{} belongs to another user", binary.file_name()));
            }
        }
        let meta = fs::symlink_metadata(&self.dir).map_err(|e| format!("install dir: {e}"))?;
        if !meta.is_dir() {
            return Err("install dir is not a directory".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !owned_by_me(&meta) {
                return Err("install dir belongs to another user".into());
            }
            if meta.mode() & 0o002 != 0 {
                return Err("install dir is writable by everyone".into());
            }
        }
        if !is_writable(&self.dir) {
            return Err("install dir is not writable".into());
        }
        match fs::symlink_metadata(self.staging()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => check_private_dir(&self.staging()),
        }
    }

    /// Creates the staging directory and an empty `new/`.
    pub fn prepare_staging(&self) -> Result<(), String> {
        private_dir(&self.staging())?;
        self.clear_staged()?;
        private_dir(&self.new_dir())
    }

    /// Deletes downloaded files, including partial ones.
    pub fn clear_staged(&self) -> Result<(), String> {
        remove_dir(&self.new_dir())
    }

    /// Downloads and verifies both files into `new/`. On any error `new/` is
    /// removed and the installed files were not touched. If this future is
    /// dropped, call `clear_staged`.
    pub async fn stage(
        &self,
        endpoints: &Endpoints,
        key: &TrustedKey,
        current: Version,
        version: Version,
        probe: &impl Probe,
        mut report: impl FnMut(StageEvent),
    ) -> Result<(), String> {
        if version <= current {
            return Err("not a newer version".into());
        }
        let result = async {
            patiently(|| self.prepare_staging()).await?;
            let target = TARGET.ok_or("no release binaries for this platform")?;
            let client = endpoints.client(current).await?;
            let sums = fetch_sums(&client, endpoints, key, version).await?;
            let wanted = Binary::SWAP_ORDER.map(|b| (b, b.asset_name(version, target)));
            // Both entries must exist before anything big is downloaded.
            for (_, name) in &wanted {
                sums.get(name)?;
            }
            for (i, (binary, name)) in wanted.iter().enumerate() {
                let part = self.staged(*binary).with_extension("part");
                download(
                    &client,
                    &endpoints.asset_url(version, name),
                    &part,
                    &sums.get(name)?,
                    MAX_BINARY_BYTES,
                    |p| report(StageEvent::Progress((i * 50) as u8 + p / 2)),
                )
                .await
                .map_err(|e| format!("{name}: {e}"))?;
                set_executable(&part).map_err(|e| format!("{name}: {e}"))?;
                patiently(|| {
                    fs::rename(&part, self.staged(*binary)).map_err(|e| format!("{name}: store: {e}"))
                })
                .await?;
            }
            report(StageEvent::Downloaded);
            for (binary, name) in &wanted {
                let found = probe_version(probe, &self.staged(*binary), *binary)
                    .await
                    .map_err(|e| format!("{name}: {e}"))?;
                if found != Some(version) {
                    return Err(format!("{name}: reports another version"));
                }
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = patiently(|| self.clear_staged()).await;
        }
        result
    }

    /// The journal, unless there is none or the staging directory cannot be
    /// trusted.
    pub fn read_journal(&self) -> Option<Journal> {
        check_private_dir(&self.staging()).ok()?;
        serde_json::from_slice(&fs::read(self.journal_path()).ok()?).ok()
    }

    /// The journal of an update that is neither finished nor undone. While
    /// there is one, `old/` must not be deleted. A journal that cannot be read
    /// is an error as long as there are backups it may speak of.
    ///
    /// `committed` closes the update for the new version only. If the old
    /// version `me` still runs and has its backups, the new daemon died after
    /// it committed and the rollback could not begin.
    fn open_journal(&self, me: Version) -> Result<Option<Journal>, String> {
        let has_backups = || Binary::SWAP_ORDER.iter().any(|b| self.backup(*b).exists());
        let parsed = match fs::read(self.journal_path()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => Err(e.to_string()),
            Ok(data) => serde_json::from_slice::<Journal>(&data).map_err(|e| e.to_string()),
        };
        match parsed {
            Ok(journal) => {
                let failed_commit =
                    journal.phase == Phase::Committed && journal.from == me.to_string() && has_backups();
                Ok(Some(journal).filter(|j| j.is_open() || failed_commit))
            }
            Err(_) if !has_backups() => Ok(None),
            Err(e) => Err(format!("journal: {e}")),
        }
    }

    fn write_journal(&self, from: Version, to: Version, phase: Phase) -> Result<(), String> {
        let journal = Journal {
            from: from.to_string(),
            to: to.to_string(),
            phase,
            pid: std::process::id(),
        };
        let write = || -> io::Result<()> {
            let tmp = self.staging().join("journal.tmp");
            let mut file = fs::File::create(&tmp)?;
            io::Write::write_all(&mut file, &serde_json::to_vec(&journal)?)?;
            file.sync_all()?;
            drop(file);
            rename_with_retry(&SystemFiles, &tmp, &self.journal_path())?;
            sync_dir(&self.staging())
        };
        write().map_err(|e| format!("journal: {e}"))
    }

    /// Takes the lock if it is free. The staging directory must exist.
    pub fn try_lock(&self) -> Result<Option<UpdateLock>, String> {
        check_private_dir(&self.staging())?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.staging().join("lock"))
            .map_err(|e| format!("update lock: {e}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(UpdateLock(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(format!("update lock: {e}")),
        }
    }

    // ------------------------------------------------------- swap, rollback

    /// Replaces both files by the staged ones. On error the old files are put
    /// back before this returns. If an earlier update is still half undone,
    /// this only completes that rollback and returns an error.
    pub fn swap(
        &self,
        _lock: &UpdateLock,
        from: Version,
        to: Version,
        ops: &impl FileOps,
        mode: SwapMode,
    ) -> Result<(), ApplyError> {
        let untouched = |reason: String| ApplyError { reason, rolled_back: true };
        // Before anything else: `old/` may hold the only copy of an old file.
        match self.finish_rollback(from, ops, mode) {
            Ok(false) => {}
            // Restoring may have moved files over the staged ones.
            Ok(true) => return Err(untouched("an earlier failed update was undone first; try again".into())),
            Err(reason) => return Err(ApplyError { reason, rolled_back: false }),
        }
        for binary in Binary::SWAP_ORDER {
            if !self.staged(binary).is_file() {
                return Err(untouched(format!("{} is not staged", binary.file_name())));
            }
        }
        remove_dir_patiently(&self.old_dir(), ops)
            .and_then(|()| private_dir(&self.old_dir()))
            .and_then(|()| self.reset_markers())
            .and_then(|()| self.write_journal(from, to, Phase::Swapping))
            .map_err(untouched)?;
        let swapped = Binary::SWAP_ORDER
            .iter()
            .try_for_each(|b| {
                self.swap_one(*b, ops, mode)
                    .map_err(|e| format!("replace {}: {e}", b.file_name()))
            })
            .and_then(|()| self.write_journal(from, to, Phase::Swapped));
        swapped.map_err(|reason| self.roll_back(from, to, reason, ops, mode))
    }

    fn swap_one(&self, binary: Binary, ops: &impl FileOps, mode: SwapMode) -> io::Result<()> {
        let (current, old) = (self.binary(binary), self.backup(binary));
        match mode {
            SwapMode::LinkOver => ops.hard_link(&current, &old)?,
            SwapMode::MoveAside => rename_with_retry(ops, &current, &old)?,
        }
        rename_with_retry(ops, &self.staged(binary), &current)?;
        sync_dir(&self.dir)
    }

    /// Puts every file found in `old/` back, the daemon first.
    fn restore(&self, ops: &impl FileOps, mode: SwapMode) -> Result<(), String> {
        let mut result = Ok(());
        for binary in Binary::SWAP_ORDER.into_iter().rev() {
            if let Err(e) = self.restore_one(binary, ops, mode) {
                result = Err(format!("restore {}: {e}", binary.file_name()));
            }
        }
        result
    }

    fn restore_one(&self, binary: Binary, ops: &impl FileOps, mode: SwapMode) -> io::Result<()> {
        let (current, old) = (self.binary(binary), self.backup(binary));
        if !old.exists() {
            return Ok(());
        }
        if mode == SwapMode::MoveAside && current.exists() {
            // The new exe may still be mapped: move it, do not replace it.
            private_dir(&self.new_dir()).map_err(io::Error::other)?;
            rename_with_retry(ops, &current, &self.staged(binary))?;
        }
        if let Err(e) = rename_with_retry(ops, &old, &current) {
            // Better the new file than none: it can start and repair this.
            if mode == SwapMode::MoveAside && !current.exists() {
                let _ = rename_with_retry(ops, &self.staged(binary), &current);
            }
            return Err(e);
        }
        // Renaming one link of a file over another link of it does nothing.
        match fs::remove_file(&old) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        sync_dir(&self.dir)
    }

    /// Puts the old files back. The journal stays open until both are, even
    /// if the new daemon had already committed. If that cannot be recorded
    /// first, no file is touched: a restore cut off half-way under a
    /// `committed` journal would never be repaired. The caller holds the lock.
    fn undo(&self, from: Version, to: Version, ops: &impl FileOps, mode: SwapMode) -> Result<(), String> {
        self.write_journal(from, to, Phase::RollingBack)
            .map_err(|e| format!("rollback not started: {e}"))?;
        self.restore(ops, mode)?;
        self.write_journal(from, to, Phase::RolledBack)
    }

    /// Completes a rollback that failed half-way or could not begin. Returns
    /// whether there was one. The caller holds the lock.
    fn finish_rollback(&self, me: Version, ops: &impl FileOps, mode: SwapMode) -> Result<bool, String> {
        let Some(journal) = self.open_journal(me)? else {
            return Ok(false);
        };
        let versions = Version::parse(&journal.from).zip(Version::parse(&journal.to));
        match versions {
            Some((from, to)) if from == me => self.undo(from, to, ops, mode).map(|()| true),
            // The old files do not belong to this daemon: `recover` decides.
            _ => Err("an earlier update is unfinished; restart Hushbox".into()),
        }
    }

    /// Before a retry: completes a rollback that failed half-way, so that both
    /// files are the ones of the running version `me` again.
    pub fn repair(&self, me: Version, ops: &impl FileOps, mode: SwapMode) -> Result<(), String> {
        if check_private_dir(&self.staging()).is_err() || matches!(self.open_journal(me), Ok(None)) {
            return Ok(());
        }
        let _lock = self.try_lock()?.ok_or("another update is running")?;
        self.finish_rollback(me, ops, mode).map(|_| ())
    }

    fn roll_back(
        &self,
        from: Version,
        to: Version,
        reason: String,
        ops: &impl FileOps,
        mode: SwapMode,
    ) -> ApplyError {
        match self.undo(from, to, ops, mode) {
            Ok(()) => ApplyError { reason, rolled_back: true },
            Err(e) => ApplyError {
                reason: format!("{reason}; {e}"),
                rolled_back: false,
            },
        }
    }

    // ----------------------------------------------------------- hand-over

    fn reset_markers(&self) -> Result<(), String> {
        for marker in [self.claimed_marker(), self.aborted_marker()] {
            let _ = fs::remove_file(marker);
        }
        fs::write(self.pending_marker(), b"").map_err(|e| format!("hand-over marker: {e}"))
    }

    /// Old daemon, after `swap`: starts the new daemon and waits until it has
    /// committed. If it exits or stays silent it is ended and the old files
    /// are put back.
    #[allow(clippy::too_many_arguments)]
    pub async fn hand_over<L: Launcher>(
        &self,
        _lock: &UpdateLock,
        from: Version,
        to: Version,
        launcher: &L,
        args: &[String],
        limits: HandoverLimits,
        ops: &impl FileOps,
        mode: SwapMode,
    ) -> Result<L::Process, ApplyError> {
        let mut tries = 1;
        let launched = loop {
            match launcher.launch(&self.binary(Binary::Daemon), args) {
                Err(e) if is_held(&e) && tries < PATIENT_TRIES => {
                    tries += 1;
                    tokio::time::sleep(PATIENT_DELAY).await;
                }
                result => break result,
            }
        };
        let mut process = match launched {
            Ok(p) => p,
            Err(e) => {
                let reason = format!("start the new version: {e}");
                return Err(self.roll_back(from, to, reason, ops, mode));
            }
        };
        let mut deadline = tokio::time::Instant::now() + limits.ready;
        let mut claimed = false;
        let reason = loop {
            // A daemon that committed and died right away counts as failed;
            // `old/` is still complete because we hold the lock.
            if launcher.has_exited(&mut process) {
                break "the new version exited during start-up";
            }
            if self.read_journal().is_some_and(|j| j.phase == Phase::Committed) {
                return Ok(process);
            }
            if tokio::time::Instant::now() >= deadline {
                if claimed || fs::rename(self.pending_marker(), self.aborted_marker()).is_ok() {
                    break "the new version did not get ready in time";
                }
                // The new daemon was faster: it is ready and about to write
                // the journal.
                claimed = true;
                deadline += limits.claimed;
            }
            tokio::time::sleep(limits.poll).await;
        };
        launcher.kill(&mut process);
        Err(self.roll_back(from, to, reason.into(), ops, mode))
    }

    /// New daemon, first thing after start: was it really started by an
    /// update from `from` to `me`?
    pub fn expect_handover(&self, from: Version, me: Version) -> Result<(), String> {
        let journal = self.read_journal().ok_or("no update journal")?;
        let matches = journal.phase == Phase::Swapped
            && journal.from == from.to_string()
            && journal.to == me.to_string();
        matches
            .then_some(())
            .ok_or_else(|| "the update journal does not match this start".into())
    }

    /// New daemon, once it is ready. Fails if the old daemon has given up in
    /// the meantime; the caller must exit then.
    pub fn commit(&self, from: Version, me: Version) -> Result<(), String> {
        self.expect_handover(from, me)?;
        // Only the previous version takes the marker away. While it is there, a
        // failure means that something holds it for a moment.
        let mut tries = 1;
        while fs::rename(self.pending_marker(), self.claimed_marker()).is_err() {
            if tries == PATIENT_TRIES || !self.pending_marker().exists() {
                return Err("the previous version has already taken over again".into());
            }
            tries += 1;
            std::thread::sleep(PATIENT_DELAY);
        }
        self.write_journal(from, me, Phase::Committed)
    }

    /// Deletes leftovers of a finished update. Returns `false` when it has to
    /// be tried again: the old daemon is still running, or Windows still
    /// locks its file. Backups the running version `me` may still need for a
    /// rollback are kept.
    pub fn clean_up(&self, me: Version) -> bool {
        if check_private_dir(&self.staging()).is_err() {
            return true;
        }
        let Ok(Some(_lock)) = self.try_lock() else {
            return false;
        };
        if !matches!(self.open_journal(me), Ok(None)) {
            return true;
        }
        for marker in [self.pending_marker(), self.claimed_marker(), self.aborted_marker()] {
            let _ = fs::remove_file(marker);
        }
        remove_dir(&self.new_dir()).is_ok() & remove_dir(&self.old_dir()).is_ok()
    }

    // ------------------------------------------------------------ recovery

    /// Repairs a swap that was cut off (power loss, killed daemon). Call it
    /// before binding the IPC socket, and not in a daemon started by an
    /// update. While another daemon is swapping, this waits up to `wait`.
    pub async fn recover(
        &self,
        me: Version,
        probe: &impl Probe,
        ops: &impl FileOps,
        mode: SwapMode,
        wait: Duration,
    ) -> Result<Recovery, String> {
        let deadline = tokio::time::Instant::now() + wait;
        let _lock = loop {
            if !self.read_journal().is_some_and(|j| j.is_open()) {
                return Ok(Recovery::Nothing);
            }
            if let Some(lock) = self.try_lock()? {
                break lock;
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(Recovery::Busy);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        // Read again: the other daemon may have finished before unlocking.
        let journal = self.read_journal();
        let files = FileState {
            me,
            old_daemon: self.backup(Binary::Daemon).exists(),
            old_viewer: self.backup(Binary::Viewer).exists(),
            viewer: probe_version(probe, &self.binary(Binary::Viewer), Binary::Viewer)
                .await
                .ok()
                .flatten(),
        };
        let plan = recovery_plan(false, journal.as_ref(), &files);
        let versions = journal
            .as_ref()
            .and_then(|j| Some((Version::parse(&j.from)?, Version::parse(&j.to)?)));
        let Some((from, to)) = versions else {
            return Ok(Recovery::Nothing);
        };
        match plan {
            RecoveryPlan::Nothing => Ok(Recovery::Nothing),
            RecoveryPlan::KeepOld => {
                self.undo(from, to, ops, mode)?;
                Ok(Recovery::RolledBack)
            }
            RecoveryPlan::Finish => {
                self.write_journal(from, to, Phase::Committed)?;
                Ok(Recovery::Finished)
            }
            RecoveryPlan::RestoreAndRelaunch => {
                self.undo(from, to, ops, mode)?;
                Ok(Recovery::Relaunch)
            }
            RecoveryPlan::Abandon => {
                self.write_journal(from, to, Phase::RolledBack)?;
                Ok(Recovery::Abandoned)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Nothing,
    /// This is the old version; the old viewer is back.
    RolledBack,
    /// This is the new version with the new viewer; the update stands.
    Finished,
    /// The old pair is back: start the daemon file again and exit.
    Relaunch,
    /// The files match neither side; they were left alone.
    Abandoned,
    /// Another daemon is still swapping files.
    Busy,
}

/// What `recovery_plan` looks at besides the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    /// Version of the running daemon.
    pub me: Version,
    pub old_daemon: bool,
    pub old_viewer: bool,
    /// Version the installed viewer reports, if it runs at all.
    pub viewer: Option<Version>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPlan {
    Nothing,
    KeepOld,
    Finish,
    RestoreAndRelaunch,
    Abandon,
}

/// Decides how to repair an interrupted swap. The running daemon's own version
/// tells which side it is on: with hard links `old/` already holds the daemon
/// a moment before it is replaced.
pub fn recovery_plan(after_update: bool, journal: Option<&Journal>, files: &FileState) -> RecoveryPlan {
    // A daemon started by an update must not decide anything here: it would
    // report success before it is ready.
    if after_update {
        return RecoveryPlan::Nothing;
    }
    let Some(journal) = journal.filter(|j| j.is_open()) else {
        return RecoveryPlan::Nothing;
    };
    let me = files.me.to_string();
    // The daemon is replaced last, so with its backup there was one of the
    // viewer too. If that is gone, a rollback has already put it back.
    let rolling_back = journal.phase == Phase::RollingBack && files.old_daemon;
    let viewer_is_old = files.viewer.is_some_and(|v| v.to_string() == journal.from);
    if me == journal.from {
        RecoveryPlan::KeepOld
    } else if me != journal.to {
        // Another version was installed by hand since.
        RecoveryPlan::Abandon
    } else if rolling_back {
        RecoveryPlan::RestoreAndRelaunch
    } else if files.viewer == Some(files.me) {
        RecoveryPlan::Finish
    } else if files.old_daemon && (files.old_viewer || viewer_is_old) {
        RecoveryPlan::RestoreAndRelaunch
    } else {
        RecoveryPlan::Abandon
    }
}

// ----------------------------------------------------------------- helpers

#[cfg(unix)]
fn owned_by_me(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn is_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: path is a valid NUL-terminated string.
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".hushbox-write-test-{}", std::process::id()));
    let ok = fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// A real directory (no link), ours, closed to everyone else.
fn check_private_dir(dir: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("update directory: {e}"))?;
    if !meta.is_dir() {
        return Err("update directory is a link or a file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !owned_by_me(&meta) || meta.mode() & 0o077 != 0 {
            return Err("update directory is not private".into());
        }
    }
    Ok(())
}

/// Creates `dir` as 0700 or accepts an existing private one.
fn private_dir(dir: &Path) -> Result<(), String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            Err(format!("create update directory: {e}"))
        }
        _ => check_private_dir(dir),
    }
}

/// Removes a directory tree; a link is an error and is not followed.
fn remove_dir(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("update directory: {e}")),
        Ok(meta) if !meta.is_dir() => return Err("update directory is a link or a file".into()),
        Ok(_) => {}
    }
    fs::remove_dir_all(dir).map_err(|e| format!("clear update directory: {e}"))
}

/// The same, waiting for a scanner that still holds one of the files.
fn remove_dir_patiently(dir: &Path, ops: &impl FileOps) -> Result<(), String> {
    let mut tries = 1;
    loop {
        match remove_dir(dir) {
            Err(_) if cfg!(windows) && tries < ops.rename_tries() => {
                tries += 1;
                std::thread::sleep(ops.retry_delay());
            }
            result => return result,
        }
    }
}

#[cfg(unix)]
fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: Version = Version::new(0, 1, 0);
    const NEW: Version = Version::new(0, 2, 0);
    const OTHER: Version = Version::new(0, 5, 0);

    #[test]
    fn asset_names_match_the_release_contract() {
        assert_eq!(
            Binary::Daemon.asset_name(NEW, "x86_64-unknown-linux-gnu"),
            "hushbox-daemon-0.2.0-x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            Binary::Viewer.asset_name(NEW, "x86_64-pc-windows-msvc"),
            "hushbox-viewer-0.2.0-x86_64-pc-windows-msvc.exe"
        );
    }

    #[test]
    fn recovery_plan_table() {
        use Phase::*;
        use RecoveryPlan as P;
        let files = |me, old_viewer, old_daemon, viewer| FileState { me, old_daemon, old_viewer, viewer };
        // (after_update, phase, files, expected)
        let table = [
            // No swap was cut off.
            (false, None, files(OLD, false, false, Some(OLD)), P::Nothing),
            (false, Some(Committed), files(NEW, true, true, Some(NEW)), P::Nothing),
            (false, Some(RolledBack), files(OLD, false, false, Some(OLD)), P::Nothing),
            // I am the old daemon: before, between and just before the last rename.
            (false, Some(Swapping), files(OLD, false, false, Some(OLD)), P::KeepOld),
            (false, Some(Swapping), files(OLD, true, false, Some(NEW)), P::KeepOld),
            (false, Some(Swapping), files(OLD, true, false, None), P::KeepOld),
            (false, Some(Swapping), files(OLD, true, true, Some(NEW)), P::KeepOld),
            // A rollback was cut off after the daemon was back.
            (false, Some(Swapped), files(OLD, true, false, Some(NEW)), P::KeepOld),
            // I am the new daemon with the new viewer.
            (false, Some(Swapping), files(NEW, true, true, Some(NEW)), P::Finish),
            (false, Some(Swapped), files(NEW, true, true, Some(NEW)), P::Finish),
            // New daemon, but the pair does not match.
            (false, Some(Swapped), files(NEW, true, true, Some(OLD)), P::RestoreAndRelaunch),
            (false, Some(Swapped), files(NEW, true, true, None), P::RestoreAndRelaunch),
            // A rollback put back the viewer only.
            (false, Some(Swapped), files(NEW, false, true, Some(OLD)), P::RestoreAndRelaunch),
            (false, Some(RollingBack), files(NEW, false, true, Some(OLD)), P::RestoreAndRelaunch),
            (false, Some(RollingBack), files(NEW, false, true, None), P::RestoreAndRelaunch),
            // ... the daemon only, or nothing at all.
            (false, Some(RollingBack), files(OLD, true, false, Some(NEW)), P::KeepOld),
            (false, Some(RollingBack), files(NEW, true, true, Some(NEW)), P::RestoreAndRelaunch),
            // The pair does not match and there is nothing to restore from.
            (false, Some(Swapped), files(NEW, false, true, None), P::Abandon),
            (false, Some(Swapped), files(NEW, false, false, None), P::Abandon),
            // Somebody installed another version by hand.
            (false, Some(Swapped), files(OTHER, true, true, Some(OTHER)), P::Abandon),
            // Started by the update: never decide here.
            (true, Some(Swapped), files(NEW, true, true, Some(NEW)), P::Nothing),
            (true, Some(Swapped), files(NEW, true, true, Some(OLD)), P::Nothing),
            (true, Some(Swapping), files(OLD, true, false, Some(NEW)), P::Nothing),
        ];
        for (i, (after_update, phase, files, expected)) in table.into_iter().enumerate() {
            let journal = phase.map(|phase| Journal {
                from: OLD.to_string(),
                to: NEW.to_string(),
                phase,
                pid: 0,
            });
            assert_eq!(recovery_plan(after_update, journal.as_ref(), &files), expected, "row {i}");
        }
    }
}
