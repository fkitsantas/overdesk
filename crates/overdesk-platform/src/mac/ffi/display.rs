// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's displays: the bounding box every capture and injection coordinate is relative
//! to, cached briefly.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::input::{Rect, Stamped, box_relative};

/// How long a [`desktop_bounds`] or [`displays`] reading is trusted. Nothing here is told of a display
/// change, so this bounds how long a hot-plug can go unnoticed.
const BOUNDS_TTL: Duration = Duration::from_secs(1);

/// The last [`desktop_bounds`] reading.
static BOUNDS: Mutex<Stamped<Rect>> = Mutex::new(Stamped::new());

/// The last [`displays`] reading.
static DISPLAYS: Mutex<Stamped<Arc<[Rect]>>> = Mutex::new(Stamped::new());

/// Bounding box of every active display in global points (main display at 0,0, y down;
/// origins may be negative). Falls back to the main display if the list is unavailable.
/// Cached for [`BOUNDS_TTL`], so the motion path does not query CoreGraphics per event.
pub(super) fn desktop_bounds() -> Rect {
    Stamped::cached(&BOUNDS, BOUNDS_TTL, read_desktop_bounds)
}

/// Queries CoreGraphics for [`desktop_bounds`].
fn read_desktop_bounds() -> Rect {
    let displays = read_displays();
    Rect::bounding(&displays).unwrap_or_else(main_display_rect)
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

/// [`read_displays`], cached for [`BOUNDS_TTL`] like [`desktop_bounds`]. Shared, so a cached
/// reading costs no allocation on the motion path.
pub(super) fn displays() -> Arc<[Rect]> {
    Stamped::cached(&DISPLAYS, BOUNDS_TTL, || read_displays().into())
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
    // Fresh, like `monitors`, so the two always describe the same layout.
    let Rect { w, h, .. } = read_desktop_bounds();
    (w, h)
}

/// Each display's rectangle in points, relative to the desktop box (see [`main_display_size`]).
pub fn monitors() -> Vec<Rect> {
    box_relative(&read_displays())
}

#[cfg(test)]
mod tests;
