//! The settings window (`hushbox-viewer settings`): a process that shows only
//! the bundled page `dist/settings.html` and passes its requests on to the
//! daemon. The commands below are registered in this process alone; the
//! process that shows Gmail has no command handler at all.

use crate::{
    app_context, connect_daemon, finish_viewer, on_daemon_closed, report_window_state,
    watch_window, ViewerCtx,
};
use hushbox_core::ipc::{IpcMessage, ViewerMode};
use hushbox_core::paths::AppPaths;
use hushbox_core::settings::{SettingChange, SettingsState, SETTINGS_PROFILE_ID};
use std::sync::{Arc, Mutex};
use tauri::webview::NewWindowResponse;
use tauri::{State, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

/// Window label; `capabilities/settings.json` grants the commands to it.
const LABEL: &str = "settings";
const PAGE: &str = "settings.html";

type Send = Box<dyn Fn(IpcMessage) -> Result<(), String> + std::marker::Send + Sync>;

/// The way to the daemon and its latest answer.
struct Link {
    send: Send,
    state: Mutex<Option<SettingsState>>,
}

/// The daemon's latest values; `null` until it has answered once.
#[tauri::command]
async fn settings_state(link: State<'_, Link>) -> Result<Option<SettingsState>, String> {
    Ok(link.state.lock().map_err(|_| "state lock")?.clone())
}

/// Asks the daemon for fresh values. Like the commands below it returns at
/// once; the page is told when the answer is there.
#[tauri::command]
async fn settings_load(link: State<'_, Link>) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsLoad)
}

#[tauri::command]
async fn settings_change(link: State<'_, Link>, change: SettingChange) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsChange { change })
}

#[tauri::command]
async fn settings_check_update(link: State<'_, Link>) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsCheckUpdate)
}

#[tauri::command]
async fn settings_install_update(link: State<'_, Link>) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsInstallUpdate)
}

#[tauri::command]
async fn settings_open_release_page(link: State<'_, Link>) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsOpenReleasePage)
}

#[tauri::command]
async fn settings_test_notification(link: State<'_, Link>) -> Result<(), String> {
    (link.send)(IpcMessage::SettingsTestNotification)
}

fn with_commands<R: tauri::Runtime>(builder: tauri::Builder<R>, send: Send) -> tauri::Builder<R> {
    builder
        .manage(Link { send, state: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            settings_state,
            settings_load,
            settings_change,
            settings_check_update,
            settings_install_update,
            settings_open_release_page,
            settings_test_notification,
        ])
}

/// The window shows the bundled page and nothing else.
fn is_settings_page(url: &Url) -> bool {
    let origin = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
    url.as_str().split(['?', '#']).next() == Some(&format!("{origin}/{PAGE}"))
}

fn show(window: &WebviewWindow, ctx: &ViewerCtx) {
    crate::bring_up(window);
    report_window_state(ctx, false);
}

fn handle_daemon_message(ctx: &Arc<ViewerCtx>, msg: IpcMessage) {
    let Some(window) = ctx.window() else { return };
    use tauri::Manager;
    match msg {
        IpcMessage::SettingsState { state } => {
            if let Ok(mut latest) = window.state::<Link>().state.lock() {
                *latest = Some(state);
            }
            // A bare signal: the page fetches the values itself.
            let _ = window.eval("window.dispatchEvent(new Event('hushbox-state'))");
        }
        IpcMessage::Show { .. } => show(&window, ctx),
        IpcMessage::Shutdown { .. } => finish_viewer(ctx, window.app_handle()),
        _ => {}
    }
}

pub fn run() -> Result<(), String> {
    let paths = AppPaths::from_env()?;
    let profile = paths.ensure_profile_dir(SETTINGS_PROFILE_ID)?;
    let client = connect_daemon(&paths, SETTINGS_PROFILE_ID, ViewerMode::Settings)?;
    let ctx = Arc::new(ViewerCtx::new(client.clone(), ViewerMode::Settings));
    let app = with_commands(tauri::Builder::default(), Box::new(move |msg| client.send(&msg)))
        .setup(move |app| {
            let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(PAGE.into()))
                .title("Hushbox 설정")
                .inner_size(560.0, 780.0)
                .min_inner_size(380.0, 360.0)
                .data_directory(profile)
                .on_navigation(is_settings_page)
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_download(|_, _| false)
                .disable_drag_drop_handler()
                .build()
                .map_err(|e| e.to_string())?;
            #[cfg(windows)]
            crate::set_big_icon(&window);
            if let Ok(mut slot) = ctx.window.lock() {
                *slot = Some(window.clone());
            }
            // Nothing here is worth keeping in memory: closing ends the process.
            let ctx_close = ctx.clone();
            let app_close = app.handle().clone();
            window.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { .. } = event {
                    finish_viewer(&ctx_close, &app_close);
                }
            });
            watch_window(window, ctx.clone());
            let (ctx_reader, ctx_closed) = (ctx.clone(), ctx.clone());
            ctx.client.start_reader(
                move |msg| handle_daemon_message(&ctx_reader, msg),
                move || on_daemon_closed(&ctx_closed),
            )?;
            Ok(())
        })
        .build(app_context())
        .map_err(|e| e.to_string())?;
    app.run(|_, _| {});
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, MockRuntime, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    const COMMANDS: [&str; 7] = [
        "settings_state",
        "settings_load",
        "settings_change",
        "settings_check_update",
        "settings_install_update",
        "settings_open_release_page",
        "settings_test_notification",
    ];
    const LOCAL: &str = if cfg!(windows) {
        "http://tauri.localhost/settings.html"
    } else {
        "tauri://localhost/settings.html"
    };

    fn invoke(window: &WebviewWindow<MockRuntime>, cmd: &str, url: &str) -> Result<(), String> {
        let request = InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: url.parse().unwrap(),
            body: InvokeBody::Json(
                serde_json::json!({"change": {"key": "autostart", "value": true}}),
            ),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        };
        get_ipc_response(window, request).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Runs against the real capabilities, with the commands registered, so
    /// the access list alone has to refuse. (The Gmail process does not even
    /// register them.)
    #[test]
    fn only_the_local_settings_page_can_invoke_commands() {
        let sent: Arc<Mutex<Vec<IpcMessage>>> = Arc::default();
        let record = sent.clone();
        let send = Box::new(move |msg| {
            record.lock().unwrap().push(msg);
            Ok(())
        });
        let app = with_commands(mock_builder(), send).build(app_context()).unwrap();
        let window = |label: &str| {
            // Tauri creates the data folder even here: not in the user's real one.
            WebviewWindowBuilder::new(&app, label, WebviewUrl::App(PAGE.into()))
                .data_directory(std::env::temp_dir())
                .build()
                .unwrap()
        };
        let (settings, main) = (window(LABEL), window("main"));

        for cmd in COMMANDS {
            for (window, url) in [
                // The Gmail window, on Gmail and even on a local page.
                (&main, "https://mail.google.com/mail/u/0/"),
                (&main, LOCAL),
                // A remote page inside the settings window.
                (&settings, "https://mail.google.com/mail/u/0/"),
                (&settings, "https://accounts.google.com/"),
                (&settings, "http://tauri.localhost.evil.example/settings.html"),
                (&settings, "http://127.0.0.1:8080/"),
            ] {
                let refused = invoke(window, cmd, url);
                assert!(refused.is_err(), "{cmd} from {} at {url}", window.label());
            }
        }
        assert!(sent.lock().unwrap().is_empty(), "nothing reached the daemon");

        for cmd in COMMANDS {
            invoke(&settings, cmd, LOCAL).unwrap();
        }
        assert_eq!(
            *sent.lock().unwrap(),
            [
                IpcMessage::SettingsLoad,
                IpcMessage::SettingsChange { change: SettingChange::Autostart(true) },
                IpcMessage::SettingsCheckUpdate,
                IpcMessage::SettingsInstallUpdate,
                IpcMessage::SettingsOpenReleasePage,
                IpcMessage::SettingsTestNotification,
            ]
        );
        // No core or plugin command either, for any window.
        for cmd in ["plugin:event|listen", "plugin:window|close", "plugin:webview|create_webview"] {
            assert!(invoke(&main, cmd, LOCAL).is_err());
            assert!(invoke(&settings, cmd, LOCAL).is_err());
        }
    }

    #[test]
    fn capabilities_name_no_remote_page() {
        for (file, windows) in [
            (include_str!("../capabilities/default.json"), serde_json::json!(["main"])),
            (include_str!("../capabilities/settings.json"), serde_json::json!([LABEL])),
        ] {
            let capability: serde_json::Value = serde_json::from_str(file).unwrap();
            assert!(capability.get("remote").is_none());
            assert_eq!(capability["windows"], windows);
        }
    }

    #[test]
    fn window_stays_on_the_settings_page() {
        let ok = |url: &str| is_settings_page(&url.parse().unwrap());
        assert!(ok(LOCAL));
        assert!(ok(&format!("{LOCAL}#x")));
        for bad in [
            "https://mail.google.com/mail/u/0/",
            "http://tauri.localhost/index.html",
            "https://tauri.localhost/settings.html",
            "http://tauri.localhost.evil.example/settings.html",
            "file:///settings.html",
            "about:blank",
            "javascript:alert(1)",
        ] {
            assert!(!ok(bad), "{bad}");
        }
    }
}
