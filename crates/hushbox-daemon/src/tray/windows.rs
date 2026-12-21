use super::{Badge, SharedUiState, TrayCommand, TrayCommandSender, UiState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    SM_CXSMICON,
};

pub fn run_tray_thread(
    state: SharedUiState,
    cmd_tx: TrayCommandSender,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let handler_tx = cmd_tx.clone();
    let _ = MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let id = event.id.0.clone();
        let cmd = if let Some(account) = id.strip_prefix("open:") {
            Some(TrayCommand::Open(account.to_string()))
        } else if let Some(account) = id.strip_prefix("del:") {
            Some(TrayCommand::DeleteAccountRequest(account.to_string()))
        } else {
            match id.as_str() {
                "check" => Some(TrayCommand::CheckNow),
                "add" => Some(TrayCommand::AddAccount),
                "confirm" => Some(TrayCommand::DeleteAccountConfirm),
                "cancel" => Some(TrayCommand::DeleteAccountCancel),
                "quit" => Some(TrayCommand::Quit),
                _ => None,
            }
        };
        if let Some(cmd) = cmd {
            let _ = handler_tx.send(cmd);
        }
    })));

    let initial = state.lock().map(|s| s.clone()).unwrap_or_default();
    let menu = match build_menu(&initial) {
        Ok(menu) => menu,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let tray: TrayIcon = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Hushbox")
        .with_icon(make_icon(initial.badge()))
        .build()
    {
        Ok(tray) => tray,
        Err(e) => {
            let _ = ready.send(Err(format!("tray-icon: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(()));

    let mut last_sig = signature(&initial);
    let mut last_badge = initial.badge();
    let mut last_status = initial.status.clone();
    while !stop.load(Ordering::Relaxed) {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let snap = state.lock().map(|s| s.clone()).unwrap_or_default();
        let sig = signature(&snap);
        if sig != last_sig {
            last_sig = sig;
            if let Ok(menu) = build_menu(&snap) {
                tray.set_menu(Some(Box::new(menu)));
            }
        }
        if snap.badge() != last_badge {
            last_badge = snap.badge();
            let _ = tray.set_icon(Some(make_icon(last_badge)));
        }
        if snap.status != last_status {
            last_status = snap.status.clone();
            let tip = if snap.status.is_empty() {
                "Hushbox".to_string()
            } else {
                format!("Hushbox · {}", snap.status)
            };
            let _ = tray.set_tooltip(Some(tip));
        }
        thread::sleep(Duration::from_millis(100));
    }
    drop(tray);
}

fn signature(ui: &UiState) -> String {
    let mut out = String::new();
    for a in &ui.accounts {
        out.push_str(&format!("{}|{}|{}|{};", a.id, a.name, a.unread, a.need_login));
    }
    out.push_str(&format!(
        "status={}|unread={}|pending={:?}",
        ui.status, ui.has_unread, ui.pending_delete
    ));
    out
}

fn build_menu(ui: &UiState) -> Result<Menu, String> {
    let menu = Menu::new();
    for account in &ui.accounts {
        let label = if account.need_login {
            format!("{} ({} · 재로그인 필요)", account.name, account.unread)
        } else {
            format!("{} ({})", account.name, account.unread)
        };
        let open = MenuItem::with_id(
            format!("open:{}", account.id),
            "열기",
            true,
            None::<tray_icon::menu::accelerator::Accelerator>,
        );
        let delete = MenuItem::with_id(
            format!("del:{}", account.id),
            "삭제",
            true,
            None::<tray_icon::menu::accelerator::Accelerator>,
        );
        let submenu = Submenu::with_items(label, true, &[&open, &delete])
            .map_err(|e| format!("submenu: {e}"))?;
        menu.append(&submenu).map_err(|e| format!("menu: {e}"))?;
    }
    if let Some(pending_id) = &ui.pending_delete {
        if let Some(account) = ui.accounts.iter().find(|a| &a.id == pending_id) {
            let sep = PredefinedMenuItem::separator();
            menu.append(&sep).map_err(|e| format!("menu: {e}"))?;
            let confirm = MenuItem::with_id(
                "confirm",
                format!("정말 삭제: {} (확인)", account.name),
                true,
                None::<tray_icon::menu::accelerator::Accelerator>,
            );
            let cancel = MenuItem::with_id("cancel", "삭제 취소", true, None::<tray_icon::menu::accelerator::Accelerator>);
            menu.append(&confirm).map_err(|e| format!("menu: {e}"))?;
            menu.append(&cancel).map_err(|e| format!("menu: {e}"))?;
        }
    }
    if !ui.accounts.is_empty() || ui.pending_delete.is_some() {
        let sep = PredefinedMenuItem::separator();
        menu.append(&sep).map_err(|e| format!("menu: {e}"))?;
    }
    let check = MenuItem::with_id("check", "지금 확인", true, None::<tray_icon::menu::accelerator::Accelerator>);
    let add = MenuItem::with_id("add", "계정 추가", true, None::<tray_icon::menu::accelerator::Accelerator>);
    menu.append(&check).map_err(|e| format!("menu: {e}"))?;
    menu.append(&add).map_err(|e| format!("menu: {e}"))?;
    let sep = PredefinedMenuItem::separator();
    menu.append(&sep).map_err(|e| format!("menu: {e}"))?;
    let status_text = if ui.status.is_empty() {
        "절전 중".to_string()
    } else {
        ui.status.clone()
    };
    let status = MenuItem::with_id("status", status_text, false, None::<tray_icon::menu::accelerator::Accelerator>);
    menu.append(&status).map_err(|e| format!("menu: {e}"))?;
    let sep = PredefinedMenuItem::separator();
    menu.append(&sep).map_err(|e| format!("menu: {e}"))?;
    let quit = MenuItem::with_id("quit", "종료", true, None::<tray_icon::menu::accelerator::Accelerator>);
    menu.append(&quit).map_err(|e| format!("menu: {e}"))?;
    Ok(menu)
}

/// Picks the pre-rendered frame closest to the system small-icon size, so the
/// tray shows the app icon without Windows rescaling a 16 px bitmap.
fn make_icon(badge: Badge) -> Icon {
    // SAFETY: GetSystemMetrics has no preconditions.
    let size = match unsafe { GetSystemMetrics(SM_CXSMICON) } {
        ..=17 => 16,
        18..=21 => 20,
        22..=27 => 24,
        _ => 32,
    };
    Icon::from_rgba(badge.rgba(size).to_vec(), size as u32, size as u32).expect("tray RGBA")
}
