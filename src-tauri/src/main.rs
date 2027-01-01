// Release builds on Windows are GUI-subsystem apps, so no console window opens.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod inbox;
mod ipc_client;
mod open_ext;
mod placement;
mod settings;
mod webview_js;

use hushbox_core::cookie::{CookieEntry, SecretString};
use hushbox_core::feed::{classify_fetched_body, FeedClassification};
use hushbox_core::ipc::{
    FeedResult, IpcMessage, ViewerMode, PROTO_VERSION, TOKEN_LEN,
};
use hushbox_core::navigation::{decide_navigation, NavDecision};
use hushbox_core::paths::AppPaths;
use hushbox_core::service::{is_loopback_http_url, resolve_viewer_endpoints};
use hushbox_core::sign_in::{is_sign_in_request, Gate, SignIn, SignInStep, GOOGLE_SIGN_IN_URL};
use hushbox_core::window_state::{self, Place};
use ipc_client::IpcClient;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

/// Label of the window that shows Gmail. Every other window holds a draft.
const MAIN_WINDOW: &str = "main";
/// Size of the Gmail window the first time.
const MAIN_SIZE: (i32, i32) = (1280, 900);

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

struct ViewerCtx {
    client: Arc<IpcClient>,
    entry_url: String,
    initial_url: String,
    feed_url: String,
    mode: ViewerMode,
    window: Mutex<Option<WebviewWindow>>,
    ready_sent: AtomicBool,
    fetch_once: AtomicBool,
    fetch_result_sent: AtomicBool,
    shutting_down: AtomicBool,
    done: AtomicBool,
    /// The window state last reported to the daemon (true = hidden).
    reported_hidden: AtomicBool,
    /// Decides when company sign-in pages may stay in the window.
    sign_in: Mutex<SignIn>,
    /// Whether the entry page is on screen.
    entry_visit: Mutex<EntryVisit>,
    /// Open draft windows. While there is one, the viewer counts as shown.
    draft_windows: AtomicUsize,
    /// Drafts that met a sign-in page. They open again once Gmail is shown.
    waiting_drafts: Mutex<Vec<Url>>,
    /// `window.toml`, for the size and place of the main window.
    window_file: PathBuf,
    /// The size of the main window as GTK counts it, kept up by its events.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    place: Mutex<Option<Place>>,
}

/// Most draft windows at one time.
const MAX_DRAFT_WINDOWS: usize = 10;

/// One stay on the entry page. Another page in between makes a new visit.
#[derive(Default)]
struct EntryVisit {
    here: bool,
    count: u64,
}

impl EntryVisit {
    fn page_shown(&mut self, on_entry: bool) {
        self.count += u64::from(on_entry && !self.here);
        self.here = on_entry;
    }

    fn current(&self) -> Option<u64> {
        self.here.then_some(self.count)
    }
}

impl ViewerCtx {
    fn new(client: Arc<IpcClient>, mode: ViewerMode) -> Self {
        Self {
            client,
            entry_url: String::new(),
            initial_url: String::new(),
            feed_url: String::new(),
            mode,
            window: Mutex::new(None),
            ready_sent: AtomicBool::new(false),
            fetch_once: AtomicBool::new(false),
            fetch_result_sent: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            done: AtomicBool::new(false),
            reported_hidden: AtomicBool::new(false),
            sign_in: Mutex::new(SignIn::default()),
            entry_visit: Mutex::new(EntryVisit::default()),
            draft_windows: AtomicUsize::new(0),
            waiting_drafts: Mutex::new(Vec::new()),
            window_file: PathBuf::new(),
            place: Mutex::new(None),
        }
    }

    fn window(&self) -> Option<WebviewWindow> {
        self.window.lock().ok().and_then(|w| w.clone())
    }

    fn sign_in(&self) -> std::sync::MutexGuard<'_, SignIn> {
        self.sign_in.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn entry_visit(&self) -> std::sync::MutexGuard<'_, EntryVisit> {
        self.entry_visit.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for the entry page. The daemon asks for a feed as soon as the
    /// viewer has started, and a failure at once would count toward the
    /// sign-in notification.
    fn wait_for_entry(&self) -> Option<u64> {
        let end = Instant::now() + webview_js::FEED_TIMEOUT;
        loop {
            let visit = self.entry_visit().current();
            if visit.is_some() || Instant::now() >= end || self.done.load(Ordering::SeqCst) {
                return visit;
            }
            thread::sleep(Duration::from_millis(150));
        }
    }

    /// Loads an address the app chose itself. Only such an address may lead to
    /// a company sign-in, so never pass one that a page asked for.
    fn open_own(&self, window: &WebviewWindow, url: Url) {
        if self.mode == ViewerMode::View {
            self.sign_in().app_opens(Instant::now());
        }
        let _ = window.navigate(url);
    }

    /// Opens an account or a mail. Going to another mail of the page that is
    /// shown loads nothing, so there is no page to wait for, and the rules for
    /// an address the app opened must not start.
    fn open_named(&self, window: &WebviewWindow, url: Url) {
        if window.url().is_ok_and(|shown| same_page(&shown, &url)) {
            let _ = window.navigate(url);
        } else {
            self.open_own(window, url);
        }
    }

    /// Carries out `SignInStep::Restart`: removes the page that asked for it.
    /// `on_page_shown` then opens Google's sign-in page. On a new thread,
    /// because the caller is a navigation handler, which must return before
    /// the next navigation starts.
    fn restart_sign_in(self: &Arc<Self>) {
        let ctx = self.clone();
        thread::spawn(move || {
            if let (Some(window), Ok(url)) = (ctx.window(), Url::parse("about:blank")) {
                let _ = window.navigate(url);
            }
        });
    }
}

/// The addresses differ only in the part after `#`, and `to` has one.
fn same_page(shown: &Url, to: &Url) -> bool {
    let page = |url: &Url| {
        let mut url = url.clone();
        url.set_fragment(None);
        url
    };
    to.fragment().is_some() && page(shown) == page(to)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The updater runs this before it installs the file: no GTK or WebView.
    if args.first().is_some_and(|a| a == "--version") {
        println!("hushbox-viewer {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.is_empty() {
        direct_show();
        return;
    }
    let parsed = match parse_viewer_args(&args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("hushbox-viewer: {e}");
            std::process::exit(2);
        }
    };
    // The id of the Start menu entry, so its taskbar button and our windows are
    // one.
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        let id: Vec<u16> = hushbox_core::service::WINDOWS_APP_ID.encode_utf16().chain([0]).collect();
        // SAFETY: a string that ends with a zero.
        unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
    }
    let result = match parsed.mode {
        ViewerMode::Settings => settings::run(),
        ViewerMode::Inbox => inbox::run(),
        ViewerMode::View | ViewerMode::Fetch => {
            run_viewer(parsed.mode, parsed.account_id, parsed.initial_url, parsed.hidden)
        }
    };
    if let Err(e) = result {
        eprintln!("hushbox-viewer: {e}");
        std::process::exit(1);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewerArgs {
    mode: ViewerMode,
    account_id: String,
    initial_url: Option<String>,
    /// Keep the main window hidden: only a draft is wanted.
    hidden: bool,
}

fn parse_viewer_args(args: &[String]) -> Result<ViewerArgs, String> {
    let mode = match args.first().map(|s| s.as_str()) {
        Some("view") => ViewerMode::View,
        Some("fetch") => ViewerMode::Fetch,
        Some("settings") => ViewerMode::Settings,
        Some("inbox") => ViewerMode::Inbox,
        other => return Err(format!("unknown mode: {other:?}")),
    };
    let mut account: Option<String> = None;
    let mut initial_url: Option<String> = None;
    let mut hidden = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--account" => {
                i += 1;
                account = Some(
                    args.get(i)
                        .ok_or_else(|| "--account needs a value".to_string())?
                        .clone(),
                );
            }
            "--initial-url" => {
                i += 1;
                initial_url = Some(
                    args.get(i)
                        .ok_or_else(|| "--initial-url needs a value".to_string())?
                        .clone(),
                );
            }
            "--hidden" => hidden = true,
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let account = account.ok_or_else(|| "--account is required".to_string())?;
    hushbox_core::config::validate_account_id(&account)?;
    Ok(ViewerArgs {
        mode,
        account_id: account,
        initial_url,
        hidden,
    })
}

/// Chooses the one URL the new viewer window starts at. A requested account
/// URL must stay on the viewer entry host and be an allowed in-app URL; an
/// invalid request is rejected instead of silently falling back to u/0.
fn initial_navigation_url(entry_url: &str, requested: Option<&str>) -> Result<Url, String> {
    let entry = Url::parse(entry_url).map_err(|e| format!("entry url: {e}"))?;
    let Some(raw) = requested else {
        return Ok(entry);
    };
    let url = Url::parse(raw).map_err(|e| format!("initial url: {e}"))?;
    if !is_entry_origin(entry_url, &url) {
        return Err("initial url host does not match the viewer entry host".into());
    }
    if !matches!(decide_navigation(raw), NavDecision::InApp) {
        return Err("initial url is not an allowed in-app URL".into());
    }
    Ok(url)
}

/// Where a page or a popup of the viewer goes. The loopback mock server that a
/// debug build was started with stays in the app although it is plain HTTP;
/// the real entry page has no such exception. `decide` rules on the rest.
fn decide_page(entry_url: &str, url: &Url, decide: impl FnOnce(&Url) -> SignInStep) -> SignInStep {
    if is_loopback_http_url(entry_url) && is_entry_origin(entry_url, url) {
        return SignInStep::Go(NavDecision::InApp);
    }
    decide(url)
}

/// Tauri (tao) sets only the window's small icon (ICON_SMALL). Without an
/// ICON_BIG, the taskbar and Alt+Tab fall back to Explorer's cached icon for
/// the exe path, which can still be an older icon after the exe is replaced.
/// Set ICON_BIG from the exe's own icon resource so the taskbar always shows
/// the current icon.
#[cfg(windows)]
fn set_big_icon(window: &WebviewWindow) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, IMAGE_ICON, LR_DEFAULTCOLOR,
        SM_CXICON, SM_CYICON, WM_SETICON,
    };
    // tauri-build embeds the app icon under this id
    // (tauri_utils::platform::WINDOWS_APP_ICON_RESOURCE_ID).
    const APP_ICON_ID: u16 = 32512;
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // SAFETY: plain Win32 calls; the resource id is passed as MAKEINTRESOURCE,
    // and the icon handle stays alive for the life of the process.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let icon = LoadImageW(
            module,
            APP_ICON_ID as usize as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTCOLOR,
        );
        if !icon.is_null() {
            SendMessageW(hwnd.0 as _, WM_SETICON, ICON_BIG as usize, icon as isize);
        }
    }
}

fn sibling_binary(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    exe.parent().unwrap_or_else(|| std::path::Path::new(".")).join(name)
}

fn direct_show() {
    let paths = match AppPaths::from_env() {
        Ok(p) => p,
        Err(_) => std::process::exit(1),
    };
    if ipc_client::send_show_direct(&paths.socket_path, None, None).is_ok() {
        return;
    }
    let daemon = {
        #[cfg(debug_assertions)]
        {
            std::env::var_os("HUSHBOX_DAEMON_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| sibling_binary(if cfg!(windows) { "hushbox-daemon.exe" } else { "hushbox-daemon" }))
        }
        #[cfg(not(debug_assertions))]
        {
            sibling_binary(if cfg!(windows) { "hushbox-daemon.exe" } else { "hushbox-daemon" })
        }
    };
    let mut cmd = std::process::Command::new(daemon);
    cmd.arg("--show")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // CREATE_NO_WINDOW: the daemon never gets a console, even when this viewer
    // was started from a terminal.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.spawn();
}

/// Whether `url` belongs to the viewer entry origin: Gmail, or the loopback
/// mock server of a debug build. A URL that only shares the host name does not.
/// Every comparison with the entry page uses this; where a page may open is
/// up to `decide_page`.
fn is_entry_origin(entry_url: &str, url: &Url) -> bool {
    let Ok(entry) = Url::parse(entry_url) else {
        return false;
    };
    let host_matches = match (url.host_str(), entry.host_str()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    host_matches
        && url.scheme() == entry.scheme()
        && url.port_or_known_default() == entry.port_or_known_default()
}

fn read_token_from_stdin() -> Result<Vec<u8>, String> {
    let mut token = vec![0u8; TOKEN_LEN];
    std::io::stdin()
        .read_exact(&mut token)
        .map_err(|_| "runtime token missing on stdin".to_string())?;
    Ok(token)
}

/// The one place that expands `generate_context!`, which embeds `dist/` and
/// the capabilities.
fn app_context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

/// Connects to the daemon that started this process and proves it with the
/// token from stdin. Returns once the daemon has accepted it, so no WebView
/// starts before that.
fn connect_daemon(
    paths: &AppPaths,
    account_id: &str,
    mode: ViewerMode,
) -> Result<Arc<IpcClient>, String> {
    let token = read_token_from_stdin()?;
    let client = IpcClient::connect(&paths.socket_path)?.with_context(account_id.to_string(), mode);
    client.send(&IpcMessage::Hello {
        proto: PROTO_VERSION,
        token: hushbox_core::cookie::SecretBytes::new(token),
        account_id: account_id.to_string(),
        mode,
    })?;
    client.wait_for_hello_ack(ipc_client::HELLO_ACK_TIMEOUT)?;
    Ok(Arc::new(client))
}

fn run_viewer(
    mode: ViewerMode,
    account_id: String,
    initial_url: Option<String>,
    hidden: bool,
) -> Result<(), String> {
    let entry_env = std::env::var("HUSHBOX_ENTRY_URL").ok();
    let feed_env = std::env::var("HUSHBOX_FEED_URL").ok();
    let (entry_url, feed_url) = resolve_viewer_endpoints(
        cfg!(debug_assertions),
        entry_env.as_deref(),
        feed_env.as_deref(),
    )?;
    let initial_url = initial_navigation_url(&entry_url, initial_url.as_deref())?.to_string();
    let paths = AppPaths::from_env()?;
    let profile = paths.ensure_profile_dir(&account_id)?;
    // Do not initialize Tauri/WebView2 until the daemon has verified the
    // stdin token and acknowledged the Hello on this same connection.
    let client = connect_daemon(&paths, &account_id, mode)?;

    let ctx = Arc::new(ViewerCtx {
        entry_url,
        initial_url,
        feed_url,
        window_file: paths.window_file(),
        ..ViewerCtx::new(client, mode)
    });

    let ctx_setup = ctx.clone();
    let profile_for_setup = profile.clone();
    let app = tauri::Builder::default()
        .setup(move |app| {
            let ctx = ctx_setup.clone();
            let profile = profile_for_setup.clone();
            let app_handle = app.handle().clone();

            // The hidden fetch window has no place of its own.
            let saved = (mode == ViewerMode::View)
                .then(|| window_state::load(&ctx.window_file).gmail)
                .flatten();
            let visible = mode == ViewerMode::View && !hidden;
            #[cfg(target_os = "linux")]
            let (width, height) = saved.map_or(MAIN_SIZE, |place| (place.width, place.height));
            #[cfg(not(target_os = "linux"))]
            let (width, height) = MAIN_SIZE;
            let mut builder = WebviewWindowBuilder::new(
                app,
                MAIN_WINDOW,
                WebviewUrl::External(Url::parse("about:blank").unwrap()),
            )
            .title("Hushbox")
            .inner_size(width.into(), height.into())
            // Windows shows it once it is where it was.
            .visible(visible && cfg!(not(windows)))
            .data_directory(profile)
            .initialization_script(include_str!("../inject/gmail.js"))
            .disable_drag_drop_handler();
            #[cfg(target_os = "linux")]
            {
                // No user agent of our own: WebKit names itself, and its name
                // grows with the system. Gmail warns about an old one.
                builder = builder.maximized(saved.is_some_and(|place| place.maximized));
            }
            // Ctrl with +, - or the wheel, as in a browser. Linux has its own
            // keys in `install_key_handler`.
            #[cfg(windows)]
            {
                builder = builder.zoom_hotkeys_enabled(true);
            }
            let ctx_page = ctx.clone();
            let ctx_new = ctx.clone();
            let ctx_nav = ctx.clone();
            let app_nav = app_handle.clone();
            builder = builder
                .on_navigation(move |url| {
                    // A hidden fetch must not open the browser when Google
                    // sends it straight on to a company.
                    if mode == ViewerMode::Fetch && is_sign_in_request(url) {
                        if !ctx_nav.fetch_once.swap(true, Ordering::SeqCst) {
                            report_need_login(ctx_nav.clone(), app_nav.clone());
                        }
                        return false;
                    }
                    let step = decide_page(&ctx_nav.entry_url, url, |url| {
                        ctx_nav.sign_in().navigate(url, Instant::now())
                    });
                    // Nobody clicked in a hidden fetch, so it opens nothing.
                    if mode == ViewerMode::Fetch {
                        if step == SignInStep::Restart && !ctx_nav.fetch_once.swap(true, Ordering::SeqCst) {
                            report_need_login(ctx_nav.clone(), app_nav.clone());
                        }
                        return step == SignInStep::Go(NavDecision::InApp);
                    }
                    let decision = match step {
                        SignInStep::Go(decision) => decision,
                        SignInStep::Restart => {
                            ctx_nav.restart_sign_in();
                            return false;
                        }
                    };
                    match decision {
                        NavDecision::InApp => true,
                        NavDecision::OpenExtracted(target) => {
                            open_ext::open_external(&target);
                            false
                        }
                        NavDecision::External(target) => {
                            open_ext::open_external(&target);
                            false
                        }
                        NavDecision::Deny => false,
                    }
                })
                // Popups never open as separate windows: a default popup window
                // would skip the navigation and download handlers above. An
                // in-app target loads in the main view instead (and passes
                // on_navigation there); everything else follows the same rules
                // as a click.
                .on_new_window(move |url, _features| {
                    if mode == ViewerMode::Fetch {
                        return NewWindowResponse::Deny;
                    }
                    let load_in_main = |url: Url| {
                        if let Some(w) = ctx_new.window() {
                            let _ = w.navigate(url);
                        }
                    };
                    let step = decide_page(&ctx_new.entry_url, &url, |url| {
                        ctx_new.sign_in().popup(url, Instant::now())
                    });
                    let decision = match step {
                        SignInStep::Go(decision) => decision,
                        SignInStep::Restart => {
                            ctx_new.restart_sign_in();
                            return NewWindowResponse::Deny;
                        }
                    };
                    match decision {
                        NavDecision::InApp if matches!(url.scheme(), "https" | "http") => {
                            load_in_main(url);
                        }
                        NavDecision::InApp | NavDecision::Deny => {}
                        NavDecision::OpenExtracted(target) | NavDecision::External(target) => {
                            open_ext::open_external(&target);
                        }
                    }
                    NewWindowResponse::Deny
                })
                .on_download(move |_webview, event| on_download(event))
                .on_page_load(move |window, payload| match payload.event() {
                    PageLoadEvent::Started => on_page_shown(&ctx_page, &window, payload.url()),
                    PageLoadEvent::Finished => {
                        on_page_finished(ctx_page.clone(), window, payload.url().clone());
                    }
                });

            let window = builder.build().map_err(|e| e.to_string())?;
            #[cfg(windows)]
            {
                set_big_icon(&window);
                restore_place(&window, saved, visible);
            }
            #[cfg(target_os = "linux")]
            if mode == ViewerMode::View {
                track_size(&window, &ctx, saved);
            }
            if let Ok(mut slot) = ctx.window.lock() {
                *slot = Some(window.clone());
            }

            let win_close = window.clone();
            let ctx_close = ctx.clone();
            window.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    hide_window(&win_close, &ctx_close);
                }
            });

            install_key_handler(&window, &ctx);
            if mode == ViewerMode::View {
                watch_window(window.clone(), ctx.clone());
            }

            let ctx_reader = ctx.clone();
            let ctx_closed = ctx.clone();
            ctx.client.start_reader(
                move |msg| handle_daemon_message(&ctx_reader, msg),
                move || on_daemon_closed(&ctx_closed),
            )?;

            if mode == ViewerMode::Fetch {
                let ctx_timeout = ctx.clone();
                let app_timeout = app_handle.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(45));
                    if !ctx_timeout.done.load(Ordering::SeqCst) {
                        let _ = ctx_timeout.client.send(&IpcMessage::FeedResult {
                            result: FeedResult::Error {
                                kind: "timeout".into(),
                            },
                        });
                        let _ = ctx_timeout
                            .client
                            .send(&IpcMessage::Exiting { reason: "timeout".into() });
                        finish_viewer(&ctx_timeout, &app_timeout);
                    }
                });
            } else {
                let ctx_timer = ctx.clone();
                thread::spawn(move || loop {
                    for _ in 0..600 {
                        thread::sleep(Duration::from_secs(1));
                        if ctx_timer.done.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    if !ctx_timer.done.load(Ordering::SeqCst) {
                        if let Some(w) = ctx_timer.window() {
                            send_cookie_sync(&w, &ctx_timer.client, &ctx_timer.feed_url, false);
                        }
                    }
                });
            }

            ctx.open_own(&window, Url::parse(&ctx.initial_url).unwrap());
            Ok(())
        })
        .build(app_context())
        .map_err(|e| e.to_string())?;

    app.run(move |_app_handle, event| {
        if let RunEvent::ExitRequested { code: None, .. } = event {
            // Viewer exit is controlled by daemon Shutdown/EOF handling.
        }
    });
    Ok(())
}

fn install_key_handler(window: &WebviewWindow, ctx: &Arc<ViewerCtx>) {
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::*;
        use webkit2gtk::WebViewExt;
        let window_clone = window.clone();
        let ctx_clone = ctx.clone();
        let _ = window.with_webview(move |wv| {
            let webview = wv.inner();
            let webview_keys = webview.clone();
            let win = window_clone.clone();
            let ctx_keys = ctx_clone.clone();
            webview.connect_key_press_event(move |_widget, event| {
                let state = event.state();
                if !state.contains(gtk::gdk::ModifierType::CONTROL_MASK) {
                    return gtk::glib::Propagation::Proceed;
                }
                let Some(key) = event.keyval().name() else {
                    return gtk::glib::Propagation::Proceed;
                };
                let key = key.to_ascii_lowercase();
                match key.as_str() {
                    // Ctrl+Q only closes the window too: quitting from here
                    // would stop the mail check and its notifications. The
                    // tray menu quits.
                    "w" | "q" => {
                        if win.label() == MAIN_WINDOW {
                            hide_window(&win, &ctx_keys);
                        } else {
                            let _ = win.close();
                        }
                        gtk::glib::Propagation::Stop
                    }
                    "r" => {
                        let _ = win.reload();
                        gtk::glib::Propagation::Stop
                    }
                    "plus" | "equal" | "kp_add" => {
                        let z = (webview_keys.zoom_level() + 0.1).min(3.0);
                        webview_keys.set_zoom_level(z);
                        gtk::glib::Propagation::Stop
                    }
                    "minus" | "kp_subtract" => {
                        let z = (webview_keys.zoom_level() - 0.1).max(0.5);
                        webview_keys.set_zoom_level(z);
                        gtk::glib::Propagation::Stop
                    }
                    "0" | "kp_0" => {
                        webview_keys.set_zoom_level(1.0);
                        gtk::glib::Propagation::Stop
                    }
                    _ => gtk::glib::Propagation::Proceed,
                }
            });
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, ctx);
    }
}

/// Keeps the daemon's idea of the window state in step with the real window.
/// A closed window is only hidden: the daemon then starts the grace timer and
/// retires the viewer (and every WebView helper process) when it expires. A
/// minimized window is still open and keeps its page.
///
/// The state is polled once a second. A change is sent at once, and the current
/// state is repeated every REPORT_REPEAT_SECS, so one lost or out-of-order
/// message (for example a close that raced a Show) cannot leave an open window
/// in the grace timer. The daemon ignores a repeat that changes nothing.
fn watch_window(window: WebviewWindow, ctx: Arc<ViewerCtx>) {
    const REPORT_REPEAT_SECS: u32 = 15;
    thread::spawn(move || {
        let mut since_report = 0u32;
        while !ctx.done.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(1));
            let Ok(visible) = window.is_visible() else {
                continue;
            };
            let hidden = !visible && !draft_is_open(&window, &ctx);
            since_report += 1;
            let changed = ctx.reported_hidden.load(Ordering::SeqCst) != hidden;
            if changed || since_report >= REPORT_REPEAT_SECS {
                since_report = 0;
                report_window_state(&ctx, hidden);
            }
        }
    });
}

fn draft_is_open(main: &WebviewWindow, ctx: &ViewerCtx) -> bool {
    ctx.draft_windows.load(Ordering::SeqCst) > 0
        && main
            .app_handle()
            .webview_windows()
            .iter()
            .any(|(label, window)| label != MAIN_WINDOW && window.is_visible().unwrap_or(false))
}

fn report_window_state(ctx: &ViewerCtx, hidden: bool) {
    ctx.reported_hidden.store(hidden, Ordering::SeqCst);
    let msg = if hidden {
        IpcMessage::WindowHidden
    } else {
        IpcMessage::WindowShown
    };
    let _ = ctx.client.send(&msg);
}

/// Puts the Gmail window where it was, then shows it if it is to be seen.
#[cfg(windows)]
fn restore_place(window: &WebviewWindow, saved: Option<Place>, visible: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    if let (Some(place), Ok(hwnd)) = (saved, window.hwnd()) {
        // Still hidden: a maximized window stays so until it is shown.
        if placement::apply(hwnd.0, place, SW_HIDE) && place.maximized {
            let _ = window.maximize();
        }
    }
    if visible {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Follows the size of the Gmail window. GTK's own count of it is the one a
/// window can be opened with again.
#[cfg(target_os = "linux")]
fn track_size(window: &WebviewWindow, ctx: &Arc<ViewerCtx>, saved: Option<Place>) {
    use gtk::prelude::*;
    let Ok(window) = window.gtk_window() else { return };
    let (width, height) = MAIN_SIZE;
    *lock(&ctx.place) = Some(saved.unwrap_or(Place { width, height, ..Place::default() }));
    let ctx = ctx.clone();
    window.connect_size_allocate(move |window, _| {
        let mut place = lock(&ctx.place);
        let Some(place) = place.as_mut() else { return };
        place.maximized = window.is_maximized();
        // A maximized window keeps the size it goes back to.
        if !place.maximized {
            (place.width, place.height) = window.size();
        }
    });
}

/// Saves the size and, on Windows, the place of the main window.
fn keep_place(window: &WebviewWindow, ctx: &ViewerCtx) {
    if ctx.mode != ViewerMode::View || window.label() != MAIN_WINDOW {
        return;
    }
    #[cfg(windows)]
    let place = window.hwnd().ok().and_then(|hwnd| placement::read(hwnd.0));
    #[cfg(not(windows))]
    let place = *lock(&ctx.place);
    if let Some(place) = place {
        placement::keep(&ctx.window_file, |state| state.gmail = Some(place));
    }
}

fn hide_window(window: &WebviewWindow, ctx: &Arc<ViewerCtx>) {
    keep_place(window, ctx);
    let _ = window.hide();
    // With a draft open, `watch_window` finds out what is still on screen.
    if ctx.draft_windows.load(Ordering::SeqCst) == 0 {
        report_window_state(ctx, true);
    }
    sync_cookies_in_background(window, ctx);
}

/// Reads the WebView cookies on a new thread and sends them to the daemon.
///
/// Never call `send_cookie_sync` on the main thread: on Windows,
/// `cookies_for_url` from an event handler (page load, close request) waits
/// for a WebView2 callback that cannot run until the handler returns, so it
/// never returns. Every later cookie read then queues behind it, which is why
/// an open viewer never delivered cookies to the daemon, and why the
/// Shutdown handler hung until the daemon killed the viewer.
fn sync_cookies_in_background(window: &WebviewWindow, ctx: &Arc<ViewerCtx>) {
    let window = window.clone();
    let ctx = ctx.clone();
    thread::spawn(move || send_cookie_sync(&window, &ctx.client, &ctx.feed_url, false));
}

fn cookie_fingerprint(
    cookies: &[CookieEntry],
) -> Vec<(&str, &str, Option<&str>, Option<&str>, bool, bool)> {
    let mut out: Vec<_> = cookies
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.value.expose(),
                c.domain.as_deref(),
                c.path.as_deref(),
                c.secure,
                c.http_only,
            )
        })
        .collect();
    out.sort();
    out
}

fn same_cookie_session(before: &[CookieEntry], after: &[CookieEntry]) -> bool {
    !before.is_empty() && !after.is_empty() && cookie_fingerprint(before) == cookie_fingerprint(after)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostFetchSync {
    None,
    Preserve,
    Revalidate,
}

fn post_fetch_sync(
    ok: bool,
    before: Option<&[CookieEntry]>,
    after: &[CookieEntry],
) -> PostFetchSync {
    if !ok {
        return PostFetchSync::None;
    }
    match before {
        Some(before) if same_cookie_session(before, after) => PostFetchSync::Preserve,
        _ => PostFetchSync::Revalidate,
    }
}

/// Blocking cookie read. Call only from a thread that is not the main thread
/// (see `sync_cookies_in_background`).
fn read_feed_cookies(window: &WebviewWindow, feed_url: &str) -> Option<Vec<CookieEntry>> {
    let url = Url::parse(feed_url).ok()?;
    let list = window.cookies_for_url(url).ok()?;
    Some(
        list.into_iter()
            .map(|c| CookieEntry {
                name: c.name().to_string(),
                value: SecretString::new(c.value().to_string()),
                domain: c.domain().map(|s| s.to_string()),
                path: c.path().map(|s| s.to_string()),
                secure: c.secure().unwrap_or(false),
                http_only: c.http_only().unwrap_or(false),
                expires: None,
            })
            .collect(),
    )
}

fn send_cookies(client: &IpcClient, cookies: Vec<CookieEntry>, from_fetch: bool) {
    let _ = client.send(&IpcMessage::CookieSync {
        cookies,
        from_fetch,
    });
}

/// Blocking cookie read and send. Call only from a thread that is not the
/// main thread (see `sync_cookies_in_background`).
fn send_cookie_sync(window: &WebviewWindow, client: &IpcClient, feed_url: &str, from_fetch: bool) {
    if let Some(cookies) = read_feed_cookies(window, feed_url) {
        send_cookies(client, cookies, from_fetch);
    }
}

/// The window has no address bar, so its title names the host of a company
/// sign-in page.
fn on_page_shown(ctx: &Arc<ViewerCtx>, window: &WebviewWindow, url: &Url) {
    ctx.entry_visit().page_shown(is_entry_origin(&ctx.entry_url, url));
    let (open_sign_in, at_company) = {
        let mut sign_in = ctx.sign_in();
        (sign_in.page_shown(url, Instant::now()), sign_in.at_company())
    };
    if open_sign_in {
        let (ctx, window) = (ctx.clone(), window.clone());
        thread::spawn(move || {
            if let Ok(url) = Url::parse(GOOGLE_SIGN_IN_URL) {
                ctx.open_own(&window, url);
            }
        });
    }
    let _ = window.set_title(&match url.host_str() {
        Some(host) if at_company => format!("{host} - Hushbox"),
        _ => "Hushbox".into(),
    });
}

fn on_page_finished(ctx: Arc<ViewerCtx>, window: WebviewWindow, url: Url) {
    if url.scheme() == "about" {
        return;
    }
    let on_entry = is_entry_origin(&ctx.entry_url, &url);
    match ctx.mode {
        ViewerMode::Settings | ViewerMode::Inbox => {}
        ViewerMode::View => {
            if on_entry {
                if !ctx.ready_sent.swap(true, Ordering::SeqCst) {
                    let _ = ctx.client.send(&IpcMessage::Ready);
                }
                sync_cookies_in_background(&window, &ctx);
                let waiting = std::mem::take(&mut *lock(&ctx.waiting_drafts));
                if !waiting.is_empty() {
                    thread::spawn(move || {
                        for url in waiting {
                            open_draft(&ctx, &window, url, true);
                        }
                    });
                }
            }
        }
        ViewerMode::Fetch => {
            if ctx.fetch_once.swap(true, Ordering::SeqCst) {
                return;
            }
            if !on_entry {
                report_need_login(ctx, window.app_handle().clone());
            } else {
                spawn_feed_fetch(&ctx, &window, true);
            }
        }
    }
}

/// Ends a fetch viewer that met a sign-in. Works off the main thread, because
/// the callers are WebView handlers.
fn report_need_login(ctx: Arc<ViewerCtx>, app: AppHandle) {
    thread::spawn(move || {
        let _ = ctx.client.send(&IpcMessage::FeedResult {
            result: FeedResult::NeedLogin,
        });
        ctx.fetch_result_sent.store(true, Ordering::SeqCst);
        let _ = ctx.client.send(&IpcMessage::Exiting {
            reason: "need_login".into(),
        });
        finish_viewer(&ctx, &app);
    });
}

fn spawn_feed_fetch(ctx: &Arc<ViewerCtx>, window: &WebviewWindow, exit_after: bool) {
    let ctx = ctx.clone();
    let window = window.clone();
    thread::spawn(move || {
        // The script runs in whatever page is shown. Only Gmail's own answer
        // counts: a company sign-in page could make up a feed.
        let visit = ctx.wait_for_entry();
        let before_cookies = read_feed_cookies(&window, &ctx.feed_url);
        let feed_url = ctx.feed_url.clone();
        let fetched = match visit {
            Some(_) => webview_js::fetch_feed_via_webview(&window, &feed_url),
            None => Err("not on the entry page".into()),
        };
        let still_there = visit.is_some() && ctx.entry_visit().current() == visit;
        let result = match fetched {
            _ if !still_there => FeedResult::Error {
                kind: "not_on_gmail".into(),
            },
            Ok((status, text)) => match classify_fetched_body(status, &text) {
                FeedClassification::Feed(_) => FeedResult::Ok { xml: text },
                FeedClassification::NeedLogin => FeedResult::NeedLogin,
                FeedClassification::Error(_) => FeedResult::Error {
                    kind: format!("http_{status}"),
                },
            },
            Err(_) => FeedResult::Error {
                kind: "fetch_failed".into(),
            },
        };
        let result = hushbox_core::ipc::bounded_feed_result(result);
        let ok = matches!(result, FeedResult::Ok { .. });
        let after_cookies = if ok {
            read_feed_cookies(&window, &ctx.feed_url).unwrap_or_default()
        } else {
            Vec::new()
        };
        match post_fetch_sync(ok, before_cookies.as_deref(), &after_cookies) {
            PostFetchSync::Preserve => {
                let _ = ctx.client.send(&IpcMessage::FeedResult { result });
                ctx.fetch_result_sent.store(true, Ordering::SeqCst);
                send_cookies(&ctx.client, after_cookies, true);
            }
            PostFetchSync::Revalidate => {
                send_cookies(&ctx.client, after_cookies, false);
                let _ = ctx.client.send(&IpcMessage::FeedResult { result });
                ctx.fetch_result_sent.store(true, Ordering::SeqCst);
            }
            PostFetchSync::None => {
                let _ = ctx.client.send(&IpcMessage::FeedResult { result });
                ctx.fetch_result_sent.store(true, Ordering::SeqCst);
            }
        }
        if exit_after {
            let _ = ctx.client.send(&IpcMessage::Exiting {
                reason: "fetch_done".into(),
            });
            let app = window.app_handle().clone();
            finish_viewer(&ctx, &app);
        } else {
            ctx.fetch_result_sent.store(false, Ordering::SeqCst);
        }
    });
}

fn show_main(ctx: &ViewerCtx, window: &WebviewWindow) {
    bring_up(window);
    report_window_state(ctx, false);
}

/// Shows a window in front of the others, also a minimized one.
fn bring_up(window: &WebviewWindow) {
    #[cfg(target_os = "linux")]
    let was_open = window.is_visible().unwrap_or(false);
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    #[cfg(target_os = "linux")]
    if was_open {
        let this = window.clone();
        let _ = window.run_on_main_thread(move || {
            if let Ok(window) = this.gtk_window() {
                inbox::insist(&window);
            }
        });
    }
}

/// Opens a Gmail draft in a window of its own, so the main window keeps its
/// page. It follows the same link rules, but never shows a company sign-in:
/// signing in happens in the main window. `again`: the draft already waited
/// for a sign-in once. It is not sent back a second time, or two pages that
/// disagree about the session would reload each other forever.
/// Never call this from a window event handler: building a window there hangs
/// on Windows.
fn open_draft(ctx: &Arc<ViewerCtx>, main: &WebviewWindow, url: Url, again: bool) {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let app = main.app_handle().clone();
    if ctx.draft_windows.load(Ordering::SeqCst) >= MAX_DRAFT_WINDOWS {
        // Show that something is there instead of doing nothing.
        if let Some((_, window)) = app.webview_windows().iter().find(|(label, _)| *label != MAIN_WINDOW) {
            bring_up(window);
        }
        return;
    }
    let label = format!("draft-{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let Ok(profile) = AppPaths::from_env().and_then(|p| p.ensure_profile_dir(hushbox_core::service::SESSION_PROFILE_ID)) else {
        return;
    };
    let builder = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url.clone()))
        .title("새 메일 - Hushbox")
        .inner_size(820.0, 720.0)
        .data_directory(profile)
        .initialization_script(include_str!("../inject/gmail.js"))
        .disable_drag_drop_handler();
    #[cfg(windows)]
    let builder = builder.zoom_hotkeys_enabled(true);
    let handed_over = Arc::new(AtomicBool::new(false));
    let sign_in_first = {
        let (ctx, app, main, label, url) = (ctx.clone(), app.clone(), main.clone(), label.clone(), url);
        move || {
            if again || handed_over.swap(true, Ordering::SeqCst) {
                return;
            }
            let (ctx, app, main, label, url) = (ctx.clone(), app.clone(), main.clone(), label.clone(), url.clone());
            thread::spawn(move || {
                lock(&ctx.waiting_drafts).push(url);
                show_main(&ctx, &main);
                // The main window may still show an inbox from before the
                // session ended. Loading it again leads to the sign-in.
                if ctx.entry_visit().current().is_some() {
                    if let Ok(entry) = Url::parse(&ctx.entry_url) {
                        ctx.open_own(&main, entry);
                    }
                }
                if let Some(window) = app.get_webview_window(&label) {
                    let _ = window.destroy();
                }
            });
        }
    };
    let (ctx_nav, ctx_new, ctx_page) = (ctx.clone(), ctx.clone(), ctx.clone());
    let (main_new, on_sign_in, gate) = (main.clone(), sign_in_first.clone(), Mutex::new(Gate::default()));
    let built = builder
        .on_navigation(move |url| {
            if lock(&gate).sends_away(url) || is_sign_in_request(url) {
                on_sign_in();
                return false;
            }
            match draft_page(&ctx_nav.entry_url, url) {
                NavDecision::InApp => true,
                NavDecision::OpenExtracted(target) | NavDecision::External(target) => {
                    open_ext::open_external(&target);
                    false
                }
                NavDecision::Deny => false,
            }
        })
        .on_new_window(move |url, _features| {
            match draft_page(&ctx_new.entry_url, &url) {
                NavDecision::InApp if matches!(url.scheme(), "https" | "http") => {
                    let (ctx, main) = (ctx_new.clone(), main_new.clone());
                    thread::spawn(move || {
                        let _ = main.navigate(url);
                        show_main(&ctx, &main);
                    });
                }
                NavDecision::InApp | NavDecision::Deny => {}
                NavDecision::OpenExtracted(target) | NavDecision::External(target) => {
                    open_ext::open_external(&target);
                }
            }
            NewWindowResponse::Deny
        })
        .on_download(move |_webview, event| on_download(event))
        .on_page_load(move |_window, payload| {
            let url = payload.url();
            if matches!(payload.event(), PageLoadEvent::Finished)
                && url.scheme() != "about"
                && !is_entry_origin(&ctx_page.entry_url, url)
            {
                sign_in_first();
            }
        })
        .build();
    let window = match built {
        Ok(window) => window,
        Err(e) => {
            eprintln!("hushbox-viewer: draft window: {e}");
            return;
        }
    };
    ctx.draft_windows.fetch_add(1, Ordering::SeqCst);
    let ctx_gone = ctx.clone();
    window.on_window_event(move |event| {
        // `watch_window` then reports whether anything is left on screen.
        if let WindowEvent::Destroyed = event {
            ctx_gone.draft_windows.fetch_sub(1, Ordering::SeqCst);
        }
    });
    #[cfg(windows)]
    set_big_icon(&window);
    install_key_handler(&window, ctx);
    let _ = window.set_focus();
    report_window_state(ctx, false);
}

/// Where a draft window goes: the rules of a click while nobody signs in.
fn draft_page(entry_url: &str, url: &Url) -> NavDecision {
    match decide_page(entry_url, url, |url| SignInStep::Go(decide_navigation(url.as_str()))) {
        SignInStep::Go(decision) => decision,
        SignInStep::Restart => NavDecision::Deny,
    }
}

fn on_download(event: DownloadEvent<'_>) -> bool {
    match event {
        DownloadEvent::Requested { url, destination } => {
            *destination = open_ext::download_destination(&url, destination);
        }
        DownloadEvent::Finished { path, success, .. } => {
            if success {
                open_ext::notify_download_done(path.as_deref());
            }
        }
        _ => {}
    }
    true
}

fn handle_daemon_message(ctx: &Arc<ViewerCtx>, msg: IpcMessage) {
    match msg {
        IpcMessage::Show { url, .. } => {
            if ctx.mode != ViewerMode::View {
                return;
            }
            let Some(window) = ctx.window() else { return };
            show_main(ctx, &window);
            if let Some(target) = url {
                match decide_navigation(&target) {
                    NavDecision::InApp => {
                        if let Ok(u) = Url::parse(&target) {
                            ctx.open_named(&window, u);
                        }
                    }
                    NavDecision::OpenExtracted(t) | NavDecision::External(t) => {
                        open_ext::open_external(&t)
                    }
                    NavDecision::Deny => {}
                }
            }
        }
        IpcMessage::Compose { url } => {
            let (Some(window), ViewerMode::View) = (ctx.window(), ctx.mode) else { return };
            match Url::parse(&url) {
                Ok(url) if is_entry_origin(&ctx.entry_url, &url) => open_draft(ctx, &window, url, false),
                _ => {}
            }
        }
        IpcMessage::Hide => {
            let Some(window) = ctx.window() else { return };
            hide_window(&window, ctx);
            // A draft may hold text that Gmail has not saved. It stays and
            // comes to the front, so the user sees what keeps Gmail running.
            for (label, draft) in window.app_handle().webview_windows() {
                if label != MAIN_WINDOW {
                    bring_up(&draft);
                }
            }
        }
        // This runs on the IPC reader thread: never block it on a cookie
        // read, or later messages (Show, Shutdown) are never handled.
        IpcMessage::SyncCookies => {
            if let Some(window) = ctx.window() {
                sync_cookies_in_background(&window, ctx);
            }
        }
        IpcMessage::FetchFeed => {
            if ctx.mode == ViewerMode::View {
                if ctx.fetch_result_sent.swap(true, Ordering::SeqCst) {
                    return;
                }
                if let Some(window) = ctx.window() {
                    spawn_feed_fetch(ctx, &window, false);
                }
            }
        }
        IpcMessage::Shutdown { .. } => {
            if ctx.shutting_down.swap(true, Ordering::SeqCst) {
                return;
            }
            // Give the final cookie sync at most 2 s, so a stuck cookie read
            // cannot keep the viewer alive until the daemon kills it.
            if let Some(window) = ctx.window() {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx_sync = ctx.clone();
                thread::spawn(move || {
                    send_cookie_sync(&window, &ctx_sync.client, &ctx_sync.feed_url, false);
                    let _ = tx.send(());
                });
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            if let Some(window) = ctx.window() {
                keep_place(&window, ctx);
            }
            let _ = ctx.client.send(&IpcMessage::Exiting {
                reason: "shutdown".into(),
            });
            if let Some(window) = ctx.window() {
                let app = window.app_handle().clone();
                finish_viewer(ctx, &app);
            }
        }
        _ => {}
    }
}

fn on_daemon_closed(ctx: &Arc<ViewerCtx>) {
    if ctx.done.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = ctx.window() {
        keep_place(&window, ctx);
        let _ = window.destroy();
        let app = window.app_handle().clone();
        app.exit(0);
    } else {
        std::process::exit(0);
    }
}

fn finish_viewer(ctx: &ViewerCtx, app: &AppHandle) {
    if ctx.done.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = ctx.window() {
        let _ = window.destroy();
    }
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_mail_of_the_shown_page_loads_nothing() {
        let same = |a: &str, b: &str| same_page(&Url::parse(a).unwrap(), &Url::parse(b).unwrap());
        let gmail = "https://mail.google.com/mail/u/0/";
        assert!(same(&format!("{gmail}#inbox"), &format!("{gmail}#all/19b")));
        assert!(same(gmail, &format!("{gmail}#all/19b")));
        assert!(!same(gmail, "https://mail.google.com/mail/u/1/#all/19b"));
        assert!(!same("https://accounts.google.com/", &format!("{gmail}#all/19b")));
        // Without a mail it is a real load, as before.
        assert!(!same(gmail, gmail));
    }

    /// A click on a page while nobody is signing in.
    fn decide_page(entry_url: &str, url: &Url) -> NavDecision {
        let step = super::decide_page(entry_url, url, |url| {
            SignIn::default().navigate(url, Instant::now())
        });
        match step {
            SignInStep::Go(decision) => decision,
            SignInStep::Restart => panic!("restarted for {url}"),
        }
    }

    #[test]
    fn initial_navigation_uses_the_selected_account_url_only() {
        let entry = "https://mail.google.com/mail/u/0/";
        let selected = "https://mail.google.com/mail/u/2/";
        let chosen = initial_navigation_url(entry, Some(selected)).unwrap();
        assert_eq!(chosen.as_str(), selected);
        assert_ne!(chosen.path(), "/mail/u/0/");
        // With no selected account the viewer opens the plain entry once.
        let plain = initial_navigation_url(entry, None).unwrap();
        assert_eq!(plain.as_str(), entry);
    }

    #[test]
    fn initial_navigation_rejects_other_hosts_without_fallback() {
        let entry = "https://mail.google.com/mail/u/0/";
        for bad in [
            "https://evil.example/mail/u/1/",
            "https://mail.google.com.evil.example/mail/u/1/",
            "https://accounts.google.com/",
            "http://mail.google.com/mail/u/1/",
            "https://www.google.com/url?q=https://mail.google.com/mail/u/1/",
        ] {
            assert!(
                initial_navigation_url(entry, Some(bad)).is_err(),
                "should reject {bad:?} instead of opening another URL"
            );
        }
    }

    #[test]
    fn only_the_mock_server_may_use_plain_http() {
        let decide = |entry: &str, url: &str| decide_page(entry, &Url::parse(url).unwrap());
        let mock = "http://127.0.0.1:4321/mock/session/entry";
        assert_eq!(decide(mock, mock), NavDecision::InApp);
        assert_eq!(decide(mock, "http://127.0.0.1:4321/other"), NavDecision::InApp);
        let (entry, _) = resolve_viewer_endpoints(false, None, None).unwrap();
        for (entry, url) in [
            (mock, "http://127.0.0.1:9/other"),
            (mock, "http://mail.google.com/mail/u/0/"),
            // The real entry page: no exception for its own host.
            (&entry, "http://mail.google.com/mail/u/0/"),
            (&entry, "http://mail.google.com:8080/"),
            (&entry, mock),
        ] {
            assert_eq!(decide(entry, url), NavDecision::External(url.into()), "{url}");
        }
        assert_eq!(decide(&entry, &entry), NavDecision::InApp);
        // A popup of Gmail and one to another site.
        assert_eq!(
            decide(&entry, "https://mail.google.com/mail/u/0/?ui=2&view=btop"),
            NavDecision::InApp
        );
        let other = "https://example.com/doc";
        assert_eq!(decide(&entry, other), NavDecision::External(other.into()));
    }

    #[test]
    fn an_entry_visit_ends_with_any_other_page() {
        let mut visit = EntryVisit::default();
        assert_eq!(visit.current(), None);
        visit.page_shown(false);
        assert_eq!(visit.current(), None);
        visit.page_shown(true);
        let first = visit.current();
        assert!(first.is_some());
        // Gmail loading itself again is still Gmail.
        visit.page_shown(true);
        assert_eq!(visit.current(), first);
        visit.page_shown(false);
        assert_eq!(visit.current(), None);
        visit.page_shown(true);
        assert!(visit.current().is_some() && visit.current() != first);
    }

    #[test]
    fn parses_initial_url_argument() {
        let args: Vec<String> = [
            "view",
            "--account",
            "main",
            "--initial-url",
            "https://mail.google.com/mail/u/1/",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_viewer_args(&args).unwrap();
        assert_eq!(parsed.mode, ViewerMode::View);
        assert_eq!(parsed.account_id, "main");
        assert_eq!(
            parsed.initial_url.as_deref(),
            Some("https://mail.google.com/mail/u/1/")
        );
        let plain: Vec<String> = ["view", "--account", "main"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(parse_viewer_args(&plain).unwrap().initial_url, None);
        let settings = ["settings", "--account", "settings"].map(String::from);
        assert_eq!(parse_viewer_args(&settings).unwrap().mode, ViewerMode::Settings);
    }

    fn test_cookie(name: &str, value: &str) -> CookieEntry {
        CookieEntry {
            name: name.into(),
            value: SecretString::new(value.into()),
            domain: Some(".google.com".into()),
            path: Some("/".into()),
            secure: true,
            http_only: true,
            expires: None,
        }
    }

    #[test]
    fn post_fetch_plan_revalidates_on_cookie_change_or_uncertainty() {
        let before = vec![test_cookie("SID", "a")];
        let switched = vec![test_cookie("SID", "b")];
        assert_eq!(
            post_fetch_sync(true, Some(&before), &before),
            PostFetchSync::Preserve
        );
        assert_eq!(
            post_fetch_sync(true, Some(&before), &switched),
            PostFetchSync::Revalidate
        );
        assert_eq!(
            post_fetch_sync(true, None, &before),
            PostFetchSync::Revalidate
        );
        assert_eq!(
            post_fetch_sync(true, Some(&before), &[]),
            PostFetchSync::Revalidate
        );
        assert_eq!(post_fetch_sync(false, Some(&before), &before), PostFetchSync::None);
    }

    #[test]
    fn entry_origin_is_scheme_host_and_port_exact() {
        let parse = |url: &str| Url::parse(url).unwrap();
        let external = |url: &str| NavDecision::External(parse(url).into());
        let entry = "https://mail.google.com/mail/u/0/";
        for good in ["https://mail.google.com/mail/u/2/", "https://mail.google.com:443/url?q=x"] {
            assert!(is_entry_origin(entry, &parse(good)), "{good}");
            assert_eq!(decide_page(entry, &parse(good)), NavDecision::InApp, "{good}");
        }
        // None of these counts as a finished load of the entry page. The
        // second value is where a link or popup to it goes.
        for (bad, target) in [
            // Plain HTTP to the entry host opens in the external browser.
            ("http://mail.google.com/mail/u/0/", None),
            ("http://mail.google.com/", None),
            ("http://mail.google.com:443/", None),
            // Other schemes cannot borrow the host name.
            ("javascript://mail.google.com/%0aalert(1)", Some(NavDecision::Deny)),
            ("file://mail.google.com/etc/passwd", Some(NavDecision::Deny)),
            ("ftp://mail.google.com/", Some(NavDecision::Deny)),
            // The allowlist names hosts, so another HTTPS port stays in the app.
            ("https://mail.google.com:8443/", Some(NavDecision::InApp)),
            ("https://mail.google.com.evil.example/", None),
            ("https://mail.google.com./", None),
            ("https://evil.example/https://mail.google.com/", None),
        ] {
            assert!(!is_entry_origin(entry, &parse(bad)), "{bad}");
            assert_eq!(decide_page(entry, &parse(bad)), target.unwrap_or_else(|| external(bad)), "{bad}");
        }
        // The debug mock server has an http loopback entry; only its exact
        // scheme, host and port may stay in the viewer.
        let mock = "http://127.0.0.1:41234/mock/session/entry";
        let feed = parse("http://127.0.0.1:41234/mock/session/u/0/feed/atom");
        assert!(is_entry_origin(mock, &feed));
        assert_eq!(decide_page(mock, &feed), NavDecision::InApp);
        for bad in [
            "http://127.0.0.1:41235/mock/session/u/0/feed/atom",
            "http://localhost:41234/mock/session/entry",
            "https://127.0.0.1:41234/mock/session/entry",
        ] {
            assert!(!is_entry_origin(mock, &parse(bad)), "{bad}");
            assert_eq!(decide_page(mock, &parse(bad)), external(bad), "{bad}");
        }
        // Even an HTTP entry page gets no exception unless it is the mock server.
        let http = "http://mail.google.com/mail/u/0/";
        assert_eq!(decide_page(http, &parse(http)), external(http));
    }

    #[test]
    fn cookie_snapshot_detects_session_switch() {
        let before = vec![test_cookie("SID", "a"), test_cookie("HSID", "h")];
        let reordered = vec![test_cookie("HSID", "h"), test_cookie("SID", "a")];
        assert!(same_cookie_session(&before, &reordered));
        let switched = vec![test_cookie("SID", "b"), test_cookie("HSID", "h")];
        assert!(!same_cookie_session(&before, &switched));
        assert!(!same_cookie_session(&before, &[]));
        assert!(!same_cookie_session(&[], &before));
        assert!(!same_cookie_session(&[], &[]));
    }
}
