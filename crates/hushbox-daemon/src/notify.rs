use hushbox_update::reason::explain;
use crate::tray::{TrayCommand, TrayCommandSender};
use std::sync::atomic::{AtomicBool, Ordering};

/// The `notifications` setting. It covers new mail, sign-in and updates; the
/// answer to a click that failed (`show_error`) is always shown.
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The body as the desktop wants it. Many Linux notification servers read a
/// little HTML in it; Windows takes plain text.
fn body_text(text: &str) -> String {
    #[cfg(target_os = "linux")]
    if reads_markup() {
        return hushbox_core::preview::escape_markup(text);
    }
    text.to_string()
}

/// Asked once, so a new mail does not wait for another D-Bus round trip. A
/// question that got no answer is asked again the next time.
#[cfg(target_os = "linux")]
fn reads_markup() -> bool {
    static MARKUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&markup) = MARKUP.get() {
        return markup;
    }
    notify_rust::get_capabilities().is_ok_and(|c| {
        let markup = c.iter().any(|c| c == "body-markup");
        *MARKUP.get_or_init(|| markup)
    })
}

/// Whether this answer to a toast is a click on it. Windows reports a click on
/// the body as `Default` and one on the button by the button's key; Linux
/// sends the key "default" for both.
fn is_click(response: &notify_rust::NotificationResponse) -> bool {
    use notify_rust::NotificationResponse as R;
    match response {
        R::Default => true,
        R::Action(key) => key == "default",
        _ => false,
    }
}

/// Runs `act` when the notification is clicked. The wait has its own thread.
fn on_click(handle: notify_rust::NotificationHandle, act: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let _ = handle.wait_for_response(move |response: &notify_rust::NotificationResponse| {
            if is_click(response) {
                act();
            }
        });
    });
}

/// Toast sender ID. Without a registered ID, notify-rust falls back to
/// PowerShell's ID, so the toast is labelled "Windows PowerShell" and shows
/// the PowerShell icon. The viewer uses the same ID.
#[cfg(windows)]
pub const APP_ID: &str = hushbox_core::service::WINDOWS_APP_ID;

fn new_notification() -> notify_rust::Notification {
    let mut n = notify_rust::Notification::new();
    n.appname("hushbox");
    #[cfg(windows)]
    n.app_id(APP_ID);
    n
}

/// Registers APP_ID under HKCU so Windows shows "Hushbox" and the app icon on
/// each toast. Safe to call on every start: it overwrites the values.
#[cfg(windows)]
pub fn register_app_id(data_dir: &std::path::Path) {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    if std::fs::create_dir_all(data_dir).is_err() {
        println!("[daemon] notify_icon_dir_failed");
        return;
    }
    let icon = data_dir.join("notify-icon.png");
    if std::fs::write(&icon, include_bytes!("../../../src-tauri/icons/icon.png")).is_err() {
        println!("[daemon] notify_icon_write_failed");
        return;
    }
    let key_path = wide(&format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: valid null-terminated UTF-16 strings and an out-pointer we own.
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        println!("[daemon] app_id_registration_failed rc={rc}");
        return;
    }
    for (name, value) in [
        ("DisplayName", "Hushbox".to_string()),
        ("IconUri", icon.display().to_string()),
    ] {
        let name = wide(name);
        let value = wide(&value);
        // SAFETY: key is open; value is a null-terminated UTF-16 buffer of the given byte length.
        unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            );
        }
    }
    // SAFETY: key was opened above.
    unsafe { RegCloseKey(key) };
}

/// `title` and `body` are made by `new_mail_text`. A click shows the list window.
pub fn notify_new_mail(title: &str, body: &str, cmd_tx: TrayCommandSender) -> bool {
    if !enabled() {
        return false;
    }
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return true;
    }
    let mut notification = new_notification();
    notification
        .summary(title)
        .body(&body_text(body))
        .action("default", "열기");
    match notification.show() {
        Ok(handle) => {
            on_click(handle, move || {
                println!("[daemon] notification_click kind=new_mail");
                let _ = cmd_tx.send(TrayCommand::Inbox);
            });
            true
        }
        Err(_) => false,
    }
}

/// The sample from the settings screen, made from an invented mail. Returns
/// whether the desktop took it. A new one replaces the one before (Linux).
pub fn notify_test(title: &str, body: &str) -> bool {
    if !enabled() {
        return false;
    }
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return true;
    }
    let mut notification = new_notification();
    notification.summary(title).body(&body_text(body));
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::AtomicU32;
        static LAST: AtomicU32 = AtomicU32::new(0);
        notification.id(LAST.load(Ordering::Relaxed));
        notification.show().map(|handle| LAST.store(handle.id(), Ordering::Relaxed)).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    notification.show().is_ok()
}

pub fn notify_need_login(account_id: &str, account_name: &str, cmd_tx: TrayCommandSender) -> bool {
    if !enabled() {
        return false;
    }
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return true;
    }
    let summary = format!("Hushbox · {}", account_name);
    let mut notification = new_notification();
    notification
        .summary(&summary)
        .body("재로그인이 필요합니다")
        .action("default", "열기");
    match notification.show() {
        Ok(handle) => {
            let account_id = account_id.to_string();
            on_click(handle, move || {
                println!("[daemon] notification_click kind=need_login");
                let _ = cmd_tx.send(TrayCommand::Open(account_id));
            });
            true
        }
        Err(_) => false,
    }
}

/// A click does what the tray item does: install, or open the release page.
/// Returns `false` if notifications are off, so the release stays unannounced.
pub fn notify_update_available(version: &str, manual: bool, cmd_tx: TrayCommandSender) -> bool {
    if !enabled() {
        return false;
    }
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return true;
    }
    let (body, action, command) = if manual {
        ("누르면 릴리스 페이지를 엽니다", "열기", TrayCommand::UpdateOpenPage)
    } else {
        ("누르면 설치하고 재시작합니다", "설치", TrayCommand::UpdateApply)
    };
    let mut notification = new_notification();
    notification
        .summary(&format!("Hushbox {version} 사용 가능"))
        .body(body)
        .action("default", action);
    if let Ok(handle) = notification.show() {
        on_click(handle, move || {
            println!("[daemon] notification_click kind=update");
            let _ = cmd_tx.send(command);
        });
    }
    true
}

/// The answer to "install" while Gmail is open. A click does nothing.
pub fn notify_update_waiting(version: &str) {
    if !enabled() || std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let mut notification = new_notification();
    notification
        .summary(&format!("Hushbox {version} 내려받음"))
        .body("Gmail 창을 닫으면 설치합니다.");
    let _ = notification.show();
}

/// A click opens the download page, so there is a way on without the updater.
pub fn notify_update_failed(version: &str, reason: &str, cmd_tx: TrayCommandSender) {
    if !enabled() || std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let body = format!("{} 누르면 직접 내려받는 페이지를 엽니다.", explain(reason));
    let mut notification = new_notification();
    notification
        .summary(&format!("Hushbox {version} 업데이트 실패"))
        .body(&body)
        .action("default", "열기");
    if let Ok(handle) = notification.show() {
        on_click(handle, move || {
            println!("[daemon] notification_click kind=update_failed");
            let _ = cmd_tx.send(TrayCommand::ReleasePage);
        });
    }
}

pub fn notify_viewer_error(cmd_tx: TrayCommandSender) {
    let _ = cmd_tx;
    show_error("보기 창을 열지 못했습니다");
}

/// The answer to a mail link that opens nothing. Always shown, for the same
/// reason. The link itself holds an address, so it is not repeated.
pub fn notify_mail_link_refused() {
    show_error("메일 링크를 열 수 없습니다. 링크가 너무 길거나 잘못됐습니다.");
}

fn show_error(body: &str) {
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let mut notification = new_notification();
    notification
        .summary("Hushbox")
        .body(body);
    let _ = notification.show();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the switch off every function returns before it reaches the
    /// desktop, so this test shows nothing.
    #[test]
    fn a_click_on_the_body_or_the_button_counts() {
        use notify_rust::{CloseReason, NotificationResponse as R};
        assert!(is_click(&R::Default));
        assert!(is_click(&R::Action("default".into())));
        assert!(!is_click(&R::Action("__closed".into())));
        assert!(!is_click(&R::Closed(CloseReason::Dismissed)));
        assert!(!is_click(&R::Closed(CloseReason::Expired)));
    }

    #[test]
    fn switch_silences_notifications() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        set_enabled(false);
        assert!(!notify_new_mail("a", "b", tx.clone()));
        assert!(!notify_test("a", "b"));
        assert!(!notify_need_login("", "Gmail", tx.clone()));
        assert!(!notify_update_available("9.9.9", false, tx));
        notify_update_waiting("9.9.9");
        notify_update_failed("9.9.9", "x", tokio::sync::mpsc::unbounded_channel().0);
        set_enabled(true);
        assert!(enabled());
    }
}
