use crate::tray::{TrayCommand, TrayCommandSender};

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

pub fn notify_new_mail(
    account_id: &str,
    account_name: &str,
    count: usize,
    cmd_tx: TrayCommandSender,
) -> bool {
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return true;
    }
    let summary = format!("Hushbox · {}", account_name);
    let body = if count > 20 {
        "새 메일 20건 이상".to_string()
    } else {
        format!("새 메일 {count}건")
    };
    let mut notification = new_notification();
    notification
        .summary(&summary)
        .body(&body)
        .action("default", "열기");
    match notification.show() {
        Ok(handle) => {
            let account_id = account_id.to_string();
            std::thread::spawn(move || {
                handle.wait_for_action(move |action| {
                    if action == "default" {
                        println!("[daemon] notification_click kind=new_mail");
                        let _ = cmd_tx.send(TrayCommand::Open(account_id.clone()));
                    }
                });
            });
            true
        }
        Err(_) => false,
    }
}

pub fn notify_need_login(account_id: &str, account_name: &str, cmd_tx: TrayCommandSender) -> bool {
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
            std::thread::spawn(move || {
                handle.wait_for_action(move |action| {
                    if action == "default" {
                        println!("[daemon] notification_click kind=need_login");
                        let _ = cmd_tx.send(TrayCommand::Open(account_id.clone()));
                    }
                });
            });
            true
        }
        Err(_) => false,
    }
}

/// A click does what the tray item does: install, or open the release page.
pub fn notify_update_available(version: &str, manual: bool, cmd_tx: TrayCommandSender) {
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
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
        std::thread::spawn(move || {
            handle.wait_for_action(move |action| {
                if action == "default" {
                    println!("[daemon] notification_click kind=update");
                    let _ = cmd_tx.send(command.clone());
                }
            });
        });
    }
}

pub fn notify_update_failed(version: &str, reason: &str, rolled_back: bool) {
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let body = if rolled_back {
        format!("이전 버전으로 복구했습니다 ({reason})")
    } else {
        format!("설치하지 못했습니다 ({reason})")
    };
    let mut notification = new_notification();
    notification
        .summary(&format!("Hushbox {version} 업데이트 실패"))
        .body(&body);
    let _ = notification.show();
}

pub fn notify_viewer_error(cmd_tx: TrayCommandSender) {
    let _ = cmd_tx;
    if std::env::var_os("HUSHBOX_NO_NOTIFY").is_some() {
        return;
    }
    let mut notification = new_notification();
    notification
        .summary("Hushbox")
        .body("보기 창을 열지 못했습니다");
    let _ = notification.show();
}
