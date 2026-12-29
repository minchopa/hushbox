//! Win32 controls that this file draws itself in the colours of `Look`. The
//! controls stay real ones, so the keyboard and screen readers know them; the
//! window paints what lies between them. The window procedure runs again inside
//! many calls (`SendMessageW` sends paint and measure requests), so no cell
//! stays borrowed across one.

use super::icon::Icon;
use super::model::{badge, short_name, Panes};
use super::*;
use crate::ipc_client::IpcClient;
use hushbox_core::inbox::{initial, tone, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::{
    DashCapRound, FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDrawLines, GdipDrawPath, GdipFillPath, GdipSetPenLineCap197819, GdipSetPenLineJoin, GdipSetSmoothingMode,
    GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, LineCapRound, LineJoinRound, PointF, SmoothingModeAntiAlias,
    UnitPixel,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, SystemParametersInfoForDpi,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F5,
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

/// tauri-build embeds the app icon under this id.
const APP_ICON_ID: usize = 32512;
/// `DWMWA_USE_IMMERSIVE_DARK_MODE` before Windows 10 20H1.
const OLD_DARK_MODE: u32 = 19;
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
    list: HWND,
    /// The text of the mail in the preview: it can be selected and copied.
    text: HWND,
    buttons: [HWND; BUTTONS.len()],
    logo: Cell<HICON>,
    /// GDI+ runs. Without it circles have rough edges, but nothing is missing.
    smooth: bool,
    fonts: Cell<Fonts>,
    look: Cell<Look>,
    grounds: Cell<Grounds>,
    model: RefCell<Model>,
    status: RefCell<String>,
    /// The mails and accounts in the list controls.
    mails: RefCell<Vec<InboxMail>>,
    accounts: RefCell<Vec<(String, usize)>>,
    /// The control under the pointer and, in a list, its row.
    hover: Cell<(HWND, usize)>,
    /// The mail on which the mouse button went down.
    pressed: RefCell<Option<InboxMail>>,
}

#[derive(Clone, Copy)]
struct Fonts {
    normal: HFONT,
    bold: HFONT,
    small: HFONT,
    heading: HFONT,
    title: HFONT,
}

#[derive(Clone, Copy)]
struct Grounds {
    side: HBRUSH,
    list: HBRUSH,
    card: HBRUSH,
    control: HBRUSH,
}

/// Where everything is, in pixels of the window.
struct Places {
    panes: Panes,
    /// Right edge of the sidebar and of the list.
    side: i32,
    middle: i32,
    /// Top of the panes below the toolbar, and of the mails.
    head: i32,
    rows: i32,
    search: RECT,
    width: i32,
    height: i32,
}

/// The parts of the preview, which depend on the length of the texts.
struct Preview {
    subject: RECT,
    /// The buttons are below the subject: beside it they would leave no room.
    stacked: bool,
    card: RECT,
    /// Line between the sender and the text.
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

pub fn run(client: Arc<IpcClient>) -> Result<(), String> {
    let error = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    // SAFETY: plain Win32 calls on this thread, which owns the window.
    unsafe {
        // Fails if the manifest has already set it.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module = GetModuleHandleW(null());
        let mut token = 0;
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..std::mem::zeroed() };
        let smooth = GdiplusStartup(&mut token, &input, null_mut()) == 0;
        if !smooth {
            eprintln!("[inbox] no GDI+");
        }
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
            | WS_VSCROLL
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
        let text = child("EDIT", "", (ES_MULTILINE | ES_READONLY) as u32, 0);
        if list.is_null() || nav.is_null() || search.is_null() || text.is_null() {
            return Err(error("controls"));
        }
        SetWindowSubclass(search, Some(search_proc), 1, 0);
        let ui = Rc::new(Ui {
            client: client.clone(),
            window,
            nav,
            search,
            list,
            text,
            buttons,
            logo: Cell::new(null_mut()),
            smooth,
            fonts: Cell::new(std::mem::zeroed()),
            look: Cell::new(LIGHT),
            grounds: Cell::new(std::mem::zeroed()),
            model: RefCell::default(),
            status: RefCell::default(),
            mails: RefCell::default(),
            accounts: RefCell::default(),
            hover: Cell::new((null_mut(), 0)),
            pressed: RefCell::default(),
        });
        UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
        ui.first_place();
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
        ShowWindow(window, SW_SHOWNORMAL);
        SetForegroundWindow(window);
        ui.focus();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let row = |list: HWND| if msg.hwnd == list { ui.row_at(list, msg.lParam) } else { None };
            match msg.message {
                WM_KEYDOWN if ui.key(msg.wParam) => continue,
                WM_MOUSEMOVE => ui.point_at(msg.hwnd, msg.lParam),
                WM_MOUSELEAVE => ui.point_at(null_mut(), 0),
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
        }
        if smooth {
            GdiplusShutdown(token);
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
            let font = SelectObject(dc, ui.fonts.get().normal);
            ui.pen(dc).write(ui.fonts.get().normal, ui.look.get().dim, SEARCH, area, DT_LEFT);
            SelectObject(dc, font);
            ReleaseDC(field, dc);
            ShowCaret(field);
        }
    }
    result
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(ui) = ui() else {
        return DefWindowProcW(window, msg, wparam, lparam);
    };
    match msg {
        // Gone from the screen, but still in the taskbar, and back at once.
        WM_CLOSE => {
            ShowWindow(window, SW_MINIMIZE);
        }
        WM_DESTROY => PostQuitMessage(0),
        WM_SIZE => ui.layout(),
        WM_SETFOCUS => ui.focus(),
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
                _ if control == ui.search => (look.control, grounds.control),
                _ if control == ui.text => (look.card, grounds.card),
                _ if control == ui.nav => (look.side, grounds.side),
                _ => (look.list, grounds.list),
            };
            SetTextColor(wparam as HDC, bgr(look.ink));
            SetBkColor(wparam as HDC, bgr(color));
            return brush as LRESULT;
        }
        // The user has seen what was new.
        WM_ACTIVATE if wparam & 0xffff == WA_INACTIVE as usize => {
            if ui.model.borrow_mut().seen() {
                InvalidateRect(ui.list);
            }
            return DefWindowProcW(window, msg, wparam, lparam);
        }
        WM_COMMAND => ui.command(wparam & 0xffff, (wparam >> 16) as u32),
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

fn shrink(area: RECT, by: i32) -> RECT {
    RECT { left: area.left + by, top: area.top + by, right: area.right - by, bottom: area.bottom - by }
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
        self.scale(86).min(255)
    }

    fn pen(&self, dc: HDC) -> Pen {
        Pen { dc, look: self.look.get(), smooth: self.smooth }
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
            for (button, name) in [(RELOAD, REFRESH), (CLEAR, BUTTONS[CLEAR]), (MAIL_REPLY, REPLY_HELP)] {
                let mut name = wide(name);
                let tool = TTTOOLINFOW {
                    // Without the last field, which only newer controls know.
                    cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.window,
                    uId: self.buttons[button] as usize,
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
                    list: ground,
                    preview: ground,
                    card: ground,
                    hover: ground,
                    line: ink,
                    control: ground,
                    ink,
                    dim: ink,
                    mark,
                    fill: mark,
                    on_fill: on_mark,
                    chosen: ground,
                    here: ground,
                    badge: ink,
                    on_badge: ground,
                    tint: ink,
                    on_tint: ground,
                    tones: [(ink, ground); TONES],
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
                list: brush(look.list),
                card: brush(look.card),
                control: brush(look.control),
            });
            for brush in [old.side, old.list, old.card, old.control] {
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
            let bars = wide(if dark != 0 { "DarkMode_Explorer" } else { "Explorer" });
            for control in [self.list, self.nav] {
                SetWindowTheme(control, bars.as_ptr(), null());
            }
            self.redraw();
        }
    }

    /// The message font of the system in the sizes used here, and the logo.
    fn load_fonts(&self) {
        unsafe {
            let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
            metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                self.dpi() as u32,
            );
            let font = |pixels: i32, weight: u32| {
                let mut font = metrics.lfMessageFont;
                font.lfHeight = -self.scale(pixels);
                font.lfWeight = weight as i32;
                font.lfQuality = CLEARTYPE_QUALITY;
                CreateFontIndirectW(&font)
            };
            let fonts = Fonts {
                normal: font(14, FW_NORMAL),
                bold: font(14, FW_BOLD),
                small: font(12, FW_NORMAL),
                heading: font(17, FW_BOLD),
                title: font(21, FW_BOLD),
            };
            let old = self.fonts.replace(fonts);
            for control in [self.list, self.nav, self.search, self.text] {
                SendMessageW(control, WM_SETFONT, fonts.normal as usize, 1);
            }
            for font in [old.normal, old.bold, old.small, old.heading, old.title] {
                DeleteObject(font);
            }
            let logo = app_icon(GetModuleHandleW(null()), self.scale(28));
            DestroyIcon(self.logo.replace(logo));
        }
    }

    fn redraw(&self) {
        unsafe { RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }

    fn places(&self) -> Places {
        let mut area: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.window, &mut area) };
        let s = |size| self.scale(size);
        let panes = Panes::new(area.right * 96 / self.dpi());
        let side = s(panes.sidebar);
        let middle = if panes.preview > 0 { side + s(panes.list) } else { area.right };
        let narrow = panes.sidebar == 0;
        let bar = if narrow { s(48) } else { 0 };
        let head = bar + s(if narrow { 50 } else { 60 });
        let top = bar + s(if narrow { 4 } else { 13 });
        Places {
            panes,
            side,
            middle,
            head,
            rows: head + s(48),
            search: RECT { left: side + s(16), top, right: middle - s(16 + 34 + 8), bottom: top + s(34) },
            width: area.right,
            height: area.bottom,
        }
    }

    fn has_preview(&self) -> bool {
        self.places().panes.preview > 0
    }

    /// None without the room for it or without a mail.
    fn preview(&self, places: &Places) -> Option<Preview> {
        let mail = self.model.borrow().selected().filter(|_| places.panes.preview > 0).cloned()?;
        let (s, fonts) = (|size| self.scale(size), self.fonts.get());
        let (left, right, top) = (places.middle + s(22), places.width - s(20), places.head + s(20));
        unsafe {
            let dc = GetDC(self.window);
            let font = SelectObject(dc, fonts.normal);
            let pen = self.pen(dc);
            let buttons = s(OPEN_MAIL_WIDTH + 8 + REPLY_WIDTH);
            let stacked = right - left - buttons < s(240);
            let width = if stacked { right - left } else { right - left - buttons - s(16) };
            let line = pen.height(fonts.title, "가", width);
            let subject_height = pen.height(fonts.title, &mail.subject, width).min(line * 2).max(line);
            let subject = RECT { left, top: top + s(2), right: left + width, bottom: top + s(2) + subject_height };
            let card_top = if stacked { subject.bottom + s(12 + 34 + 16) } else { subject.bottom.max(top + s(34)) + s(18) };
            let split = card_top + s(96);
            let (text_left, text_right) = (left + s(18), right - s(18));
            // The control has a little less room in a line than the measure.
            let text_height = match mail.snippet.as_str() {
                "" => 0,
                text => pen.height(fonts.normal, text, text_right - text_left - s(8)) + s(4),
            };
            let part_height = pen.height(fonts.small, if text_height == 0 { NO_TEXT } else { PART }, text_right - text_left);
            SelectObject(dc, font);
            ReleaseDC(self.window, dc);
            // A low window cuts the text, never the note below it.
            let room = places.height - s(20) - split - s(18 + 14 + 18) - part_height;
            let text = RECT {
                left: text_left,
                top: split + s(18),
                right: text_right,
                bottom: split + s(18) + text_height.min(room.max(0)),
            };
            let part_top = if text_height == 0 { text.top } else { text.bottom + s(14) };
            let part = RECT { top: part_top, bottom: part_top + part_height, ..text };
            Some(Preview {
                subject,
                stacked,
                card: RECT { left, top: card_top, right, bottom: part.bottom + s(18) },
                line: split,
                text,
                part,
            })
        }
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
        let (edge, row) = (s(12), s(38));
        if wide_enough {
            let inner = p.side - 2 * edge - 1;
            place(ALL_MAIL, true, edge, s(62), inner, row);
            let mut bottom = p.height - edge;
            for (button, on) in [(PREFER, true), (OPEN, true), (CLOSE, gmail_open)] {
                if on {
                    bottom -= row;
                }
                place(button, on, edge, bottom, inner, row);
            }
            let top = s(NAV_TOP);
            self.place(self.nav, true, edge, top, inner, bottom - s(6) - top);
        } else {
            let mut x = p.width - s(16);
            for (button, on, width) in [(OPEN, true, 96), (CLOSE, gmail_open, 96), (PREFER, true, 34)] {
                if on {
                    x -= s(width);
                }
                place(button, on, x, s(10), s(width), s(34));
                if on {
                    x -= s(6);
                }
            }
            place(ALL_MAIL, false, 0, 0, 0, 0);
            self.place(self.nav, false, 0, 0, 0, 0);
            let name = self.menu_width().min(x - s(8));
            place(MENU, true, s(8), s(10), name, s(34));
        }
        if wide_enough {
            place(MENU, false, 0, 0, 0, 0);
        }

        // The toolbar.
        let height = s(20);
        let f = p.search;
        let clear = if searching { s(30) } else { s(10) };
        self.place(self.search, true, f.left + s(36), (f.top + f.bottom - height) / 2, f.right - clear - f.left - s(36), height);
        place(CLEAR, searching, f.right - s(29), f.top + s(4), s(26), s(26));
        place(RELOAD, true, f.right + s(8), f.top, s(34), s(34));

        // The list.
        self.place(self.list, !empty, p.side, p.rows, p.middle - p.side, p.height - p.rows);
        let middle = (p.side + p.middle) / 2;
        place(EMPTY_OPEN, empty, middle - s(54), self.empty_top(&p) + s(162), s(108), s(34));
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
        let (mut x, mut y, mut text) = (0, 0, RECT { left: 0, top: 0, right: 0, bottom: 0 });
        if let Some(preview) = &preview {
            let width = s(OPEN_MAIL_WIDTH + 8 + REPLY_WIDTH);
            (x, y) = if preview.stacked {
                (preview.subject.left, preview.subject.bottom + s(12))
            } else {
                (preview.card.right - width, preview.subject.top - s(2))
            };
            text = preview.text;
        }
        self.place(self.buttons[MAIL_OPEN], on, x, y, s(OPEN_MAIL_WIDTH), s(34));
        self.place(self.buttons[MAIL_REPLY], on, x + s(OPEN_MAIL_WIDTH + 8), y, s(REPLY_WIDTH), s(34));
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
        self.model.borrow().account().unwrap_or(ALL).to_string()
    }

    fn menu_width(&self) -> i32 {
        unsafe {
            let dc = GetDC(self.window);
            let font = SelectObject(dc, self.fonts.get().bold);
            let width = self.pen(dc).width(self.fonts.get().bold, &self.menu_name());
            SelectObject(dc, font);
            ReleaseDC(self.window, dc);
            width + self.scale(8 + 24 + 4)
        }
    }

    /// Top of what stands in place of an empty list.
    fn empty_top(&self, places: &Places) -> i32 {
        ((places.rows + places.height) / 2 - self.scale(110)).max(places.rows + self.scale(8))
    }

    /// Brings the controls to what the model says.
    fn show_state(&self) {
        let (accounts, mails, selected, here, status) = {
            let model = self.model.borrow();
            let accounts: Vec<(String, usize)> = model
                .state()
                .map(|state| state.accounts.iter().map(|a| (a.email.clone(), a.unread)).collect())
                .unwrap_or_default();
            let here = model.account().and_then(|name| accounts.iter().position(|(account, _)| account == name));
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
                let lines = accounts.iter().map(|(name, unread)| wide(&format!("{name}, {unread}"))).collect();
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

    /// The text of the selected mail. Setting the same one again would drop
    /// what the user has marked in it.
    fn show_text(&self) {
        let text = self.model.borrow().selected().map(|mail| mail.snippet.clone()).unwrap_or_default();
        let mut old = vec![0u16; unsafe { GetWindowTextLengthW(self.text) }.max(0) as usize + 1];
        unsafe { GetWindowTextW(self.text, old.as_mut_ptr(), old.len() as i32) };
        if old != wide(&text) {
            unsafe { SetWindowTextW(self.text, wide(&text).as_ptr()) };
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
            let area = RECT { left: places.middle, top: places.head, right: places.width, bottom: places.height };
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
                let names = std::iter::once(None).chain(accounts.iter().map(|(name, _)| Some(name.as_str())));
                for (index, account) in names.enumerate() {
                    let count = badge(model.unread(account)).map(|count| format!("  ({count})")).unwrap_or_default();
                    let text = format!("{}{count}", account.unwrap_or(ALL)).replace('&', "&&");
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
            index => self.set_account(accounts.get(index as usize - 2).map(|(name, _)| name.clone())),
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
                self.set_account(account.map(|(name, _)| name));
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
        let control = unsafe { GetKeyState(VK_CONTROL.into()) } < 0;
        let searching = unsafe { GetFocus() } == self.search;
        match (control, key as u8) {
            (true, b'W') => unsafe {
                ShowWindow(self.window, SW_MINIMIZE);
            },
            (true, b'R') => self.refresh(),
            (false, _) if key == VK_F5 as usize => self.refresh(),
            (true, b'Q') => self.send(IpcMessage::QuitRequest),
            (true, b'F') => unsafe {
                SetFocus(self.search);
                SendMessageW(self.search, EM_SETSEL, 0, -1);
            },
            (false, _) if searching && key == VK_ESCAPE as usize => {
                self.clear_search(self.search);
                self.focus();
            }
            (false, _) if searching && key == VK_DOWN as usize => self.focus(),
            _ => return false,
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

    /// Follows the pointer, for the colour of what is under it.
    fn point_at(&self, control: HWND, place: LPARAM) {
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
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: control,
                    dwHoverTime: 0,
                });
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

    /// Draws into a picture first, so that nothing flickers.
    fn buffered(&self, to: HDC, area: RECT, act: impl FnOnce(&Pen)) {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        if width <= 0 || height <= 0 {
            return;
        }
        unsafe {
            let dc = CreateCompatibleDC(to);
            let picture = CreateCompatibleBitmap(to, width, height);
            let old = SelectObject(dc, picture);
            SetViewportOrgEx(dc, -area.left, -area.top, null_mut());
            SetBkMode(dc, TRANSPARENT as i32);
            let font = SelectObject(dc, self.fonts.get().normal);
            act(&self.pen(dc));
            SelectObject(dc, font);
            BitBlt(to, area.left, area.top, width, height, dc, area.left, area.top, SRCCOPY);
            SelectObject(dc, old);
            DeleteObject(picture);
            DeleteDC(dc);
        }
    }

    /// What lies between the controls.
    fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let p = self.places();
            self.buffered(dc, paint.rcPaint, |pen| {
                let area = RECT { left: 0, top: 0, right: p.width, bottom: p.height };
                pen.fill(area, pen.look.list);
                self.paint_head(pen, &p);
                if p.panes.sidebar > 0 {
                    self.paint_side(pen, &p);
                }
                if p.panes.preview > 0 {
                    self.paint_preview(pen, &p);
                }
                pen.fill(RECT { left: p.side, top: p.head - 1, right: p.width, bottom: p.head }, pen.look.line);
                pen.fill(RECT { left: p.side, top: p.rows - 1, right: p.middle, bottom: p.rows }, pen.look.line);
                pen.fill(RECT { bottom: 1, ..area }, pen.look.line);
            });
            EndPaint(self.window, &paint);
        }
    }

    fn paint_side(&self, pen: &Pen, p: &Places) {
        let (s, look, fonts) = (|size| self.scale(size), pen.look, self.fonts.get());
        pen.fill(RECT { left: 0, top: 0, right: p.side - 1, bottom: p.height }, look.side);
        pen.fill(RECT { left: p.side - 1, top: 0, right: p.side, bottom: p.height }, look.line);
        unsafe { DrawIconEx(pen.dc, s(22), s(17), self.logo.get(), s(28), s(28), 0, null_mut(), DI_NORMAL) };
        let brand = RECT { left: s(59), top: s(16), right: p.side - s(8), bottom: s(46) };
        pen.write(fonts.heading, look.ink, "Hushbox", brand, DT_LEFT);
        let label = RECT { left: s(23), top: s(NAV_TOP - 28), right: p.side - s(8), bottom: s(NAV_TOP - 6) };
        pen.write(fonts.small, look.dim, ACCOUNTS, label, DT_LEFT);
    }

    /// The search field, the title of the list, and the text of an empty one.
    fn paint_head(&self, pen: &Pen, p: &Places) {
        let (s, look, fonts) = (|size| self.scale(size), pen.look, self.fonts.get());
        let focus = unsafe { GetFocus() } == self.search;
        pen.round(p.search, s(14), look.control, Some(if focus { look.mark } else { look.line }));
        let middle = (p.search.top + p.search.bottom) / 2;
        pen.icon(Icon::Search, around(p.search.left + s(20), middle, s(18)), look.dim);

        let (count, empty, sign) = {
            let model = self.model.borrow();
            let empty = model.empty();
            (model.count(), empty, empty.map(|(kind, ..)| empty_icon(kind, model.state())))
        };
        let mut line = RECT { left: p.side + s(16), top: p.head, right: p.middle - s(16), bottom: p.rows - 1 };
        pen.write(fonts.heading, look.ink, TITLE, line, DT_LEFT);
        line.left += pen.width(fonts.heading, TITLE) + s(9);
        if let Some(count) = badge(count) {
            line.left = self.pill(pen, line.left, (line.top + line.bottom) / 2, &count, (look.badge, look.on_badge)) + s(8);
        }
        pen.write(fonts.small, look.dim, &self.status.borrow(), line, DT_RIGHT);

        if let (Some((_, title, help)), Some(sign)) = (empty, sign) {
            let (top, middle) = (self.empty_top(p), (p.side + p.middle) / 2);
            let circle = around(middle, top + s(28), s(56));
            pen.round(circle, s(56), if look.chosen == look.list { look.list } else { look.chosen }, None);
            pen.icon(sign, around(middle, top + s(28), s(26)), look.mark);
            let text = RECT { left: p.side + s(24), top: top + s(70), right: p.middle - s(24), bottom: top + s(98) };
            pen.write(fonts.heading, look.ink, title, text, DT_CENTER);
            // Two lines: the sentence is longer than a narrow list.
            pen.lines(fonts.small, look.dim, help, RECT { top: top + s(106), bottom: top + s(150), ..text }, DT_CENTER);
        }
    }

    fn paint_preview(&self, pen: &Pen, p: &Places) {
        let (s, look, fonts) = (|size| self.scale(size), pen.look, self.fonts.get());
        pen.fill(RECT { left: p.middle, top: p.head, right: p.width, bottom: p.height }, look.preview);
        pen.fill(RECT { left: p.middle, top: p.head, right: p.middle + 1, bottom: p.height }, look.line);
        let mail = self.model.borrow().selected().cloned();
        let (Some(mail), Some(view)) = (mail, self.preview(p)) else { return };
        pen.lines(fonts.title, look.ink, &mail.subject, view.subject, DT_LEFT);
        pen.round(view.card, s(18), look.card, Some(look.line));
        let inner = shrink(view.card, s(18));
        self.avatar(pen, &mail.sender, around(inner.left + s(19), inner.top + s(19), s(38)));
        let time = full_time(mail.time);
        let line = |number: i32, height: i32| RECT {
            left: inner.left + s(51),
            top: inner.top - s(3) + s(22) * number,
            right: inner.right,
            bottom: inner.top - s(3) + s(22) * number + s(height),
        };
        let mut first = line(0, 22);
        pen.write(fonts.small, look.dim, &time, first, DT_RIGHT);
        first.right -= pen.width(fonts.small, &time) + s(12);
        pen.write(fonts.bold, look.ink, &mail.sender, first, DT_LEFT);
        let address = if mail.address == mail.sender { "" } else { mail.address.as_str() };
        let account = format!("받은 계정: {}", mail.account);
        for (number, text) in [address, &account].into_iter().filter(|text| !text.is_empty()).enumerate() {
            pen.write(fonts.small, look.dim, text, line(number as i32 + 1, 20), DT_LEFT);
        }
        pen.fill(RECT { left: view.card.left + 1, top: view.line, right: view.card.right - 1, bottom: view.line + 1 }, look.line);
        pen.lines(fonts.small, look.dim, if mail.snippet.is_empty() { NO_TEXT } else { PART }, view.part, DT_LEFT);
    }

    fn avatar(&self, pen: &Pen, sender: &str, circle: RECT) {
        let (ground, letter) = pen.look.tones[tone(sender)];
        pen.round(circle, circle.right - circle.left, ground, None);
        pen.write(self.fonts.get().normal, letter, &initial(sender), circle, DT_CENTER);
    }

    /// A short text on a round ground. Returns its right edge.
    fn pill(&self, pen: &Pen, left: i32, middle: i32, text: &str, (ground, ink): (u32, u32)) -> i32 {
        let (s, font) = (|size| self.scale(size), self.fonts.get().small);
        let width = (pen.width(font, text) + s(14)).max(s(22));
        let area = RECT { left, top: middle - s(10), right: left + width, bottom: middle + s(10) };
        pen.round(area, s(20), ground, None);
        pen.write(font, ink, text, area, DT_CENTER);
        area.right
    }

    /// Draws one button or row.
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let hover = self.hover.get();
        let row = if item.CtlType == ODT_LISTBOX { item.itemID as usize } else { 0 };
        let item = Item {
            area: item.rcItem,
            row,
            hover: hover == (item.hwndItem, row),
            down: item.itemState & ODS_SELECTED != 0,
            focus: item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0,
            has_keyboard: item.itemState & ODS_FOCUS != 0,
            control: item.hwndItem,
            dc: item.hDC,
        };
        self.buffered(item.dc, item.area, |pen| match () {
            _ if item.control == self.list => self.draw_mail(pen, &item),
            _ if item.control == self.nav => self.draw_account(pen, &item),
            _ => self.draw_button(pen, &item),
        });
    }

    /// A row of the sidebar.
    fn draw_nav(&self, pen: &Pen, item: &Item, icon: Icon, text: &str, count: usize, here: bool) {
        let (s, look, fonts) = (|size| self.scale(size), pen.look, self.fonts.get());
        let area = item.area;
        pen.fill(area, look.side);
        let back = match (here, item.hover || item.down) {
            (true, _) => look.here,
            (false, true) => look.hover,
            _ => look.side,
        };
        // In high contrast all grounds are the same.
        let marked = item.focus || here && look.here == look.side;
        pen.round(area, s(14), back, marked.then_some(look.mark));
        let middle = (area.top + area.bottom) / 2;
        pen.icon(icon, around(area.left + s(20), middle, s(18)), look.ink);
        let mut line = RECT { left: area.left + s(39), right: area.right - s(10), ..area };
        if let Some(count) = badge(count) {
            let width = (pen.width(fonts.small, &count) + s(14)).max(s(22));
            line.right -= width;
            self.pill(pen, line.right, middle, &count, (look.badge, look.on_badge));
            line.right -= s(8);
        }
        pen.write(if here { fonts.bold } else { fonts.normal }, look.ink, text, line, DT_LEFT);
    }

    fn draw_account(&self, pen: &Pen, item: &Item) {
        pen.fill(item.area, pen.look.side);
        let accounts = self.accounts.borrow().clone();
        // An empty list asks for the focus frame of row -1.
        let Some((name, unread)) = accounts.get(item.row) else { return };
        let here = self.model.borrow().account() == Some(name);
        self.draw_nav(pen, item, Icon::Person, short_name(name, &accounts), *unread, here);
    }

    fn draw_button(&self, pen: &Pen, item: &Item) {
        let (s, look, fonts, area) = (|size| self.scale(size), pen.look, self.fonts.get(), item.area);
        let Some(button) = self.buttons.iter().position(|b| *b == item.control) else { return };
        let sidebar = self.places().panes.sidebar > 0;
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
            PREFER if sidebar => return self.draw_nav(pen, item, Icon::Gear, SETTINGS, 0, false),
            _ => {}
        }
        let main = matches!(button, OPEN | MAIL_OPEN | EMPTY_OPEN);
        let bare = matches!(button, MENU | CLEAR);
        let ground = match button {
            MAIL_OPEN | MAIL_REPLY => look.preview,
            CLEAR => look.control,
            _ => look.list,
        };
        pen.fill(area, ground);
        let lit = item.hover || item.down;
        let (back, frame, ink) = match (main, bare) {
            (true, _) => (look.fill, if lit || item.focus { look.ink } else { look.fill }, look.on_fill),
            (_, true) => (if lit { look.hover } else { ground }, if lit { look.hover } else { ground }, look.ink),
            _ => (if lit { look.hover } else { look.control }, look.line, look.ink),
        };
        let frame = if item.focus && !main { look.mark } else { frame };
        pen.round(area, s(14), back, Some(frame));
        let middle = (area.top + area.bottom) / 2;
        let (icon, text) = match button {
            MENU => {
                let text = RECT { left: area.left + s(8), right: area.right - s(28), ..area };
                pen.write(fonts.bold, ink, &self.menu_name(), text, DT_LEFT);
                return pen.icon(Icon::Down, around(area.right - s(15), middle, s(16)), ink);
            }
            PREFER => (Some(Icon::Gear), ""),
            CLEAR => (Some(Icon::Close), ""),
            RELOAD => (Some(Icon::Refresh), ""),
            MAIL_OPEN => (Some(Icon::External), OPEN_MAIL),
            MAIL_REPLY => (Some(Icon::Reply), REPLY),
            CLOSE => (None, CLOSE_GMAIL),
            _ => (None, OPEN_GMAIL),
        };
        let font = if main { fonts.bold } else { fonts.normal };
        let size = s(18);
        let (text_width, gap) = (pen.width(font, text), if icon.is_some() && !text.is_empty() { s(7) } else { 0 });
        let width = text_width + gap + if icon.is_some() { size } else { 0 };
        let mut left = (area.left + area.right - width) / 2;
        if let Some(icon) = icon {
            pen.icon(icon, around(left + size / 2, middle, size), ink);
            left += size + gap;
        }
        pen.write(font, ink, text, RECT { left, right: area.right, ..area }, DT_LEFT);
    }

    fn draw_mail(&self, pen: &Pen, item: &Item) {
        let (s, look, fonts, area) = (|size| self.scale(size), pen.look, self.fonts.get(), item.area);
        pen.fill(area, look.list);
        // An empty list asks for the focus frame of row -1.
        let Some(mail) = self.mails.borrow().get(item.row).cloned() else { return };
        let (fresh, chosen) = {
            let model = self.model.borrow();
            (model.is_fresh(&mail), model.selected_index() == Some(item.row))
        };
        // Without the preview the selection only matters to the keyboard.
        let chosen = chosen && (item.has_keyboard && item.focus || self.has_preview());
        let back = match (chosen, item.hover) {
            (true, _) => look.chosen,
            (false, true) => look.hover,
            _ => look.list,
        };
        pen.fill(area, back);
        pen.fill(RECT { top: area.bottom - 1, ..area }, look.line);
        if chosen {
            pen.fill(RECT { right: area.left + s(3), ..area }, look.mark);
        }
        let middle = (area.top + area.bottom - 1) / 2;
        pen.round(around(area.left + s(14), middle, s(8)), s(8), look.mark, None);
        self.avatar(pen, &mail.sender, around(area.left + s(43), middle, s(38)));

        let text = RECT { left: area.left + s(75), right: area.right - s(16), ..area };
        let first = middle - s(31);
        let line = |number: i32| RECT { top: first + s(21) * number, bottom: first + s(21) * (number + 1), ..text };
        let mut top = line(0);
        let time = mail_time(mail.time);
        pen.write(fonts.small, look.dim, &time, top, DT_RIGHT);
        top.right -= pen.width(fonts.small, &time) + s(8);
        pen.write(fonts.bold, look.ink, &mail.sender, top, DT_LEFT);
        let mut second = line(1);
        if fresh {
            let width = (pen.width(fonts.small, NEW) + s(14)).max(s(22));
            second.right -= width;
            self.pill(pen, second.right, (second.top + second.bottom) / 2, NEW, (look.tint, look.on_tint));
            second.right -= s(8);
        }
        pen.write(fonts.normal, look.ink, &mail.subject, second, DT_LEFT);
        pen.write(fonts.small, look.dim, &mail.snippet, line(2), DT_LEFT);
    }
}

/// Widths of the buttons in the preview, and the top of the accounts.
const OPEN_MAIL_WIDTH: i32 = 146;
const REPLY_WIDTH: i32 = 78;
const NAV_TOP: i32 = 142;

/// A control or a row that has to be drawn.
struct Item {
    area: RECT,
    row: usize,
    hover: bool,
    down: bool,
    /// The keyboard is here, and the user uses it.
    focus: bool,
    has_keyboard: bool,
    control: HWND,
    dc: HDC,
}

/// Windows writes colours the other way round, 0x00BBGGRR. Works both ways.
fn bgr(color: u32) -> u32 {
    color.swap_bytes() >> 8
}

fn opaque(color: u32) -> u32 {
    0xff00_0000 | color
}

struct Pen {
    dc: HDC,
    look: Look,
    smooth: bool,
}

impl Pen {
    fn fill(&self, area: RECT, color: u32) {
        unsafe {
            SetDCBrushColor(self.dc, bgr(color));
            FillRect(self.dc, &area, GetStockObject(DC_BRUSH));
        }
    }

    /// One line, cut with `…` at the end of `area`. `&` is an ordinary character.
    fn write(&self, font: HFONT, color: u32, text: &str, mut area: RECT, side: DRAW_TEXT_FORMAT) {
        // An empty `Vec` has no address to read from, and the call may still try.
        if text.is_empty() {
            return;
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        let format = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | side;
        unsafe {
            SelectObject(self.dc, font);
            SetTextColor(self.dc, bgr(color));
            DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut area, format);
        }
    }

    fn width(&self, font: HFONT, text: &str) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut area: RECT = std::mem::zeroed();
            SelectObject(self.dc, font);
            DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut area, DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT);
            area.right
        }
    }

    /// At most as many lines as fit into `area`.
    fn lines(&self, font: HFONT, color: u32, text: &str, mut area: RECT, side: DRAW_TEXT_FORMAT) {
        if text.is_empty() {
            return;
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        let format = DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_END_ELLIPSIS | side;
        unsafe {
            SelectObject(self.dc, font);
            SetTextColor(self.dc, bgr(color));
            DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut area, format);
        }
    }

    /// Height of a text that is broken into lines of this width.
    fn height(&self, font: HFONT, text: &str, width: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut area = RECT { left: 0, top: 0, right: width.max(1), bottom: 0 };
        unsafe {
            SelectObject(self.dc, font);
            let format = DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_CALCRECT;
            DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut area, format);
        }
        area.bottom
    }

    /// A filled shape whose corners are arcs of this diameter: a circle, if it
    /// is as large as the shape.
    fn round(&self, area: RECT, corner: i32, fill: u32, frame: Option<u32>) {
        let frame = frame.unwrap_or(fill);
        // SAFETY: every object is made and freed here. If one cannot be made it
        // stays null, and the calls only return an error.
        unsafe {
            if !self.smooth {
                SetDCBrushColor(self.dc, bgr(fill));
                SetDCPenColor(self.dc, bgr(frame));
                let old = [SelectObject(self.dc, GetStockObject(DC_BRUSH)), SelectObject(self.dc, GetStockObject(DC_PEN))];
                RoundRect(self.dc, area.left, area.top, area.right, area.bottom, corner, corner);
                for old in old {
                    SelectObject(self.dc, old);
                }
                return;
            }
            // The last pixel belongs to the shape.
            let (x, y) = (area.left as f32, area.top as f32);
            let (w, h) = ((area.right - area.left - 1) as f32, (area.bottom - area.top - 1) as f32);
            let d = (corner as f32).min(w).min(h);
            let (mut graphics, mut path) = (null_mut(), null_mut());
            GdipCreateFromHDC(self.dc, &mut graphics);
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipCreatePath(FillModeAlternate, &mut path);
            for (ax, ay, angle) in [(x, y, 180.0), (x + w - d, y, 270.0), (x + w - d, y + h - d, 0.0), (x, y + h - d, 90.0)] {
                GdipAddPathArc(path, ax, ay, d, d, angle, 90.0);
            }
            GdipClosePathFigure(path);
            let mut brush = null_mut();
            GdipCreateSolidFill(opaque(fill), &mut brush);
            GdipFillPath(graphics, brush.cast(), path);
            GdipDeleteBrush(brush.cast());
            let mut line = null_mut();
            GdipCreatePen1(opaque(frame), 1.0, UnitPixel, &mut line);
            GdipDrawPath(graphics, line, path);
            GdipDeletePen(line);
            GdipDeletePath(path);
            GdipDeleteGraphics(graphics);
        }
    }

    fn icon(&self, icon: Icon, area: RECT, color: u32) {
        let scale = (area.right - area.left) as f32 / 24.0;
        let place = |(x, y): (f32, f32)| (area.left as f32 + x * scale, area.top as f32 + y * scale);
        // 1.5 pixels at the usual size of 18.
        let thick = scale * 2.0;
        // SAFETY: as in `round`.
        unsafe {
            if !self.smooth {
                let line_pen = CreatePen(PS_SOLID, thick.round().max(1.0) as i32, bgr(color));
                let old = SelectObject(self.dc, line_pen);
                for line in icon.lines() {
                    let points: Vec<POINT> =
                        line.into_iter().map(place).map(|(x, y)| POINT { x: x.round() as i32, y: y.round() as i32 }).collect();
                    Polyline(self.dc, points.as_ptr(), points.len() as i32);
                }
                SelectObject(self.dc, old);
                DeleteObject(line_pen);
                return;
            }
            let (mut graphics, mut line_pen) = (null_mut(), null_mut());
            GdipCreateFromHDC(self.dc, &mut graphics);
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipCreatePen1(opaque(color), thick, UnitPixel, &mut line_pen);
            GdipSetPenLineCap197819(line_pen, LineCapRound, LineCapRound, DashCapRound);
            GdipSetPenLineJoin(line_pen, LineJoinRound);
            for line in icon.lines() {
                let points: Vec<PointF> = line.into_iter().map(place).map(|(x, y)| PointF { X: x, Y: y }).collect();
                GdipDrawLines(graphics, line_pen, points.as_ptr(), points.len() as i32);
            }
            GdipDeletePen(line_pen);
            GdipDeleteGraphics(graphics);
        }
    }
}

#[allow(non_snake_case)]
unsafe fn InvalidateRect(window: HWND) {
    windows_sys::Win32::Graphics::Gdi::InvalidateRect(window, null(), 1);
}
