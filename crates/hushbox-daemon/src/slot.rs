use hushbox_core::ipc::{IpcMessage, ViewerMode};

pub const SPAWN_TIMEOUT_MS: u64 = 15_000;
pub const SHUTDOWN_DEADLINE_MS: u64 = 5_000;
pub const FETCH_TIMEOUT_SECS: u64 = 45;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOpen {
    pub account_id: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    Idle,
    Spawning {
        account_id: String,
        mode: ViewerMode,
    },
    Fetching {
        account_id: String,
    },
    Visible {
        account_id: String,
    },
    Grace {
        account_id: String,
    },
    Stopping {
        account_id: String,
        next: Option<PendingOpen>,
    },
}

impl SlotState {
    pub fn active_account(&self) -> Option<&str> {
        match self {
            SlotState::Idle => None,
            SlotState::Spawning { account_id, .. }
            | SlotState::Fetching { account_id }
            | SlotState::Visible { account_id }
            | SlotState::Grace { account_id }
            | SlotState::Stopping { account_id, .. } => Some(account_id),
        }
    }

    /// Short state name for the log.
    pub fn label(&self) -> &'static str {
        match self {
            SlotState::Idle => "idle",
            SlotState::Spawning { .. } => "spawning",
            SlotState::Fetching { .. } => "fetching",
            SlotState::Visible { .. } => "visible",
            SlotState::Grace { .. } => "grace",
            SlotState::Stopping { .. } => "stopping",
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, SlotState::Idle)
    }

    /// Drops a queued reopen URL when the session changes underneath a
    /// stopping viewer, so the next spawn cannot open a stale account. A
    /// queued open without a URL names no account and stays queued.
    pub fn discard_pending_open(&mut self) -> Option<PendingOpen> {
        match self {
            SlotState::Stopping { next, .. } => next.take_if(|open| open.url.is_some()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotEvent {
    OpenRequest {
        account_id: String,
        url: Option<String>,
    },
    FallbackNeeded {
        account_id: String,
    },
    Hello {
        account_id: String,
        mode: ViewerMode,
    },
    Hidden,
    Shown,
    GraceExpired,
    ShutdownDeadline,
    SpawnTimeout,
    FetchTimeout,
    FetchResultDelivered,
    Exited,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotAction {
    SpawnViewer {
        account_id: String,
        mode: ViewerMode,
        url: Option<String>,
    },
    Send(IpcMessage),
    KillViewer,
    SlotError { kind: String },
    ExitDaemon,
}

fn shutdown_msg() -> IpcMessage {
    IpcMessage::Shutdown {
        deadline_ms: SHUTDOWN_DEADLINE_MS,
    }
}

/// Pure viewer-slot state machine. Timers (grace, spawn timeout, fetch
/// timeout, shutdown deadline) are driven by the controller, which sends
/// `GraceExpired`/`SpawnTimeout`/`FetchTimeout`/`ShutdownDeadline` events.
pub fn transition(
    state: &mut SlotState,
    event: SlotEvent,
    grace_secs: u64,
) -> Vec<SlotAction> {
    let _ = grace_secs;
    use SlotAction as A;
    use SlotEvent as E;
    use SlotState as S;

    match (state.clone(), event) {
        (S::Idle, E::OpenRequest { account_id, url }) => {
            *state = S::Spawning {
                account_id: account_id.clone(),
                mode: ViewerMode::View,
            };
            vec![A::SpawnViewer {
                account_id,
                mode: ViewerMode::View,
                url,
            }]
        }
        (S::Idle, E::FallbackNeeded { account_id }) => {
            *state = S::Fetching {
                account_id: account_id.clone(),
            };
            vec![A::SpawnViewer {
                account_id,
                mode: ViewerMode::Fetch,
                url: None,
            }]
        }
        (S::Idle, E::Quit) => vec![A::ExitDaemon],
        (S::Idle, _) => vec![],

        (S::Spawning { account_id, mode }, E::Hello { account_id: hello_id, mode: hello_mode }) => {
            if hello_id == account_id && hello_mode == mode {
                *state = match mode {
                    ViewerMode::View => S::Visible {
                        account_id: account_id.clone(),
                    },
                    // The settings window never uses this slot.
                    ViewerMode::Fetch | ViewerMode::Settings => S::Fetching { account_id },
                };
            }
            vec![]
        }
        (S::Spawning { account_id, mode }, E::OpenRequest { account_id: new_id, url }) => {
            if new_id == account_id && mode == ViewerMode::View {
                return vec![];
            }
            *state = S::Stopping {
                account_id,
                next: Some(PendingOpen {
                    account_id: new_id,
                    url,
                }),
            };
            vec![A::Send(shutdown_msg())]
        }
        (S::Spawning { .. }, E::SpawnTimeout) => {
            *state = S::Idle;
            vec![
                A::KillViewer,
                A::SlotError {
                    kind: "spawn_timeout".into(),
                },
            ]
        }
        (S::Spawning { .. }, E::Exited) => {
            *state = S::Idle;
            vec![A::SlotError {
                kind: "spawn_exited".into(),
            }]
        }
        (S::Spawning { .. }, E::Quit) => vec![A::ExitDaemon],
        (S::Spawning { .. }, _) => vec![],

        (S::Fetching { account_id }, E::Hello { account_id: hello_id, mode: ViewerMode::Fetch }) => {
            if hello_id != account_id {
                *state = S::Stopping {
                    account_id,
                    next: None,
                };
                return vec![A::Send(shutdown_msg()), A::KillViewer];
            }
            vec![]
        }
        (S::Fetching { account_id }, E::OpenRequest { account_id: new_id, url }) => {
            *state = S::Stopping {
                account_id,
                next: Some(PendingOpen {
                    account_id: new_id,
                    url,
                }),
            };
            vec![A::Send(shutdown_msg())]
        }
        (S::Fetching { account_id }, E::FetchTimeout) => {
            *state = S::Stopping {
                account_id,
                next: None,
            };
            vec![A::Send(shutdown_msg())]
        }
        (S::Fetching { .. }, E::FetchResultDelivered) => vec![],
        (S::Fetching { .. }, E::Exited) => {
            *state = S::Idle;
            vec![]
        }
        (S::Fetching { .. }, E::Quit) => vec![A::ExitDaemon],
        (S::Fetching { .. }, _) => vec![],

        (S::Visible { account_id }, E::OpenRequest { account_id: new_id, url }) => {
            if new_id == account_id {
                vec![A::Send(IpcMessage::Show {
                    account_id: Some(new_id),
                    url,
                })]
            } else {
                *state = S::Stopping {
                    account_id,
                    next: Some(PendingOpen {
                        account_id: new_id,
                        url,
                    }),
                };
                vec![A::Send(shutdown_msg())]
            }
        }
        (S::Visible { account_id }, E::Hidden) => {
            *state = S::Grace { account_id };
            vec![]
        }
        (S::Visible { .. }, E::Shown) => vec![],
        (S::Visible { .. }, E::Exited) => {
            *state = S::Idle;
            vec![]
        }
        (S::Visible { .. }, E::Quit) => vec![A::ExitDaemon],
        (S::Visible { .. }, _) => vec![],

        (S::Grace { account_id }, E::OpenRequest { account_id: new_id, url }) => {
            if new_id == account_id {
                *state = S::Visible {
                    account_id: account_id.clone(),
                };
                vec![A::Send(IpcMessage::Show {
                    account_id: Some(new_id),
                    url,
                })]
            } else {
                *state = S::Stopping {
                    account_id,
                    next: Some(PendingOpen {
                        account_id: new_id,
                        url,
                    }),
                };
                vec![A::Send(shutdown_msg())]
            }
        }
        (S::Grace { account_id }, E::Shown) => {
            *state = S::Visible { account_id };
            vec![]
        }
        (S::Grace { account_id }, E::GraceExpired) => {
            *state = S::Stopping {
                account_id,
                next: None,
            };
            vec![A::Send(shutdown_msg())]
        }
        (S::Grace { .. }, E::Exited) => {
            *state = S::Idle;
            vec![]
        }
        (S::Grace { .. }, E::Quit) => vec![A::ExitDaemon],
        (S::Grace { .. }, _) => vec![],

        (S::Stopping { account_id, next }, E::Exited) => {
            match next {
                Some(pending) => {
                    *state = S::Spawning {
                        account_id: pending.account_id.clone(),
                        mode: ViewerMode::View,
                    };
                    vec![A::SpawnViewer {
                        account_id: pending.account_id,
                        mode: ViewerMode::View,
                        url: pending.url,
                    }]
                }
                None => {
                    let _ = account_id;
                    *state = S::Idle;
                    vec![]
                }
            }
        }
        (S::Stopping { account_id, next }, E::ShutdownDeadline) => {
            let mut actions = vec![A::KillViewer];
            match next {
                Some(pending) => {
                    *state = S::Spawning {
                        account_id: pending.account_id.clone(),
                        mode: ViewerMode::View,
                    };
                    actions.push(A::SpawnViewer {
                        account_id: pending.account_id,
                        mode: ViewerMode::View,
                        url: pending.url,
                    });
                }
                None => {
                    let _ = account_id;
                    *state = S::Idle;
                }
            }
            actions
        }
        (S::Stopping { account_id, next: _ }, E::OpenRequest { account_id: new_id, url }) => {
            *state = S::Stopping {
                account_id,
                next: Some(PendingOpen {
                    account_id: new_id,
                    url,
                }),
            };
            vec![]
        }
        (S::Stopping { .. }, E::Quit) => vec![A::ExitDaemon],
        (S::Stopping { .. }, _) => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(id: &str) -> SlotEvent {
        SlotEvent::OpenRequest {
            account_id: id.into(),
            url: None,
        }
    }

    fn hello(id: &str, mode: ViewerMode) -> SlotEvent {
        SlotEvent::Hello {
            account_id: id.into(),
            mode,
        }
    }

    #[test]
    fn open_hello_visible_hidden_grace_expire_stop_exit() {
        let mut s = SlotState::Idle;
        let actions = transition(&mut s, open("a"), 180);
        assert_eq!(
            s,
            SlotState::Spawning {
                account_id: "a".into(),
                mode: ViewerMode::View
            }
        );
        assert!(matches!(actions[0], SlotAction::SpawnViewer { .. }));

        transition(&mut s, hello("a", ViewerMode::View), 180);
        assert_eq!(
            s,
            SlotState::Visible {
                account_id: "a".into()
            }
        );

        transition(&mut s, SlotEvent::Hidden, 180);
        assert_eq!(s, SlotState::Grace { account_id: "a".into() });

        let actions = transition(&mut s, SlotEvent::GraceExpired, 180);
        assert_eq!(
            s,
            SlotState::Stopping {
                account_id: "a".into(),
                next: None
            }
        );
        assert!(matches!(
            actions[0],
            SlotAction::Send(IpcMessage::Shutdown { deadline_ms: 5000 })
        ));

        transition(&mut s, SlotEvent::Exited, 180);
        assert_eq!(s, SlotState::Idle);
    }

    #[test]
    fn same_account_open_while_visible_sends_show() {
        let mut s = SlotState::Visible {
            account_id: "a".into(),
        };
        let actions = transition(
            &mut s,
            SlotEvent::OpenRequest {
                account_id: "a".into(),
                url: Some("https://mail.google.com/mail/u/0/#inbox/1".into()),
            },
            180,
        );
        assert_eq!(
            s,
            SlotState::Visible {
                account_id: "a".into()
            }
        );
        assert!(matches!(
            &actions[0],
            SlotAction::Send(IpcMessage::Show { url: Some(_), .. })
        ));
    }

    #[test]
    fn grace_open_same_account_restores_without_respawn() {
        let mut s = SlotState::Grace {
            account_id: "a".into(),
        };
        let actions = transition(&mut s, open("a"), 180);
        assert_eq!(
            s,
            SlotState::Visible {
                account_id: "a".into()
            }
        );
        assert!(matches!(
            actions[0],
            SlotAction::Send(IpcMessage::Show { .. })
        ));
    }

    #[test]
    fn switch_account_stops_then_spawns_next() {
        let mut s = SlotState::Visible {
            account_id: "a".into(),
        };
        let actions = transition(&mut s, open("b"), 180);
        assert_eq!(
            s,
            SlotState::Stopping {
                account_id: "a".into(),
                next: Some(PendingOpen {
                    account_id: "b".into(),
                    url: None
                })
            }
        );
        assert!(matches!(
            actions[0],
            SlotAction::Send(IpcMessage::Shutdown { .. })
        ));

        let actions = transition(&mut s, SlotEvent::Exited, 180);
        assert_eq!(
            s,
            SlotState::Spawning {
                account_id: "b".into(),
                mode: ViewerMode::View
            }
        );
        assert!(matches!(
            &actions[0],
            SlotAction::SpawnViewer { account_id, mode: ViewerMode::View, .. } if account_id == "b"
        ));
    }

    #[test]
    fn shutdown_deadline_kills_then_continues() {
        let mut s = SlotState::Stopping {
            account_id: "a".into(),
            next: Some(PendingOpen {
                account_id: "b".into(),
                url: None,
            }),
        };
        let actions = transition(&mut s, SlotEvent::ShutdownDeadline, 180);
        assert_eq!(
            s,
            SlotState::Spawning {
                account_id: "b".into(),
                mode: ViewerMode::View
            }
        );
        assert!(matches!(actions[0], SlotAction::KillViewer));
        assert!(matches!(actions[1], SlotAction::SpawnViewer { .. }));
    }

    #[test]
    fn spawn_timeout_kills_and_reports_error() {
        let mut s = SlotState::Spawning {
            account_id: "a".into(),
            mode: ViewerMode::View,
        };
        let actions = transition(&mut s, SlotEvent::SpawnTimeout, 180);
        assert_eq!(s, SlotState::Idle);
        assert!(matches!(actions[0], SlotAction::KillViewer));
        assert!(matches!(actions[1], SlotAction::SlotError { .. }));
    }

    #[test]
    fn fetch_lifecycle_and_open_priority() {
        let mut s = SlotState::Idle;
        let actions = transition(
            &mut s,
            SlotEvent::FallbackNeeded {
                account_id: "a".into(),
            },
            180,
        );
        assert_eq!(
            s,
            SlotState::Fetching {
                account_id: "a".into()
            }
        );
        assert!(matches!(
            &actions[0],
            SlotAction::SpawnViewer {
                mode: ViewerMode::Fetch,
                ..
            }
        ));
        transition(&mut s, hello("a", ViewerMode::Fetch), 180);
        assert_eq!(
            s,
            SlotState::Fetching {
                account_id: "a".into()
            }
        );
        transition(&mut s, SlotEvent::FetchResultDelivered, 180);
        assert_eq!(
            s,
            SlotState::Fetching {
                account_id: "a".into()
            }
        );
        transition(&mut s, SlotEvent::Exited, 180);
        assert_eq!(s, SlotState::Idle);

        transition(
            &mut s,
            SlotEvent::FallbackNeeded {
                account_id: "a".into(),
            },
            180,
        );
        let actions = transition(&mut s, open("a"), 180);
        assert!(matches!(
            s,
            SlotState::Stopping { next: Some(_), .. }
        ));
        assert!(matches!(
            actions[0],
            SlotAction::Send(IpcMessage::Shutdown { .. })
        ));
    }

    #[test]
    fn fetch_timeout_stops() {
        let mut s = SlotState::Fetching {
            account_id: "a".into(),
        };
        transition(&mut s, SlotEvent::FetchTimeout, 180);
        assert_eq!(
            s,
            SlotState::Stopping {
                account_id: "a".into(),
                next: None
            }
        );
    }

    #[test]
    fn unexpected_exit_returns_idle() {
        for state in [
            SlotState::Visible {
                account_id: "a".into(),
            },
            SlotState::Grace {
                account_id: "a".into(),
            },
        ] {
            let mut s = state;
            transition(&mut s, SlotEvent::Exited, 180);
            assert_eq!(s, SlotState::Idle);
        }
    }

    #[test]
    fn quit_requests_daemon_exit() {
        let mut s = SlotState::Visible {
            account_id: "a".into(),
        };
        assert_eq!(
            transition(&mut s, SlotEvent::Quit, 180),
            vec![SlotAction::ExitDaemon]
        );
    }

    #[test]
    fn session_change_keeps_a_plain_open() {
        let mut s = SlotState::Fetching { account_id: "main".into() };
        transition(&mut s, open("main"), 180);
        assert!(s.discard_pending_open().is_none());
        let actions = transition(&mut s, SlotEvent::Exited, 180);
        assert!(actions
            .iter()
            .any(|a| matches!(a, SlotAction::SpawnViewer { mode: ViewerMode::View, .. })));
    }

    #[test]
    fn session_change_discards_pending_open_url_before_respawn() {
        let mut s = SlotState::Stopping {
            account_id: "main".into(),
            next: Some(PendingOpen {
                account_id: "main".into(),
                url: Some("https://mail.google.com/mail/u/1/".into()),
            }),
        };
        let discarded = s.discard_pending_open().expect("pending open");
        assert_eq!(
            discarded.url.as_deref(),
            Some("https://mail.google.com/mail/u/1/")
        );
        assert_eq!(
            s,
            SlotState::Stopping {
                account_id: "main".into(),
                next: None
            }
        );
        let actions = transition(&mut s, SlotEvent::Exited, 180);
        assert_eq!(s, SlotState::Idle);
        assert!(!actions
            .iter()
            .any(|a| matches!(a, SlotAction::SpawnViewer { .. })));

        let mut deadline = SlotState::Stopping {
            account_id: "main".into(),
            next: Some(PendingOpen {
                account_id: "main".into(),
                url: Some("https://mail.google.com/mail/u/2/".into()),
            }),
        };
        deadline.discard_pending_open();
        let actions = transition(&mut deadline, SlotEvent::ShutdownDeadline, 180);
        assert_eq!(deadline, SlotState::Idle);
        assert!(!actions
            .iter()
            .any(|a| matches!(a, SlotAction::SpawnViewer { .. })));
    }
}
