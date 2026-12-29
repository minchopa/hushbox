//! Swap, hand-over, rollback and recovery on real files.

mod support;

use hushbox_update::install::*;
use hushbox_update::version::Version;
use std::cell::Cell;
use std::io;
use std::path::Path;
use std::time::Duration;
use support::*;

const OTHER: Version = Version::new(0, 3, 0);
const MODES: [SwapMode; 2] = [SwapMode::LinkOver, SwapMode::MoveAside];

/// Works for `budget` operations, then fails until refilled.
struct FlakyFiles {
    budget: Cell<u32>,
    /// Fails for renames into this path only.
    broken_target: Option<std::path::PathBuf>,
    /// Fails for renames of this backup back into place.
    broken_restore: Option<std::path::PathBuf>,
}

impl FlakyFiles {
    fn good() -> Self {
        Self { budget: Cell::new(u32::MAX), broken_target: None, broken_restore: None }
    }

    fn after(budget: u32) -> Self {
        Self { budget: Cell::new(budget), broken_target: None, broken_restore: None }
    }

    fn cannot_restore(t: &TestInstall, binary: Binary) -> Self {
        Self { broken_restore: Some(backup(t, binary)), ..Self::good() }
    }

    fn spend(&self) -> io::Result<()> {
        match self.budget.get() {
            0 => Err(io::Error::other("injected")),
            n => {
                self.budget.set(n - 1);
                Ok(())
            }
        }
    }
}

impl FileOps for FlakyFiles {
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.spend()?;
        std::fs::hard_link(from, to)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.spend()?;
        // Moving the new file in fails, moving the old one back does not.
        if self.broken_target.as_deref() == Some(to) && from.parent().unwrap().ends_with("new") {
            return Err(io::Error::other("injected"));
        }
        if self.broken_restore.as_deref() == Some(from) {
            return Err(io::Error::other("injected"));
        }
        std::fs::rename(from, to)
    }
    fn retry_delay(&self) -> Duration {
        Duration::ZERO
    }
}

/// What the fake new daemon does.
#[derive(Clone, Copy, PartialEq)]
enum NewDaemon {
    Commits,
    CommitsThenDies,
    DiesAtOnce,
    /// As above, and from then on the journal cannot be written.
    CommitsThenDiesJournalBroken,
    DiesAtOnceJournalBroken,
    Hangs,
    /// Claims the hand-over, writes the journal only later.
    ClaimsAtTheDeadline,
}

struct FakeLauncher<'a> {
    install: &'a InstallDir,
    behaviour: NewDaemon,
    killed: Cell<bool>,
}

#[derive(Debug)]
struct FakeProcess {
    polls: u32,
}

impl Launcher for FakeLauncher<'_> {
    type Process = FakeProcess;

    fn launch(&self, daemon: &Path, args: &[String]) -> io::Result<FakeProcess> {
        assert_eq!(daemon, self.install.binary(Binary::Daemon));
        assert_eq!(args, ["--after-update", "0.1.0"]);
        // The new daemon sees a finished swap and nothing committed.
        assert_eq!(self.install.read_journal().unwrap().phase, Phase::Swapped);
        self.install.expect_handover(OLD, NEW).unwrap();
        Ok(FakeProcess { polls: 0 })
    }

    fn has_exited(&self, process: &mut FakeProcess) -> bool {
        process.polls += 1;
        let staging = &self.install.binary(Binary::Daemon).with_file_name(".hushbox-update");
        match self.behaviour {
            NewDaemon::Commits if process.polls == 3 => {
                self.install.commit(OLD, NEW).unwrap();
                false
            }
            NewDaemon::CommitsThenDies => {
                self.install.commit(OLD, NEW).unwrap();
                true
            }
            NewDaemon::CommitsThenDiesJournalBroken => {
                self.install.commit(OLD, NEW).unwrap();
                break_journal(staging);
                true
            }
            NewDaemon::DiesAtOnceJournalBroken => {
                break_journal(staging);
                true
            }
            NewDaemon::ClaimsAtTheDeadline if process.polls == 1 => {
                std::fs::rename(staging.join("handover.pending"), staging.join("handover.claimed")).unwrap();
                false
            }
            NewDaemon::ClaimsAtTheDeadline if process.polls == 20 => {
                let journal = staging.join("journal.json");
                let text = std::fs::read_to_string(&journal).unwrap();
                std::fs::write(&journal, text.replace("swapped", "committed")).unwrap();
                false
            }
            NewDaemon::DiesAtOnce => true,
            _ => false,
        }
    }

    fn kill(&self, _process: &mut FakeProcess) {
        self.killed.set(true);
    }
}

const LIMITS: HandoverLimits = HandoverLimits {
    ready: Duration::from_millis(100),
    claimed: Duration::from_millis(500),
    poll: Duration::from_millis(10),
};

fn args() -> Vec<String> {
    vec!["--after-update".into(), OLD.to_string()]
}

async fn hand_over(t: &TestInstall, behaviour: NewDaemon, mode: SwapMode) -> (Result<(), ApplyError>, bool) {
    hand_over_with(t, behaviour, mode, &FlakyFiles::good()).await
}

async fn hand_over_with(
    t: &TestInstall,
    behaviour: NewDaemon,
    mode: SwapMode,
    ops: &FlakyFiles,
) -> (Result<(), ApplyError>, bool) {
    t.stage_new();
    let lock = lock(t);
    t.install.swap(&lock, OLD, NEW, ops, mode).unwrap();
    assert!(t.is_pair(NEW));
    let launcher = FakeLauncher { install: &t.install, behaviour, killed: Cell::new(false) };
    let result = t
        .install
        .hand_over(&lock, OLD, NEW, &launcher, &args(), LIMITS, ops, mode)
        .await
        .map(|_| ());
    (result, launcher.killed.get())
}

fn phase(t: &TestInstall) -> Phase {
    t.install.read_journal().unwrap().phase
}

/// A process forked by a parallel test shares our lock until it calls exec, so
/// a lock that was just dropped may look taken for a moment.
fn cleans_up(t: &TestInstall, me: Version) -> bool {
    (0..100).any(|_| {
        t.install.clean_up(me) || {
            std::thread::sleep(Duration::from_millis(20));
            false
        }
    })
}

/// Like `cleans_up`: waits out a fork that still shares the last lock.
fn lock(t: &TestInstall) -> UpdateLock {
    (0..100)
        .find_map(|_| {
            t.install.try_lock().unwrap().or_else(|| {
                std::thread::sleep(Duration::from_millis(20));
                None
            })
        })
        .expect("the lock is free")
}

/// Every journal write fails until `mend_journal`; reading still works.
fn break_journal(staging: &Path) {
    std::fs::create_dir(staging.join("journal.tmp")).unwrap();
}

fn mend_journal(t: &TestInstall) {
    std::fs::remove_dir(t.staging().join("journal.tmp")).unwrap();
}

fn backup(t: &TestInstall, binary: Binary) -> std::path::PathBuf {
    t.staging().join("old").join(binary.file_name())
}

/// The new daemon failed and `broken` could not be put back.
async fn partly_rolled_back(behaviour: NewDaemon, mode: SwapMode, broken: Binary) -> TestInstall {
    let t = TestInstall::new();
    let ops = FlakyFiles::cannot_restore(&t, broken);
    let error = hand_over_with(&t, behaviour, mode, &ops).await.0.unwrap_err();
    assert!(!error.rolled_back && error.reason.contains(broken.program()), "{error:?}");
    assert_unfinished(&t, broken);
    t
}

/// `broken` is still the new version, the other file the old one, and the
/// backup of `broken` is untouched even by a clean-up.
fn assert_unfinished(t: &TestInstall, broken: Binary) {
    for me in [OLD, NEW] {
        assert!(cleans_up(t, me), "nothing to wait for");
    }
    assert_eq!(std::fs::read(backup(t, broken)).unwrap(), program(broken, OLD));
    for binary in Binary::SWAP_ORDER {
        let version = if binary == broken { NEW } else { OLD };
        assert_eq!(std::fs::read(t.install.binary(binary)).unwrap(), program(binary, version));
    }
    assert!(t.install.read_journal().unwrap().is_open());
}

const PARTIAL: [(NewDaemon, Binary); 4] = [
    (NewDaemon::DiesAtOnce, Binary::Viewer),
    (NewDaemon::DiesAtOnce, Binary::Daemon),
    // The journal already said `committed` when the rollback began.
    (NewDaemon::CommitsThenDies, Binary::Viewer),
    (NewDaemon::CommitsThenDies, Binary::Daemon),
];

#[tokio::test]
async fn retry_after_a_partial_rollback_restores_the_pair_first() {
    for mode in MODES {
        for (behaviour, broken) in PARTIAL {
            let t = partly_rolled_back(behaviour, mode, broken).await;
            // Still broken: no new swap, the backup stays, however often.
            for _ in 0..2 {
                t.stage_new();
                let ops = FlakyFiles::cannot_restore(&t, broken);
                let error = t.install.swap(&lock(&t), OLD, NEW, &ops, mode).unwrap_err();
                assert!(!error.rolled_back, "{error:?}");
                assert_unfinished(&t, broken);
            }
            // Another running version must not use these backups.
            let error = t.install.swap(&lock(&t), NEW, OTHER, &FlakyFiles::good(), mode).unwrap_err();
            assert!(!error.rolled_back, "{error:?}");
            assert_unfinished(&t, broken);

            // The cause is gone: the old pair comes back, then updates work.
            t.stage_new();
            let error = t.install.swap(&lock(&t), OLD, OTHER, &FlakyFiles::good(), mode).unwrap_err();
            assert!(error.rolled_back, "{error:?}");
            assert!(t.is_pair(OLD));
            let journal = t.install.read_journal().unwrap();
            assert_eq!((journal.phase, journal.to), (Phase::RolledBack, NEW.to_string()));
            t.stage_new();
            t.install.swap(&lock(&t), OLD, NEW, &FlakyFiles::good(), mode).unwrap();
            assert!(t.is_pair(NEW));
        }
    }
}

#[tokio::test]
async fn restart_after_a_partial_rollback_restores_the_pair() {
    for mode in MODES {
        for (behaviour, broken) in PARTIAL {
            let t = partly_rolled_back(behaviour, mode, broken).await;
            // The daemon file that is installed is the one that starts.
            let (me, expected) = match broken {
                Binary::Viewer => (OLD, Recovery::RolledBack),
                Binary::Daemon => (NEW, Recovery::Relaunch),
            };
            let wait = Duration::from_secs(2);
            let ops = FlakyFiles::cannot_restore(&t, broken);
            t.install.recover(me, &TextProbe, &ops, mode, wait).await.unwrap_err();
            assert_unfinished(&t, broken);
            let recovery = t.install.recover(me, &TextProbe, &FlakyFiles::good(), mode, wait).await;
            assert_eq!(recovery.unwrap(), expected, "{mode:?} {broken:?}");
            assert!(t.is_pair(OLD));
            assert_eq!(phase(&t), Phase::RolledBack);
            assert!(cleans_up(&t, OLD));
            assert!(t.is_pair(OLD));
        }
    }
}

/// Neither file came back: the new daemon had failed, so a restart must not
/// declare the update finished.
#[tokio::test]
async fn restart_after_a_rollback_that_restored_nothing() {
    for mode in MODES {
        let t = TestInstall::new();
        t.stage_new();
        let guard = lock(&t);
        t.install.swap(&guard, OLD, NEW, &FlakyFiles::good(), mode).unwrap();
        let launcher =
            FakeLauncher { install: &t.install, behaviour: NewDaemon::DiesAtOnce, killed: Cell::new(false) };
        let error = t
            .install
            .hand_over(&guard, OLD, NEW, &launcher, &args(), LIMITS, &FlakyFiles::after(0), mode)
            .await
            .unwrap_err();
        assert!(!error.rolled_back && t.is_pair(NEW), "{error:?}");
        drop(guard);
        let recovery = t
            .install
            .recover(NEW, &TextProbe, &FlakyFiles::good(), mode, Duration::from_secs(2))
            .await;
        assert_eq!(recovery.unwrap(), Recovery::Relaunch);
        assert!(t.is_pair(OLD));
    }
}

/// The new daemon failed and `rolling_back` could not be recorded.
async fn rollback_not_started(behaviour: NewDaemon, mode: SwapMode) -> TestInstall {
    let t = TestInstall::new();
    // Even a file system that fails at the second file must not matter:
    // nothing may be moved at all.
    let ops = FlakyFiles::cannot_restore(&t, Binary::Viewer);
    let error = hand_over_with(&t, behaviour, mode, &ops).await.0.unwrap_err();
    assert!(!error.rolled_back && error.reason.contains("rollback not started"), "{error:?}");
    assert_not_started(&t, behaviour);
    t
}

/// Both files are still the new ones, both backups exist and the old daemon,
/// which still runs, does not clean them up.
fn assert_not_started(t: &TestInstall, behaviour: NewDaemon) {
    assert!(cleans_up(t, OLD), "nothing to wait for");
    assert!(t.is_pair(NEW));
    for binary in Binary::SWAP_ORDER {
        assert_eq!(std::fs::read(backup(t, binary)).unwrap(), program(binary, OLD));
    }
    let expected = match behaviour {
        NewDaemon::CommitsThenDiesJournalBroken => Phase::Committed,
        _ => Phase::Swapped,
    };
    assert_eq!(phase(t), expected);
}

const NOT_STARTED: [NewDaemon; 2] =
    [NewDaemon::CommitsThenDiesJournalBroken, NewDaemon::DiesAtOnceJournalBroken];

#[tokio::test]
async fn retry_after_a_rollback_that_could_not_be_recorded() {
    for mode in MODES {
        for behaviour in NOT_STARTED {
            let t = rollback_not_started(behaviour, mode).await;
            let good = FlakyFiles::good();
            // Still broken: neither way to retry touches anything.
            for _ in 0..2 {
                t.stage_new();
                let error = t.install.swap(&lock(&t), OLD, NEW, &good, mode).unwrap_err();
                assert!(!error.rolled_back, "{error:?}");
                assert_not_started(&t, behaviour);
                t.install.repair(OLD, &good, mode).unwrap_err();
                assert_not_started(&t, behaviour);
            }
            mend_journal(&t);

            // Now the rollback begins but is cut off: that is on record.
            let ops = FlakyFiles::cannot_restore(&t, Binary::Viewer);
            t.stage_new();
            let error = t.install.swap(&lock(&t), OLD, NEW, &ops, mode).unwrap_err();
            assert!(!error.rolled_back, "{error:?}");
            assert_unfinished(&t, Binary::Viewer);
            assert_eq!(phase(&t), Phase::RollingBack);

            t.stage_new();
            let error = t.install.swap(&lock(&t), OLD, NEW, &good, mode).unwrap_err();
            assert!(error.rolled_back, "{error:?}");
            assert!(t.is_pair(OLD));
            assert_eq!(phase(&t), Phase::RolledBack);
            t.stage_new();
            t.install.swap(&lock(&t), OLD, NEW, &good, mode).unwrap();
            assert!(t.is_pair(NEW));
        }
    }
}

/// Both installed files are new, so it is the new daemon that starts.
#[tokio::test]
async fn restart_after_a_rollback_that_could_not_be_recorded() {
    for mode in MODES {
        for behaviour in NOT_STARTED {
            let t = rollback_not_started(behaviour, mode).await;
            let good = FlakyFiles::good();
            let recover = || t.install.recover(NEW, &TextProbe, &good, mode, Duration::from_secs(2));
            let committed = behaviour == NewDaemon::CommitsThenDiesJournalBroken;
            if committed {
                assert_eq!(recover().await.unwrap(), Recovery::Nothing);
            } else {
                recover().await.unwrap_err();
            }
            assert_not_started(&t, behaviour);

            mend_journal(&t);
            let expected = if committed { Recovery::Nothing } else { Recovery::Finished };
            assert_eq!(recover().await.unwrap(), expected);
            assert_eq!(phase(&t), Phase::Committed);
            for binary in Binary::SWAP_ORDER {
                assert_eq!(std::fs::read(backup(&t, binary)).unwrap(), program(binary, OLD));
            }
            // The new pair runs and stands; only now the backups may go.
            assert!(t.is_pair(NEW));
            assert!(cleans_up(&t, NEW));
            assert!(!t.staging().join("old").exists());
            assert!(t.is_pair(NEW));
        }
    }
}

#[tokio::test]
async fn unreadable_journal_keeps_the_backups() {
    let t = partly_rolled_back(NewDaemon::DiesAtOnce, SwapMode::NATIVE, Binary::Viewer).await;
    std::fs::write(t.staging().join("journal.json"), b"{").unwrap();
    t.stage_new();
    let error = t.install.swap(&lock(&t), OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap_err();
    assert!(!error.rolled_back, "{error:?}");
    assert!(cleans_up(&t, OLD));
    let kept = std::fs::read(backup(&t, Binary::Viewer)).unwrap();
    assert_eq!(kept, program(Binary::Viewer, OLD));
}

#[tokio::test]
async fn download_to_committed() {
    for mode in MODES {
        let (server, release, t) = (Server::start(), Release::new(), TestInstall::new());
        release.publish(&server, NEW);
        t.install.can_self_install().unwrap();
        t.install
            .stage(&server.endpoints(), &release.key(), OLD, NEW, &TextProbe, |_| ())
            .await
            .unwrap();
        let lock = t.install.try_lock().unwrap().unwrap();
        let ops = FlakyFiles::good();
        t.install.swap(&lock, OLD, NEW, &ops, mode).unwrap();
        let launcher =
            FakeLauncher { install: &t.install, behaviour: NewDaemon::Commits, killed: Cell::new(false) };
        t.install
            .hand_over(&lock, OLD, NEW, &launcher, &args(), LIMITS, &ops, mode)
            .await
            .unwrap();
        assert!(!launcher.killed.get());
        assert_eq!(phase(&t), Phase::Committed);
        assert!(t.is_pair(NEW));
        // The new daemon cleans up only after the old one is gone.
        assert!(!t.install.clean_up(NEW));
        assert!(t.staging().join("old").exists());
        drop(lock);
        assert!(cleans_up(&t, NEW));
        assert!(!t.staging().join("old").exists() && !t.staging().join("new").exists());
        assert!(t.is_pair(NEW));
    }
}

#[tokio::test]
async fn failing_new_daemon_is_rolled_back() {
    for mode in MODES {
        for (behaviour, expect) in [
            (NewDaemon::Hangs, "in time"),
            (NewDaemon::DiesAtOnce, "exited"),
            (NewDaemon::CommitsThenDies, "exited"),
        ] {
            let t = TestInstall::new();
            let (result, killed) = hand_over(&t, behaviour, mode).await;
            let error = result.unwrap_err();
            assert!(error.rolled_back && error.reason.contains(expect), "{error:?}");
            assert!(killed);
            assert!(t.is_pair(OLD));
            assert_eq!(phase(&t), Phase::RolledBack);
            // A new daemon that is somehow late can no longer win.
            assert!(t.install.commit(OLD, NEW).is_err());
            assert_eq!(phase(&t), Phase::RolledBack);
        }
    }
}

#[tokio::test]
async fn commit_and_timeout_cannot_both_win() {
    let t = TestInstall::new();
    // Claimed before the deadline, written after it: the update stands.
    let (result, killed) = hand_over(&t, NewDaemon::ClaimsAtTheDeadline, SwapMode::NATIVE).await;
    result.unwrap();
    assert!(!killed && t.is_pair(NEW));

    // Given up by the old daemon first: the new one must not commit.
    let t = TestInstall::new();
    t.stage_new();
    let lock = t.install.try_lock().unwrap().unwrap();
    t.install.swap(&lock, OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap();
    std::fs::rename(
        t.staging().join("handover.pending"),
        t.staging().join("handover.aborted"),
    )
    .unwrap();
    assert!(t.install.commit(OLD, NEW).is_err());
    assert_eq!(phase(&t), Phase::Swapped);
}

#[test]
fn hand_over_needs_a_matching_journal() {
    let t = TestInstall::new();
    assert!(t.install.expect_handover(OLD, NEW).is_err());
    t.stage_new();
    let lock = t.install.try_lock().unwrap().unwrap();
    t.install.swap(&lock, OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap();
    assert!(t.install.commit(OLD, Version::new(0, 3, 0)).is_err());
    assert!(t.install.commit(NEW, NEW).is_err());
    t.install.commit(OLD, NEW).unwrap();
    assert!(t.install.commit(OLD, NEW).is_err());
}

#[test]
fn second_file_failure_restores_the_first() {
    for mode in MODES {
        let t = TestInstall::new();
        t.stage_new();
        let lock = t.install.try_lock().unwrap().unwrap();
        let ops = FlakyFiles {
            budget: Cell::new(u32::MAX),
            broken_target: Some(t.install.binary(Binary::Daemon)),
            broken_restore: None,
        };
        let error = t.install.swap(&lock, OLD, NEW, &ops, mode).unwrap_err();
        assert!(error.rolled_back && error.reason.contains("hushbox-daemon"), "{error:?}");
        assert!(t.is_pair(OLD));
        assert_eq!(phase(&t), Phase::RolledBack);
        // The next attempt works.
        t.stage_new();
        t.install.swap(&lock, OLD, NEW, &FlakyFiles::good(), mode).unwrap();
        assert!(t.is_pair(NEW));
    }
}

/// Stops after every possible number of file operations, as a power cut would,
/// then starts whatever daemon file is installed.
#[tokio::test]
async fn interrupted_swap_converges_to_a_matching_pair() {
    for mode in MODES {
        for budget in 0..4 {
            let t = TestInstall::new();
            t.stage_new();
            let lock = t.install.try_lock().unwrap().unwrap();
            let error = t
                .install
                .swap(&lock, OLD, NEW, &FlakyFiles::after(budget), mode)
                .err();
            drop(lock);
            // Windows only: cut between the two renames of the daemon, there
            // is no daemon that could start. Documented in DESIGN.md.
            if !t.install.binary(Binary::Daemon).exists() {
                assert!(mode == SwapMode::MoveAside && budget == 3);
                continue;
            }
            let me = if std::fs::read(t.install.binary(Binary::Daemon)).unwrap() == program(Binary::Daemon, NEW) {
                NEW
            } else {
                OLD
            };
            let recovery = t
                .install
                .recover(me, &TextProbe, &FlakyFiles::good(), mode, Duration::from_secs(2))
                .await
                .unwrap();
            if budget < 4 && error.is_some_and(|e| !e.rolled_back) {
                assert_eq!(recovery, Recovery::RolledBack, "{mode:?} {budget}");
                assert_eq!(phase(&t), Phase::RolledBack);
            }
            assert!(t.is_pair(me), "{mode:?} {budget} {recovery:?}");
            assert!(!t.install.read_journal().unwrap().is_open());
            assert!(cleans_up(&t, me));
            assert!(t.is_pair(me));
        }
    }
}

#[tokio::test]
async fn recovery_from_a_finished_swap() {
    for mode in MODES {
        // Both files are new, nobody committed: go forward.
        let t = TestInstall::new();
        t.stage_new();
        let lock = t.install.try_lock().unwrap().unwrap();
        t.install.swap(&lock, OLD, NEW, &SystemFiles, mode).unwrap();
        let recover = || t.install.recover(NEW, &TextProbe, &SystemFiles, mode, Duration::from_millis(500));
        // Not while the other daemon is still at it.
        assert_eq!(recover().await.unwrap(), Recovery::Busy);
        assert_eq!(phase(&t), Phase::Swapped);
        drop(lock);
        assert_eq!(recover().await.unwrap(), Recovery::Finished);
        assert_eq!(phase(&t), Phase::Committed);
        assert!(t.is_pair(NEW));
        assert_eq!(recover().await.unwrap(), Recovery::Nothing);

        // The new viewer does not run: back to the old pair.
        let t = TestInstall::new();
        t.stage_new();
        let lock = t.install.try_lock().unwrap().unwrap();
        t.install.swap(&lock, OLD, NEW, &SystemFiles, mode).unwrap();
        drop(lock);
        std::fs::write(t.install.binary(Binary::Viewer), b"").unwrap();
        let recovery = t.install.recover(NEW, &TextProbe, &SystemFiles, mode, Duration::from_secs(2)).await;
        assert_eq!(recovery.unwrap(), Recovery::Relaunch);
        assert!(t.is_pair(OLD));
        assert_eq!(phase(&t), Phase::RolledBack);
    }
}

#[tokio::test]
async fn no_journal_means_no_recovery_and_no_staging_dir() {
    let t = TestInstall::new();
    let r = t.install.recover(OLD, &TextProbe, &SystemFiles, SwapMode::NATIVE, Duration::ZERO).await;
    assert_eq!(r.unwrap(), Recovery::Nothing);
    assert!(t.install.clean_up(OLD));
    assert!(!t.staging().exists());
}

#[test]
fn manual_mode_decisions() {
    let t = TestInstall::new();
    t.install.can_self_install().unwrap();
    std::fs::write(t.dir.join(".cargo-lock"), b"").unwrap();
    assert!(t.install.can_self_install().unwrap_err().contains("cargo"));
    for missing in Binary::SWAP_ORDER {
        let t = TestInstall::new();
        std::fs::remove_file(t.install.binary(missing)).unwrap();
        assert!(t.install.can_self_install().unwrap_err().contains("missing"));
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn manual_mode_for_unsafe_directories() {
        let t = TestInstall::new();
        for (mode, expect) in [(0o555, "not writable"), (0o757, "by everyone"), (0o1777, "by everyone")] {
            // Root may write anywhere, so the first row means nothing there.
            if mode == 0o555 && unsafe { libc::geteuid() } == 0 {
                continue;
            }
            set_mode(&t.dir, mode);
            assert!(t.install.can_self_install().unwrap_err().contains(expect));
        }
        set_mode(&t.dir, 0o755);
        t.install.can_self_install().unwrap();
        // "/" belongs to root.
        assert!(InstallDir::new("/usr/bin").can_self_install().is_err());

        let viewer = t.install.binary(Binary::Viewer);
        std::fs::rename(&viewer, t.dir.join("elsewhere")).unwrap();
        symlink(t.dir.join("elsewhere"), &viewer).unwrap();
        assert!(t.install.can_self_install().unwrap_err().contains("regular file"));
    }

    #[test]
    fn linked_staging_directories_are_refused() {
        let t = TestInstall::new();
        let target = t.dir.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep"), b"x").unwrap();
        symlink(&target, t.staging()).unwrap();
        assert!(t.install.can_self_install().is_err());
        assert!(t.install.prepare_staging().is_err());
        assert!(t.install.try_lock().is_err());
        assert_eq!(t.install.read_journal(), None);
        std::fs::remove_file(t.staging()).unwrap();

        t.install.prepare_staging().unwrap();
        std::fs::remove_dir(t.staging().join("new")).unwrap();
        symlink(&target, t.staging().join("new")).unwrap();
        assert!(t.install.prepare_staging().is_err());
        assert!(target.join("keep").exists());
    }

    #[tokio::test]
    async fn system_probe_runs_the_file() {
        let t = TestInstall::new();
        let file = t.dir.join("prog");
        let run = |script: &str| {
            t.write(&file, script.as_bytes());
            async { SystemProbe::default().version_line(&file).await }
        };
        assert_eq!(run("#!/bin/sh\necho hushbox-daemon 0.2.0 $1\necho more").await.unwrap(), "hushbox-daemon 0.2.0 --version");
        assert!(run("#!/bin/sh\necho hushbox-daemon 0.2.0\nexit 3").await.is_err());
        assert!(run("not an executable").await.is_err());
        t.write(&file, b"#!/bin/sh\nexec sleep 60");
        assert_eq!(SystemProbe::default().timeout, Duration::from_secs(60));
        let quick = SystemProbe { timeout: Duration::from_millis(300) };
        assert!(quick.version_line(&file).await.unwrap_err().contains("timed out"));
    }

    /// Real processes: the "daemon" is a script.
    #[tokio::test]
    async fn real_process_that_never_commits_is_ended() {
        for (script, expect) in [("exit 1", "exited"), ("echo $$ > pid; exec sleep 60", "in time")] {
            let t = TestInstall::new();
            t.stage_new();
            let body = format!("#!/bin/sh\ncd \"$(dirname \"$0\")\"\n{script}\n");
            t.write(&t.staging().join("new/hushbox-daemon"), body.as_bytes());
            let lock = t.install.try_lock().unwrap().unwrap();
            t.install.swap(&lock, OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap();
            let limits = HandoverLimits { ready: Duration::from_millis(700), ..Default::default() };
            let error = t
                .install
                .hand_over(&lock, OLD, NEW, &SystemLauncher, &args(), limits, &SystemFiles, SwapMode::NATIVE)
                .await
                .unwrap_err();
            assert!(error.rolled_back && error.reason.contains(expect), "{error:?}");
            assert!(t.is_pair(OLD));
            if let Ok(pid) = std::fs::read_to_string(t.dir.join("pid")) {
                let pid: i32 = pid.trim().parse().unwrap();
                assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "process still runs");
            }
        }
    }
}

/// A running exe can be moved aside and moved back.
#[cfg(windows)]
#[test]
fn swap_works_while_the_exe_runs() {
    let t = TestInstall::new();
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let daemon = t.install.binary(Binary::Daemon);
    std::fs::copy(system.join("PING.EXE"), &daemon).unwrap();
    let before = std::fs::read(&daemon).unwrap();
    let mut child = std::process::Command::new(&daemon)
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(child.try_wait().unwrap().is_none());
    t.stage_new();
    let lock = t.install.try_lock().unwrap().unwrap();
    t.install.swap(&lock, OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap();
    assert!(t.is_pair(NEW));
    assert!(child.try_wait().unwrap().is_none());
    // The old exe is still mapped, so it cannot be deleted yet.
    t.install.commit(OLD, NEW).unwrap();
    drop(lock);
    assert!(!t.install.clean_up(NEW));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(cleans_up(&t, NEW));
    assert_eq!(std::fs::read(&daemon).unwrap(), program(Binary::Daemon, NEW));
    assert_ne!(before, program(Binary::Daemon, NEW));
}

/// A virus scanner opens new files so that nobody else can touch them, and lets
/// go seconds later.
#[cfg(windows)]
#[tokio::test]
async fn files_held_by_a_scanner_only_delay_the_update() {
    use std::os::windows::fs::OpenOptionsExt;
    let hold = |path: std::path::PathBuf| {
        let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(std::fs::rename(&path, path.with_extension("moved")).is_err(), "it is really held");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            drop(file);
        })
    };
    let t = TestInstall::new();
    t.stage_new();
    let lock = t.install.try_lock().unwrap().unwrap();
    let held = [t.staging().join("new").join(Binary::Viewer.file_name()), t.install.binary(Binary::Daemon)].map(hold);
    t.install.swap(&lock, OLD, NEW, &SystemFiles, SwapMode::NATIVE).unwrap();
    assert!(t.is_pair(NEW));
    held.map(|thread| thread.join().unwrap());

    let marker = hold(t.staging().join("handover.pending"));
    t.install.commit(OLD, NEW).unwrap();
    marker.join().unwrap();

    // The first start of a new program.
    let program = t.dir.join("probe.exe");
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    std::fs::copy(system.join("cmd.exe"), &program).unwrap();
    let scan = hold(program.clone());
    let answer = SystemProbe { timeout: Duration::from_secs(5) }.version_line(&program).await;
    assert!(!answer.is_err_and(|e| e.starts_with("start:")));
    scan.join().unwrap();
}
