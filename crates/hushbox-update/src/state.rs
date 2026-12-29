use crate::version::Version;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    /// A newer release exists. `manual`: this install cannot replace itself,
    /// so the only offer is the release page.
    Available { version: Version, manual: bool },
    Downloading { version: Version, percent: u8 },
    Verifying { version: Version },
    /// Verified, but Gmail or a draft is open: the files are swapped once it
    /// is closed.
    Waiting { version: Version },
    Applying { version: Version },
    Failed { version: Version, reason: String, rolled_back: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    /// The latest release is newer than this build.
    Found { version: Version, manual: bool },
    /// The latest release is not newer (or was withdrawn).
    UpToDate,
    CheckFailed,
    /// The user asked for the update. `manual` is evaluated at that moment.
    Click { manual: bool },
    Progress(u8),
    /// Both files are on disk with the right hashes.
    Downloaded,
    /// Both files report the right version.
    Verified,
    /// As `Verified`, but a window is in use that an install would close.
    Deferred,
    /// That window is gone.
    Free,
    Failed { reason: String, rolled_back: bool },
    /// The new daemon is up.
    Committed,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    None,
    NotifyAvailable { version: Version, manual: bool },
    StartDownload(Version),
    OpenReleasePage(Version),
    Apply(Version),
    NotifyWaiting(Version),
    NotifyFailed { version: Version, reason: String, rolled_back: bool },
    /// Quit at once.
    Quit,
    /// Stop the download, delete the staged files, then quit.
    CancelAndQuit,
    /// The new daemon runs: leave. `stop_new`: the user asked to quit while
    /// the update was being applied, so the new daemon must stop as well.
    HandOver { stop_new: bool },
}

/// Pure updater state machine; the daemon carries out the returned action.
#[derive(Debug)]
pub struct UpdateMachine {
    state: UpdateState,
    quit_pending: bool,
}

impl Default for UpdateMachine {
    fn default() -> Self {
        Self {
            state: UpdateState::Idle,
            quit_pending: false,
        }
    }
}

impl UpdateMachine {
    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    /// A download or an install is running, or waits for a window. The staged
    /// files must be left alone meanwhile.
    pub fn is_busy(&self) -> bool {
        use UpdateState as S;
        matches!(
            self.state,
            S::Downloading { .. } | S::Verifying { .. } | S::Waiting { .. } | S::Applying { .. }
        )
    }

    pub fn handle(&mut self, event: UpdateEvent) -> UpdateAction {
        use UpdateAction as A;
        use UpdateEvent as E;
        use UpdateState as S;
        match (self.state.clone(), event) {
            // Checks never disturb a running update.
            (_, E::CheckFailed) => A::None,
            (_, E::Found { .. } | E::UpToDate) if self.is_busy() => A::None,
            // The same release again keeps the state (a failure stays shown).
            (S::Available { version: v, .. } | S::Failed { version: v, .. }, E::Found { version, .. })
                if v == version =>
            {
                A::None
            }
            (_, E::Found { version, manual }) => {
                self.state = S::Available { version, manual };
                A::NotifyAvailable { version, manual }
            }
            // A withdrawn release is not offered any longer.
            (_, E::UpToDate) => {
                self.state = S::Idle;
                A::None
            }

            (S::Available { version, .. } | S::Failed { version, .. }, E::Click { manual: true }) => {
                self.state = S::Available { version, manual: true };
                A::OpenReleasePage(version)
            }
            (S::Available { version, .. } | S::Failed { version, .. }, E::Click { manual: false }) => {
                self.state = S::Downloading { version, percent: 0 };
                A::StartDownload(version)
            }
            // Nothing to install, or a second click on a running update.
            (_, E::Click { .. }) => A::None,

            (S::Downloading { version, .. }, E::Progress(percent)) => {
                self.state = S::Downloading { version, percent: percent.min(100) };
                A::None
            }
            (S::Downloading { version, .. }, E::Downloaded) => {
                self.state = S::Verifying { version };
                A::None
            }
            (S::Verifying { version }, E::Verified) => {
                self.state = S::Applying { version };
                A::Apply(version)
            }
            (S::Verifying { version }, E::Deferred) => {
                self.state = S::Waiting { version };
                A::NotifyWaiting(version)
            }
            (S::Waiting { version }, E::Free) => {
                self.state = S::Applying { version };
                A::Apply(version)
            }
            (S::Applying { .. }, E::Committed) => {
                self.state = S::Idle;
                A::HandOver { stop_new: self.quit_pending }
            }
            (
                S::Downloading { version, .. } | S::Verifying { version } | S::Applying { version },
                E::Failed { reason, rolled_back },
            ) => {
                self.state = S::Failed { version, reason: reason.clone(), rolled_back };
                if self.quit_pending {
                    A::Quit
                } else {
                    A::NotifyFailed { version, reason, rolled_back }
                }
            }

            // Files are being swapped: finish (or roll back) first.
            (S::Applying { .. }, E::Quit) => {
                self.quit_pending = true;
                A::None
            }
            (S::Downloading { .. } | S::Verifying { .. } | S::Waiting { .. }, E::Quit) => {
                self.state = S::Idle;
                A::CancelAndQuit
            }
            (_, E::Quit) => A::Quit,

            // Late events of a cancelled run.
            (
                _,
                E::Progress(_)
                | E::Downloaded
                | E::Verified
                | E::Deferred
                | E::Free
                | E::Failed { .. }
                | E::Committed,
            ) => A::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UpdateAction as A;
    use UpdateEvent as E;
    use UpdateState as S;

    const V2: Version = Version::new(0, 2, 0);
    const V3: Version = Version::new(0, 3, 0);

    fn machine(events: &[E]) -> UpdateMachine {
        let mut m = UpdateMachine::default();
        for e in events {
            m.handle(e.clone());
        }
        m
    }

    fn found(version: Version) -> E {
        E::Found { version, manual: false }
    }

    const CLICK: E = E::Click { manual: false };

    fn failed() -> E {
        E::Failed { reason: "x".into(), rolled_back: false }
    }

    fn downloading() -> Vec<E> {
        vec![found(V2), CLICK]
    }

    fn verifying() -> Vec<E> {
        [downloading(), vec![E::Downloaded]].concat()
    }

    fn applying() -> Vec<E> {
        [verifying(), vec![E::Verified]].concat()
    }

    fn waiting() -> Vec<E> {
        [verifying(), vec![E::Deferred]].concat()
    }

    #[test]
    fn an_install_waits_for_the_window_in_use() {
        let mut m = machine(&verifying());
        assert_eq!(m.handle(E::Deferred), A::NotifyWaiting(V2));
        assert_eq!(m.state(), &S::Waiting { version: V2 });
        assert_eq!(m.handle(E::Free), A::Apply(V2));
        assert_eq!(m.state(), &S::Applying { version: V2 });
        assert_eq!(m.handle(E::Committed), A::HandOver { stop_new: false });
        // A closed window means nothing when no install waits for it.
        for run in [vec![], vec![found(V2)], downloading(), verifying(), applying()] {
            let mut m = machine(&run);
            let before = m.state().clone();
            assert_eq!(m.handle(E::Free), A::None);
            assert_eq!(m.state(), &before);
        }
        // A swap that fails after the wait can be tried again.
        let mut m = machine(&[waiting(), vec![E::Free]].concat());
        assert!(matches!(m.handle(failed()), A::NotifyFailed { .. }));
        assert_eq!(m.handle(CLICK), A::StartDownload(V2));
    }

    #[test]
    fn full_successful_run() {
        let mut m = UpdateMachine::default();
        assert_eq!(m.handle(found(V2)), A::NotifyAvailable { version: V2, manual: false });
        assert_eq!(m.handle(CLICK), A::StartDownload(V2));
        assert_eq!(m.handle(E::Progress(42)), A::None);
        assert_eq!(m.state(), &S::Downloading { version: V2, percent: 42 });
        assert_eq!(m.handle(E::Downloaded), A::None);
        assert_eq!(m.state(), &S::Verifying { version: V2 });
        assert_eq!(m.handle(E::Verified), A::Apply(V2));
        assert_eq!(m.state(), &S::Applying { version: V2 });
        assert_eq!(m.handle(E::Committed), A::HandOver { stop_new: false });
        assert_eq!(m.state(), &S::Idle);
    }

    #[test]
    fn idle_ignores_no_news_and_clicks() {
        let mut m = UpdateMachine::default();
        for e in [E::UpToDate, E::CheckFailed, CLICK, E::Click { manual: true }] {
            assert_eq!(m.handle(e), A::None);
            assert_eq!(m.state(), &S::Idle);
        }
    }

    #[test]
    fn manual_mode_opens_the_release_page_and_never_downloads() {
        let mut m = UpdateMachine::default();
        m.handle(E::Found { version: V2, manual: true });
        assert_eq!(m.handle(E::Click { manual: true }), A::OpenReleasePage(V2));
        assert_eq!(m.state(), &S::Available { version: V2, manual: true });
        // An install that became read-only after the check.
        let mut m = machine(&[found(V2)]);
        assert_eq!(m.handle(E::Click { manual: true }), A::OpenReleasePage(V2));
        let mut m = machine(&[downloading(), vec![failed()]].concat());
        assert_eq!(m.handle(E::Click { manual: true }), A::OpenReleasePage(V2));
    }

    #[test]
    fn clicks_and_checks_during_a_run_are_ignored() {
        for run in [downloading(), verifying(), waiting(), applying()] {
            let mut m = machine(&run);
            let before = m.state().clone();
            assert!(m.is_busy());
            for e in [CLICK, E::Click { manual: true }, found(V3), E::UpToDate, E::CheckFailed] {
                assert_eq!(m.handle(e), A::None);
                assert_eq!(m.state(), &before);
            }
        }
    }

    #[test]
    fn every_running_state_can_fail_and_retry() {
        for run in [downloading(), verifying(), applying()] {
            let mut m = machine(&run);
            let e = E::Failed { reason: "r".into(), rolled_back: true };
            assert_eq!(
                m.handle(e),
                A::NotifyFailed { version: V2, reason: "r".into(), rolled_back: true }
            );
            assert_eq!(
                m.state(),
                &S::Failed { version: V2, reason: "r".into(), rolled_back: true }
            );
            assert_eq!(m.handle(CLICK), A::StartDownload(V2));
            assert_eq!(m.state(), &S::Downloading { version: V2, percent: 0 });
        }
    }

    #[test]
    fn newer_and_withdrawn_releases() {
        for start in [vec![found(V2)], [downloading(), vec![failed()]].concat()] {
            let mut m = machine(&start);
            let before = m.state().clone();
            assert_eq!(m.handle(found(V2)), A::None);
            assert_eq!(m.handle(E::CheckFailed), A::None);
            assert_eq!(m.state(), &before);
            assert_eq!(m.handle(found(V3)), A::NotifyAvailable { version: V3, manual: false });
            assert_eq!(m.state(), &S::Available { version: V3, manual: false });
            assert_eq!(m.handle(E::UpToDate), A::None);
            assert_eq!(m.state(), &S::Idle);
        }
    }

    #[test]
    fn quit_requests() {
        assert_eq!(machine(&[]).handle(E::Quit), A::Quit);
        assert_eq!(machine(&[found(V2)]).handle(E::Quit), A::Quit);
        for run in [downloading(), verifying(), waiting()] {
            let mut m = machine(&run);
            assert_eq!(m.handle(E::Quit), A::CancelAndQuit);
            assert_eq!(m.state(), &S::Idle);
            // Events of the cancelled task change nothing.
            for late in [E::Progress(9), E::Downloaded, E::Verified, E::Deferred, E::Free, failed(), E::Committed] {
                assert_eq!(m.handle(late), A::None);
                assert_eq!(m.state(), &S::Idle);
            }
        }
        // Applying: deferred to the end of the swap, either way it ends.
        let mut m = machine(&applying());
        assert_eq!(m.handle(E::Quit), A::None);
        assert_eq!(m.handle(E::Committed), A::HandOver { stop_new: true });
        let mut m = machine(&applying());
        assert_eq!(m.handle(E::Quit), A::None);
        assert_eq!(m.handle(failed()), A::Quit);
    }
}
