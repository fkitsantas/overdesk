// SPDX-License-Identifier: AGPL-3.0-only
//! The virtual screen and the process's DPI awareness: every capture and injection coordinate
//! is relative to the screen's corner.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

use windows_sys::Win32::Foundation::{LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows_sys::core::BOOL;

use crate::input::{Rect, Stamped, Warning, box_relative, to_local};

/// Makes this process report coordinates in real pixels, not DPI-virtualised ones.
/// Process-wide, set once; a refusal is returned by every call.
///
/// Windows refuses the change once a window exists in the process (and when the manifest
/// already fixed an awareness), so an app must call this as early as it can, before it
/// creates any window; starting capture or injection calls it too, but may be too late then.
pub fn ensure_dpi_aware() -> Option<Warning> {
    static ONCE: Once = Once::new();
    static REFUSED: AtomicBool = AtomicBool::new(false);
    ONCE.call_once(|| {
        // SAFETY: plain Win32 call with a documented constant.
        if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } == 0 {
            REFUSED.store(true, Ordering::Release);
        }
    });
    REFUSED.load(Ordering::Acquire).then_some(Warning::DpiAwarenessRefused)
}

/// How long a [`virtual_screen`] reading is trusted. Message-only windows get no
/// `WM_DISPLAYCHANGE` broadcast, so this bounds how long a hot-plug can go unnoticed.
const VIRTUAL_TTL: Duration = Duration::from_secs(1);

/// The last [`virtual_screen`] reading.
static VIRTUAL: Mutex<Stamped<Rect>> = Mutex::new(Stamped::new());

/// The virtual screen (bounding box of all monitors) in global pixels; its origin is
/// negative when a monitor sits left of or above the primary one. Cached for
/// [`VIRTUAL_TTL`], so the motion path does not ask the
/// OS four questions per event while monitor hot-plug is still picked up.
pub(super) fn virtual_screen() -> Rect {
    let _ = ensure_dpi_aware(); // a refusal is reported to every caller; startup surfaces it
    Stamped::cached(&VIRTUAL, VIRTUAL_TTL, read_virtual_screen)
}

/// An uncached [`virtual_screen`] reading, for the layout read.
fn read_virtual_screen() -> Rect {
    // SAFETY: plain Win32 calls.
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32,
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32,
        }
    }
}

/// The primary monitor in global pixels (origin 0,0): the span of an absolute pointer report
/// that does not ask for the virtual desktop.
pub(super) fn primary_screen() -> Rect {
    // SAFETY: plain Win32 calls.
    unsafe {
        Rect {
            x: 0,
            y: 0,
            w: GetSystemMetrics(SM_CXSCREEN) as u32,
            h: GetSystemMetrics(SM_CYSCREEN) as u32,
        }
    }
}

/// Desktop size in pixels: the virtual screen spanning all monitors, this PC's screen on
/// the Desk.
pub fn main_display_size() -> (u32, u32) {
    let _ = ensure_dpi_aware(); // see `virtual_screen`
    // Fresh, like `monitors`, so the two always describe the same layout.
    let Rect { w, h, .. } = read_virtual_screen();
    (w, h)
}

/// Each monitor's rectangle in pixels, relative to the virtual screen (see [`main_display_size`]).
pub fn monitors() -> Vec<Rect> {
    let _ = ensure_dpi_aware(); // see `virtual_screen`
    /// `EnumDisplayMonitors` callback: appends the monitor's bounds to the `Vec<Rect>` in `data`.
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut Vec<Rect>` passed below, alive for the whole call; `r` is valid.
        let (all, r) = unsafe { (&mut *(data as *mut Vec<Rect>), &*r) };
        all.push(Rect {
            x: r.left,
            y: r.top,
            w: (r.right - r.left) as u32,
            h: (r.bottom - r.top) as u32,
        });
        1
    }
    let mut all: Vec<Rect> = Vec::new();
    // SAFETY: the callback only runs during this call and `all` outlives it.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(each),
            &mut all as *mut _ as LPARAM,
        )
    };
    box_relative(&all)
}

/// The system cursor in virtual-screen-relative pixels.
pub(super) fn cursor_local() -> (i32, i32) {
    // The last position GetCursorPos reported; it fails on the secure desktop, and (0, 0) there
    // would read as the virtual-screen corner and could trigger a handoff.
    static LAST: Mutex<POINT> = Mutex::new(POINT { x: 0, y: 0 });
    let mut at = POINT { x: 0, y: 0 };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: writes one POINT.
    if unsafe { GetCursorPos(&mut at) } != 0 {
        *last = at;
    } else {
        at = *last;
    }
    drop(last);
    let Rect { x: ox, y: oy, .. } = virtual_screen();
    (to_local(at.x, ox), to_local(at.y, oy))
}

#[cfg(test)]
mod tests;
