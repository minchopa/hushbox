//! Writing where a window was to `window.toml`, and on Windows reading and
//! restoring it. Linux keeps only the size: where a window goes is the
//! desktop's choice there.

use hushbox_core::window_state::{self, WindowState};
use std::path::Path;

/// Keeps one window's part of the file. A failure costs only the place.
pub fn keep(file: &Path, change: impl FnOnce(&mut WindowState)) {
    if let Err(e) = window_state::update(file, change) {
        eprintln!("[viewer] {e}");
    }
}

#[cfg(windows)]
pub use win::{apply, read};

#[cfg(windows)]
mod win {
    use hushbox_core::window_state::Place;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, SetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT,
        WPF_RESTORETOMAXIMIZED,
    };

    /// Width of each end of a title bar that alone would be too little to
    /// take hold of, and its height; in screen pixels.
    const HOLD: i32 = 64;
    const TITLE: i32 = 32;

    /// The place of the window, also while it is minimized or maximized: the
    /// one it goes back to.
    pub fn read(window: HWND) -> Option<Place> {
        // SAFETY: the struct is ours and names its own size.
        let placement = unsafe {
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            (GetWindowPlacement(window, &mut placement) != 0).then_some(placement)?
        };
        let rect = placement.rcNormalPosition;
        let shown = placement.showCmd as i32;
        Some(Place {
            x: Some(rect.left),
            y: Some(rect.top),
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            maximized: shown == SW_SHOWMAXIMIZED
                || shown == SW_SHOWMINIMIZED && placement.flags & WPF_RESTORETOMAXIMIZED != 0,
        })
    }

    /// Puts the window where it was and in the state `show` (an `SW_`
    /// value). False, and nothing is done, if its title bar would be on no
    /// screen of now; a screen that got smaller makes the window smaller.
    pub fn apply(window: HWND, place: Place, show: i32) -> bool {
        let (Some(x), Some(y)) = (place.x, place.y) else {
            return false;
        };
        let title = RECT {
            left: x.saturating_add(HOLD),
            top: y,
            right: x.saturating_add(place.width - HOLD),
            bottom: y.saturating_add(TITLE),
        };
        // SAFETY: plain structs of ours; the window is the caller's own.
        unsafe {
            let monitor = MonitorFromRect(&title, MONITOR_DEFAULTTONULL);
            if monitor.is_null() {
                return false;
            }
            let (mut width, mut height) = (place.width, place.height);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                width = width.min(info.rcWork.right - info.rcWork.left);
                height = height.min(info.rcWork.bottom - info.rcWork.top);
            }
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            placement.showCmd = show as u32;
            placement.rcNormalPosition =
                RECT { left: x, top: y, right: x.saturating_add(width), bottom: y.saturating_add(height) };
            // Twice: the first move to a screen with another scale makes the
            // window rescale itself.
            SetWindowPlacement(window, &placement) != 0 && SetWindowPlacement(window, &placement) != 0
        }
    }
}
