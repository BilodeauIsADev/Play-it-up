//! Windows: drag the window between monitors with different scaling.
//!
//! winit resizes the window the moment Windows reports the new monitor's scale mid-drag. That
//! fights the system's move loop: the window flips between the two sizes at the monitor edge and
//! barely follows the mouse. Hold the scale change until the drag ends instead. Slint also keeps
//! the minimum size in the first monitor's pixels, so recompute it for the monitor in use.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GetWindowRect, MINMAXINFO, SetWindowLongPtrW, GWLP_WNDPROC, WM_DPICHANGED, WM_ENTERSIZEMOVE,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WNDPROC,
};

/// AppWindow's min-width and min-height in ui/app.slint, in logical pixels.
const MIN: (i32, i32) = (1024, 640);

// One main window, so plain statics.
static PREV: AtomicIsize = AtomicIsize::new(0);
static MOVING: AtomicBool = AtomicBool::new(false);
/// The wParam of a scale change held back until the drag ends (0: none).
static HELD: AtomicUsize = AtomicUsize::new(0);

/// Hooks the window's messages. False until Slint has created the native window.
pub fn hook(window: &slint::Window) -> bool {
    let handle = window.window_handle();
    let Ok(h) = handle.window_handle() else { return false };
    let RawWindowHandle::Win32(h) = h.as_raw() else { return true };
    if PREV.load(Relaxed) == 0 {
        let prev = unsafe { SetWindowLongPtrW(h.hwnd.get() as HWND, GWLP_WNDPROC, proc as *const () as isize) };
        PREV.store(prev, Relaxed);
    }
    true
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: PREV holds the window procedure this one replaced (winit's).
    let prev: WNDPROC = unsafe { std::mem::transmute(PREV.load(Relaxed)) };
    match msg {
        WM_ENTERSIZEMOVE => MOVING.store(true, Relaxed),
        WM_DPICHANGED if MOVING.load(Relaxed) => {
            HELD.store(wp, Relaxed);
            return 0;
        }
        _ => {}
    }
    let result = unsafe { CallWindowProcW(prev, hwnd, msg, wp, lp) };
    match msg {
        WM_EXITSIZEMOVE => {
            MOVING.store(false, Relaxed);
            let held = HELD.swap(0, Relaxed);
            if held != 0 {
                // Take on the scale of the monitor it was dropped on, keeping the top-left corner.
                // winit skips this when that's the scale it already has (dragged back).
                let mut rect: RECT = unsafe { std::mem::zeroed() };
                unsafe {
                    GetWindowRect(hwnd, &mut rect);
                    CallWindowProcW(prev, hwnd, WM_DPICHANGED, held, &rect as *const RECT as LPARAM);
                }
            }
        }
        WM_GETMINMAXINFO => {
            let dpi = unsafe { GetDpiForWindow(hwnd) } as i32;
            if dpi > 0 {
                // SAFETY: WM_GETMINMAXINFO's lParam points to a MINMAXINFO.
                let info = unsafe { &mut *(lp as *mut MINMAXINFO) };
                info.ptMinTrackSize = POINT { x: MIN.0 * dpi / 96, y: MIN.1 * dpi / 96 };
            }
        }
        _ => {}
    }
    result
}
