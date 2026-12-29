//! The list window: a viewer process of its own (`hushbox-viewer inbox`)
//! without a WebView. It stays while Gmail comes and goes, so closing it only
//! minimizes it and it has no grace period. It shows what the daemon sends and
//! asks the daemon to open mails; it never holds an address or a cookie.

use crate::ipc::IpcEvent;
use crate::poller::PollState;
use crate::slot::{self, SlotState};
use crate::tray::TrayCommand;
use crate::{viewer, Daemon};
use hushbox_core::inbox::{newest, InboxAccount, InboxState, InboxStatus, INBOX_PROFILE_ID};
use hushbox_core::ipc::{IpcMessage, ViewerMode};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant as StdInstant};
use tokio::sync::mpsc;
use tokio::time::Instant;

const STOP_WAIT: Duration = Duration::from_secs(3);

/// Brings a running list window to the front without the main loop, which can
/// wait several seconds for a slow network.
#[derive(Clone, Default)]
pub struct Door(Arc<Mutex<Option<mpsc::Sender<IpcMessage>>>>);

impl Door {
    fn set(&self, out: Option<mpsc::Sender<IpcMessage>>) {
        if let Ok(mut door) = self.0.lock() {
            *door = out;
        }
    }

    fn show(&self) -> bool {
        let show = IpcMessage::Show { account_id: None, url: None };
        self.0.lock().is_ok_and(|door| door.as_ref().is_some_and(|out| out.try_send(show).is_ok()))
    }

    /// Passes on what `from` brings, except requests that `show` has answered.
    pub fn guard<T: Asks>(&self, mut from: mpsc::UnboundedReceiver<T>) -> mpsc::UnboundedReceiver<T> {
        let (to, rest) = mpsc::unbounded_channel();
        let door = self.clone();
        tokio::spawn(async move {
            while let Some(request) = from.recv().await {
                if !(request.asks_for_the_list() && door.show()) && to.send(request).is_err() {
                    break;
                }
            }
        });
        rest
    }
}

pub trait Asks: Send + 'static {
    fn asks_for_the_list(&self) -> bool;
}

impl Asks for IpcEvent {
    fn asks_for_the_list(&self) -> bool {
        matches!(self, IpcEvent::ClientShow { account_id: None })
    }
}

impl Asks for TrayCommand {
    fn asks_for_the_list(&self) -> bool {
        matches!(self, TrayCommand::Inbox)
    }
}

pub struct InboxWindow {
    proc: viewer::ViewerProc,
    /// None once it has said Hello.
    starting: Option<Instant>,
    last_sent: Option<InboxState>,
    /// The user asked for fresh mail and waits for an answer.
    refresh: bool,
}

impl Daemon {
    pub async fn open_inbox(&mut self) {
        if self.inbox.is_some() {
            self.door.show();
            return;
        }
        match viewer::spawn_viewer(&self.auth, INBOX_PROFILE_ID, ViewerMode::Inbox, None, false, None).await {
            Ok(proc) => {
                println!("[daemon] inbox_open pid={}", proc.pid);
                self.inbox = Some(InboxWindow {
                    proc,
                    starting: Some(Instant::now()),
                    last_sent: None,
                    refresh: false,
                });
            }
            Err(e) => {
                println!("[daemon] inbox_open_failed error={e}");
                self.open_account("").await;
            }
        }
    }

    pub fn inbox_starting(&self) -> bool {
        self.inbox.as_ref().is_some_and(|w| w.starting.is_some())
    }

    pub fn is_inbox_conn(&self, conn_id: u64) -> bool {
        self.inbox.as_ref().is_some_and(|w| w.proc.conn_id == Some(conn_id))
    }

    pub async fn inbox_hello(&mut self, conn_id: u64, out: mpsc::Sender<IpcMessage>) {
        let Some(window) = self.inbox.as_mut().filter(|w| w.starting.is_some()) else {
            return;
        };
        let _ = out.send(IpcMessage::HelloAck).await;
        window.proc.conn_id = Some(conn_id);
        window.proc.out_tx = Some(out.clone());
        window.starting = None;
        self.door.set(Some(out));
        self.push_inbox().await;
    }

    /// The process ends on its own when its connection is gone.
    pub fn inbox_disconnected(&mut self) {
        self.door.set(None);
        if let Some(window) = self.inbox.as_mut() {
            window.proc.conn_id = None;
            window.proc.out_tx = None;
        }
    }

    pub async fn handle_inbox_message(&mut self, msg: IpcMessage) {
        match msg {
            IpcMessage::InboxOpenMail { account, id } => {
                self.open_mail(&account, Some(id)).await;
                // An account that is gone changes nothing else in the window.
                self.answer_inbox();
            }
            IpcMessage::InboxReply { account, id } => {
                self.reply(&account, id).await;
                self.answer_inbox();
            }
            IpcMessage::InboxOpenGmail => self.open_account("").await,
            IpcMessage::InboxCloseGmail => {
                if matches!(self.slot, SlotState::Visible { .. }) {
                    println!("[daemon] inbox_close_gmail");
                    // The wait starts when the viewer reports that no window
                    // is left; an open draft keeps it running.
                    self.send_to_viewer(IpcMessage::Hide).await;
                }
            }
            IpcMessage::InboxRefresh => {
                self.session.next_poll = StdInstant::now();
                if let Some(window) = self.inbox.as_mut() {
                    window.refresh = true;
                }
            }
            IpcMessage::SettingsRequest => self.open_settings().await,
            IpcMessage::QuitRequest => {
                println!("[daemon] inbox_quit_request");
                self.request_quit().await;
            }
            _ => {}
        }
        self.mark_dirty();
    }

    fn answer_inbox(&mut self) {
        if let Some(window) = self.inbox.as_mut() {
            window.last_sent = None;
        }
    }

    fn inbox_state(&self) -> InboxState {
        let session = &self.session;
        InboxState {
            status: match session.state {
                PollState::Ok => InboxStatus::Ok,
                PollState::Offline { .. } => InboxStatus::Offline,
                PollState::NeedLogin => InboxStatus::NeedLogin,
                PollState::NoCookies | PollState::Stale => InboxStatus::Checking,
            },
            synced_at: session.synced_at,
            accounts: session
                .accounts
                .iter()
                .map(|a| InboxAccount { email: a.email.clone(), unread: a.unread })
                .collect(),
            mails: newest(session.accounts.iter().flat_map(|a| a.mails.iter().cloned()).collect()),
            opening: self.queued_open.is_some()
                || matches!(
                    self.slot,
                    SlotState::Spawning { mode: ViewerMode::View, .. } | SlotState::Stopping { next: Some(_), .. }
                ),
            gmail_open: matches!(self.slot, SlotState::Visible { .. }),
        }
    }

    /// Sends the list when it differs from what the window shows.
    pub async fn push_inbox(&mut self) {
        let Some(out) = self.inbox.as_ref().and_then(|w| w.proc.out_tx.clone()) else {
            return;
        };
        let state = self.inbox_state();
        if let Some(window) = self.inbox.as_mut() {
            if window.last_sent.as_ref() != Some(&state) {
                window.last_sent = Some(state.clone());
                let _ = out.send(IpcMessage::InboxState { state }).await;
            }
        }
    }

    pub async fn tick_inbox(&mut self) {
        let polled = self.session.state == PollState::NeedLogin || !self.session.is_due(StdInstant::now());
        let Some(window) = self.inbox.as_mut() else {
            return;
        };
        if let Ok(Some(status)) = window.proc.child.try_wait() {
            println!("[daemon] inbox_closed pid={} code={:?}", window.proc.pid, status.code());
            let failed = window.starting.is_some();
            self.forget_inbox();
            if failed {
                // No list on this system: Gmail itself still works.
                self.open_account("").await;
            }
            return;
        }
        if window.starting.is_some_and(|since| since.elapsed() >= Duration::from_millis(slot::SPAWN_TIMEOUT_MS)) {
            println!("[daemon] inbox_killed reason=start_timeout");
            // The exit is seen on the next tick.
            viewer::kill_proc(&mut window.proc);
        }
        if window.refresh && polled {
            window.refresh = false;
            window.last_sent = None;
            self.push_inbox().await;
        }
    }

    fn forget_inbox(&mut self) {
        self.inbox = None;
        self.door.set(None);
        self.auth.clear_for(ViewerMode::Inbox);
    }

    /// Ends the window before a quit or an update. Returns whether it ran.
    pub async fn stop_inbox(&mut self) -> bool {
        let Some(mut window) = self.inbox.take() else {
            return false;
        };
        if let Some(out) = window.proc.out_tx.take() {
            let _ = out.send(IpcMessage::Shutdown { deadline_ms: STOP_WAIT.as_millis() as u64 }).await;
        }
        if tokio::time::timeout(STOP_WAIT, window.proc.child.wait()).await.is_err() {
            viewer::kill_proc(&mut window.proc);
            let _ = tokio::time::timeout(Duration::from_secs(1), window.proc.child.wait()).await;
        }
        self.forget_inbox();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_door_answers_only_requests_for_an_open_list() {
        let door = Door::default();
        let (tx, rx) = mpsc::unbounded_channel();
        let mut rest = door.guard(rx);
        // No window yet: the main loop has to start one.
        tx.send(TrayCommand::Inbox).unwrap();
        assert!(matches!(rest.recv().await, Some(TrayCommand::Inbox)));
        let (out, mut window) = mpsc::channel(4);
        door.set(Some(out));
        tx.send(TrayCommand::Inbox).unwrap();
        tx.send(TrayCommand::Quit).unwrap();
        assert!(matches!(rest.recv().await, Some(TrayCommand::Quit)));
        assert!(matches!(window.recv().await, Some(IpcMessage::Show { .. })));
        // The window is gone, but nobody has told the door yet.
        drop(window);
        tx.send(TrayCommand::Inbox).unwrap();
        assert!(matches!(rest.recv().await, Some(TrayCommand::Inbox)));
    }

    #[test]
    fn a_named_account_is_not_a_request_for_the_list() {
        assert!(IpcEvent::ClientShow { account_id: None }.asks_for_the_list());
        assert!(!IpcEvent::ClientShow { account_id: Some(String::new()) }.asks_for_the_list());
        assert!(!TrayCommand::Open(String::new()).asks_for_the_list());
    }
}
