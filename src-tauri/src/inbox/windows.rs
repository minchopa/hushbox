//! Win32 controls that this file draws itself in the colours of `Look`. The
//! controls stay real ones, so the keyboard and screen readers know them; the
//! window paints what lies between them, also the scroll bars. The window procedure runs again inside
//! many calls (`SendMessageW` sends paint and measure requests), so no cell
//! stays borrowed across one.

use super::canvas::{Canvas, Font, Hit, Passage, Pen, Side};
use super::icon::Icon;
use super::mark::{word, Bar};
use super::model::{account_name, mute_menu, shortcut, Key, Panes, Shortcut};
use super::*;
use crate::ipc_client::IpcClient;
use hushbox_core::inbox::{InboxAccount, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use hushbox_core::window_state;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{GlobalFree, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::SystemInformation::{GetTickCount64, OSVERSIONINFOW};
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, SystemParametersInfoForDpi,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::Ime::ImmAssociateContext;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, IsWindowEnabled, MapVirtualKeyW, ReleaseCapture, SetCapture, SetFocus,
    TrackMouseEvent, MAPVK_VK_TO_CHAR, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F5,
    VK_LBUTTON, VK_MENU, VK_NUMPAD0, VK_NUMPAD9, VK_RBUTTON, VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ID_LIST: usize = 100;
const ID_NAV: usize = 101;
const ID_SEARCH: usize = 102;
/// The buttons have the ids from here on, in the order of `Ui::buttons`.
const ID_BUTTON: usize = 110;
const ALL_MAIL: usize = 0;
const CLOSE: usize = 1;
const OPEN: usize = 2;
const PREFER: usize = 3;
/// The accounts, in a narrow window.
const MENU: usize = 4;
const CLEAR: usize = 5;
const RELOAD: usize = 6;
const MAIL_OPEN: usize = 7;
const MAIL_REPLY: usize = 8;
/// Below the text of an empty list.
const EMPTY_OPEN: usize = 9;
const BUTTONS: [&str; 10] =
    [ALL, CLOSE_GMAIL, OPEN_GMAIL, SETTINGS, ACCOUNTS, "검색 지우기", REFRESH, OPEN_MAIL, REPLY, OPEN_GMAIL];

/// Styles of a static text: it hears the mouse, and `&` is a letter.
const SS_NOTIFY: u32 = 0x100;
const SS_NOPREFIX: u32 = 0x80;
/// tauri-build embeds the app icon under this id.
const APP_ICON_ID: usize = 32512;
/// `DWMWA_USE_IMMERSIVE_DARK_MODE` before Windows 10 20H1.
const OLD_DARK_MODE: u32 = 19;
/// The scroll bars come and go.
const FADE: usize = 1;
const FADE_STEPS: u8 = 6;
/// How long a scroll bar stays after the list has moved.
const BAR_STAYS_MS: u64 = 900;
/// Something waits in `INCOMING`.
const WM_INCOMING: u32 = WM_APP + 1;

enum Incoming {
    State(InboxState),
    Show,
    Quit,
}

/// From the reader thread to the window.
static INCOMING: Mutex<Vec<Incoming>> = Mutex::new(Vec::new());

struct Ui {
    client: Arc<IpcClient>,
    window: HWND,
    /// The accounts in the sidebar. The row for all of them is a button above.
    nav: HWND,
    search: HWND,
    tips: Cell<HWND>,
    list: HWND,
    /// The text of the mail in the preview: it can be selected and copied.
    text: HWND,
    buttons: [HWND; BUTTONS.len()],
    canvas: Canvas,
    fonts: RefCell<Rc<Fonts>>,
    /// The search field writes with the older text functions of Windows.
    field_font: Cell<HFONT>,
    look: Cell<Look>,
    grounds: Cell<Grounds>,
    model: RefCell<Model>,
    status: RefCell<String>,
    /// The mails and accounts in the list controls.
    mails: RefCell<Vec<InboxMail>>,
    accounts: RefCell<Vec<InboxAccount>>,
    /// The control under the pointer and, in a list, its row.
    hover: Cell<(HWND, usize)>,
    /// The mail on which the mouse button went down.
    pressed: RefCell<Option<InboxMail>>,
    words: RefCell<Words>,
    /// Of the list and of the accounts.
    scrolls: [Scroll; 2],
    /// Turns of the wheel that did not make a whole row yet.
    wheel: Cell<i32>,
    /// The control that had the keyboard when the user left the window.
    last_focus: Cell<HWND>,
    /// Where place and split are kept.
    layout_file: PathBuf,
    /// Width of the list, once the user has moved the split.
    list_width: Cell<Option<i32>>,
    /// While the split is dragged: the pointer minus the line.
    drag: Cell<Option<i32>>,
}

/// The text in the preview.
#[derive(Default)]
struct Words {
    text: Vec<u16>,
    /// The same text as it is on the screen. None while there is no preview.
    passage: Option<Passage>,
    /// Where the marking began and where it is now.
    marked: (usize, usize),
    /// What a low window has scrolled away, in pixels.
    above: i32,
}

impl Words {
    fn range(&self) -> (usize, usize) {
        (self.marked.0.min(self.marked.1), self.marked.0.max(self.marked.1))
    }
}

#[derive(Default)]
struct Scroll {
    bar: Cell<Bar>,
    moved: Cell<u64>,
    /// The pointer is on the list or its bar, or on the bar.
    near: Cell<bool>,
    on: Cell<bool>,
    /// Where the thumb was taken.
    held: Cell<Option<i32>>,
    /// From 0, not there, to `FADE_STEPS`.
    level: Cell<u8>,
}

struct Fonts {
    normal: Font,
    strong: Font,
    small: Font,
    /// The text of a mail.
    body: Font,
    heading: Font,
    title: Font,
}

#[derive(Clone, Copy)]
struct Grounds {
    side: HBRUSH,
    panel: HBRUSH,
    field: HBRUSH,
}

/// Where everything is, in pixels of the window.
struct Places {
    panes: Panes,
    narrow: bool,
    /// The sheet with the list and the preview, on the ground of the window.
    panel: RECT,
    /// Right edge of the list.
    middle: i32,
    /// Top of the line below the title of the list, and of the mails.
    status: i32,
    rows: i32,
    search: RECT,
    width: i32,
    height: i32,
}

/// The parts of the preview, which depend on the length of the texts.
struct Preview {
    actions: i32,
    subject: (String, RECT),
    /// Top of the sender, and of the line between this and the text.
    from: i32,
    line: i32,
    text: RECT,
    part: RECT,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn ui() -> Option<Rc<Ui>> {
    UI.with(|ui| ui.borrow().clone())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn local_time(unix: i64) -> Option<LocalTime> {
    if unix == 0 {
        return None;
    }
    let time = SYSTEMTIME::from_unix(unix)?;
    // SAFETY: both structures are valid; no time zone means the current one.
    unsafe {
        let mut local: SYSTEMTIME = std::mem::zeroed();
        (SystemTimeToTzSpecificLocalTime(null(), &time, &mut local) != 0).then_some(LocalTime {
            year: local.wYear.into(),
            month: local.wMonth.into(),
            day: local.wDay.into(),
            hour: local.wHour.into(),
            minute: local.wMinute.into(),
        })
    }
}

trait FromUnix: Sized {
    fn from_unix(unix: i64) -> Option<Self>;
}

impl FromUnix for SYSTEMTIME {
    fn from_unix(unix: i64) -> Option<Self> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Time::FileTimeToSystemTime;
        // 100 ns steps since 1601.
        let ticks = u64::try_from(unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?).ok()?;
        let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        // SAFETY: both structures are valid.
        unsafe {
            let mut time: SYSTEMTIME = std::mem::zeroed();
            (FileTimeToSystemTime(&file, &mut time) != 0).then_some(time)
        }
    }
}

fn post(window: usize, what: Incoming) {
    INCOMING.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    // SAFETY: a window that is gone only makes this fail.
    unsafe { PostMessageW(window as HWND, WM_INCOMING, 0, 0) };
}

pub fn run(client: Arc<IpcClient>, layout_file: PathBuf) -> Result<(), String> {
    let error = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    // SAFETY: plain Win32 calls on this thread, which owns the window.
    unsafe {
        // Fails if the manifest has already set it.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module = GetModuleHandleW(null());
        let canvas = Canvas::new().map_err(|e| format!("Direct2D: {e}"))?;
        let class = wide("HushboxInbox");
        let registered = RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: app_icon(module, GetSystemMetrics(SM_CXICON)),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: app_icon(module, GetSystemMetrics(SM_CXSMICON)),
        });
        if registered == 0 {
            return Err(error("window class"));
        }
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide("Hushbox").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SIZE.0,
            SIZE.1,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if window.is_null() {
            return Err(error("window"));
        }
        // In the order of the Tab key.
        let child = |class: &str, text: &str, style: u32, id: usize| {
            CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_TABSTOP | style,
                0,
                0,
                0,
                0,
                window,
                id as HMENU,
                module,
                null(),
            )
        };
        let button = |index: usize| child("BUTTON", BUTTONS[index], BS_OWNERDRAW as u32, ID_BUTTON + index);
        // Strings make the rows readable for a screen reader.
        let rows = WS_VISIBLE
            | (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32;
        let mut buttons = [null_mut(); BUTTONS.len()];
        for index in [MENU, ALL_MAIL] {
            buttons[index] = button(index);
        }
        let nav = child("LISTBOX", "", rows & !WS_VISIBLE, ID_NAV);
        for index in [CLOSE, OPEN, PREFER] {
            buttons[index] = button(index);
        }
        let search = child("EDIT", "", WS_VISIBLE | ES_AUTOHSCROLL as u32, ID_SEARCH);
        for index in [CLEAR, RELOAD] {
            buttons[index] = button(index);
        }
        let list = child("LISTBOX", "", rows, ID_LIST);
        for index in [EMPTY_OPEN, MAIL_OPEN, MAIL_REPLY] {
            buttons[index] = button(index);
        }
        // A screen reader reads the words of a static text.
        let text = child("STATIC", "", SS_NOTIFY | SS_NOPREFIX, 0);
        if list.is_null() || nav.is_null() || search.is_null() || text.is_null() {
            return Err(error("controls"));
        }
        // Letters are shortcuts everywhere but in the search field. With Korean
        // input on, an input method would take them first.
        for control in buttons.into_iter().chain([window, nav, list, text]) {
            ImmAssociateContext(control, null_mut());
        }
        SetWindowSubclass(search, Some(search_proc), 1, 0);
        SetWindowSubclass(text, Some(text_proc), 1, 0);
        let fonts = Rc::new(fonts(&canvas, window).map_err(|e| format!("DirectWrite: {e}"))?);
        let saved = window_state::load(&layout_file);
        let ui = Rc::new(Ui {
            client: client.clone(),
            window,
            nav,
            search,
            tips: Cell::new(null_mut()),
            list,
            text,
            buttons,
            canvas,
            fonts: RefCell::new(fonts),
            field_font: Cell::new(null_mut()),
            look: Cell::new(LIGHT),
            grounds: Cell::new(std::mem::zeroed()),
            model: RefCell::default(),
            status: RefCell::default(),
            mails: RefCell::default(),
            accounts: RefCell::default(),
            hover: Cell::new((null_mut(), 0)),
            pressed: RefCell::default(),
            words: RefCell::default(),
            scrolls: Default::default(),
            wheel: Cell::new(0),
            last_focus: Cell::new(null_mut()),
            layout_file,
            list_width: Cell::new(saved.inbox_list_width),
            drag: Cell::new(None),
        });
        UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
        ui.first_place();
        allow_dark_menus();
        ui.name_icons(module);
        ui.load_look();
        ui.load_fonts();
        ui.show_state();
        let id = window as usize;
        client.start_reader(
            move |msg| match msg {
                IpcMessage::InboxState { state } => post(id, Incoming::State(state)),
                IpcMessage::Show { .. } => post(id, Incoming::Show),
                IpcMessage::Shutdown { .. } => post(id, Incoming::Quit),
                _ => {}
            },
            move || post(id, Incoming::Quit),
        )?;
        // Where it was, if that is still on a screen.
        let restored = saved.inbox.is_some_and(|place| {
            let show = if place.maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL };
            crate::placement::apply(window, place, show)
        });
        if !restored {
            ShowWindow(window, SW_SHOWNORMAL);
        }
        SetForegroundWindow(window);
        ui.focus();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let row = |list: HWND| if msg.hwnd == list { ui.row_at(list, msg.lParam) } else { None };
            match msg.message {
                WM_KEYDOWN if ui.key(msg.wParam) => continue,
                WM_MOUSEMOVE => ui.point_at(msg.hwnd, msg.lParam),
                WM_MOUSELEAVE => ui.point_at(null_mut(), 0),
                WM_MOUSEWHEEL => {
                    ui.turn_wheel(msg.wParam, msg.pt);
                    continue;
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if msg.hwnd == ui.list || msg.hwnd == ui.nav => {
                    let pressed = row(ui.list).filter(|_| msg.message == WM_LBUTTONDOWN);
                    let mail = pressed.and_then(|index| ui.mails.borrow().get(index).cloned());
                    ui.pressed.replace(mail);
                    // The control would take the last row for the room below it.
                    if row(ui.list).or(row(ui.nav)).is_none() {
                        SetFocus(msg.hwnd);
                        continue;
                    }
                }
                _ => {}
            }
            // It passes on most messages itself, also a mouse click.
            if IsDialogMessageW(window, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == WM_LBUTTONUP {
                let pressed = ui.pressed.take();
                // The list may have changed while the button was down.
                let index = row(ui.list).filter(|index| pressed.is_some() && ui.mails.borrow().get(*index) == pressed.as_ref());
                if let Some(index) = index.filter(|_| !ui.has_preview()) {
                    SendMessageW(ui.list, LB_SETCURSEL, index, 0);
                    ui.selected();
                    ui.open();
                }
            }
            ui.watch_lists();
        }
    }
    Ok(())
}

unsafe fn app_icon(module: HMODULE, size: i32) -> HICON {
    LoadImageW(module, APP_ICON_ID as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as HICON
}

/// The search field with its hint. The control's own hint has a fixed grey
/// that is hard to read on a dark ground.
unsafe extern "system" fn search_proc(
    field: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let result = DefSubclassProc(field, msg, wparam, lparam);
    if msg == WM_PAINT && GetWindowTextLengthW(field) == 0 {
        if let Some(ui) = ui() {
            let mut area: RECT = std::mem::zeroed();
            GetClientRect(field, &mut area);
            HideCaret(field);
            let dc = GetDC(field);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, bgr(ui.look.get().dim));
            let font = SelectObject(dc, ui.field_font.get());
            let hint = wide(SEARCH);
            DrawTextW(dc, hint.as_ptr(), hint.len() as i32 - 1, &mut area, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            SelectObject(dc, font);
            ReleaseDC(field, dc);
            ShowCaret(field);
        }
    }
    result
}

/// The text of the mail. Words in it can be marked and copied.
unsafe extern "system" fn text_proc(
    field: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let Some(ui) = ui() else { return DefSubclassProc(field, msg, wparam, lparam) };
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(field, &mut paint);
            ui.paint_text(dc);
            EndPaint(field, &paint);
        }
        WM_GETDLGCODE => return DLGC_WANTCHARS as LRESULT,
        // The control would draw the new text itself, in its own way.
        WM_SETTEXT => {
            let result = DefWindowProcW(field, msg, wparam, lparam);
            InvalidateRect(field);
            return result;
        }
        // As in an input field: the Tab key marks everything.
        WM_SETFOCUS if GetKeyState(VK_LBUTTON.into()) >= 0 && GetKeyState(VK_RBUTTON.into()) >= 0 => ui.mark_all(),
        WM_SETFOCUS => {}
        WM_KILLFOCUS => ui.mark(0, 0),
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_IBEAM));
            return 1;
        }
        WM_LBUTTONDOWN => {
            SetFocus(field);
            SetCapture(field);
            ui.mark_to(lparam, GetKeyState(VK_SHIFT.into()) >= 0);
        }
        WM_RBUTTONDOWN => {
            SetFocus(field);
        }
        WM_MOUSEMOVE if GetCapture() == field => ui.mark_to(lparam, false),
        WM_LBUTTONUP => {
            ReleaseCapture();
        }
        WM_LBUTTONDBLCLK => ui.mark_word(lparam),
        WM_CONTEXTMENU => ui.text_menu(lparam),
        _ => return DefSubclassProc(field, msg, wparam, lparam),
    }
    0
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(ui) = ui() else {
        return DefWindowProcW(window, msg, wparam, lparam);
    };
    match msg {
        // Gone from the screen, but still in the taskbar, and back at once.
        WM_CLOSE => {
            ui.save_layout();
            ShowWindow(window, SW_MINIMIZE);
        }
        WM_DESTROY => {
            ui.save_layout();
            PostQuitMessage(0);
        }
        // The window was moved or sized.
        WM_EXITSIZEMOVE => ui.save_layout(),
        // The menu of a mail: a right click, or the menu key.
        WM_CONTEXTMENU if wparam as HWND == ui.list => ui.mail_menu(lparam),
        WM_SETCURSOR if wparam as HWND == window && (lparam & 0xffff) as u32 == HTCLIENT => {
            let mut at: POINT = std::mem::zeroed();
            GetCursorPos(&mut at);
            ScreenToClient(window, &mut at);
            if ui.drag.get().is_none() && !ui.on_split(at) {
                return DefWindowProcW(window, msg, wparam, lparam);
            }
            SetCursor(LoadCursorW(null_mut(), IDC_SIZEWE));
            return 1;
        }
        WM_SIZE => ui.layout(),
        WM_SETFOCUS => ui.return_focus(),
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT { x: ui.scale(MIN_SIZE.0), y: ui.scale(MIN_SIZE.1) };
        }
        WM_DPICHANGED => {
            let area = &*(lparam as *const RECT);
            ui.load_fonts();
            SetWindowPos(
                window,
                null_mut(),
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            ui.layout();
        }
        WM_SETTINGCHANGE if !changes_look(wparam, lparam) => return DefWindowProcW(window, msg, wparam, lparam),
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            ui.load_look();
            ui.load_fonts();
            ui.layout();
        }
        WM_MEASUREITEM => (*(lparam as *mut MEASUREITEMSTRUCT)).itemHeight = ui.row_height() as u32,
        WM_DRAWITEM => ui.draw(&*(lparam as *const DRAWITEMSTRUCT)),
        WM_ERASEBKGND => return 1,
        WM_PAINT => ui.paint(),
        // A field that can only be read counts as a static text.
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let (look, grounds, control) = (ui.look.get(), ui.grounds.get(), lparam as HWND);
            let (color, brush) = match () {
                _ if control == ui.search => (look.field, grounds.field),
                _ if control == ui.nav => (look.side, grounds.side),
                _ => (look.panel, grounds.panel),
            };
            SetTextColor(wparam as HDC, bgr(look.ink));
            SetBkColor(wparam as HDC, bgr(color));
            return brush as LRESULT;
        }
        // The user has seen what was new.
        WM_ACTIVATE if wparam & 0xffff == WA_INACTIVE as usize => {
            let focus = GetFocus();
            if IsChild(window, focus) != 0 {
                ui.last_focus.set(focus);
            }
            if ui.model.borrow_mut().seen() {
                InvalidateRect(ui.list);
            }
            ui.save_layout();
            return DefWindowProcW(window, msg, wparam, lparam);
        }
        WM_COMMAND => ui.command(wparam & 0xffff, (wparam >> 16) as u32),
        WM_TIMER if wparam == FADE => ui.fade_bars(),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let at = point(lparam);
            if ui.on_split(at) {
                ui.drag.set(Some(at.x - ui.places().middle));
                SetCapture(window);
            } else {
                ui.take_bar(at);
            }
        }
        WM_MOUSEMOVE => {
            ui.pull_bar(point(lparam));
            ui.pull_split(point(lparam));
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
        }
        WM_CAPTURECHANGED => {
            ui.leave_bar();
            if ui.drag.take().is_some() {
                ui.save_layout();
            }
        }
        WM_INCOMING => {
            let incoming = std::mem::take(&mut *INCOMING.lock().unwrap_or_else(|e| e.into_inner()));
            for what in incoming {
                match what {
                    Incoming::State(state) => {
                        ui.model.borrow_mut().update(state);
                        ui.show_state();
                    }
                    Incoming::Show => ui.present(),
                    Incoming::Quit => {
                        DestroyWindow(window);
                    }
                }
            }
        }
        _ => return DefWindowProcW(window, msg, wparam, lparam),
    }
    0
}

/// The key with this virtual code, if a shortcut may use it.
fn key_named(key: u16, shift: bool) -> Option<Key> {
    Some(match key {
        VK_ESCAPE => Key::Escape,
        VK_DOWN => Key::Down,
        VK_F5 => Key::F5,
        // The codes of the letters are those of their capitals.
        0x41..=0x5a => Key::Char(char::from(key as u8).to_ascii_lowercase()),
        _ if shift => return None,
        0x30..=0x39 => Key::Char(char::from(key as u8)),
        VK_NUMPAD0..=VK_NUMPAD9 => Key::Char(char::from(b'0' + (key - VK_NUMPAD0) as u8)),
        // Where '/' is depends on the keyboard layout.
        _ if unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_CHAR) } == u32::from('/') => Key::Char('/'),
        _ => return None,
    })
}

fn point(lparam: LPARAM) -> POINT {
    POINT { x: i32::from(lparam as i16), y: i32::from((lparam >> 16) as i16) }
}

fn inside(area: &RECT, at: POINT) -> bool {
    at.x >= area.left && at.x < area.right && at.y >= area.top && at.y < area.bottom
}

/// `part` steps out of `FADE_STEPS` from one colour to another.
fn mix(from: u32, to: u32, part: u8) -> u32 {
    let one = |shift: u32| {
        let (a, b, steps) = (from >> shift & 0xff, to >> shift & 0xff, u32::from(FADE_STEPS));
        ((a * (steps - u32::from(part)) + b * u32::from(part)) / steps) << shift
    };
    one(16) | one(8) | one(0)
}

/// Whether a `WM_SETTINGCHANGE` is about colours or fonts. Windows sends it
/// for many other settings too, such as the environment variables.
unsafe fn changes_look(wparam: WPARAM, lparam: LPARAM) -> bool {
    if wparam == SPI_SETHIGHCONTRAST as usize || wparam == SPI_SETNONCLIENTMETRICS as usize {
        return true;
    }
    let name = lparam as *const u16;
    // SAFETY: a non-null `lparam` is a NUL-terminated name; the comparison
    // stops at the first difference, so it does not read past the NUL.
    !name.is_null()
        && ["ImmersiveColorSet", "WindowsThemeElement", "WindowMetrics"].iter().any(|known| {
            known.encode_utf16().chain([0]).enumerate().all(|(at, unit)| unsafe { *name.add(at) } == unit)
        })
}

/// The build number of Windows; 0 if it cannot be read.
fn windows_build() -> u32 {
    // SAFETY: `RtlGetVersion` fills the structure, which says its size.
    unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        let Some(get) = GetProcAddress(ntdll, b"RtlGetVersion\0".as_ptr()) else { return 0 };
        let get: unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32 = std::mem::transmute(get);
        let mut info: OSVERSIONINFOW = std::mem::zeroed();
        info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        if get(&mut info) == 0 { info.dwBuildNumber } else { 0 }
    }
}

/// Lets the menus follow the dark mode of the apps. Windows has no public name
/// for this. Without it they stay light, and nothing else changes.
fn allow_dark_menus() {
    // Before Windows 10 version 1809 these numbers name something else.
    if windows_build() < 17763 {
        return;
    }
    // SAFETY: both functions are in every Windows since 10 version 1809, and
    // the first one takes one number.
    unsafe {
        let theme = GetModuleHandleW(wide("uxtheme.dll").as_ptr());
        if theme.is_null() {
            return;
        }
        if let Some(allow) = GetProcAddress(theme, 135 as *const u8) {
            let allow: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(allow);
            allow(1);
        }
        if let Some(refresh) = GetProcAddress(theme, 136 as *const u8) {
            let refresh: unsafe extern "system" fn() = std::mem::transmute(refresh);
            refresh();
        }
    }
}

/// The message font of the system in the sizes used here, in even steps: 12,
/// 14, 17, 20 and 24.
fn fonts(canvas: &Canvas, window: HWND) -> ::windows::core::Result<Fonts> {
    let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    let name = message_font(dpi).lfFaceName;
    let end = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    let font = |size: i32, strong: bool, height: i32| canvas.font(&name, size * dpi / 96, strong, height * dpi / 96);
    Ok(Fonts {
        normal: font(14, false, 20)?,
        strong: font(14, true, 20)?,
        small: font(12, false, 18)?,
        body: font(15, false, 25)?,
        heading: font(20, true, 28)?,
        title: font(24, true, 32)?,
    })
}

fn message_font(dpi: i32) -> LOGFONTW {
    // SAFETY: the structure is valid and says its size.
    unsafe {
        let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
        metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let place = (&mut metrics as *mut NONCLIENTMETRICSW).cast();
        SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, metrics.cbSize, place, 0, dpi as u32);
        metrics.lfMessageFont
    }
}

/// A square around a point.
fn around(x: i32, y: i32, size: i32) -> RECT {
    RECT { left: x - size / 2, top: y - size / 2, right: x - size / 2 + size, bottom: y - size / 2 + size }
}

/// SAFETY of the methods: they run on the thread of the window, on handles
/// that live as long as it does. Strings are passed with their final zero or
/// their length.
impl Ui {
    fn dpi(&self) -> i32 {
        unsafe { GetDpiForWindow(self.window) }.max(96) as i32
    }

    fn scale(&self, size: i32) -> i32 {
        size * self.dpi() / 96
    }

    /// The controls allow 255 at most.
    fn row_height(&self) -> i32 {
        self.scale(82).min(255)
    }

    fn fonts(&self) -> Rc<Fonts> {
        self.fonts.borrow().clone()
    }

    /// Draws a part of a window or control.
    fn draw_on(&self, window: HWND, dc: HDC, area: RECT, act: impl FnOnce(&Pen)) {
        if self.canvas.draw(window, dc, area, act) {
            unsafe { InvalidateRect(window) };
        }
    }

    fn send(&self, msg: IpcMessage) {
        let _ = self.client.send(&msg);
    }

    /// The first size, on a small screen cut to what fits on it.
    fn first_place(&self) {
        unsafe {
            let (mut place, mut work): (RECT, RECT) = std::mem::zeroed();
            GetWindowRect(self.window, &mut place);
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
            let width = self.scale(SIZE.0).min(work.right - work.left);
            let height = self.scale(SIZE.1).min(work.bottom - work.top);
            let x = place.left.min(work.right - width).max(work.left);
            let y = place.top.min(work.bottom - height).max(work.top);
            SetWindowPos(self.window, null_mut(), x, y, width, height, SWP_NOZORDER);
        }
    }

    /// Tooltips for the buttons whose text does not say it all.
    fn name_icons(&self, module: HMODULE) {
        unsafe {
            let class = wide("tooltips_class32");
            let style = WS_POPUP | TTS_ALWAYSTIP;
            let tips = CreateWindowExW(
                WS_EX_TOPMOST, class.as_ptr(), null(), style, 0, 0, 0, 0, self.window, null_mut(), module, null(),
            );
            self.tips.set(tips);
            let named = [(RELOAD, REFRESH), (CLEAR, BUTTONS[CLEAR]), (MAIL_REPLY, REPLY_HELP)];
            let named = named.map(|(button, name)| (self.buttons[button], name));
            for (control, name) in named.into_iter().chain([(self.search, SEARCH_HELP)]) {
                let mut name = wide(name);
                let tool = TTTOOLINFOW {
                    // Without the last field, which only newer controls know.
                    cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.window,
                    uId: control as usize,
                    lpszText: name.as_mut_ptr(),
                    ..std::mem::zeroed()
                };
                SendMessageW(tips, TTM_ADDTOOLW, 0, &tool as *const TTTOOLINFOW as LPARAM);
            }
        }
    }

    /// The colours of the light or dark mode that is set for apps. With high
    /// contrast they are the ones the user has chosen.
    fn load_look(&self) {
        unsafe {
            let mut contrast: HIGHCONTRASTW = std::mem::zeroed();
            contrast.cbSize = std::mem::size_of::<HIGHCONTRASTW>() as u32;
            let size = contrast.cbSize;
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, size, (&mut contrast as *mut HIGHCONTRASTW).cast(), 0);
            let (mut light, mut size) = (1u32, 4u32);
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize").as_ptr(),
                wide("AppsUseLightTheme").as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&mut light as *mut u32).cast(),
                &mut size,
            );
            let high_contrast = contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
            let look = if high_contrast {
                let color = |index| bgr(GetSysColor(index));
                let (ground, ink) = (color(COLOR_WINDOW), color(COLOR_WINDOWTEXT));
                let (mark, on_mark) = (color(COLOR_HIGHLIGHT), color(COLOR_HIGHLIGHTTEXT));
                Look {
                    side: ground,
                    side_hover: ground,
                    side_here: ground,
                    panel: ground,
                    hover: ground,
                    chosen: ground,
                    line: ink,
                    field: ground,
                    field_hover: ground,
                    ink,
                    dim: ink,
                    fill: mark,
                    fill_hover: mark,
                    on_fill: on_mark,
                    mark,
                    tint: ground,
                    thumb: ink,
                    thumb_hover: mark,
                }
            } else if light == 0 {
                DARK
            } else {
                LIGHT
            };
            self.look.set(look);
            let brush = |color| CreateSolidBrush(bgr(color));
            let old = self.grounds.replace(Grounds {
                side: brush(look.side),
                panel: brush(look.panel),
                field: brush(look.field),
            });
            for brush in [old.side, old.panel, old.field] {
                DeleteObject(brush);
            }
            // An older Windows does not know these and keeps its title bar.
            let dark = i32::from(!high_contrast && light == 0);
            let set = |name: u32, value: *const i32| DwmSetWindowAttribute(self.window, name, value.cast(), 4);
            if set(DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark) != 0 {
                set(OLD_DARK_MODE, &dark);
            }
            // The default, for the title bar of a high-contrast theme.
            let caption = if high_contrast { -1 } else { bgr(look.side) as i32 };
            set(DWMWA_CAPTION_COLOR as u32, &caption);
            // Windows 10 repaints a title bar only when something else changes.
            let same = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
            SetWindowPos(self.window, null_mut(), 0, 0, 0, 0, same);
            let theme = wide(if dark != 0 { "DarkMode_Explorer" } else { "Explorer" });
            SetWindowTheme(self.tips.get(), theme.as_ptr(), null());
            self.redraw();
        }
    }

    fn load_fonts(&self) {
        match fonts(&self.canvas, self.window) {
            Ok(fonts) => drop(self.fonts.replace(Rc::new(fonts))),
            Err(e) => eprintln!("[inbox] fonts: {e}"),
        }
        let mut font = message_font(self.dpi());
        font.lfHeight = -self.scale(14);
        font.lfWeight = FW_NORMAL as i32;
        font.lfQuality = CLEARTYPE_NATURAL_QUALITY as u8;
        unsafe {
            let font = CreateFontIndirectW(&font);
            for control in [self.list, self.nav, self.search] {
                SendMessageW(control, WM_SETFONT, font as usize, 1);
            }
            DeleteObject(self.field_font.replace(font));
        }
    }

    fn redraw(&self) {
        unsafe { RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }

    fn places(&self) -> Places {
        let mut area: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.window, &mut area) };
        let s = |size| self.scale(size);
        let panes = Panes::new(area.right * 96 / self.dpi(), self.list_width.get());
        let narrow = panes.sidebar == 0;
        let panel = if narrow {
            RECT { left: 0, top: 0, right: area.right, bottom: area.bottom }
        } else {
            RECT { left: s(panes.sidebar), top: s(4), right: area.right - s(8), bottom: area.bottom - s(8) }
        };
        let middle = if panes.preview > 0 { panel.left + s(panes.list) } else { panel.right };
        // The title and its line, then the search; a narrow window has a menu
        // for a title.
        let (search, status) = if narrow { (s(52), s(92)) } else { (panel.top + s(74), panel.top + s(42)) };
        Places {
            panes,
            narrow,
            panel,
            middle,
            status,
            rows: if narrow { s(120) } else { search + s(36 + 12) },
            search: RECT {
                left: panel.left + s(EDGE),
                top: search,
                right: middle - s(if narrow { EDGE + 36 + 8 } else { EDGE }),
                bottom: search + s(36),
            },
            width: area.right,
            height: area.bottom,
        }
    }

    /// Whether a point of the window takes hold of the split. The scroll bar
    /// of the list is left of the line; right of it the preview has nothing.
    fn on_split(&self, at: POINT) -> bool {
        let p = self.places();
        let grip = RECT { left: p.middle - self.scale(1), right: p.middle + self.scale(8), ..p.panel };
        p.panes.preview > 0 && inside(&grip, at)
    }

    fn pull_split(&self, at: POINT) {
        let Some(grip) = self.drag.get() else { return };
        let p = self.places();
        let logical = |pixels: i32| pixels * 96 / self.dpi();
        let panes = Panes::new(logical(p.width), Some(logical(at.x - grip - p.panel.left)));
        if panes.preview > 0 && self.list_width.get() != Some(panes.list) {
            self.list_width.set(Some(panes.list));
            self.layout();
        }
    }

    fn save_layout(&self) {
        let place = crate::placement::read(self.window);
        let list = self.list_width.get();
        crate::placement::keep(&self.layout_file, |state| {
            state.inbox = place.or(state.inbox);
            state.inbox_list_width = list;
        });
    }

    fn mail_menu(&self, lparam: LPARAM) {
        let mut at = point(lparam);
        let index = unsafe {
            if lparam == -1 {
                // From the keyboard: below the selected mail.
                let Ok(index) = usize::try_from(SendMessageW(self.list, LB_GETCURSEL, 0, 0)) else { return };
                let mut row: RECT = std::mem::zeroed();
                SendMessageW(self.list, LB_GETITEMRECT, index, &mut row as *mut RECT as LPARAM);
                at = POINT { x: row.left, y: row.bottom };
                ClientToScreen(self.list, &mut at);
                index
            } else {
                let mut inner = at;
                ScreenToClient(self.list, &mut inner);
                let inner = (inner.y as u16 as u32) << 16 | u32::from(inner.x as u16);
                let Some(index) = self.row_at(self.list, inner as LPARAM) else { return };
                SendMessageW(self.list, LB_SETCURSEL, index, 0);
                index
            }
        };
        self.model.borrow_mut().select(index);
        self.selected();
        let Some(mail) = self.model.borrow().selected().cloned() else { return };
        let items = mute_menu(&mail);
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            for (number, (text, domain)) in items.iter().enumerate() {
                let off = if domain.is_none() { MF_GRAYED } else { 0 };
                AppendMenuW(menu, MF_STRING | off, number + 1, wide(&text.replace('&', "&&")).as_ptr());
            }
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, 0, self.window, null());
            DestroyMenu(menu);
            chosen
        };
        let domain = usize::try_from(chosen).ok().and_then(|n| items.get(n.checked_sub(1)?)?.1);
        if let Some(domain) = domain {
            self.send(IpcMessage::InboxMute { account: mail.account, id: mail.id, domain });
        }
    }

    fn has_preview(&self) -> bool {
        self.places().panes.preview > 0
    }

    /// None without the room for it or without a mail.
    fn preview(&self, places: &Places) -> Option<Preview> {
        let mail = self.model.borrow().selected().filter(|_| places.panes.preview > 0).cloned()?;
        let (s, fonts) = (|size| self.scale(size), self.fonts());
        let left = places.middle + s(32);
        // Longer lines are hard to read.
        let right = (places.panel.right - s(32)).min(left + s(680));
        let width = right - left;
        let below = |top: i32, height: i32| RECT { left, top, right, bottom: top + height };
        let actions = places.panel.top + s(14);
        let (subject, height) = self.canvas.cut(&fonts.title, &mail.subject, width, 3);
        let subject = (subject, below(actions + s(32 + 24), height));
        let from = subject.1.bottom + s(16);
        let address = !mail.address.is_empty() && mail.address != mail.sender;
        let line = from + s(if address { 60 } else { 40 } + 16);
        let text_height = if mail.snippet.is_empty() { 0 } else { self.canvas.cut(&fonts.body, &mail.snippet, width, usize::MAX).1 };
        let note = if text_height == 0 { NO_TEXT } else { PART };
        let part_height = self.canvas.cut(&fonts.small, note, width, usize::MAX).1;
        // A low window cuts the text, never the note below it.
        let text = below(line + s(20), 0);
        let room = places.panel.bottom - s(16 + 20) - part_height - text.top;
        let text = below(text.top, text_height.min(room.max(0)));
        let part = below(if text_height == 0 { text.top } else { text.bottom + s(20) }, part_height);
        Some(Preview { actions, subject, from, line, text, part })
    }

    fn layout(&self) {
        let p = self.places();
        // Minimized: there is no room, and the old places are right again later.
        if p.height == 0 {
            return;
        }
        let s = |size| self.scale(size);
        let (wide_enough, empty, gmail_open, searching) = {
            let model = self.model.borrow();
            (p.panes.sidebar > 0, model.empty().is_some(), model.gmail_open(), unsafe { GetWindowTextLengthW(self.search) } > 0)
        };
        let place = |button: usize, on: bool, x: i32, y: i32, w: i32, h: i32| self.place(self.buttons[button], on, x, y, w, h);

        // The sidebar, or its buttons above the list.
        let (edge, row) = (s(EDGE), s(36));
        if wide_enough {
            let inner = p.panel.left - 2 * edge;
            place(ALL_MAIL, true, edge, p.panel.top + s(10), inner, row);
            let mut bottom = p.height - edge;
            for (button, on) in [(PREFER, true), (OPEN, true), (CLOSE, gmail_open)] {
                if on {
                    bottom -= row;
                }
                place(button, on, edge, bottom, inner, row);
            }
            let top = p.panel.top + s(NAV_TOP);
            self.place(self.nav, true, edge, top, inner, bottom - s(8) - top);
            place(MENU, false, 0, 0, 0, 0);
        } else {
            let mut x = p.width - edge;
            for (button, on, width) in [(OPEN, true, 100), (CLOSE, gmail_open, 100), (PREFER, true, 32)] {
                if on {
                    x -= s(width);
                }
                place(button, on, x, s(10), s(width), s(32));
                if on {
                    x -= s(8);
                }
            }
            place(ALL_MAIL, false, 0, 0, 0, 0);
            self.place(self.nav, false, 0, 0, 0, 0);
            place(MENU, true, s(4), s(10), self.menu_width().min(x - s(4)), s(32));
        }

        // The search field and the button that asks for new mail.
        let height = s(20);
        let f = p.search;
        let clear = if searching { s(34) } else { s(12) };
        self.place(self.search, true, f.left + s(40), (f.top + f.bottom - height) / 2, f.right - clear - f.left - s(40), height);
        place(CLEAR, searching, f.right - s(32), f.top + s(4), s(28), s(28));
        if p.narrow {
            place(RELOAD, true, f.right + s(8), f.top, s(36), s(36));
        } else {
            place(RELOAD, true, p.middle - s(EDGE + 32), p.panel.top + s(14), s(32), s(32));
        }

        // The list. The room beside it is for its scroll bar.
        let left = p.panel.left + edge;
        let bottom = p.panel.bottom - if p.narrow { 0 } else { edge };
        self.place(self.list, !empty, left, p.rows, p.middle - edge - left, bottom - p.rows);
        let middle = (p.panel.left + p.middle) / 2;
        place(EMPTY_OPEN, empty, middle - s(56), self.empty_top(&p) + s(136), s(112), s(32));
        unsafe {
            SendMessageW(self.list, LB_SETITEMHEIGHT, 0, self.row_height() as isize);
            SendMessageW(self.nav, LB_SETITEMHEIGHT, 0, row.min(255) as isize);
        }
        self.layout_preview(&p);
        self.redraw();
    }

    fn layout_preview(&self, places: &Places) {
        let preview = self.preview(places);
        let s = |size| self.scale(size);
        let on = preview.is_some();
        let mut text = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let (mut x, mut y) = (0, 0);
        if let Some(preview) = preview {
            text = preview.text;
            (x, y) = (text.left, preview.actions);
            let mut words = self.words.borrow_mut();
            words.passage = self.canvas.passage(&self.fonts().body, &words.text, text.right - text.left).ok();
            words.above = 0;
        }
        self.place(self.buttons[MAIL_OPEN], on, x, y, s(OPEN_MAIL_WIDTH), s(32));
        self.place(self.buttons[MAIL_REPLY], on, x + s(OPEN_MAIL_WIDTH + 8), y, s(REPLY_WIDTH), s(32));
        self.place(self.text, on && text.bottom > text.top, text.left, text.top, text.right - text.left, text.bottom - text.top);
    }

    /// Moves a control and shows or hides it. One that disappears must not
    /// keep the keyboard.
    fn place(&self, control: HWND, on: bool, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            if on {
                MoveWindow(control, x, y, w.max(0), h.max(0), 0);
            }
            let shown = GetWindowLongW(control, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            if shown != on {
                let had_focus = !on && GetFocus() == control;
                ShowWindow(control, if on { SW_SHOWNA } else { SW_HIDE });
                if had_focus {
                    self.focus();
                }
            }
        }
    }

    fn menu_name(&self) -> String {
        let model = self.model.borrow();
        model.account().map_or(ALL, |email| model.title_of(email)).to_string()
    }

    fn menu_width(&self) -> i32 {
        self.canvas.width(&self.fonts().strong, &self.menu_name()) + self.scale(8 + 28)
    }

    /// Top of what stands in place of an empty list.
    fn empty_top(&self, places: &Places) -> i32 {
        ((places.rows + places.height) / 2 - self.scale(100)).max(places.rows)
    }

    /// Brings the controls to what the model says.
    fn show_state(&self) {
        let (accounts, mails, selected, here, status) = {
            let model = self.model.borrow();
            let accounts = model.accounts().to_vec();
            let here = model.account().and_then(|name| accounts.iter().position(|a| a.email == name));
            let status = list_status(&model);
            (accounts, model.mails().to_vec(), model.selected_index(), here, status)
        };
        self.status.replace(status);
        unsafe {
            let refill = |list: HWND, lines: Vec<Vec<u16>>| {
                SendMessageW(list, WM_SETREDRAW, 0, 0);
                SendMessageW(list, LB_RESETCONTENT, 0, 0);
                for line in &lines {
                    SendMessageW(list, LB_ADDSTRING, 0, line.as_ptr() as isize);
                }
                SendMessageW(list, WM_SETREDRAW, 1, 0);
            };
            let at = |index: Option<usize>| index.unwrap_or(usize::MAX);
            if *self.accounts.borrow() != accounts {
                let lines = accounts
                    .iter()
                    .map(|a| wide(&format!("{}, {}", a.label.as_ref().unwrap_or(&a.email), a.unread)))
                    .collect();
                self.accounts.replace(accounts);
                refill(self.nav, lines);
            }
            SendMessageW(self.nav, LB_SETCURSEL, at(here), 0);
            if *self.mails.borrow() != mails {
                let same = |a: &InboxMail, b: &InboxMail| a.id == b.id && a.account == b.account;
                // What the user reads stays in its place, whatever came in
                // above it; at the top, new mail comes into view.
                let top = SendMessageW(self.list, LB_GETTOPINDEX, 0, 0).max(0) as usize;
                let seen = SendMessageW(self.list, LB_GETCURSEL, 0, 0) >= 0 && self.selected_in_view();
                let old = self.mails.borrow().get(top).filter(|_| top > 0).cloned();
                let top = old.and_then(|old| mails.iter().position(|m| same(m, &old))).unwrap_or(0);
                let lines = mails.iter().map(|m| wide(&format!("{}, {}", m.sender, m.subject))).collect();
                self.mails.replace(mails);
                refill(self.list, lines);
                SendMessageW(self.list, LB_SETCURSEL, at(selected), 0);
                SendMessageW(self.list, LB_SETTOPINDEX, top, 0);
                if seen && !self.selected_in_view() {
                    SendMessageW(self.list, LB_SETCURSEL, at(selected), 0);
                }
            }
        }
        self.show_text();
        self.layout();
    }

    fn selected_in_view(&self) -> bool {
        unsafe {
            let (mut row, mut area): (RECT, RECT) = std::mem::zeroed();
            let index = SendMessageW(self.list, LB_GETCURSEL, 0, 0);
            GetClientRect(self.list, &mut area);
            index >= 0
                && SendMessageW(self.list, LB_GETITEMRECT, index as usize, &mut row as *mut RECT as LPARAM) >= 0
                && row.top >= 0
                && row.bottom <= area.bottom
        }
    }

    /// The text of the selected mail. The same one keeps what is marked in it.
    fn show_text(&self) {
        let text = self.model.borrow().selected().map(|mail| mail.snippet.clone()).unwrap_or_default();
        let units: Vec<u16> = text.encode_utf16().collect();
        if self.words.borrow().text != units {
            self.words.replace(Words { text: units, ..Words::default() });
            unsafe { SetWindowTextW(self.text, wide(&text).as_ptr()) };
        }
    }

    fn paint_text(&self, dc: HDC) {
        let mut area: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.text, &mut area) };
        let look = self.look.get();
        self.draw_on(self.text, dc, area, |pen| {
            pen.fill(area, look.panel);
            let words = self.words.borrow();
            let Some(passage) = &words.passage else { return };
            let (from, to) = words.range();
            for part in passage.areas(from, to) {
                let part = RECT { top: part.top - words.above, bottom: part.bottom - words.above, ..part };
                // In high contrast the ground stays, and a frame marks it.
                let frame = (look.tint == look.panel).then_some((look.mark, 1));
                pen.round(part, 0, look.tint, frame);
            }
            pen.passage(passage, look.ink, 0, -words.above);
        });
    }

    fn text_place(&self, lparam: LPARAM) -> Hit {
        let (at, words) = (point(lparam), self.words.borrow());
        words.passage.as_ref().map_or(Hit::default(), |passage| passage.hit(at.x, at.y + words.above))
    }

    fn mark(&self, from: usize, to: usize) {
        self.words.borrow_mut().marked = (from, to);
        unsafe { InvalidateRect(self.text) };
    }

    /// Marks up to a point, or begins there.
    fn mark_to(&self, lparam: LPARAM, begin: bool) {
        let at = self.text_place(lparam).edge;
        let from = if begin { at } else { self.words.borrow().marked.0 };
        self.mark(from, at);
    }

    fn mark_word(&self, lparam: LPARAM) {
        let at = self.text_place(lparam).letter;
        let (from, to) = word(&self.words.borrow().text, at);
        self.mark(from, to);
    }

    fn mark_all(&self) {
        let all = self.words.borrow().text.len();
        self.mark(0, all);
    }

    fn copy(&self) {
        let mut marked = {
            let words = self.words.borrow();
            let (from, to) = words.range();
            words.text[from..to].to_vec()
        };
        if marked.is_empty() {
            return;
        }
        marked.push(0);
        // SAFETY: the memory has room for the text and belongs to the
        // clipboard once that has taken it. What was in the clipboard goes
        // only when the new text is ready.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, marked.len() * 2);
            if memory.is_null() {
                return;
            }
            let place = GlobalLock(memory).cast::<u16>();
            let mut taken = false;
            if !place.is_null() {
                std::ptr::copy_nonoverlapping(marked.as_ptr(), place, marked.len());
                GlobalUnlock(memory);
                if OpenClipboard(self.window) != 0 {
                    taken = EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT.into(), memory).is_null();
                    CloseClipboard();
                }
            }
            if !taken {
                GlobalFree(memory);
            }
        }
    }

    /// `lparam`: a place on the screen, or -1 from the keyboard.
    fn text_menu(&self, lparam: LPARAM) {
        let (from, to) = self.words.borrow().range();
        let mut at = point(lparam);
        let chosen = unsafe {
            if lparam == -1 {
                at = POINT { x: 0, y: 0 };
                ClientToScreen(self.text, &mut at);
            }
            let menu = CreatePopupMenu();
            let off = if from == to { MF_GRAYED } else { 0 };
            AppendMenuW(menu, MF_STRING | off, 1, wide("복사\tCtrl+C").as_ptr());
            AppendMenuW(menu, MF_STRING, 2, wide("모두 선택\tCtrl+A").as_ptr());
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, 0, self.window, null());
            DestroyMenu(menu);
            chosen
        };
        match chosen {
            1 => self.copy(),
            2 => self.mark_all(),
            _ => {}
        }
    }

    /// Another mail is selected.
    fn selected(&self) {
        let index = unsafe { SendMessageW(self.list, LB_GETCURSEL, 0, 0) };
        let Ok(index) = usize::try_from(index) else { return };
        self.model.borrow_mut().select(index);
        // The control has drawn both rows before it told us.
        unsafe { InvalidateRect(self.list) };
        self.show_text();
        let places = self.places();
        if places.panes.preview > 0 {
            self.layout_preview(&places);
            let area = RECT { left: places.middle, ..places.panel };
            unsafe { RedrawWindow(self.window, &area, null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
        }
    }

    /// The keyboard goes to the list or, if it is empty, to the button in
    /// its place.
    fn focus(&self) {
        unsafe {
            let list = GetWindowLongW(self.list, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            SetFocus(if list { self.list } else { self.buttons[EMPTY_OPEN] });
        }
    }

    /// The window has the keyboard again: it goes back to where it was, if
    /// that is still on screen.
    fn return_focus(&self) {
        let before = self.last_focus.get();
        unsafe {
            if !before.is_null() && IsWindowVisible(before) != 0 && IsWindowEnabled(before) != 0 {
                SetFocus(before);
                return;
            }
        }
        self.focus();
    }

    fn present(&self) {
        unsafe {
            ShowWindow(self.window, if IsIconic(self.window) != 0 { SW_RESTORE } else { SW_SHOW });
            // Windows may refuse the focus, but the window still comes up.
            for order in [HWND_TOPMOST, HWND_NOTOPMOST] {
                SetWindowPos(self.window, order, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            }
            SetForegroundWindow(self.window);
        }
    }

    fn open(&self) {
        let mail = self.model.borrow().selected().cloned();
        if let Some(mail) = mail {
            self.send(IpcMessage::InboxOpenMail { account: mail.account, id: mail.id });
        }
    }

    fn reply(&self) {
        let mail = self.model.borrow().selected().cloned();
        if let Some(mail) = mail {
            self.send(IpcMessage::InboxReply { account: mail.account, id: mail.id });
        }
    }

    fn refresh(&self) {
        self.status.replace(REFRESHING.into());
        self.redraw();
        self.send(IpcMessage::InboxRefresh);
    }

    fn set_account(&self, account: Option<String>) {
        self.model.borrow_mut().set_account(account);
        self.show_state();
    }

    fn account_menu(&self) {
        let accounts = self.accounts.borrow().clone();
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            {
                let model = self.model.borrow();
                let names = std::iter::once(None).chain(accounts.iter().map(|a| Some(a.email.as_str())));
                for (index, account) in names.enumerate() {
                    let count = badge(model.unread(account)).map(|count| format!("\t{count}")).unwrap_or_default();
                    let name = account.map_or(ALL, |email| model.title_of(email));
                    let text = format!("{name}{count}").replace('&', "&&");
                    let checked = if model.account() == account { MF_CHECKED } else { 0 };
                    AppendMenuW(menu, MF_STRING | checked, index + 1, wide(&text).as_ptr());
                }
            }
            let mut place: RECT = std::mem::zeroed();
            GetWindowRect(self.buttons[MENU], &mut place);
            let chosen =
                TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, place.left, place.bottom, 0, self.window, null());
            DestroyMenu(menu);
            chosen
        };
        match chosen {
            0 => {}
            1 => self.set_account(None),
            index => self.set_account(accounts.get(index as usize - 2).map(|a| a.email.clone())),
        }
    }

    /// `code`: what happened to the control; 0 is a click.
    fn command(&self, id: usize, code: u32) {
        match (id, code) {
            (ID_LIST, LBN_SELCHANGE) => self.selected(),
            (ID_LIST, LBN_DBLCLK) if self.has_preview() => self.open(),
            (ID_NAV, LBN_SELCHANGE) => {
                let index = unsafe { SendMessageW(self.nav, LB_GETCURSEL, 0, 0) };
                let account = usize::try_from(index).ok().and_then(|i| self.accounts.borrow().get(i).cloned());
                self.set_account(account.map(|a| a.email));
            }
            (ID_SEARCH, EN_CHANGE) => {
                let mut text = vec![0u16; unsafe { GetWindowTextLengthW(self.search) }.max(0) as usize + 1];
                let length = unsafe { GetWindowTextW(self.search, text.as_mut_ptr(), text.len() as i32) };
                self.model.borrow_mut().set_query(&String::from_utf16_lossy(&text[..length.max(0) as usize]));
                self.show_state();
            }
            (ID_SEARCH, EN_SETFOCUS | EN_KILLFOCUS) => self.redraw(),
            // The Enter key, from `IsDialogMessageW`.
            (id, 0) if id == IDOK as usize => unsafe {
                let focus = GetFocus();
                if self.buttons.contains(&focus) {
                    self.command(GetDlgCtrlID(focus) as usize, 0);
                } else if focus == self.list {
                    // The user must see which mail opens.
                    let index = SendMessageW(self.list, LB_GETCURSEL, 0, 0);
                    if index >= 0 && !self.selected_in_view() {
                        SendMessageW(self.list, LB_SETCURSEL, index as usize, 0);
                    }
                    self.open();
                } else if focus == self.search {
                    self.focus();
                }
            },
            (_, 0) => match id.wrapping_sub(ID_BUTTON) {
                ALL_MAIL => self.set_account(None),
                CLOSE => self.send(IpcMessage::InboxCloseGmail),
                OPEN | EMPTY_OPEN => self.send(IpcMessage::InboxOpenGmail),
                PREFER => self.send(IpcMessage::SettingsRequest),
                MENU => self.account_menu(),
                CLEAR => self.clear_search(self.search),
                RELOAD => self.refresh(),
                MAIL_OPEN => self.open(),
                MAIL_REPLY => self.reply(),
                _ => {}
            },
            _ => {}
        }
    }

    fn clear_search(&self, next: HWND) {
        unsafe {
            SetFocus(next);
            SetWindowTextW(self.search, wide("").as_ptr());
        }
    }

    /// Whether the key was one of ours.
    fn key(&self, key: WPARAM) -> bool {
        let down = |vk: u16| unsafe { GetKeyState(vk.into()) } < 0;
        let (control, alt, shift) = (down(VK_CONTROL), down(VK_MENU), down(VK_SHIFT));
        let focus = unsafe { GetFocus() };
        let Some(key) = key_named(key as u16, shift) else { return false };
        if control && !alt && focus == self.text {
            match key {
                Key::Char('c') => return { self.copy(); true },
                Key::Char('a') => return { self.mark_all(); true },
                _ => {}
            }
        }
        let searching = self.model.borrow().searching();
        let Some(does) = shortcut(key, control, alt, focus == self.search, searching) else { return false };
        match does {
            Shortcut::Next | Shortcut::Previous => {
                let index = self.model.borrow().neighbour(does == Shortcut::Next);
                if let Some(index) = index {
                    unsafe { SendMessageW(self.list, LB_SETCURSEL, index, 0) };
                    self.selected();
                }
            }
            Shortcut::Open => self.open(),
            Shortcut::Reply => self.reply(),
            Shortcut::Search => unsafe {
                SetFocus(self.search);
                SendMessageW(self.search, EM_SETSEL, 0, -1);
            },
            Shortcut::ClearSearch => {
                self.clear_search(self.search);
                self.focus();
            }
            Shortcut::FocusList => self.focus(),
            Shortcut::Account(0) => self.set_account(None),
            Shortcut::Account(n) => {
                let account = self.accounts.borrow().get(n - 1).map(|a| a.email.clone());
                if let Some(account) = account {
                    self.set_account(Some(account));
                }
            }
            Shortcut::Refresh => self.refresh(),
            Shortcut::Minimize => unsafe {
                ShowWindow(self.window, SW_MINIMIZE);
            },
        }
        true
    }

    /// The row at a point of a list.
    fn row_at(&self, list: HWND, place: LPARAM) -> Option<usize> {
        let hit = unsafe { SendMessageW(list, LB_ITEMFROMPOINT, 0, place) } as usize;
        let count = if list == self.list { self.mails.borrow().len() } else { self.accounts.borrow().len() };
        // The high half says whether the point is outside of all rows.
        (hit >> 16 == 0 && (hit & 0xffff) < count).then_some(hit & 0xffff)
    }

    /// A list, its scroll bar and the room for that beside the list.
    fn bar(&self, which: usize) -> (HWND, Bar, RECT) {
        let list = [self.list, self.nav][which];
        let mut area: RECT = unsafe { std::mem::zeroed() };
        let send = |msg: u32| unsafe { SendMessageW(list, msg, 0, 0) } as i32;
        if unsafe { GetWindowLongW(list, GWL_STYLE) } as u32 & WS_VISIBLE == 0 {
            return (list, Bar::default(), area);
        }
        unsafe {
            GetWindowRect(list, &mut area);
            MapWindowPoints(null_mut(), self.window, (&mut area as *mut RECT).cast(), 2);
        }
        let bar = Bar {
            top: send(LB_GETTOPINDEX),
            count: send(LB_GETCOUNT),
            row: send(LB_GETITEMHEIGHT),
            height: area.bottom - area.top,
        };
        (list, bar, RECT { left: area.right, right: area.right + self.scale(EDGE), ..area })
    }

    fn shortest_thumb(&self) -> i32 {
        self.scale(32)
    }

    /// The bars come up when their list has moved, whatever moved it.
    fn watch_lists(&self) {
        for (which, scroll) in self.scrolls.iter().enumerate() {
            let (_, bar, track) = self.bar(which);
            if scroll.bar.replace(bar) != bar {
                scroll.moved.set(unsafe { GetTickCount64() });
                unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.window, &track, 0) };
                self.wake_bars();
            }
        }
    }

    fn wake_bars(&self) {
        unsafe { SetTimer(self.window, FADE, 20, None) };
    }

    fn fade_bars(&self) {
        let now = unsafe { GetTickCount64() };
        let mut moving: i32 = 1;
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut moving as *mut i32).cast(), 0) };
        let mut rest = true;
        for (which, scroll) in self.scrolls.iter().enumerate() {
            let fresh = now.saturating_sub(scroll.moved.get()) < BAR_STAYS_MS;
            let wanted = fresh || scroll.near.get() || scroll.held.get().is_some();
            let (level, goal) = (scroll.level.get(), if wanted { FADE_STEPS } else { 0 });
            let next = match () {
                _ if moving == 0 => goal,
                _ if level < goal => level + 1,
                _ if level > goal => level - 1,
                _ => level,
            };
            rest &= next == goal && !fresh;
            if next != level {
                scroll.level.set(next);
                let (_, _, track) = self.bar(which);
                unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.window, &track, 0) };
            }
        }
        if rest {
            unsafe { KillTimer(self.window, FADE) };
        }
    }

    fn paint_bar(&self, pen: &Pen, which: usize) {
        let (look, scroll, (_, bar, track)) = (self.look.get(), &self.scrolls[which], self.bar(which));
        let Some((start, length)) = bar.thumb(self.shortest_thumb()) else { return };
        // A bar that comes and goes is hard to find in high contrast.
        let level = if look.side == look.panel { FADE_STEPS } else { scroll.level.get() };
        if level == 0 {
            return;
        }
        let lit = scroll.on.get() || scroll.held.get().is_some();
        let width = self.scale(if lit { 6 } else { 4 });
        let left = (track.left + track.right - width) / 2;
        let thumb = RECT { left, top: track.top + start, right: left + width, bottom: track.top + start + length };
        let ground = if which == 0 { look.panel } else { look.side };
        pen.round(thumb, width / 2, mix(ground, if lit { look.thumb_hover } else { look.thumb }, level), None);
    }

    fn take_bar(&self, at: POINT) {
        for (which, scroll) in self.scrolls.iter().enumerate() {
            let (_, bar, track) = self.bar(which);
            let Some((start, length)) = bar.thumb(self.shortest_thumb()).filter(|_| inside(&track, at)) else { continue };
            let grip = at.y - track.top - start;
            // Beside the thumb: it comes to the pointer.
            scroll.held.set(Some(if (0..length).contains(&grip) { grip } else { length / 2 }));
            unsafe { SetCapture(self.window) };
            self.pull_bar(at);
            self.wake_bars();
        }
    }

    fn pull_bar(&self, at: POINT) {
        for (which, scroll) in self.scrolls.iter().enumerate() {
            if let Some(grip) = scroll.held.get() {
                let (list, bar, track) = self.bar(which);
                let top = bar.top_at(at.y - track.top - grip, self.shortest_thumb());
                unsafe { SendMessageW(list, LB_SETTOPINDEX, top as usize, 0) };
            }
        }
    }

    fn leave_bar(&self) {
        for scroll in &self.scrolls {
            if scroll.held.take().is_some() {
                self.wake_bars();
                self.redraw();
            }
        }
    }

    /// The wheel moves what is under the pointer, not what has the keyboard.
    fn turn_wheel(&self, wparam: WPARAM, mut at: POINT) {
        let delta = i32::from((wparam >> 16) as i16);
        let mut lines = 3u32;
        unsafe {
            if GetKeyState(VK_CONTROL.into()) < 0 {
                return;
            }
            SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&mut lines as *mut u32).cast(), 0);
            ScreenToClient(self.window, &mut at);
        }
        for which in 0..self.scrolls.len() {
            let (list, bar, track) = self.bar(which);
            let mut area: RECT = track;
            area.left = if which == 0 { self.places().panel.left } else { 0 };
            if !inside(&area, at) {
                continue;
            }
            // A step of the wheel is three lines, and that is one row here.
            let page = bar.height / bar.row.max(1);
            let rows = if lines > 100 { page.max(1) * 3 } else { lines as i32 };
            let before = self.wheel.get();
            let turned = if before.signum() == -delta.signum() { delta * rows } else { before + delta * rows };
            self.wheel.set(turned % 360);
            let top = (bar.top - turned / 360).clamp(0, bar.last_top());
            if top != bar.top {
                unsafe { SendMessageW(list, LB_SETTOPINDEX, top as usize, 0) };
                // Another row is under the pointer now.
                let mut row = at;
                unsafe { MapWindowPoints(self.window, list, &mut row, 1) };
                self.point_at(list, ((row.y << 16) | (row.x & 0xffff)) as LPARAM);
            }
            return;
        }
        let mut area: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            MapWindowPoints(self.window, self.text, &mut at, 1);
            GetClientRect(self.text, &mut area);
        }
        if inside(&area, at) {
            let mut words = self.words.borrow_mut();
            let height = words.passage.as_ref().map_or(0, |passage| passage.height);
            words.above = (words.above - delta * self.fonts().body.height * 2 / 120).clamp(0, (height - area.bottom).max(0));
            drop(words);
            unsafe { InvalidateRect(self.text) };
        }
    }

    /// Whether the pointer is at a scroll bar or its list.
    fn point_at_bars(&self) {
        let mut at = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut at);
            let here = WindowFromPoint(at);
            ScreenToClient(self.window, &mut at);
            if here != self.window && GetAncestor(here, GA_ROOT) != self.window {
                at = POINT { x: -1, y: -1 };
            }
        }
        for (which, scroll) in self.scrolls.iter().enumerate() {
            let (list, _, track) = self.bar(which);
            let mut area: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(list, &mut area) };
            let on = inside(&track, at);
            let near = on || inside(&RECT { left: track.left - area.right, ..track }, at);
            if scroll.near.replace(near) != near || scroll.on.replace(on) != on {
                unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.window, &track, 0) };
                self.wake_bars();
            }
        }
    }

    /// Follows the pointer, for the colour of what is under it.
    fn point_at(&self, control: HWND, place: LPARAM) {
        self.point_at_bars();
        if control == self.window {
            // To hear when the pointer leaves the bar.
            self.wait_for_leave(control);
        }
        let is_list = |control: HWND| !control.is_null() && (control == self.list || control == self.nav);
        let now = if is_list(control) {
            self.row_at(control, place).map_or((null_mut(), 0), |index| (control, index))
        } else if self.buttons.contains(&control) {
            (control, 0)
        } else {
            (null_mut(), 0)
        };
        let before = self.hover.replace(now);
        if before == now {
            return;
        }
        unsafe {
            if !control.is_null() {
                self.wait_for_leave(control);
            }
            for (control, index) in [before, now] {
                let mut row: RECT = std::mem::zeroed();
                if is_list(control) {
                    SendMessageW(control, LB_GETITEMRECT, index, &mut row as *mut RECT as LPARAM);
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(control, &row, 0);
                } else if !control.is_null() {
                    InvalidateRect(control);
                }
            }
        }
    }

    fn wait_for_leave(&self, control: HWND) {
        let mut wait = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: control,
            dwHoverTime: 0,
        };
        unsafe { TrackMouseEvent(&mut wait) };
    }

    /// What lies between the controls.
    fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (p, look) = (self.places(), self.look.get());
            self.draw_on(self.window, dc, paint.rcPaint, |pen| {
                let area = RECT { left: 0, top: 0, right: p.width, bottom: p.height };
                if p.narrow {
                    pen.fill(area, look.panel);
                } else {
                    pen.fill(area, look.side);
                    pen.round(p.panel, self.scale(12), look.panel, Some((look.line, self.scale(1))));
                    let label = RECT {
                        left: self.scale(EDGE + 12),
                        top: p.panel.top + self.scale(NAV_TOP - 26),
                        right: p.panel.left,
                        bottom: p.panel.top + self.scale(NAV_TOP - 4),
                    };
                    pen.write(&self.fonts().small, look.dim, ACCOUNTS, label, Side::Left);
                    self.paint_bar(pen, 1);
                }
                self.paint_head(pen, &p);
                self.paint_bar(pen, 0);
                if p.panes.preview > 0 {
                    self.paint_preview(pen, &p);
                }
            });
            EndPaint(self.window, &paint);
        }
    }

    /// The title of the list, the search field, and the text of an empty list.
    fn paint_head(&self, pen: &Pen, p: &Places) {
        let (s, look, fonts) = (|size| self.scale(size), self.look.get(), self.fonts());
        let (left, right) = (p.panel.left + s(EDGE + 12), p.middle - s(EDGE + 32 + 8));
        if !p.narrow {
            let title = RECT { left, top: p.panel.top + s(14), right, bottom: p.panel.top + s(14 + 28) };
            pen.write(&fonts.heading, look.ink, TITLE, title, Side::Left);
        }
        let status = RECT { left, top: p.status, right: p.middle - s(EDGE), bottom: p.status + s(20) };
        pen.write(&fonts.small, look.dim, &self.status.borrow(), status, Side::Left);

        let frame = match unsafe { GetFocus() } == self.search {
            true => Some((look.mark, s(2))),
            false => (look.field == look.panel).then_some((look.line, s(1))),
        };
        pen.round(p.search, s(10), look.field, frame);
        let middle = (p.search.top + p.search.bottom) / 2;
        self.icon(pen, Icon::Search, p.search.left + s(22), middle, 20, look.dim);

        let empty = {
            let model = self.model.borrow();
            model.empty().map(|(kind, title, help)| (empty_icon(kind, model.state()), title, help))
        };
        if let Some((sign, title, help)) = empty {
            let top = self.empty_top(p);
            self.icon(pen, sign, (p.panel.left + p.middle) / 2, top + s(16), 32, look.dim);
            let text = RECT { left: p.panel.left + s(24), top: top + s(44), right: p.middle - s(24), bottom: top + s(68) };
            pen.write(&fonts.strong, look.ink, title, text, Side::Center);
            pen.lines(&fonts.small, look.dim, help, RECT { top: top + s(74), ..text }, Side::Center);
        }
    }

    fn paint_preview(&self, pen: &Pen, p: &Places) {
        let (s, look, fonts) = (|size| self.scale(size), self.look.get(), self.fonts());
        pen.fill(RECT { left: p.middle, top: p.panel.top + s(1), right: p.middle + s(1), bottom: p.panel.bottom - s(1) }, look.line);
        let mail = self.model.borrow().selected().cloned();
        let (Some(mail), Some(view)) = (mail, self.preview(p)) else { return };
        pen.lines(&fonts.title, look.ink, &view.subject.0, view.subject.1, Side::Left);
        let line = |number: i32| RECT { top: view.from + s(20) * number, bottom: view.from + s(20) * (number + 1), ..view.subject.1 };
        let time = full_time(mail.time);
        let mut first = line(0);
        pen.write(&fonts.small, look.dim, &time, first, Side::Right);
        first.right -= self.canvas.width(&fonts.small, &time) + s(16);
        pen.write(&fonts.strong, look.ink, &mail.sender, first, Side::Left);
        let address = if mail.address == mail.sender { "" } else { mail.address.as_str() };
        let account = self.model.borrow().account_line(&mail);
        for (number, text) in [address, &account].into_iter().filter(|text| !text.is_empty()).enumerate() {
            pen.write(&fonts.small, look.dim, text, line(number as i32 + 1), Side::Left);
        }
        pen.fill(RECT { top: view.line, bottom: view.line + s(1), ..view.part }, look.line);
        pen.lines(&fonts.small, look.dim, if mail.snippet.is_empty() { NO_TEXT } else { PART }, view.part, Side::Left);
    }

    /// `size`: 20 for the usual width of the lines.
    fn icon(&self, pen: &Pen, icon: Icon, x: i32, y: i32, size: i32, color: u32) {
        pen.icon(icon, around(x, y, self.scale(size)), color, super::icon::LINE * self.dpi() as f32 / 96.0);
    }

    /// Draws one button or row.
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let hover = self.hover.get();
        let row = if item.CtlType == ODT_LISTBOX { item.itemID as usize } else { 0 };
        let (control, dc) = (item.hwndItem, item.hDC);
        let item = Item {
            area: item.rcItem,
            row,
            lit: hover == (control, row) || item.CtlType != ODT_LISTBOX && item.itemState & ODS_SELECTED != 0,
            focus: item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0,
            control,
        };
        self.draw_on(control, dc, item.area, |pen| match () {
            _ if control == self.list => self.draw_mail(pen, &item),
            _ if control == self.nav => self.draw_account(pen, &item),
            _ => self.draw_button(pen, &item),
        });
    }

    /// The frame of what has the keyboard or, in high contrast, is selected.
    fn frame(&self, focus: bool, chosen: bool, same_ground: bool) -> Option<(u32, i32)> {
        (focus || chosen && same_ground).then_some((self.look.get().mark, self.scale(2)))
    }

    /// A row of the sidebar.
    fn draw_nav(&self, pen: &Pen, item: &Item, icon: Icon, text: &str, count: usize, here: bool) {
        let (s, look, fonts, area) = (|size| self.scale(size), self.look.get(), self.fonts(), item.area);
        pen.fill(area, look.side);
        let back = match (here, item.lit) {
            (true, _) => look.side_here,
            (false, true) => look.side_hover,
            _ => look.side,
        };
        pen.round(area, s(10), back, self.frame(item.focus, here, look.side_here == look.side));
        let middle = (area.top + area.bottom) / 2;
        self.icon(pen, icon, area.left + s(22), middle, 20, if here { look.ink } else { look.dim });
        let mut line = RECT { left: area.left + s(42), right: area.right - s(12), ..area };
        if let Some(count) = badge(count) {
            pen.write(&fonts.small, if here { look.ink } else { look.dim }, &count, line, Side::Right);
            line.right -= self.canvas.width(&fonts.small, &count) + s(8);
        }
        pen.write(if here { &fonts.strong } else { &fonts.normal }, look.ink, text, line, Side::Left);
    }

    fn draw_account(&self, pen: &Pen, item: &Item) {
        pen.fill(item.area, self.look.get().side);
        let accounts = self.accounts.borrow().clone();
        // An empty list asks for the focus frame of row -1.
        let Some(account) = accounts.get(item.row) else { return };
        let here = self.model.borrow().account() == Some(&account.email);
        self.draw_nav(pen, item, Icon::Person, account_name(account, &accounts), account.unread, here);
    }

    fn draw_button(&self, pen: &Pen, item: &Item) {
        let (s, look, fonts, area) = (|size| self.scale(size), self.look.get(), self.fonts(), item.area);
        let Some(button) = self.buttons.iter().position(|b| *b == item.control) else { return };
        let sidebar = !self.places().narrow;
        match button {
            ALL_MAIL => {
                let (count, here) = {
                    let model = self.model.borrow();
                    (model.unread(None), model.account().is_none())
                };
                return self.draw_nav(pen, item, Icon::Inbox, ALL, count, here);
            }
            CLOSE if sidebar => return self.draw_nav(pen, item, Icon::Close, CLOSE_GMAIL, 0, false),
            OPEN if sidebar => return self.draw_nav(pen, item, Icon::External, OPEN_GMAIL, 0, false),
            PREFER if sidebar => return self.draw_nav(pen, item, Icon::Sliders, SETTINGS, 0, false),
            _ => {}
        }
        let main = matches!(button, OPEN | MAIL_OPEN | EMPTY_OPEN);
        let bare = matches!(button, MENU | CLEAR | RELOAD | PREFER);
        let ground = if button == CLEAR { look.field } else { look.panel };
        pen.fill(area, ground);
        let (back, ink) = match (main, bare, item.lit) {
            (true, _, lit) => (if lit { look.fill_hover } else { look.fill }, look.on_fill),
            (_, true, false) => (ground, look.ink),
            (_, _, true) => (look.field_hover, look.ink),
            _ => (look.field, look.ink),
        };
        // High contrast: a button is a frame there.
        let plain = (look.field == look.panel && !bare).then_some((look.line, s(1)));
        pen.round(area, s(10), back, self.frame(item.focus, false, false).or(plain));
        let middle = (area.top + area.bottom) / 2;
        let (icon, text) = match button {
            MENU => {
                let text = RECT { left: area.left + s(8), right: area.right - s(26), ..area };
                pen.write(&fonts.strong, ink, &self.menu_name(), text, Side::Left);
                return self.icon(pen, Icon::Down, area.right - s(16), middle, 16, ink);
            }
            PREFER => (Some(Icon::Sliders), ""),
            CLEAR => (Some(Icon::Close), ""),
            RELOAD => (Some(Icon::Refresh), ""),
            MAIL_OPEN => (Some(Icon::External), OPEN_MAIL),
            MAIL_REPLY => (Some(Icon::Reply), REPLY),
            CLOSE => (None, CLOSE_GMAIL),
            _ => (None, OPEN_GMAIL),
        };
        let font = if main { &fonts.strong } else { &fonts.normal };
        let size = if text.is_empty() { 20 } else { 18 };
        let gap = if icon.is_some() && !text.is_empty() { s(8) } else { 0 };
        let width = self.canvas.width(font, text) + gap + if icon.is_some() { s(size) } else { 0 };
        let mut left = (area.left + area.right - width) / 2;
        if let Some(icon) = icon {
            self.icon(pen, icon, left + s(size) / 2, middle, size, ink);
            left += s(size) + gap;
        }
        pen.write(font, ink, text, RECT { left, right: area.right, ..area }, Side::Left);
    }

    fn draw_mail(&self, pen: &Pen, item: &Item) {
        let (s, look, fonts) = (|size| self.scale(size), self.look.get(), self.fonts());
        pen.fill(item.area, look.panel);
        // An empty list asks for the focus frame of row -1.
        let Some(mail) = self.mails.borrow().get(item.row).cloned() else { return };
        let (fresh, chosen, tag) = {
            let model = self.model.borrow();
            let tag = model.row_tag(&mail).map(String::from);
            (model.is_fresh(&mail), model.selected_index() == Some(item.row), tag)
        };
        // Without the preview the selection only matters to the keyboard.
        let chosen = chosen && (item.focus || self.has_preview());
        let back = match (chosen, item.lit) {
            (true, _) => look.chosen,
            (false, true) => look.hover,
            _ => look.panel,
        };
        let area = RECT { bottom: item.area.bottom - s(2), ..item.area };
        pen.round(area, s(10), back, self.frame(item.focus && chosen, chosen, look.chosen == look.panel));

        let text = RECT { left: area.left + s(12), right: area.right - s(12), ..area };
        let line = |top: i32| RECT { top: area.top + s(top), bottom: area.top + s(top + 20), ..text };
        let mut first = line(9);
        let time = mail_time(mail.time);
        pen.write(&fonts.small, look.dim, &time, first, Side::Right);
        first.right -= self.canvas.width(&fonts.small, &time) + s(8);
        if let Some(tag) = tag {
            pen.write(&fonts.small, look.dim, &tag, first, Side::Right);
            first.right -= self.canvas.width(&fonts.small, &tag) + s(8);
        }
        if fresh {
            // In high contrast only the colour of the text is sure to be readable.
            let ink = if look.side == look.panel { look.ink } else { look.mark };
            pen.write(&fonts.small, ink, NEW, first, Side::Right);
            first.right -= self.canvas.width(&fonts.small, NEW) + s(8);
        }
        pen.write(&fonts.strong, look.ink, &mail.sender, first, Side::Left);
        pen.write(&fonts.normal, look.ink, &mail.subject, line(29), Side::Left);
        pen.write(&fonts.small, look.dim, &mail.snippet, line(50), Side::Left);
    }
}

/// Room between the edge of a pane and what is in it; also of a scroll bar.
const EDGE: i32 = 12;
/// Widths of the buttons in the preview, and the top of the accounts.
const OPEN_MAIL_WIDTH: i32 = 148;
const REPLY_WIDTH: i32 = 80;
const NAV_TOP: i32 = 88;

/// A control or a row that has to be drawn.
struct Item {
    area: RECT,
    row: usize,
    /// Under the pointer, or a button that is pressed.
    lit: bool,
    /// The keyboard is here, and the user uses it.
    focus: bool,
    control: HWND,
}

/// Windows writes colours the other way round, 0x00BBGGRR. Works both ways.
fn bgr(color: u32) -> u32 {
    color.swap_bytes() >> 8
}

#[allow(non_snake_case)]
unsafe fn InvalidateRect(window: HWND) {
    windows_sys::Win32::Graphics::Gdi::InvalidateRect(window, null(), 1);
}
