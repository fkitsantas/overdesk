// SPDX-License-Identifier: AGPL-3.0-only
//! OS units to native pixels and back, the one conversion at the platform boundary: the engine,
//! the Desk and the wire only ever see each monitor's own pixels, the sizes the OS's display
//! settings show (a 1920 x 1080 laptop at 125% is 1920 x 1080 on the Desk, a Retina display its
//! backing pixels). Pure arithmetic, so it is tested on every OS.
//!
//! A [`Map`] is a few [`Piece`]s: a rectangle in the OS's units, the rectangle it takes on the
//! Desk's pixel plane, and the [`Scale`] that relates the two. Windows (per-monitor DPI aware)
//! and X11 already speak pixels, so their scale is one and the map only puts the desktop's corner
//! at 0,0 and keeps points on a monitor; macOS speaks points, and each display has its own backing
//! scale, so it has one piece per display.

use crate::input::Rect;

/// Most pieces a [`Map`] holds: the cap on monitors a computer announces (`MAX_MONITORS` in the
/// protocol). Fixed, so a map is `Copy` and the pointer path never allocates.
const MAX_PIECES: usize = 16;

/// Pixels per OS unit as `(pixels, units)`: `(1, 1)` where the OS speaks pixels, a display mode's
/// pixel width and point width on macOS. A ratio of two integers keeps 2x exact.
pub(crate) type Scale = (u32, u32);

/// A usable scale: a zero or absurd one from a failed query counts as one pixel per unit.
fn sane((px, units): Scale) -> f64 {
    let k = f64::from(px) / f64::from(units);
    if (0.125..=8.0).contains(&k) { k } else { 1.0 }
}

/// `v` as an `i32`, rounded to the nearest (halves away from zero) and saturating: hostile or
/// broken coordinates must not wrap.
fn round(v: f64) -> i32 {
    v.round() as i32
}

/// The last unit of the span `(start, len)`.
fn last((start, len): (i32, u32)) -> f64 {
    f64::from(start) + f64::from(len) - 1.0
}

/// `v` on an axis whose span `from` maps to the span `to` at `k` target units per source unit,
/// kept inside `to`. The last unit of `from` is the last of `to`, not the first of the units it
/// covers: some things react only on the outermost pixel of a screen.
fn axis(v: f64, from: (i32, u32), to: (i32, u32), k: f64) -> f64 {
    if v >= last(from) {
        return last(to);
    }
    (f64::from(to.0) + (v - f64::from(from.0)) * k).clamp(f64::from(to.0), last(to))
}

/// One rectangle in OS units and where it sits on the Desk's pixel plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    /// In OS units (pixels; points on macOS), global.
    os: Rect,
    /// In pixels, relative to the desktop's corner.
    desk: Rect,
    /// Pixels per OS unit, from a [`Scale`].
    k: f64,
}

impl Piece {
    /// A piece of `os` at `scale`, its pixel rectangle at `(x, y)`.
    fn new(mut os: Rect, scale: Scale, (x, y): (i32, i32)) -> Self {
        let k = sane(scale);
        // An empty monitor would leave a span with no last unit.
        (os.w, os.h) = (os.w.max(1), os.h.max(1));
        let size = |v: u32| (f64::from(v) * k).round().clamp(1.0, f64::from(u32::MAX)) as u32;
        Self {
            os,
            desk: Rect {
                x,
                y,
                w: size(os.w),
                h: size(os.h),
            },
            k,
        }
    }

    /// An OS point as pixels by this piece, kept on it.
    fn desk_of(self, (x, y): (f64, f64)) -> (f64, f64) {
        let (o, d) = (self.os, self.desk);
        (
            axis(x, (o.x, o.w), (d.x, d.w), self.k),
            axis(y, (o.y, o.h), (d.y, d.h), self.k),
        )
    }

    /// The inverse of [`Piece::desk_of`].
    fn os_of(self, (x, y): (f64, f64)) -> (f64, f64) {
        let (o, d) = (self.os, self.desk);
        (
            axis(x, (d.x, d.w), (o.x, o.w), 1.0 / self.k),
            axis(y, (d.y, d.h), (o.y, o.h), 1.0 / self.k),
        )
    }
}

/// The whole conversion for one desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Map {
    /// The first `n` are in use.
    pieces: [Piece; MAX_PIECES],
    /// How many pieces are in use.
    n: usize,
}

/// How far `v` is outside the span of `size` units from `lo` (zero inside), squared by the caller.
/// A unit covers its fraction too: 1511.6 is on a display whose last point is 1511.
fn gap(v: f64, lo: i32, size: u32) -> f64 {
    (f64::from(lo) - v).max(v.floor() - last((lo, size))).max(0.0)
}

impl Map {
    /// No pieces: every point passes through unchanged (nothing is known about the screens).
    pub(crate) fn empty() -> Self {
        let none = Piece::new(Rect::whole(1, 1), (1, 1), (0, 0));
        Self {
            pieces: [none; MAX_PIECES],
            n: 0,
        }
    }

    /// The pieces in use.
    fn all(&self) -> &[Piece] {
        &self.pieces[..self.n]
    }

    /// The whole desktop `os` as one piece of pixels (X11): its corner goes to 0,0.
    #[cfg(any(free_unix, test))]
    pub(crate) fn single(os: Rect) -> Self {
        let mut m = Self::empty();
        m.pieces[0] = Piece::new(os, (1, 1), (0, 0));
        m.n = 1;
        m
    }

    /// One piece per monitor, `monitors` being each one's rectangle in OS units and its scale
    /// (Windows: pixels, scale one; macOS: points and each display's backing scale). The primary
    /// monitor (the one at the OS origin) keeps its place; each monitor that adjoins a placed one
    /// is put flush against it, so shared edges stay shared whatever the scales, and slides along
    /// that edge by the OS offset in the placed monitor's scale; of several placed neighbours it
    /// takes the first that leaves it overlapping nothing. With one scale everywhere this is the
    /// OS's own arrangement moved to 0,0. Limits with mixed scales: a monitor beside two
    /// differently scaled ones can sit a few pixels off the seam of the other (the pixel plane
    /// cannot match every edge in OS units), and a monitor that touches no other goes by its
    /// scaled offset from the primary and may overlap one. At most 16 monitors count.
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn tiled(monitors: &[(Rect, Scale)]) -> Self {
        let mut m = Self::empty();
        m.n = monitors.len().min(MAX_PIECES);
        for (slot, &(r, scale)) in m.pieces.iter_mut().zip(monitors) {
            *slot = Piece::new(r, scale, (0, 0));
        }
        if m.n == 0 {
            return m;
        }
        let first = m.all().iter().position(|p| (p.os.x, p.os.y) == (0, 0)).unwrap_or(0);
        let mut placed = [false; MAX_PIECES];
        let mut order = [first; MAX_PIECES];
        placed[first] = true;
        let p = m.pieces[first];
        (m.pieces[first].desk.x, m.pieces[first].desk.y) =
            (round(f64::from(p.os.x) * p.k), round(f64::from(p.os.y) * p.k));
        for done in 1..m.n {
            // The first unplaced monitor that adjoins a placed one at a spot nothing else holds, else
            // at any spot, else (touching none) by its scaled offset from the primary.
            let find = |strict: bool| {
                (0..m.n).filter(|&b| !placed[b]).find_map(|b| {
                    order[..done].iter().find_map(|&a| {
                        let (x, y) = beside(&m.pieces[a], &m.pieces[b])?;
                        let at = Rect {
                            x,
                            y,
                            ..m.pieces[b].desk
                        };
                        let free = !order[..done].iter().any(|&o| m.pieces[o].desk.overlaps(&at));
                        (free || !strict).then_some((b, (x, y)))
                    })
                })
            };
            let (b, origin) = find(true).or_else(|| find(false)).unwrap_or_else(|| {
                let b = (0..m.n).find(|&b| !placed[b]).unwrap_or(0);
                (b, scaled_offset(&m.pieces[first], &m.pieces[b]))
            });
            (m.pieces[b].desk.x, m.pieces[b].desk.y) = origin;
            placed[b] = true;
            order[done] = b;
        }
        // Back to a corner at 0,0: every coordinate the engine sees is relative to the desktop box.
        let (ox, oy) = m
            .all()
            .iter()
            .fold((i32::MAX, i32::MAX), |(x, y), p| (x.min(p.desk.x), y.min(p.desk.y)));
        for p in &mut m.pieces[..m.n] {
            p.desk.x = p.desk.x.saturating_sub(ox);
            p.desk.y = p.desk.y.saturating_sub(oy);
        }
        m
    }

    /// Each piece's pixel rectangle: the monitors.
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn rects(&self) -> impl Iterator<Item = Rect> + '_ {
        self.all().iter().map(|p| p.desk)
    }

    /// Width and height of the desktop box in pixels, which starts at 0,0.
    pub(crate) fn size(&self) -> (u32, u32) {
        let right = self.all().iter().map(|p| p.desk.right()).max().unwrap_or(0);
        let bottom = self.all().iter().map(|p| p.desk.bottom()).max().unwrap_or(0);
        (
            right.clamp(0, i64::from(u32::MAX)) as u32,
            bottom.clamp(0, i64::from(u32::MAX)) as u32,
        )
    }

    /// The piece nearest `at` by its `region`; the one holding it when there is one.
    fn nearest(&self, region: fn(&Piece) -> Rect, (x, y): (f64, f64)) -> Option<&Piece> {
        self.all().iter().min_by(|a, b| {
            let d = |p: &Piece| {
                let r = region(p);
                let (gx, gy) = (gap(x, r.x, r.w), gap(y, r.y, r.h));
                gx * gx + gy * gy
            };
            d(a).total_cmp(&d(b))
        })
    }

    /// A point in OS units as pixels, by the piece that holds it (the nearest one when none does).
    /// With no pieces the point is returned as it is.
    pub(crate) fn desk_of(&self, at: (f64, f64)) -> (f64, f64) {
        self.nearest(|p| p.os, at).map_or(at, |p| p.desk_of(at))
    }

    /// A pixel point as OS units, by the piece that holds it (the nearest one when none does).
    /// With no pieces the point is returned as it is.
    ///
    /// shortcut: on X11 the one piece is the whole desktop, so a point is kept on the desktop, not
    /// on a monitor inside it; the X server keeps the cursor on a monitor anyway.
    pub(crate) fn os_of(&self, at: (f64, f64)) -> (f64, f64) {
        self.nearest(|p| p.desk, at).map_or(at, |p| p.os_of(at))
    }

    /// [`Map::desk_of`] for whole OS pixels.
    #[cfg(any(windows, free_unix, test))]
    pub(crate) fn desk_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let (x, y) = self.desk_of((f64::from(x), f64::from(y)));
        (round(x), round(y))
    }

    /// [`Map::os_of`] for whole pixels.
    #[cfg(any(windows, free_unix, test))]
    pub(crate) fn os_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let (x, y) = self.os_of((f64::from(x), f64::from(y)));
        (round(x), round(y))
    }

    /// Pixels per OS unit at the OS point `at`: the scale of the display it is on (the nearest one
    /// when none holds it), one with no pieces. A motion in OS units times this is the same motion
    /// in pixels, as the cursor makes it on that display.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn scale_at(&self, at: (f64, f64)) -> f64 {
        self.nearest(|p| p.os, at).map_or(1.0, |p| p.k)
    }
}

/// Where the pixel corner of `b` goes when its OS rectangle adjoins the placed `a`: flush across
/// the shared edge, slid along it by their OS offset in `a`'s scale.
#[cfg(any(windows, target_os = "macos", test))]
fn beside(a: &Piece, b: &Piece) -> Option<(i32, i32)> {
    let (ap, bp, al) = (a.os, b.os, a.desk);
    let rows = i64::from(bp.y) < ap.bottom() && i64::from(ap.y) < bp.bottom();
    let cols = i64::from(bp.x) < ap.right() && i64::from(ap.x) < bp.right();
    let (slide_x, slide_y) = scaled_offset(a, b);
    let narrow = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let (left, top) = (i64::from(bp.x), i64::from(bp.y));
    if rows && left == ap.right() {
        Some((narrow(al.right()), slide_y))
    } else if rows && bp.right() == i64::from(ap.x) {
        Some((narrow(i64::from(al.x) - i64::from(b.desk.w)), slide_y))
    } else if cols && top == ap.bottom() {
        Some((slide_x, narrow(al.bottom())))
    } else if cols && bp.bottom() == i64::from(ap.y) {
        Some((slide_x, narrow(i64::from(al.y) - i64::from(b.desk.h))))
    } else {
        None
    }
}

/// `b`'s corner as the placed `a`'s pixel corner plus their OS offset in `a`'s scale.
#[cfg(any(windows, target_os = "macos", test))]
fn scaled_offset(a: &Piece, b: &Piece) -> (i32, i32) {
    let off = |from: i32, to: i32| round((f64::from(to) - f64::from(from)) * a.k);
    (
        a.desk.x.saturating_add(off(a.os.x, b.os.x)),
        a.desk.y.saturating_add(off(a.os.y, b.os.y)),
    )
}

#[cfg(test)]
mod tests;
