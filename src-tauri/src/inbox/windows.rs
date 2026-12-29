//! Plain Win32 controls. The window procedure runs again inside many calls
//! (`SendMessageW` sends paint and measure requests), so no cell stays
//! borrowed across one.

use super::{mail_time, status_text, CLOSE_GMAIL, OPEN_GMAIL, REFRESH, REFRESHING, SETTINGS};
use crate::ipc_client::IpcClient;
use hushbox_core::inbox::{empty_text, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, DrawFocusRect, DrawTextW, FillRect, GetSysColor, GetSysColorBrush,
    SelectObject, SetBkMode, SetTextColor, COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_WINDOW, COLOR_WINDOWTEXT, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_SEMIBOLD,
    HDC, HFONT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, SystemParametersInfoForDpi,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_F5};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ID_LIST: usize = 100;
const ID_REFRESH: usize = 101;
const ID_SETTINGS: usize = 102;
const ID_OPEN: usize = 103;
const ID_CLOSE: usize = 104;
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
    status: HWND,
    list: HWND,
    /// In place of an empty list: a title and one line of help.
    empty: [HWND; 2],
    /// Left to right: refresh, settings, close Gmail, open Gmail.
    buttons: [HWND; 4],
    fonts: Cell<(HFONT, HFONT)>,
    mails: RefCell<Vec<InboxMail>>,
    with_account: Cell<bool>,
    gmail_open: Cell<bool>,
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
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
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
            480,
            680,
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
            child("BUTTON", text, WS_TABSTOP | if visible { WS_VISIBLE } else { 0 }, id)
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
            ],
            status: child("STATIC", "", WS_VISIBLE | 0x4000 /* SS_ENDELLIPSIS */ | 0x80 /* SS_NOPREFIX */, 0),
            list: child("LISTBOX", "", WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | list_style as u32, ID_LIST),
            empty: [0, 1].map(|_| child("STATIC", "", 0x1 /* SS_CENTER */ | 0x80 /* SS_NOPREFIX */, 0)),
            fonts: Cell::new((null_mut(), null_mut())),
            mails: RefCell::new(Vec::new()),
            with_account: Cell::new(false),
            gmail_open: Cell::new(false),
        });
        if ui.list.is_null() {
            return Err(error("list"));
        }
        UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
        let dpi = GetDpiForWindow(window) as i32;
        SetWindowPos(window, null_mut(), 0, 0, 480 * dpi / 96, 680 * dpi / 96, SWP_NOMOVE | SWP_NOZORDER);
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
            if msg.message == WM_KEYDOWN && ui.key(msg.wParam) {
                continue;
            }
            // It passes on most messages itself, also a mouse click.
            if IsDialogMessageW(window, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == WM_LBUTTONUP && msg.hwnd == ui.list {
                let hit = SendMessageW(ui.list, LB_ITEMFROMPOINT, 0, msg.lParam) as usize;
                // The high half says whether the point is outside of all rows.
                if hit >> 16 == 0 {
                    ui.open(hit & 0xffff);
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
            info.ptMinTrackSize = POINT { x: ui.scale(420), y: ui.scale(260) };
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
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
            ui.load_fonts();
            ui.layout();
        }
        WM_MEASUREITEM => (*(lparam as *mut MEASUREITEMSTRUCT)).itemHeight = ui.row_height() as u32,
        WM_DRAWITEM => ui.draw(&*(lparam as *const DRAWITEMSTRUCT)),
        WM_COMMAND => ui.command(wparam & 0xffff),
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

    fn row_height(&self) -> i32 {
        self.scale(if self.with_account.get() { 88 } else { 70 })
    }

    fn send(&self, msg: IpcMessage) {
        let _ = self.client.send(&msg);
    }

    /// The message font of the system, and the same in bold.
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
            let normal = CreateFontIndirectW(&metrics.lfMessageFont);
            metrics.lfMessageFont.lfWeight = FW_SEMIBOLD as i32;
            let bold = CreateFontIndirectW(&metrics.lfMessageFont);
            let old = self.fonts.replace((normal, bold));
            for control in self.buttons.iter().chain([&self.status, &self.list, &self.empty[1]]) {
                SendMessageW(*control, WM_SETFONT, normal as usize, 1);
            }
            SendMessageW(self.empty[0], WM_SETFONT, bold as usize, 1);
            DeleteObject(old.0);
            DeleteObject(old.1);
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
            let (gap, height, width) = (self.scale(8), self.scale(28), self.scale(92));
            let place = |control, x, y, w: i32, h: i32| {
                MoveWindow(control, x, y, w.max(0), h.max(0), 1);
            };
            place(self.buttons[0], gap, gap, width, height);
            place(self.buttons[1], gap * 2 + width, gap, self.scale(60), height);
            place(self.buttons[2], area.right - (gap + width) * 2, gap, width, height);
            place(self.buttons[3], area.right - gap - width, gap, width, height);
            let line = self.scale(20);
            place(self.status, gap, gap * 2 + height, area.right - gap * 2, line);
            let top = gap * 3 + height + line;
            place(self.list, 0, top, area.right, area.bottom - top);
            let middle = (top + area.bottom) / 2 - line * 2;
            let side = self.scale(24);
            place(self.empty[0], side, middle, area.right - side * 2, line);
            // Two lines: the sentence is longer than a narrow window.
            place(self.empty[1], side, middle + line + gap, area.right - side * 2, line * 2);
            SendMessageW(self.list, LB_SETITEMHEIGHT, 0, self.row_height() as isize);
            InvalidateRect(self.list);
        }
    }

    fn update(&self, state: InboxState) {
        self.set_status(&status_text(&state));
        self.gmail_open.set(state.gmail_open);
        self.with_account.set(state.accounts > 1);
        unsafe {
            let empty = empty_text(&state);
            for (control, text) in self.empty.iter().zip(empty.map_or(["", ""], |(title, help)| [title, help])) {
                SetWindowTextW(*control, wide(text).as_ptr());
                ShowWindow(*control, if empty.is_some() { SW_SHOW } else { SW_HIDE });
            }
            // A control that disappears must not keep the keyboard.
            let focus = GetFocus();
            let moves = !state.gmail_open && focus == self.buttons[2] || empty.is_some() && focus == self.list;
            ShowWindow(self.buttons[2], if state.gmail_open { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.list, if empty.is_some() { SW_HIDE } else { SW_SHOW });
            if moves {
                self.focus();
            }
            SendMessageW(self.list, LB_SETITEMHEIGHT, 0, self.row_height() as isize);
            if *self.mails.borrow() != state.mails {
                // The same mail stays selected, whatever came in above it.
                let selected = SendMessageW(self.list, LB_GETCURSEL, 0, 0);
                let selected = usize::try_from(selected).ok().and_then(|i| self.mails.borrow().get(i).cloned());
                let top = SendMessageW(self.list, LB_GETTOPINDEX, 0, 0);
                let lines: Vec<Vec<u16>> =
                    state.mails.iter().map(|m| wide(&format!("{}, {}", m.sender, m.subject))).collect();
                let again = selected.and_then(|old| {
                    state.mails.iter().position(|m| m.id == old.id && m.account == old.account)
                });
                *self.mails.borrow_mut() = state.mails;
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
        }
    }

    /// The keyboard goes to the list or, if it is empty, to "Gmail 열기".
    fn focus(&self) {
        unsafe {
            let list = GetWindowLongW(self.list, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            SetFocus(if list { self.list } else { self.buttons[3] });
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
                if GetFocus() == self.list {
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

    fn draw(&self, item: &DRAWITEMSTRUCT) {
        // An empty list asks for the focus frame of row -1.
        let Some(mail) = self.mails.borrow().get(item.itemID as usize).cloned() else {
            return;
        };
        let selected = item.itemState & ODS_SELECTED != 0;
        let (back, text, dim) = if selected {
            (COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HIGHLIGHTTEXT)
        } else {
            (COLOR_WINDOW, COLOR_WINDOWTEXT, COLOR_GRAYTEXT)
        };
        let (normal, bold) = self.fonts.get();
        let (side, pad, line) = (self.scale(12), self.scale(8), self.scale(18));
        unsafe {
            FillRect(item.hDC, &item.rcItem, GetSysColorBrush(back));
            SetBkMode(item.hDC, TRANSPARENT as i32);
            let before = SelectObject(item.hDC, normal);
            let row = |number: i32| RECT {
                left: item.rcItem.left + side,
                top: item.rcItem.top + pad + line * number,
                right: item.rcItem.right - side,
                bottom: item.rcItem.top + pad + line * (number + 1),
            };
            let write = |font: HFONT, color, text: &str, mut area: RECT, right: bool| {
                SelectObject(item.hDC, font);
                SetTextColor(item.hDC, GetSysColor(color));
                draw_line(item.hDC, text, &mut area, right);
            };
            let time_width = self.scale(96);
            let mut sender = row(0);
            sender.right -= time_width;
            let mut time = row(0);
            time.left = time.right - time_width;
            write(bold, text, &mail.sender, sender, false);
            write(normal, dim, &mail_time(mail.time), time, true);
            write(bold, text, &mail.subject, row(1), false);
            write(normal, dim, &mail.snippet, row(2), false);
            if self.with_account.get() {
                write(normal, dim, &mail.account, row(3), false);
            }
            if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
                SetTextColor(item.hDC, GetSysColor(COLOR_WINDOWTEXT));
                DrawFocusRect(item.hDC, &item.rcItem);
            }
            SelectObject(item.hDC, before);
        }
    }
}

/// One line, cut with `…` at the end of `area`. `&` is an ordinary character.
unsafe fn draw_line(dc: HDC, text: &str, area: &mut RECT, right: bool) {
    let text: Vec<u16> = text.encode_utf16().collect();
    let format = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | if right { DT_RIGHT } else { 0 };
    DrawTextW(dc, text.as_ptr(), text.len() as i32, area, format);
}

#[allow(non_snake_case)]
unsafe fn InvalidateRect(window: HWND) {
    windows_sys::Win32::Graphics::Gdi::InvalidateRect(window, null(), 1);
}
