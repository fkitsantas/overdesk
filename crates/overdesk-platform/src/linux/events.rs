// SPDX-License-Identifier: AGPL-3.0-only
//! Pure X11 input semantics.

use overdesk_proto::{Button, Rect};

use crate::input::UNITS_PER_NOTCH;

/// Pointer buttons and their X11 button numbers (1 left, 2 middle, 3 right; 4-7 are the wheel).
const X_BUTTONS: [(Button, u8); 5] = [
    (Button::Left, 1),
    (Button::Middle, 2),
    (Button::Right, 3),
    (Button::Back, 8),
    (Button::Forward, 9),
];

/// X11 button number for `button`.
pub fn x_button(button: Button) -> u8 {
    X_BUTTONS.iter().find(|e| e.0 == button).map_or(1, |e| e.1)
}

/// The Overdesk button for X11 button number `n`, or `None` for the wheel (4-7) and
/// anything else.
pub fn button_from_x(n: u32) -> Option<Button> {
    X_BUTTONS.iter().find(|e| u32::from(e.1) == n).map(|e| e.0)
}

/// What button number `n` of a device means under the server's pointer `map` (`xmodmap -e "pointer =
/// 3 2 1"`): raw events carry the number before the map. 0 is a button the user switched off; a
/// number past the map stays as it is.
pub fn mapped_button(map: &[u8], n: u32) -> u32 {
    let i = usize::try_from(n).ok().and_then(|n| n.checked_sub(1));
    i.and_then(|i| map.get(i)).map_or(n, |&m| u32::from(m))
}

/// The number to press so that the server's pointer `map` makes it `n`: the inverse of
/// [`mapped_button`], for XTest, whose buttons go through the map. `n` itself when nothing maps to it.
pub fn unmapped_button(map: &[u8], n: u8) -> u8 {
    (1..=u8::MAX).zip(map).find(|e| *e.1 == n).map_or(n, |e| e.0)
}

/// A wheel button press (4 up, 5 down, 6 left, 7 right) as `(dx, dy)` in 1/120 clicks,
/// positive right and up like `Captured::Scroll`.
pub fn wheel_from_x(n: u32) -> Option<(i32, i32)> {
    Some(match n {
        4 => (0, UNITS_PER_NOTCH),
        5 => (0, -UNITS_PER_NOTCH),
        6 => (-UNITS_PER_NOTCH, 0),
        7 => (UNITS_PER_NOTCH, 0),
        _ => return None,
    })
}

/// Joins monitors that overlap into the box around them, until none do. RandR lists one monitor per
/// active CRTC, so mirrored screens come as two in the same place, and a desk with overlapping
/// monitors is refused.
pub fn merge_overlapping(mut monitors: Vec<Rect>) -> Vec<Rect> {
    let mut i = 0;
    while i < monitors.len() {
        let a = monitors[i];
        if let Some(j) = (i + 1..monitors.len()).find(|&j| a.overlaps(&monitors[j])) {
            let b = monitors.remove(j);
            monitors[i] = Rect::bounding(&[a, b]).unwrap_or(a);
            // The larger box can reach a monitor already passed: look at all of them again.
            i = 0;
        } else {
            i += 1;
        }
    }
    monitors
}

#[cfg(test)]
mod tests;
