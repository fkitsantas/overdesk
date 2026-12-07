// SPDX-License-Identifier: AGPL-3.0-only
//! OS pixels to logical (DPI-independent) units and back, the one conversion at the platform
//! boundary: the engine, the Desk and the wire only ever see logical units (96 dpi is 1 logical
//! pixel per pixel, as macOS points are). Pure arithmetic, so it is tested on every OS.
//!
//! A [`Map`] is a few [`Piece`]s: a rectangle of OS pixels, the rectangle it takes on the logical
//! plane, and the dpi that relates the two. Windows has one piece per monitor (every monitor has
//! its own scale); X11 has one for the whole desktop (one scale for all of it).

use crate::input::Rect;

/// Most pieces a [`Map`] holds: the cap on monitors a computer announces (`MAX_MONITORS` in the
/// protocol). Fixed, so a map is `Copy` and the pointer path never allocates.
const MAX_PIECES: usize = 16;

/// The dpi that is 100%: one pixel per logical pixel.
const BASE_DPI: i64 = 96;

/// `v * num / den` rounded to the nearest, halves away from zero (`den` is positive).
fn mul_div(v: i64, num: i64, den: i64) -> i64 {
    let n = v * num;
    (2 * n + n.signum() * den) / (2 * den)
}

/// `v` as an `i32`, saturating: hostile or broken coordinates must not wrap.
fn narrow(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A usable dpi: zero or absurd values from a failed query count as 100%.
fn sane(dpi: u32) -> u32 {
    if (24..=2048).contains(&dpi) {
        dpi
    } else {
        BASE_DPI as u32
    }
}

/// One rectangle of OS pixels and where it sits on the logical plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    /// In OS pixels, global.
    phys: Rect,
    /// In logical units, relative to the desktop's logical corner.
    logical: Rect,
    /// Pixels per 96 logical pixels.
    dpi: u32,
}

impl Piece {
    /// A piece of `phys` at `dpi`, its logical rectangle at `(lx, ly)`.
    fn new(mut phys: Rect, dpi: u32, (lx, ly): (i32, i32)) -> Self {
        let dpi = sane(dpi);
        // An empty monitor would make `physical_point`'s clamp panic (min > max).
        (phys.w, phys.h) = (phys.w.max(1), phys.h.max(1));
        let size = |v: u32| mul_div(i64::from(v), BASE_DPI, i64::from(dpi)).clamp(1, i64::from(u32::MAX)) as u32;
        Self {
            phys,
            logical: Rect {
                x: lx,
                y: ly,
                w: size(phys.w),
                h: size(phys.h),
            },
            dpi,
        }
    }

    /// Pixel coordinate `v` (on an axis whose piece starts at `from`) as logical, from `to`; not clamped.
    fn forward(&self, v: i32, from: i32, to: i32) -> i32 {
        to.saturating_add(narrow(mul_div(
            i64::from(v) - i64::from(from),
            BASE_DPI,
            i64::from(self.dpi),
        )))
    }

    /// The inverse of [`Piece::forward`].
    fn back(&self, v: i32, from: i32, to: i32) -> i32 {
        to.saturating_add(narrow(mul_div(
            i64::from(v) - i64::from(from),
            i64::from(self.dpi),
            BASE_DPI,
        )))
    }
}

/// The whole conversion for one desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Map {
    /// The first `n` are in use.
    pieces: [Piece; MAX_PIECES],
    /// How many pieces are in use.
    n: usize,
}

/// The desktop's scale on X11 as a dpi, from the `Xft.dpi` resource in the root window's
/// `RESOURCE_MANAGER` text (`resources`, what `xrdb` loads); the last assignment wins, as in
/// `xrdb`. At least 96 and `None` when there is none or it is no number. One scale for every
/// monitor, like the toolkits: GTK and Qt take `Xft/DPI` from XSETTINGS (Qt falls back to this
/// resource) and Qt 6 keeps the quotient `dpi / 96` fractional, so 125% or 150% stays so here. The
/// desktops (GNOME, KDE, Xfce) write both; this reads the resource, as XSETTINGS needs a selection
/// owner and a parser. The toolkit behaviour is from memory of their docs, not re-checked against
/// source; RandR has no per-output scale to read.
#[cfg(any(free_unix, test))]
pub(crate) fn xft_dpi(resources: &[u8]) -> Option<u32> {
    // Per line: the property is Latin-1 text, so one odd byte in a comment must not hide the dpi.
    let value = resources
        .rsplit(|&b| b == b'\n')
        .find_map(|line| std::str::from_utf8(line).ok()?.trim().strip_prefix("Xft.dpi:"))?;
    let dpi: f64 = value.trim().parse().ok()?;
    (dpi.is_finite() && dpi > 0.0).then(|| dpi.round().clamp(96.0, 2048.0) as u32)
}

/// How far `v` is outside the span of `size` from `lo` (zero inside), squared by the caller.
fn gap(v: i32, lo: i32, size: u32) -> i64 {
    (i64::from(lo) - i64::from(v))
        .max(i64::from(v) - (i64::from(lo) + i64::from(size) - 1))
        .max(0)
}

impl Map {
    /// No pieces: every point and motion passes through unchanged (nothing is known about the screens).
    pub(crate) fn empty() -> Self {
        let none = Piece::new(Rect::whole(1, 1), 96, (0, 0));
        Self {
            pieces: [none; MAX_PIECES],
            n: 0,
        }
    }

    /// The pieces in use.
    fn all(&self) -> &[Piece] {
        &self.pieces[..self.n]
    }

    /// One scale for the whole desktop `phys` (X11): its logical rectangle starts at the corner.
    #[cfg(any(free_unix, test))]
    pub(crate) fn single(phys: Rect, dpi: u32) -> Self {
        let mut m = Self::empty();
        m.pieces[0] = Piece::new(phys, dpi, (0, 0));
        m.n = 1;
        m
    }

    /// One scale per monitor (Windows), `monitors` being each one's OS-pixel rectangle and dpi.
    /// The primary monitor (the one at the OS origin) keeps its place; each monitor that adjoins
    /// a placed one is put flush against it, so shared edges stay shared whatever the scales,
    /// and slides along that edge by the physical offset in the placed monitor's scale; of
    /// several placed neighbours it takes the first that leaves it overlapping nothing. Like
    /// Windows' own arrangement view, which draws monitors at their scaled size. Limits: a
    /// monitor beside two differently scaled ones can sit a few pixels off the seam of the other
    /// (the logical plane cannot match every physical edge), and a monitor that touches no other
    /// (Windows does not allow it) goes by its scaled offset from the primary and may overlap one.
    /// At most 16 monitors count.
    #[cfg(any(windows, test))]
    pub(crate) fn tiled(monitors: &[(Rect, u32)]) -> Self {
        let mut m = Self::empty();
        m.n = monitors.len().min(MAX_PIECES);
        for (slot, &(r, dpi)) in m.pieces.iter_mut().zip(monitors) {
            *slot = Piece::new(r, dpi, (0, 0));
        }
        if m.n == 0 {
            return m;
        }
        let first = m.all().iter().position(|p| (p.phys.x, p.phys.y) == (0, 0)).unwrap_or(0);
        let mut placed = [false; MAX_PIECES];
        let mut order = [first; MAX_PIECES];
        placed[first] = true;
        let at = |v: i32, dpi: u32| narrow(mul_div(i64::from(v), BASE_DPI, i64::from(dpi)));
        let p = m.pieces[first];
        (m.pieces[first].logical.x, m.pieces[first].logical.y) = (at(p.phys.x, p.dpi), at(p.phys.y, p.dpi));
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
                            ..m.pieces[b].logical
                        };
                        let free = !order[..done].iter().any(|&o| m.pieces[o].logical.overlaps(&at));
                        (free || !strict).then_some((b, (x, y)))
                    })
                })
            };
            let (b, origin) = find(true).or_else(|| find(false)).unwrap_or_else(|| {
                let b = (0..m.n).find(|&b| !placed[b]).unwrap_or(0);
                (b, scaled_offset(&m.pieces[first], &m.pieces[b]))
            });
            m.pieces[b].logical.x = origin.0;
            m.pieces[b].logical.y = origin.1;
            placed[b] = true;
            order[done] = b;
        }
        // Back to a corner at 0,0: every coordinate the engine sees is relative to the desktop box.
        let (ox, oy) = m.all().iter().fold((i32::MAX, i32::MAX), |(x, y), p| {
            (x.min(p.logical.x), y.min(p.logical.y))
        });
        for p in &mut m.pieces[..m.n] {
            p.logical.x = p.logical.x.saturating_sub(ox);
            p.logical.y = p.logical.y.saturating_sub(oy);
        }
        m
    }

    /// Each piece's logical rectangle: the monitors, on Windows.
    #[cfg(any(windows, test))]
    pub(crate) fn rects(&self) -> impl Iterator<Item = Rect> + '_ {
        self.all().iter().map(|p| p.logical)
    }

    /// Width and height of the logical desktop box, which starts at 0,0.
    #[cfg(any(windows, free_unix, test))]
    pub(crate) fn size(&self) -> (u32, u32) {
        let right = self.all().iter().map(|p| p.logical.right()).max().unwrap_or(0);
        let bottom = self.all().iter().map(|p| p.logical.bottom()).max().unwrap_or(0);
        (
            right.clamp(0, i64::from(u32::MAX)) as u32,
            bottom.clamp(0, i64::from(u32::MAX)) as u32,
        )
    }

    /// The piece nearest `at` by its `region`; the one holding it when there is one.
    fn nearest(&self, region: fn(&Piece) -> Rect, (x, y): (i32, i32)) -> Option<&Piece> {
        self.all().iter().min_by_key(|p| {
            let r = region(p);
            let (gx, gy) = (gap(x, r.x, r.w), gap(y, r.y, r.h));
            gx.saturating_mul(gx).saturating_add(gy.saturating_mul(gy))
        })
    }

    /// An OS-pixel point as logical, by the piece that holds it (the nearest one when none does).
    /// With no pieces the point is returned as it is.
    pub(crate) fn logical_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let Some(p) = self.nearest(|p| p.phys, (x, y)) else {
            return (x, y);
        };
        let (l, ph) = (p.logical, p.phys);
        (
            p.forward(x, ph.x, l.x).clamp(l.x, narrow(l.right() - 1)),
            p.forward(y, ph.y, l.y).clamp(l.y, narrow(l.bottom() - 1)),
        )
    }

    /// A logical point as OS pixels, by the piece that holds it (the nearest one when none does). The
    /// last unit of a piece is its last pixel, not the first of the pixels it covers: some things
    /// react only on the outermost pixel of a screen.
    ///
    /// shortcut: on X11 the one piece is the whole desktop, so this holds at the desktop's outer edges
    /// only, not at a monitor's edge inside it.
    pub(crate) fn physical_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let Some(p) = self.nearest(|p| p.logical, (x, y)) else {
            return (x, y);
        };
        let (l, ph) = (p.logical, p.phys);
        (
            if i64::from(x) >= l.right() - 1 {
                narrow(ph.right() - 1)
            } else {
                p.back(x, l.x, ph.x).clamp(ph.x, narrow(ph.right() - 1))
            },
            if i64::from(y) >= l.bottom() - 1 {
                narrow(ph.bottom() - 1)
            } else {
                p.back(y, l.y, ph.y).clamp(ph.y, narrow(ph.bottom() - 1))
            },
        )
    }

    /// An OS-pixel rectangle as a logical one, edge by edge so rectangles that share an edge
    /// still do (X11 monitors). Taken by the piece at its corner.
    #[cfg(any(free_unix, test))]
    pub(crate) fn rect(&self, r: Rect) -> Rect {
        let Some(p) = self.nearest(|p| p.phys, (r.x, r.y)) else {
            return r;
        };
        let (l, ph) = (p.logical, p.phys);
        let edge = |v: i64, from: i32, to: i32| p.forward(narrow(v), from, to);
        let (x, y) = (edge(i64::from(r.x), ph.x, l.x), edge(i64::from(r.y), ph.y, l.y));
        let (right, bottom) = (edge(r.right(), ph.x, l.x), edge(r.bottom(), ph.y, l.y));
        let span = |lo: i32, hi: i32| (i64::from(hi) - i64::from(lo)).clamp(1, i64::from(u32::MAX)) as u32;
        Rect {
            x,
            y,
            w: span(x, right),
            h: span(y, bottom),
        }
    }

    /// A motion of `(dx, dy)` OS pixels as logical units (fractional, for a carry), by the scale of
    /// the piece that holds the logical point `at`.
    #[cfg(any(windows, test))]
    pub(crate) fn delta(&self, at: (i32, i32), dx: i32, dy: i32) -> (f64, f64) {
        let k = self
            .nearest(|p| p.logical, at)
            .map_or(1.0, |p| f64::from(BASE_DPI as u32) / f64::from(p.dpi));
        (f64::from(dx) * k, f64::from(dy) * k)
    }
}

/// Where the logical corner of `b` goes when its OS-pixel rectangle adjoins the placed `a`: flush
/// across the shared edge, slid along it by their physical offset in `a`'s scale.
#[cfg(any(windows, test))]
fn beside(a: &Piece, b: &Piece) -> Option<(i32, i32)> {
    let (ap, bp, al) = (a.phys, b.phys, a.logical);
    let rows = i64::from(bp.y) < ap.bottom() && i64::from(ap.y) < bp.bottom();
    let cols = i64::from(bp.x) < ap.right() && i64::from(ap.x) < bp.right();
    let (slide_x, slide_y) = scaled_offset(a, b);
    let (left, top) = (i64::from(bp.x), i64::from(bp.y));
    if rows && left == ap.right() {
        Some((narrow(al.right()), slide_y))
    } else if rows && bp.right() == i64::from(ap.x) {
        Some((narrow(i64::from(al.x) - i64::from(b.logical.w)), slide_y))
    } else if cols && top == ap.bottom() {
        Some((slide_x, narrow(al.bottom())))
    } else if cols && bp.bottom() == i64::from(ap.y) {
        Some((slide_x, narrow(i64::from(al.y) - i64::from(b.logical.h))))
    } else {
        None
    }
}

/// `b`'s corner as the placed `a`'s logical corner plus their physical offset in `a`'s scale.
#[cfg(any(windows, test))]
fn scaled_offset(a: &Piece, b: &Piece) -> (i32, i32) {
    let off = |from: i32, to: i32| narrow(mul_div(i64::from(to) - i64::from(from), BASE_DPI, i64::from(a.dpi)));
    (
        a.logical.x.saturating_add(off(a.phys.x, b.phys.x)),
        a.logical.y.saturating_add(off(a.phys.y, b.phys.y)),
    )
}

#[cfg(test)]
mod tests;
