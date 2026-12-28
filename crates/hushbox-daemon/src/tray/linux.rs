use super::{Badge, SharedUiState, TrayCommand, TrayCommandSender, UiState, INBOX_LABEL, SETTINGS_LABEL};
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, Tray};

pub struct LinuxTray {
    state: SharedUiState,
    cmd_tx: TrayCommandSender,
}

impl LinuxTray {
    pub fn new(state: SharedUiState, cmd_tx: TrayCommandSender) -> Self {
        Self { state, cmd_tx }
    }

    fn snapshot(&self) -> UiState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Tray for LinuxTray {
    fn id(&self) -> String {
        "hushbox".into()
    }

    fn title(&self) -> String {
        "Hushbox".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Communications
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let badge = self.snapshot().badge();
        [16, 24, 32].into_iter().map(|size| make_icon(badge, size)).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let snap = self.snapshot();
        let description = if snap.status.is_empty() {
            "hushbox".to_string()
        } else {
            snap.status.clone()
        };
        ksni::ToolTip {
            title: "Hushbox".into(),
            description,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.cmd_tx.send(TrayCommand::Inbox);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let snap = self.snapshot();
        let tx = self.cmd_tx.clone();
        let inbox = StandardItem {
            label: INBOX_LABEL.into(),
            activate: Box::new(move |_this: &mut Self| {
                let _ = tx.send(TrayCommand::Inbox);
            }),
            ..Default::default()
        };
        let mut items: Vec<MenuItem<Self>> = vec![inbox.into(), MenuItem::Separator];
        // One item per signed-in account; accounts are added and removed in
        // Gmail's own account menu, so there are no add or delete items.
        for account in &snap.accounts {
            let tx = self.cmd_tx.clone();
            let email = account.email.clone();
            items.push(
                StandardItem {
                    label: format!("{} ({})", account.email, account.unread),
                    activate: Box::new(move |_this: &mut Self| {
                        let _ = tx.send(TrayCommand::Open(email.clone()));
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        if snap.needs_plain_open() {
            let tx = self.cmd_tx.clone();
            items.push(
                StandardItem {
                    label: if snap.need_login { "Gmail 열기 (로그인 필요)".into() } else { "Gmail 열기".into() },
                    activate: Box::new(move |_this: &mut Self| {
                        let _ = tx.send(TrayCommand::Open(String::new()));
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);
        let tx = self.cmd_tx.clone();
        items.push(
            StandardItem {
                label: "지금 확인".into(),
                activate: Box::new(move |_this: &mut Self| {
                    let _ = tx.send(TrayCommand::CheckNow);
                }),
                ..Default::default()
            }
            .into(),
        );
        if let Some((label, command)) = snap.update.item() {
            let tx = self.cmd_tx.clone();
            items.push(
                StandardItem {
                    label,
                    enabled: command.is_some(),
                    activate: Box::new(move |_this: &mut Self| {
                        if let Some(command) = &command {
                            let _ = tx.send(command.clone());
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        let tx = self.cmd_tx.clone();
        items.push(
            StandardItem {
                label: SETTINGS_LABEL.into(),
                activate: Box::new(move |_this: &mut Self| {
                    let _ = tx.send(TrayCommand::Settings);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: if snap.status.is_empty() {
                    "절전 중".into()
                } else {
                    snap.status.clone()
                },
                enabled: false,
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        let tx = self.cmd_tx.clone();
        items.push(
            StandardItem {
                label: "종료".into(),
                activate: Box::new(move |_this: &mut Self| {
                    let _ = tx.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Converts a pre-rendered RGBA frame to the ARGB32 (network byte order)
/// pixmap StatusNotifierItem expects.
fn make_icon(badge: Badge, size: usize) -> Icon {
    let data = badge
        .rgba(size)
        .chunks_exact(4)
        .flat_map(|p| [p[3], p[0], p[1], p[2]])
        .collect();
    Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}
