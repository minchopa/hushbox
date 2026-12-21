use super::{Badge, SharedUiState, TrayCommand, TrayCommandSender, UiState};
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
        let snap = self.snapshot();
        if let Some(account) = snap.accounts.first() {
            let _ = self.cmd_tx.send(TrayCommand::Open(account.id.clone()));
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let snap = self.snapshot();
        let mut items: Vec<MenuItem<Self>> = Vec::new();
        let mut pending_name: Option<String> = None;
        for account in snap.accounts {
            let label = if account.need_login {
                format!("{} ({} · 재로그인 필요)", account.name, account.unread)
            } else {
                format!("{} ({})", account.name, account.unread)
            };
            if snap.pending_delete.as_deref() == Some(account.id.as_str()) {
                pending_name = Some(account.name.clone());
            }
            let tx_open = self.cmd_tx.clone();
            let open_id = account.id.clone();
            let tx_del = self.cmd_tx.clone();
            let del_id = account.id.clone();
            items.push(
                ksni::menu::SubMenu {
                    label,
                    submenu: vec![
                        StandardItem {
                            label: "열기".into(),
                            activate: Box::new(move |_this: &mut Self| {
                                let _ = tx_open.send(TrayCommand::Open(open_id.clone()));
                            }),
                            ..Default::default()
                        }
                        .into(),
                        StandardItem {
                            label: "삭제".into(),
                            activate: Box::new(move |_this: &mut Self| {
                                let _ = tx_del.send(TrayCommand::DeleteAccountRequest(del_id.clone()));
                            }),
                            ..Default::default()
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
            );
        }
        if let Some(name) = pending_name {
            items.push(MenuItem::Separator);
            let tx = self.cmd_tx.clone();
            items.push(
                StandardItem {
                    label: format!("정말 삭제: {name} (확인)"),
                    activate: Box::new(move |_this: &mut Self| {
                        let _ = tx.send(TrayCommand::DeleteAccountConfirm);
                    }),
                    ..Default::default()
                }
                .into(),
            );
            let tx = self.cmd_tx.clone();
            items.push(
                StandardItem {
                    label: "삭제 취소".into(),
                    activate: Box::new(move |_this: &mut Self| {
                        let _ = tx.send(TrayCommand::DeleteAccountCancel);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        if !items.is_empty() {
            items.push(MenuItem::Separator);
        }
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
        let tx = self.cmd_tx.clone();
        items.push(
            StandardItem {
                label: "계정 추가".into(),
                activate: Box::new(move |_this: &mut Self| {
                    let _ = tx.send(TrayCommand::AddAccount);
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
