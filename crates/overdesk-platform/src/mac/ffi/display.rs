// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's displays, cached briefly. macOS speaks points; the Desk speaks each display's own
//! pixels, as System Settings' arrangement shows them. A display's backing scale (its mode's pixel
//! width per point width: 2 on Retina, 1 on a display at its native resolution) converts between
//! the two, so a 1512 x 982 point Retina display is 3024 x 1964 on the Desk. Every capture and
//! injection coordinate goes through the one [`map`] (see `crate::scale`), display by display.

use std::sync::Mutex;
use std::time::Duration;

use objc2_core_graphics::{CGDirectDisplayID, CGDisplayMode};

use crate::input::{Rect, Stamped};
use crate::scale::{Map, Scale};

/// How long a [`map`] reading is trusted. Nothing here is told of a display change, so this
/// bounds how long a hot-plug or a resolution change can go unnoticed.
const BOUNDS_TTL: Duration = Duration::from_secs(1);

/// The last [`map`] reading.
static MAP: Mutex<Stamped<Map>> = Mutex::new(Stamped::new());

/// Points (global: main display at 0,0, y down, origins may be negative) to desktop-box pixels
/// and back, per display. Cached for [`BOUNDS_TTL`] so the motion path does not query
/// CoreGraphics per event.
pub(super) fn map() -> Map {
    Stamped::cached(&MAP, BOUNDS_TTL, read_map)
}

/// One display's bounds in global points and its backing scale; one pixel per point when macOS
/// gives no mode.
fn display(id: CGDirectDisplayID) -> (Rect, Scale) {
    let r = objc2_core_graphics::CGDisplayBounds(id);
    let rect = Rect {
        x: r.origin.x as i32,
        y: r.origin.y as i32,
        w: r.size.width as u32,
        h: r.size.height as u32,
    };
    let mode = objc2_core_graphics::CGDisplayCopyDisplayMode(id);
    let mode = mode.as_deref();
    // Both widths from the mode, so a rotated display (whose bounds are turned) keeps its scale.
    let scale = (
        CGDisplayMode::pixel_width(mode) as u32,
        CGDisplayMode::width(mode) as u32,
    );
    (rect, scale)
}

/// Every active display (the main one when CoreGraphics lists none), as a [`Map`].
fn read_map() -> Map {
    use objc2_core_graphics::CGGetActiveDisplayList;
    const MAX: usize = 32;
    let mut ids: [CGDirectDisplayID; MAX] = [0; MAX];
    let mut n = 0u32;
    // SAFETY: `ids` has room for `MAX` entries and `n` is a valid out-pointer.
    let ok = unsafe { CGGetActiveDisplayList(MAX as u32, ids.as_mut_ptr(), &mut n) }.0 == 0;
    let mut list: Vec<_> = if ok { &ids[..(n as usize).min(MAX)] } else { &[] }
        .iter()
        .map(|&id| display(id))
        .collect();
    if list.is_empty() {
        list.push(display(objc2_core_graphics::CGMainDisplayID()));
    }
    Map::tiled(&list)
}

/// Desktop size in pixels: the box around all displays, this Mac's screen on the Desk.
pub fn main_display_size() -> (u32, u32) {
    // Cached, like `monitors`, so a layout read asks CoreGraphics once and both describe one reading.
    map().size()
}

/// Each display's rectangle in pixels, relative to the desktop box (see [`main_display_size`]).
pub fn monitors() -> Vec<Rect> {
    map().rects().collect()
}

#[cfg(test)]
mod tests;
