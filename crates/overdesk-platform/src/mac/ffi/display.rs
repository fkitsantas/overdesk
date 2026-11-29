// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's displays: the bounding box every capture and injection coordinate is relative
//! to, cached briefly.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::input::{Rect, Stamped, bounding_box, box_relative};

/// How long a [`desktop_bounds`] reading is trusted. Nothing here is told of a display
/// change, so this bounds how long a hot-plug can go unnoticed.
const BOUNDS_TTL: Duration = Duration::from_secs(1);

/// The last [`desktop_bounds`] reading.
static BOUNDS: Mutex<Stamped<Rect>> = Mutex::new(Stamped::new());

/// Bounding box of every active display in global points (main display at 0,0, y down;
/// origins may be negative). Falls back to the main display if the list is unavailable.
/// Cached for [`BOUNDS_TTL`], so the motion path does not query CoreGraphics per event.
pub(super) fn desktop_bounds() -> Rect {
    let now = Instant::now();
    if let Some(r) = BOUNDS.lock().ok().and_then(|c| c.get(now, BOUNDS_TTL)) {
        return r;
    }
    let r = read_desktop_bounds();
    if let Ok(mut c) = BOUNDS.lock() {
        c.set(r, now);
    }
    r
}

/// Queries CoreGraphics for [`desktop_bounds`].
fn read_desktop_bounds() -> Rect {
    let displays = read_displays();
    bounding_box(displays.iter().copied()).unwrap_or_else(main_display_rect)
}

/// The main display's bounds, for when the active list is unavailable.
fn main_display_rect() -> Rect {
    display_rect(objc2_core_graphics::CGMainDisplayID())
}

/// One display's bounds in global points.
fn display_rect(id: objc2_core_graphics::CGDirectDisplayID) -> Rect {
    let r = objc2_core_graphics::CGDisplayBounds(id);
    Rect {
        x: r.origin.x as i32,
        y: r.origin.y as i32,
        w: r.size.width as u32,
        h: r.size.height as u32,
    }
}

/// Every active display's bounds in global points; empty when CoreGraphics reports none.
fn read_displays() -> Vec<Rect> {
    use objc2_core_graphics::{CGDirectDisplayID, CGGetActiveDisplayList};
    const MAX: usize = 32;
    let mut ids: [CGDirectDisplayID; MAX] = [0; MAX];
    let mut n = 0u32;
    // SAFETY: `ids` has room for `MAX` entries and `n` is a valid out-pointer.
    let ok = unsafe { CGGetActiveDisplayList(MAX as u32, ids.as_mut_ptr(), &mut n) }.0 == 0;
    let ids = if ok { &ids[..(n as usize).min(MAX)] } else { &[] };
    ids.iter().map(|&id| display_rect(id)).collect()
}

/// Desktop size in points: the bounding box of all displays, this Mac's screen on the Desk.
pub fn main_display_size() -> (u32, u32) {
    let Rect { w, h, .. } = desktop_bounds();
    (w, h)
}

/// Each display's rectangle in points, relative to the desktop box (see [`main_display_size`]).
pub fn monitors() -> Vec<Rect> {
    box_relative(&read_displays())
}
