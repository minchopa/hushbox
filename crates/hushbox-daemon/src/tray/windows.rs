use super::{opens_inbox, Badge, LeftButton, SharedUiState, TrayCommand, TrayCommandSender, UiState, INBOX_LABEL, SETTINGS_LABEL};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, MsgWaitForMultipleObjectsEx, PeekMessageW, PostThreadMessageW,
    TranslateMessage, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXSMICON, WM_APP,
};

/// Longest sleep without a message, should a wake ever be lost.
const IDLE_MS: u32 = 60_000;

/// Makes the tray thread look at the state and its stop flag again.
pub fn wake(thread_id: u32) {
    // SAFETY: the message carries no pointer; an ended thread makes it fail.
    unsafe {
        PostThreadMessageW(thread_id, WM_APP, 0, 0);
    }
}

pub fn run_tray_thread(
    state: SharedUiState,
    cmd_tx: TrayCommandSender,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<u32, String>>,
) {
    let handler_tx = cmd_tx.clone();
    let _ = MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(cmd) = command_for(&event.id.0) {
            let _ = handler_tx.send(cmd);
        }
    })));

    // A left click shows the inbox window; the menu is on the right button.
    let click_tx = cmd_tx.clone();
    let second_click = AtomicBool::new(false);
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if left_button(&event).is_some_and(|button| opens_inbox(button, &second_click)) {
            let _ = click_tx.send(TrayCommand::Inbox);
        }
    }));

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
        .with_menu_on_left_click(false)
        .with_tooltip(initial.tooltip())
        .with_icon(make_icon(initial.badge()))
        .build()
    {
        Ok(tray) => tray,
        Err(e) => {
            let _ = ready.send(Err(format!("tray-icon: {e}")));
            return;
        }
    };
    // SAFETY: no preconditions. Making the icon created the message queue of
    // this thread, so a wake sent from now on arrives.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    let mut last_sig = signature(&initial);
    let mut last_badge = initial.badge();
    let mut last_tooltip = initial.tooltip();
    // Asleep until the icon, the menu or `wake` sends a message.
    loop {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Looked at after the queue is empty: a stop set after this leaves its
        // wake in the queue, and the wait below returns at once.
        if stop.load(Ordering::SeqCst) {
            break;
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
        let tooltip = snap.tooltip();
        if tooltip != last_tooltip {
            let _ = tray.set_tooltip(Some(&tooltip));
            last_tooltip = tooltip;
        }
        // SAFETY: no handles, only the message queue of this thread.
        unsafe {
            MsgWaitForMultipleObjectsEx(0, std::ptr::null(), IDLE_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
    drop(tray);
}

/// The part of a tray event that `opens_inbox` looks at; None for the other
/// buttons and for movements.
fn left_button(event: &TrayIconEvent) -> Option<LeftButton> {
    match event {
        TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => Some(LeftButton::DoubleClick),
        TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => {
            Some(LeftButton::Up)
        }
        TrayIconEvent::Click { button: MouseButton::Left, .. } => Some(LeftButton::Down),
        _ => None,
    }
}

/// Command of the menu item with this id.
fn command_for(id: &str) -> Option<TrayCommand> {
    if let Some(email) = id.strip_prefix("open:") {
        return Some(TrayCommand::Open(email.to_string()));
    }
    match id {
        "inbox" => Some(TrayCommand::Inbox),
        "check" => Some(TrayCommand::CheckNow),
        "update-apply" => Some(TrayCommand::UpdateApply),
        "update-page" => Some(TrayCommand::UpdateOpenPage),
        "settings" => Some(TrayCommand::Settings),
        "quit" => Some(TrayCommand::Quit),
        _ => None,
    }
}

fn signature(ui: &UiState) -> String {
    let mut out = String::new();
    for a in &ui.accounts {
        out.push_str(&format!("{}|{};", a.email, a.unread));
    }
    out.push_str(&format!(
        "status={}|unread={}|login={}|ok={}|update={:?}",
        ui.status, ui.has_unread, ui.need_login, ui.session_ok, ui.update
    ));
    out
}

fn build_menu(ui: &UiState) -> Result<Menu, String> {
    type Accel = tray_icon::menu::accelerator::Accelerator;
    let menu = Menu::new();
    let inbox = MenuItem::with_id("inbox", INBOX_LABEL, true, None::<Accel>);
    menu.append(&inbox).map_err(|e| format!("menu: {e}"))?;
    menu.append(&PredefinedMenuItem::separator()).map_err(|e| format!("menu: {e}"))?;
    // One item per signed-in account; it opens that account's inbox in the
    // one viewer. Accounts are added and removed in Gmail's own account
    // menu, so the tray has no add or delete items.
    for account in &ui.accounts {
        let label = format!("{} ({})", account.email, account.unread);
        let open = MenuItem::with_id(format!("open:{}", account.email), label, true, None::<Accel>);
        menu.append(&open).map_err(|e| format!("menu: {e}"))?;
    }
    if ui.needs_plain_open() {
        let label = if ui.need_login { "Gmail 열기 (로그인 필요)" } else { "Gmail 열기" };
        let open = MenuItem::with_id("open:", label, true, None::<Accel>);
        menu.append(&open).map_err(|e| format!("menu: {e}"))?;
    }
    let sep = PredefinedMenuItem::separator();
    menu.append(&sep).map_err(|e| format!("menu: {e}"))?;
    let check = MenuItem::with_id("check", "지금 확인", true, None::<tray_icon::menu::accelerator::Accelerator>);
    menu.append(&check).map_err(|e| format!("menu: {e}"))?;
    if let Some((label, command)) = ui.update.item() {
        let id = match command {
            Some(TrayCommand::UpdateOpenPage) => "update-page",
            _ => "update-apply",
        };
        let update = MenuItem::with_id(id, label, command.is_some(), None::<Accel>);
        menu.append(&update).map_err(|e| format!("menu: {e}"))?;
    }
    let settings = MenuItem::with_id("settings", SETTINGS_LABEL, true, None::<Accel>);
    menu.append(&settings).map_err(|e| format!("menu: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_has_a_working_settings_item() {
        let menu = build_menu(&UiState::default()).unwrap();
        let items = menu.items();
        let settings = items
            .iter()
            .filter_map(|item| item.as_menuitem())
            .find(|item| item.text() == SETTINGS_LABEL)
            .expect("settings item");
        assert!(settings.is_enabled());
        assert!(matches!(command_for(&settings.id().0), Some(TrayCommand::Settings)));
    }
}
