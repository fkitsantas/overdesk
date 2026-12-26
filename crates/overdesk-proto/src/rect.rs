// SPDX-License-Identifier: AGPL-3.0-only
//! The one rectangle type: monitors, desktop boxes and Desk screens.

use serde::{Deserialize, Serialize};

/// A screen or monitor rectangle in a global desktop plane, always in each monitor's native
/// pixels, the sizes the OS's own display settings show: a 1920 x 1080 laptop at 125% is
/// 1920 x 1080, a Retina display its backing pixels (3024 x 1964 for 1512 x 982 points). The
/// scale setting changes nothing here. Every platform adapter converts at its boundary (macOS
/// from points, display by display), so a rectangle, a cursor position or a motion means the
/// same on every computer; only platform-internal helpers hold OS units. One exception: a scaled
/// Wayland output is in the compositor's logical pixels, as the portals give no scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge in global pixels.
    pub x: i32,
    /// Top edge in global pixels.
    pub y: i32,
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
}

impl Rect {
    /// The `w` x `h` rectangle at the origin: a screen's whole box in its own coordinates.
    pub fn whole(w: u32, h: u32) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    /// Exclusive right edge (`x + w`) in global pixels.
    // i64 so x + w cannot overflow; check_rect guarantees results fit i32.
    pub fn right(&self) -> i64 {
        self.x as i64 + self.w as i64
    }

    /// Exclusive bottom edge (`y + h`) in global pixels.
    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.h as i64
    }

    /// Whether the global point lies inside; right and bottom edges are exclusive.
    pub fn contains(&self, (x, y): (i64, i64)) -> bool {
        (self.x as i64..self.right()).contains(&x) && (self.y as i64..self.bottom()).contains(&y)
    }

    /// Nearest pixel inside the rectangle to the global point; a zero-size rectangle (a wire value
    /// can be one) has no pixel, so the point goes to its top-left corner.
    pub fn clamp(&self, (x, y): (i64, i64)) -> (i64, i64) {
        let (lx, ly) = (self.x as i64, self.y as i64);
        (
            x.clamp(lx, (self.right() - 1).max(lx)),
            y.clamp(ly, (self.bottom() - 1).max(ly)),
        )
    }

    /// Whether the two rectangles share any pixel; rectangles that only touch do not.
    pub fn overlaps(&self, o: &Rect) -> bool {
        (self.x as i64) < o.right()
            && (o.x as i64) < self.right()
            && (self.y as i64) < o.bottom()
            && (o.y as i64) < self.bottom()
    }

    /// Whether `n` lies directly across this rectangle's edge in direction (`sx`, `sy`), one of
    /// (1, 0) right, (-1, 0) left, (0, 1) down, (0, -1) up, and shares part of that edge. Any other
    /// direction, and a corner-only or gapped neighbour, is `false`.
    pub fn adjacent(&self, n: &Rect, sx: i64, sy: i64) -> bool {
        let overlap = |a0: i64, a1: i64, b0: i64, b1: i64| a0 < b1 && b0 < a1;
        match (sx, sy) {
            (1, 0) => n.x as i64 == self.right() && overlap(self.y as i64, self.bottom(), n.y as i64, n.bottom()),
            (-1, 0) => n.right() == self.x as i64 && overlap(self.y as i64, self.bottom(), n.y as i64, n.bottom()),
            (0, 1) => n.y as i64 == self.bottom() && overlap(self.x as i64, self.right(), n.x as i64, n.right()),
            (0, -1) => n.bottom() == self.y as i64 && overlap(self.x as i64, self.right(), n.x as i64, n.right()),
            _ => false,
        }
    }

    /// Whether `n` is [`adjacent`](Self::adjacent) to this rectangle on any of its four sides.
    pub fn touches(&self, n: &Rect) -> bool {
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .into_iter()
            .any(|(sx, sy)| self.adjacent(n, sx, sy))
    }

    /// The smallest rectangle holding all of `rects`, or `None` when there are none. A side too
    /// long for `u32`, which only rectangles past `i32` coordinates can make, is cut to `u32::MAX`.
    pub fn bounding(rects: &[Rect]) -> Option<Rect> {
        let (x, y) = (rects.iter().map(|r| r.x).min()?, rects.iter().map(|r| r.y).min()?);
        let (right, bottom) = (
            rects.iter().map(Rect::right).max()?,
            rects.iter().map(Rect::bottom).max()?,
        );
        let side = |far: i64, near: i32| u32::try_from(far - i64::from(near)).unwrap_or(u32::MAX);
        Some(Rect {
            x,
            y,
            w: side(right, x),
            h: side(bottom, y),
        })
    }
}

#[cfg(test)]
mod tests;
