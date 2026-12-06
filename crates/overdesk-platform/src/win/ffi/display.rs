// SPDX-License-Identifier: AGPL-3.0-only
//! The virtual screen and the process's DPI awareness. Everything this adapter reports or accepts
//! (sizes, monitors, cursor positions, motion) is in logical units, as the protocol documents.
//!
//! Design. The process is per-monitor DPI aware (v2), so the OS speaks physical pixels on one
//! virtual screen, but each monitor has its own scale (`GetDpiForMonitor`, effective dpi / 96),
//! so physical pixels cannot be divided by one number. [`Screens`] keeps a piecewise map instead
//! (see `crate::scale`): each monitor gets a logical rectangle (its size divided by its scale)
//! and the primary stays at the origin; a monitor that adjoins a placed one is put flush against
//! it, slid along the edge by the physical offset in the placed monitor's scale, as Windows'
//! arrangement view draws monitors at their scaled size. A point is converted by the monitor
//! that holds it (the nearest one in a hole); motion is scaled by the monitor the cursor is on.
//! The logical desktop box starts at 0,0, so coordinates are box-relative as before. The
//! conversion happens here, at the boundary: capture reports logical, injection takes logical.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

use windows_sys::Win32::Foundation::{LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows_sys::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows_sys::core::BOOL;

use crate::input::{Rect, Stamped, Warning};
use crate::scale::Map;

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
        let set = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } != 0;
        // A refusal is only a problem when the awareness is something else: a manifest that already
        // chose per-monitor v2 makes the call fail with access denied, and that is the wanted state.
        // SAFETY: plain Win32 queries with no pointers.
        let already = || unsafe {
            AreDpiAwarenessContextsEqual(
                GetThreadDpiAwarenessContext(),
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            ) != 0
        };
        if !set && !already() {
            REFUSED.store(true, Ordering::Release);
        }
    });
    REFUSED.load(Ordering::Acquire).then_some(Warning::DpiAwarenessRefused)
}

/// How long a [`screens`] reading is trusted. Message-only windows get no
/// `WM_DISPLAYCHANGE` broadcast, so this bounds how long a hot-plug or a scale change can go unnoticed.
const SCREENS_TTL: Duration = Duration::from_secs(1);

/// The desktop as the OS and as the engine see it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Screens {
    /// The virtual screen (bounding box of all monitors) in global pixels; its origin is
    /// negative when a monitor sits left of or above the primary one.
    pub(super) virt: Rect,
    /// Pixels to logical units and back.
    pub(super) map: Map,
}

/// The last [`screens`] reading.
static SCREENS: Mutex<Stamped<Screens>> = Mutex::new(Stamped::new());

/// The desktop, cached for [`SCREENS_TTL`] so the motion path does not ask the OS a dozen
/// questions per event (and never allocates) while hot-plug is still picked up.
pub(super) fn screens() -> Screens {
    let _ = ensure_dpi_aware(); // a refusal is reported to every caller; startup surfaces it
    Stamped::cached(&SCREENS, SCREENS_TTL, read_screens)
}

/// The virtual screen in global pixels (see [`Screens::virt`]).
pub(super) fn virtual_screen() -> Rect {
    screens().virt
}

/// An uncached [`screens`] reading.
fn read_screens() -> Screens {
    // SAFETY: plain Win32 calls.
    let virt = unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32,
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32,
        }
    };
    /// What `EnumDisplayMonitors` finds: up to [`MAX`] monitors with their dpi, no allocation.
    struct Found {
        /// How many are filled in.
        n: usize,
        /// Each monitor's rectangle in pixels and effective dpi.
        list: [(Rect, u32); MAX],
    }
    /// Most monitors that count (the protocol's limit).
    const MAX: usize = 16;
    /// `EnumDisplayMonitors` callback: appends the monitor to the `Found` in `data`.
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut Found` passed below, alive for the whole call; `r` is valid.
        let (found, r) = unsafe { (&mut *(data as *mut Found), &*r) };
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        // SAFETY: two valid out-pointers; on failure they stay 0, which `Map` takes as 100%.
        unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        if found.n < MAX {
            let rect = Rect {
                x: r.left,
                y: r.top,
                w: (r.right - r.left) as u32,
                h: (r.bottom - r.top) as u32,
            };
            found.list[found.n] = (rect, dpi_x);
            found.n += 1;
        }
        1
    }
    let mut found = Found {
        n: 0,
        list: [(virt, 96); MAX],
    };
    // SAFETY: the callback only runs during this call and `found` outlives it.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(each),
            &mut found as *mut _ as LPARAM,
        )
    };
    // Nothing listed: the virtual screen as one monitor at 100%.
    let map = Map::tiled(&found.list[..found.n.max(1)]);
    Screens { virt, map }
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

/// Desktop size in logical units: the box around all monitors, this PC's screen on the Desk.
pub fn main_display_size() -> (u32, u32) {
    let _ = ensure_dpi_aware(); // see `screens`
    // Fresh, like `monitors`, so the two always describe the same layout.
    read_screens().map.size()
}

/// Each monitor's rectangle in logical units, relative to the desktop box (see [`main_display_size`]).
pub fn monitors() -> Vec<Rect> {
    let _ = ensure_dpi_aware(); // see `screens`
    read_screens().map.rects().collect()
}

/// The system cursor in global pixels.
pub(super) fn cursor_pixels() -> (i32, i32) {
    // The last position GetCursorPos reported; it fails on the secure desktop, and (0, 0) there
    // would read as a corner of the screen and could trigger a handoff.
    static LAST: Mutex<POINT> = Mutex::new(POINT { x: 0, y: 0 });
    let mut at = POINT { x: 0, y: 0 };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: writes one POINT.
    if unsafe { GetCursorPos(&mut at) } != 0 {
        *last = at;
    } else {
        at = *last;
    }
    (at.x, at.y)
}

/// The system cursor in logical, desktop-box-relative units.
pub(super) fn cursor_local() -> (i32, i32) {
    screens().map.logical_point(cursor_pixels())
}

#[cfg(test)]
mod tests;
