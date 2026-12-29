//! Win32 controls that this file draws itself in the colours of `Look`. The
//! controls stay real ones, so the keyboard and screen readers know them. The
//! window procedure runs again inside many calls (`SendMessageW` sends paint
//! and measure requests), so no cell stays borrowed across one.

use super::{
    empty_mark, mail_time, status_text, Fresh, Look, CLOSE_GMAIL, COLUMN, DARK, LIGHT, NEW, OPEN_GMAIL, REFRESH,
    REFRESHING, SETTINGS, TITLE, TONE_COLORS,
};
use crate::ipc_client::IpcClient;
use hushbox_core::inbox::{empty_text, initial, tone, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawPath,
    GdipFillPath, GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, SmoothingModeAntiAlias, UnitPixel,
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
    GetFocus, GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_F5,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ID_LIST: usize = 100;
const ID_REFRESH: usize = 101;
const ID_SETTINGS: usize = 102;
const ID_OPEN: usize = 103;
const ID_CLOSE: usize = 104;
/// The circle above the text of an empty list.
const ID_MARK: usize = 105;
/// Space beside the column in a narrow window: a scroll bar fits into it.
const SIDE: i32 = 24;
/// tauri-build embeds the app icon under this id.
const APP_ICON_ID: usize = 32512;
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
    title: HWND,
    status: HWND,
    list: HWND,
    /// In place of an empty list: a sign, a title and one line of help.
    empty: [HWND; 3],
    /// Left to right: refresh, settings, close Gmail, open Gmail; and the one
    /// below the text of an empty list, which opens Gmail too.
    buttons: [HWND; 5],
    fonts: Cell<Fonts>,
    look: Cell<Look>,
    ground: Cell<HBRUSH>,
    state: RefCell<Option<InboxState>>,
    fresh: RefCell<Fresh>,
    /// The mails in the list control.
    mails: RefCell<Vec<InboxMail>>,
    /// The control under the pointer and, in the list, its row.
    hover: Cell<(HWND, usize)>,
}

#[derive(Clone, Copy)]
struct Fonts {
    normal: HFONT,
    bold: HFONT,
    small: HFONT,
    title: HFONT,
    symbol: HFONT,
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
        // Smooth circles and corners. It ends with the process.
        let mut token = 0;
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..std::mem::zeroed() };
        GdiplusStartup(&mut token, &input, null_mut());
        let icon = |metric| {
            let size = GetSystemMetrics(metric);
            LoadImageW(module, APP_ICON_ID as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as HICON
        };
        let class = wide("HushboxInbox");
        let registered = RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: icon(SM_CXICON),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: icon(SM_CXSMICON),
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
            500,
            720,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if window.is_null() {
            return Err(error("window"));
        }
        let child = |class: &str, text: &str, style: u32, id: usize| {
            CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | style,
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
        let button = |text, visible, id| {
            child("BUTTON", text, BS_OWNERDRAW as u32 | WS_TABSTOP | if visible { WS_VISIBLE } else { 0 }, id)
        };
        // Strings make the rows readable for a screen reader.
        let list_style = LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT;
        let ui = Rc::new(Ui {
            client: client.clone(),
            window,
            buttons: [
                button(REFRESH, true, ID_REFRESH),
                button(SETTINGS, true, ID_SETTINGS),
                button(CLOSE_GMAIL, false, ID_CLOSE),
                button(OPEN_GMAIL, true, ID_OPEN),
                button(OPEN_GMAIL, false, ID_OPEN),
            ],
            title: child("STATIC", TITLE, WS_VISIBLE, 0),
            status: child("STATIC", "", WS_VISIBLE | 0x4000 /* SS_ENDELLIPSIS */ | 0x80 /* SS_NOPREFIX */, 0),
            list: child("LISTBOX", "", WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | list_style as u32, ID_LIST),
            empty: [(0xd /* SS_OWNERDRAW */, ID_MARK), (0x1 /* SS_CENTER */, 0), (0x1, 0)]
                .map(|(style, id)| child("STATIC", "", style | 0x80 /* SS_NOPREFIX */, id)),
            fonts: Cell::new(std::mem::zeroed()),
            look: Cell::new(LIGHT),
            ground: Cell::new(null_mut()),
            state: RefCell::default(),
            fresh: RefCell::default(),
            mails: RefCell::default(),
            hover: Cell::new((null_mut(), 0)),
        });
        if ui.list.is_null() {
            return Err(error("list"));
        }
        UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
        let dpi = GetDpiForWindow(window) as i32;
        SetWindowPos(window, null_mut(), 0, 0, 500 * dpi / 96, 720 * dpi / 96, SWP_NOMOVE | SWP_NOZORDER);
        ui.name_icons(module);
        ui.load_look();
        ui.load_fonts();
        ui.layout();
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
            match msg.message {
                WM_KEYDOWN if ui.key(msg.wParam) => continue,
                WM_MOUSEMOVE => ui.point_at(msg.hwnd, msg.lParam),
                WM_MOUSELEAVE => ui.point_at(null_mut(), 0),
                _ => {}
            }
            // It passes on most messages itself, also a mouse click.
            if IsDialogMessageW(window, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == WM_LBUTTONUP && msg.hwnd == ui.list {
                if let Some(index) = ui.mail_at(msg.lParam) {
                    ui.open(index);
                }
            }
        }
    }
    Ok(())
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
            info.ptMinTrackSize = POINT { x: ui.scale(440), y: ui.scale(320) };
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
        WM_ERASEBKGND => {
            let mut area: RECT = std::mem::zeroed();
            GetClientRect(window, &mut area);
            FillRect(wparam as HDC, &area, ui.ground.get());
            return 1;
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            let look = ui.look.get();
            let strong = lparam as HWND == ui.title || lparam as HWND == ui.empty[1];
            SetTextColor(wparam as HDC, bgr(if strong { look.ink } else { look.dim }));
            SetBkColor(wparam as HDC, bgr(look.ground));
            return ui.ground.get() as LRESULT;
        }
        // The user has seen what was new.
        WM_ACTIVATE if wparam & 0xffff == WA_INACTIVE as usize => {
            ui.fresh.take();
            InvalidateRect(ui.list);
            return DefWindowProcW(window, msg, wparam, lparam);
        }
        // 0: a click. The other codes, such as a double click, came with one.
        WM_COMMAND if wparam >> 16 == 0 => ui.command(wparam & 0xffff),
        WM_INCOMING => {
            let incoming = std::mem::take(&mut *INCOMING.lock().unwrap_or_else(|e| e.into_inner()));
            for what in incoming {
                match what {
                    Incoming::State(state) => ui.update(state),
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

/// SAFETY of the methods: they run on the thread of the window, on handles
/// that live as long as it does. Strings are passed with their final zero or
/// their length.
impl Ui {
    fn scale(&self, size: i32) -> i32 {
        size * (unsafe { GetDpiForWindow(self.window) }.max(96) as i32) / 96
    }

    /// The controls allow 255 at most.
    fn row_height(&self) -> i32 {
        self.scale(84).min(255)
    }

    fn send(&self, msg: IpcMessage) {
        let _ = self.client.send(&msg);
    }

    /// Tooltips for the two buttons that show only an icon.
    fn name_icons(&self, module: HMODULE) {
        unsafe {
            let class = wide("tooltips_class32");
            let style = WS_POPUP | TTS_ALWAYSTIP;
            let tips = CreateWindowExW(
                WS_EX_TOPMOST, class.as_ptr(), null(), style, 0, 0, 0, 0, self.window, null_mut(), module, null(),
            );
            for (button, name) in self.buttons.iter().zip([REFRESH, SETTINGS]) {
                let mut name = wide(name);
                let tool = TTTOOLINFOW {
                    // Without the last field, which only newer controls know.
                    cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.window,
                    uId: *button as usize,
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
            let look = if contrast.dwFlags & HCF_HIGHCONTRASTON != 0 {
                let color = |index| bgr(GetSysColor(index));
                let (ground, ink) = (color(COLOR_WINDOW), color(COLOR_WINDOWTEXT));
                Look {
                    ground,
                    panel: ground,
                    hover: ground,
                    line: ink,
                    control: color(COLOR_BTNFACE),
                    ink,
                    dim: ink,
                    mark: color(COLOR_HIGHLIGHT),
                    fill: color(COLOR_HIGHLIGHT),
                    on_fill: color(COLOR_HIGHLIGHTTEXT),
                    tint: ground,
                }
            } else if light == 0 {
                DARK
            } else {
                LIGHT
            };
            self.look.set(look);
            DeleteObject(self.ground.replace(CreateSolidBrush(bgr(look.ground))));
            // An older Windows does not know these and keeps its title bar.
            let dark = i32::from(look.ground == DARK.ground);
            let caption = bgr(look.ground);
            for (name, value) in [
                (DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const i32 as *const _),
                (DWMWA_CAPTION_COLOR, &caption as *const u32 as *const _),
            ] {
                DwmSetWindowAttribute(self.window, name as u32, value, 4);
            }
            let bars = wide(if dark != 0 { "DarkMode_Explorer" } else { "Explorer" });
            SetWindowTheme(self.list, bars.as_ptr(), null());
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
        }
    }

    /// The message font of the system in the sizes used here.
    fn load_fonts(&self) {
        unsafe {
            let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
            metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
            let dpi = GetDpiForWindow(self.window).max(96);
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                dpi,
            );
            let font = |pixels: i32, weight: u32, face: Option<&str>| {
                let mut font = metrics.lfMessageFont;
                font.lfHeight = -self.scale(pixels);
                font.lfWeight = weight as i32;
                font.lfQuality = CLEARTYPE_QUALITY;
                if let Some(face) = face {
                    font.lfFaceName = [0; 32];
                    for (to, from) in font.lfFaceName.iter_mut().zip(face.encode_utf16()) {
                        *to = from;
                    }
                }
                CreateFontIndirectW(&font)
            };
            let fonts = Fonts {
                normal: font(13, FW_NORMAL, None),
                bold: font(13, FW_BOLD, None),
                small: font(12, FW_NORMAL, None),
                title: font(20, FW_BOLD, None),
                symbol: font(16, FW_NORMAL, Some("Segoe UI Symbol")),
            };
            let old = self.fonts.replace(fonts);
            for (control, font) in [
                (self.title, fonts.title),
                (self.status, fonts.small),
                (self.list, fonts.normal),
                (self.empty[1], fonts.title),
                (self.empty[2], fonts.small),
            ] {
                SendMessageW(control, WM_SETFONT, font as usize, 1);
            }
            for font in [old.normal, old.bold, old.small, old.title, old.symbol] {
                DeleteObject(font);
            }
        }
    }

    /// Left and right edge of the column that holds everything.
    fn column(&self) -> (i32, i32) {
        unsafe {
            let mut area: RECT = std::mem::zeroed();
            GetClientRect(self.window, &mut area);
            let side = ((area.right - self.scale(COLUMN)) / 2).max(self.scale(SIDE));
            (side, area.right - side)
        }
    }

    fn layout(&self) {
        unsafe {
            let mut area: RECT = std::mem::zeroed();
            // Minimized: there is no room, and the old places are right again
            // later.
            if GetClientRect(self.window, &mut area) == 0 || area.bottom == 0 {
                return;
            }
            let s = |size| self.scale(size);
            let place = |control, x, y, w: i32, h: i32| {
                MoveWindow(control, x, y, w.max(0), h.max(0), 1);
            };
            let (left, right) = self.column();
            let gmail_open = self.state.borrow().as_ref().is_some_and(|state| state.gmail_open);
            let mut x = right;
            for (button, width) in [(3, 92), (2, if gmail_open { 92 } else { 0 }), (1, 34), (0, 34)] {
                if width > 0 {
                    x -= s(width);
                    place(self.buttons[button], x, s(18), s(width), s(34));
                    x -= s(6);
                }
            }
            place(self.title, left, s(12), x - left, s(28));
            place(self.status, left, s(40), x - left, s(18));
            let top = s(72);
            place(self.list, 0, top, area.right, area.bottom - top);
            let middle = ((top + area.bottom) / 2 - s(100)).max(top);
            let text = right - left;
            place(self.empty[0], (area.right - s(56)) / 2, middle, s(56), s(56));
            place(self.empty[1], left, middle + s(70), text, s(28));
            // Two lines: the sentence is longer than a narrow window.
            place(self.empty[2], left, middle + s(104), text, s(36));
            place(self.buttons[4], (area.right - s(108)) / 2, middle + s(148), s(108), s(34));
            SendMessageW(self.list, LB_SETITEMHEIGHT, 0, self.row_height() as isize);
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
        }
    }

    fn update(&self, state: InboxState) {
        self.set_status(&status_text(&state));
        self.fresh.borrow_mut().update(self.state.borrow().as_ref(), &state);
        let (empty, gmail_open, mails) = (empty_text(&state), state.gmail_open, state.mails.clone());
        let before = self.state.replace(Some(state));
        unsafe {
            for (control, text) in self.empty[1..].iter().zip(empty.map_or(["", ""], |(title, help)| [title, help])) {
                SetWindowTextW(*control, wide(text).as_ptr());
            }
            let show = |control: HWND, on: bool| {
                ShowWindow(control, if on { SW_SHOW } else { SW_HIDE });
            };
            // A control that disappears must not keep the keyboard.
            let focus = GetFocus();
            let moves = !gmail_open && focus == self.buttons[2]
                || empty.is_some() && focus == self.list
                || empty.is_none() && focus == self.buttons[4];
            show(self.buttons[2], gmail_open);
            show(self.list, empty.is_none());
            for control in self.empty.iter().chain([&self.buttons[4]]) {
                show(*control, empty.is_some());
            }
            if moves {
                self.focus();
            }
            if before.is_none_or(|b| b.gmail_open != gmail_open) {
                self.layout();
            }
            if *self.mails.borrow() != mails {
                // The same mail stays selected, whatever came in above it.
                let selected = SendMessageW(self.list, LB_GETCURSEL, 0, 0);
                let selected = usize::try_from(selected).ok().and_then(|i| self.mails.borrow().get(i).cloned());
                let top = SendMessageW(self.list, LB_GETTOPINDEX, 0, 0);
                let lines: Vec<Vec<u16>> =
                    mails.iter().map(|m| wide(&format!("{}, {}", m.sender, m.subject))).collect();
                let again =
                    selected.and_then(|old| mails.iter().position(|m| m.id == old.id && m.account == old.account));
                *self.mails.borrow_mut() = mails;
                SendMessageW(self.list, WM_SETREDRAW, 0, 0);
                SendMessageW(self.list, LB_RESETCONTENT, 0, 0);
                for line in &lines {
                    SendMessageW(self.list, LB_ADDSTRING, 0, line.as_ptr() as isize);
                }
                if let Some(index) = again {
                    SendMessageW(self.list, LB_SETCURSEL, index, 0);
                }
                SendMessageW(self.list, LB_SETTOPINDEX, top.max(0) as usize, 0);
                SendMessageW(self.list, WM_SETREDRAW, 1, 0);
            }
            // Also for the same mails: a time of today becomes a date.
            InvalidateRect(self.list);
            InvalidateRect(self.empty[0]);
        }
    }

    /// The keyboard goes to the list or, if it is empty, to the button in
    /// its place.
    fn focus(&self) {
        unsafe {
            let list = GetWindowLongW(self.list, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            SetFocus(if list { self.list } else { self.buttons[4] });
        }
    }

    fn set_status(&self, text: &str) {
        unsafe { SetWindowTextW(self.status, wide(text).as_ptr()) };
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

    fn open(&self, index: usize) {
        let mail = self.mails.borrow().get(index).cloned();
        if let Some(mail) = mail {
            self.send(IpcMessage::InboxOpenMail { account: mail.account, id: mail.id });
        }
    }

    fn refresh(&self) {
        self.set_status(REFRESHING);
        self.send(IpcMessage::InboxRefresh);
    }

    fn command(&self, id: usize) {
        match id {
            ID_REFRESH => self.refresh(),
            ID_SETTINGS => self.send(IpcMessage::SettingsRequest),
            ID_OPEN => self.send(IpcMessage::InboxOpenGmail),
            ID_CLOSE => self.send(IpcMessage::InboxCloseGmail),
            // The Enter key, from `IsDialogMessageW`.
            id if id == IDOK as usize => unsafe {
                let focus = GetFocus();
                if self.buttons.contains(&focus) {
                    self.command(GetDlgCtrlID(focus) as usize);
                } else if focus == self.list {
                    if let Ok(index) = usize::try_from(SendMessageW(self.list, LB_GETCURSEL, 0, 0)) {
                        self.open(index);
                    }
                }
            },
            _ => {}
        }
    }

    /// Whether the key was one of ours.
    fn key(&self, key: WPARAM) -> bool {
        let control = unsafe { GetKeyState(VK_CONTROL.into()) } < 0;
        match (control, key as u8) {
            (true, b'W') => unsafe {
                ShowWindow(self.window, SW_MINIMIZE);
            },
            (true, b'R') => self.refresh(),
            (false, _) if key == VK_F5 as usize => self.refresh(),
            (true, b'Q') => self.send(IpcMessage::QuitRequest),
            _ => return false,
        }
        true
    }

    /// The row at a point of the list, which holds a card only in the column.
    fn mail_at(&self, place: LPARAM) -> Option<usize> {
        let hit = unsafe { SendMessageW(self.list, LB_ITEMFROMPOINT, 0, place) } as usize;
        let x = (place & 0xffff) as i16 as i32;
        let (left, right) = self.column();
        // The high half says whether the point is outside of all rows.
        (hit >> 16 == 0 && (left..right).contains(&x) && (hit & 0xffff) < self.mails.borrow().len())
            .then_some(hit & 0xffff)
    }

    /// Follows the pointer, for the colour of what is under it.
    fn point_at(&self, control: HWND, place: LPARAM) {
        let now = if control == self.list && !control.is_null() {
            self.mail_at(place).map_or((null_mut(), 0), |index| (control, index))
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
                if control == self.list && !control.is_null() {
                    SendMessageW(control, LB_GETITEMRECT, index, &mut row as *mut RECT as LPARAM);
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(control, &row, 0);
                } else if !control.is_null() {
                    InvalidateRect(control);
                }
            }
        }
    }

    /// Draws one control or row off the screen first, so that nothing flickers.
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let area = item.rcItem;
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        unsafe {
            let dc = CreateCompatibleDC(item.hDC);
            let picture = CreateCompatibleBitmap(item.hDC, width, height);
            let old = SelectObject(dc, picture);
            SetViewportOrgEx(dc, -area.left, -area.top, null_mut());
            FillRect(dc, &area, self.ground.get());
            SetBkMode(dc, TRANSPARENT as i32);
            let font = SelectObject(dc, self.fonts.get().normal);
            let pen = Pen { dc, look: self.look.get() };
            match item.CtlType {
                ODT_BUTTON => self.draw_button(&pen, item),
                ODT_LISTBOX => self.draw_mail(&pen, item),
                _ => {
                    let sign = self.state.borrow().as_ref().map_or("", empty_mark);
                    pen.round(area, height, pen.look.tint, None);
                    pen.write(self.fonts.get().title, pen.look.mark, sign, area, DT_CENTER);
                }
            }
            SelectObject(dc, font);
            BitBlt(item.hDC, area.left, area.top, width, height, dc, area.left, area.top, SRCCOPY);
            SelectObject(dc, old);
            DeleteObject(picture);
            DeleteDC(dc);
        }
    }

    fn draw_button(&self, pen: &Pen, item: &DRAWITEMSTRUCT) {
        let (look, fonts) = (pen.look, self.fonts.get());
        let main = item.CtlID as usize == ID_OPEN;
        let lit = self.hover.get().0 == item.hwndItem || item.itemState & ODS_SELECTED != 0;
        let (back, ink) = match (main, lit) {
            (true, _) => (look.fill, look.on_fill),
            (false, true) => (look.line, if look.line == look.ink { look.ground } else { look.ink }),
            (false, false) => (look.control, look.ink),
        };
        let focus = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
        let frame = if focus || main && lit { Some(look.ink) } else { None };
        pen.round(item.rcItem, self.scale(12), back, frame);
        let (font, text) = match item.CtlID as usize {
            ID_REFRESH => (fonts.symbol, "\u{21bb}"),
            ID_SETTINGS => (fonts.symbol, "\u{2699}"),
            ID_CLOSE => (fonts.normal, CLOSE_GMAIL),
            _ => (fonts.bold, OPEN_GMAIL),
        };
        pen.write(font, ink, text, item.rcItem, DT_CENTER);
    }

    fn draw_mail(&self, pen: &Pen, item: &DRAWITEMSTRUCT) {
        // An empty list asks for the focus frame of row -1.
        let index = item.itemID as usize;
        let Some(mail) = self.mails.borrow().get(index).cloned() else {
            return;
        };
        let with_account = self.state.borrow().as_ref().is_some_and(|state| state.accounts > 1);
        let fresh = self.fresh.borrow().has(&mail);
        let (look, fonts, s) = (pen.look, self.fonts.get(), |size| self.scale(size));
        let (left, right) = self.column();
        // A scroll bar takes its room from the row.
        let card = RECT {
            left,
            top: item.rcItem.top,
            right: right.min(item.rcItem.right - s(6)),
            bottom: item.rcItem.bottom - s(6),
        };
        let back = match self.hover.get() == (item.hwndItem, index) {
            true => look.hover,
            false if fresh => look.tint,
            false => look.panel,
        };
        let focus = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
        pen.round(card, s(16), back, Some(if focus { look.mark } else { look.line }));

        let middle = (card.top + card.bottom) / 2;
        let circle = |x: i32, y: i32, size: i32| RECT { left: x, top: y - size / 2, right: x + size, bottom: y - size / 2 + size };
        let avatar = circle(card.left + s(14), middle, s(38));
        pen.round(avatar, s(38), TONE_COLORS[tone(&mail.sender)], None);
        pen.write(fonts.bold, 0xffffff, &initial(&mail.sender), avatar, DT_CENTER);

        let text = RECT { left: avatar.right + s(14), right: card.right - s(14), ..card };
        let first = middle - s(28);
        let line = |number: i32| RECT { top: first + s(19) * number, bottom: first + s(19) * (number + 1), ..text };
        let mut top = line(0);
        pen.round(circle(top.left, (top.top + top.bottom) / 2, s(8)), s(8), look.mark, None);
        top.left += s(16);
        let time = mail_time(mail.time);
        pen.write(fonts.small, look.dim, &time, top, DT_RIGHT);
        top.right -= pen.width(fonts.small, &time) + s(8);
        if fresh {
            let badge = RECT { left: top.right - pen.width(fonts.small, NEW) - s(12), top: top.top + s(1), ..top };
            pen.round(badge, s(8), look.fill, None);
            pen.write(fonts.small, look.on_fill, NEW, badge, DT_CENTER);
            top.right = badge.left - s(8);
        }
        pen.write(fonts.bold, look.ink, &mail.sender, top, DT_LEFT);
        pen.write(fonts.normal, look.ink, &mail.subject, line(1), DT_LEFT);
        let mut last = line(2);
        if with_account {
            let width = pen.width(fonts.small, &mail.account).min((last.right - last.left) * 9 / 20);
            pen.write(fonts.small, look.dim, &mail.account, RECT { left: last.right - width, ..last }, DT_RIGHT);
            last.right -= width + s(12);
        }
        pen.write(fonts.small, look.dim, &mail.snippet, last, DT_LEFT);
    }
}

/// Windows writes colours the other way round, 0x00BBGGRR. Works both ways.
fn bgr(color: u32) -> u32 {
    color.swap_bytes() >> 8
}

struct Pen {
    dc: HDC,
    look: Look,
}

impl Pen {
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

    /// A filled shape whose corners are arcs of this diameter: a circle, if it
    /// is as large as the shape.
    fn round(&self, area: RECT, corner: i32, fill: u32, frame: Option<u32>) {
        let opaque = |color: u32| 0xff00_0000 | color;
        // The last pixel belongs to the shape.
        let (x, y) = (area.left as f32, area.top as f32);
        let (w, h) = ((area.right - area.left - 1) as f32, (area.bottom - area.top - 1) as f32);
        let d = (corner as f32).min(w).min(h);
        // SAFETY: every object is made and freed here. If one cannot be made it
        // stays null, and the calls only return an error.
        unsafe {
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
            GdipCreatePen1(opaque(frame.unwrap_or(fill)), 1.0, UnitPixel, &mut line);
            GdipDrawPath(graphics, line, path);
            GdipDeletePen(line);
            GdipDeletePath(path);
            GdipDeleteGraphics(graphics);
        }
    }
}

#[allow(non_snake_case)]
unsafe fn InvalidateRect(window: HWND) {
    windows_sys::Win32::Graphics::Gdi::InvalidateRect(window, null(), 1);
}
