// SPDX-License-Identifier: AGPL-3.0-only
//! Platform-free Overdesk logic: the layout of this computer's screen and its one peer's,
//! cursor handoff between them, held-key tracking.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
pub mod engine;

pub use overdesk_proto::Rect;
use overdesk_proto::{Desk, Os, PeerId};

/// Why a Desk is not a valid pair of screens: this computer's and its peer's.
#[derive(Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// A screen has zero width or height.
    ZeroSize,
    /// A screen's size or far edge does not fit in `i32` coordinates.
    OutOfRange,
    /// The two screens overlap.
    Overlap,
    /// The Desk is not exactly one screen for this computer and one for its peer.
    NotThisPair,
}

/// A plain sentence for a person.
impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ZeroSize => "a screen has no width or height",
            Self::OutOfRange => "a screen is too large",
            Self::Overlap => "the two screens overlap",
            Self::NotThisPair => "the layout is not this computer and the other one",
        })
    }
}

impl std::error::Error for LayoutError {}

/// The screens of `desk` as `(this computer's, the peer's)`, in Desk coordinates.
///
/// # Errors
/// [`LayoutError::NotThisPair`] unless `desk` has exactly one screen for `me` and one for `peer`.
pub fn desk_pair(desk: &Desk, me: PeerId, peer: PeerId) -> Result<(Rect, Rect), LayoutError> {
    match desk.screens.as_slice() {
        [a, b] if a.peer == me && b.peer == peer => Ok((a.into(), b.into())),
        [a, b] if b.peer == me && a.peer == peer => Ok((b.into(), a.into())),
        _ => Err(LayoutError::NotThisPair),
    }
}

/// Whether `r` can be a screen: it has a size, no side beyond [`overdesk_proto::MAX_SCREEN_SIDE`], and
/// its far edges fit `i32`, which keeps every global and local coordinate within `i32`.
///
/// # Errors
/// [`LayoutError::ZeroSize`] or [`LayoutError::OutOfRange`].
pub fn check_rect(r: &Rect) -> Result<(), LayoutError> {
    let max = overdesk_proto::MAX_SCREEN_SIDE;
    if r.w == 0 || r.h == 0 {
        Err(LayoutError::ZeroSize)
    } else if r.w > max || r.h > max || r.right() > i64::from(i32::MAX) || r.bottom() > i64::from(i32::MAX) {
        Err(LayoutError::OutOfRange)
    } else {
        Ok(())
    }
}

/// Moves a cursor by (`dx`, `dy`) without letting it change screens: `step` applies a delta and
/// returns the new position, or undoes itself and returns `None` when it would cross. When the
/// whole delta crosses, each axis is tried alone, so a drag along an edge keeps its other
/// component. `None` if nothing could move.
#[doc(hidden)]
pub fn slide<T>(dx: i32, dy: i32, mut step: impl FnMut(i32, i32) -> Option<T>) -> Option<T> {
    step(dx, dy).or_else(|| {
        // `step` moves the cursor as a side effect, so the order is fixed: the vertical move is
        // applied first (always), then the horizontal one on top of it; the later call's result,
        // taken from the cursor after both, is the one returned. A zero axis would only report
        // the unmoved cursor.
        let vertical = if dy != 0 { step(0, dy) } else { None };
        let horizontal = if dx != 0 { step(dx, 0) } else { None };
        horizontal.or(vertical)
    })
}

/// Whether the screen `n` lies directly across `cur`'s edge in direction (`sx`, `sy`), sharing part of it.
pub fn touches(cur: &Rect, n: &Rect, sx: i64, sy: i64) -> bool {
    let overlap = |a0: i64, a1: i64, b0: i64, b1: i64| a0 < b1 && b0 < a1;
    match (sx, sy) {
        (1, 0) => n.x as i64 == cur.right() && overlap(cur.y as i64, cur.bottom(), n.y as i64, n.bottom()),
        (-1, 0) => n.right() == cur.x as i64 && overlap(cur.y as i64, cur.bottom(), n.y as i64, n.bottom()),
        (0, 1) => n.y as i64 == cur.bottom() && overlap(cur.x as i64, cur.right(), n.x as i64, n.right()),
        (0, -1) => n.bottom() == cur.y as i64 && overlap(cur.x as i64, cur.right(), n.x as i64, n.right()),
        _ => false,
    }
}

/// Where a straight exit from `cur` lands on the screen `n` across the edge: the position
/// along the shared edge is mapped proportionally, so screens of different sizes have no
/// dead zones. `edge` is the clamped exit point, `target` the unclamped one, (`sx`, `sy`)
/// the exit direction (exactly one of them non-zero).
#[doc(hidden)]
pub fn edge_landing(cur: &Rect, n: &Rect, edge: (i64, i64), target: (i64, i64), (sx, _): (i64, i64)) -> (i64, i64) {
    if sx != 0 {
        let y = n.y as i64 + (edge.1 - cur.y as i64) * n.h as i64 / cur.h as i64;
        (target.0.clamp(n.x as i64, n.right() - 1), y)
    } else {
        let x = n.x as i64 + (edge.0 - cur.x as i64) * n.w as i64 / cur.w as i64;
        (x, target.1.clamp(n.y as i64, n.bottom() - 1))
    }
}

/// A device's screen is its bounding box on the Desk, but its monitors may cover only part
/// of it (an L-shaped layout: a laptop beside a taller display leaves a hole). `monitors`
/// are the real rectangles, local to the box. These two functions are the whole hole rule.
///
/// The nearest pixel of any monitor to `(x, y)`: the point itself when it is on a monitor.
/// Where the cursor enters from a peer is a point of the box, which may fall in a hole the
/// OS would clamp somewhere arbitrary. `(x, y)` is returned unchanged without monitors (unlike
/// [`exit_push`], which then takes the whole box: an engine always passes at least the box).
pub fn snap_to_monitors(monitors: &[Rect], x: i32, y: i32) -> (i32, i32) {
    let p = (i64::from(x), i64::from(y));
    if monitors.iter().any(|m| m.contains(p)) {
        return (x, y);
    }
    monitors
        .iter()
        .filter(|m| m.w > 0 && m.h > 0)
        .map(|m| m.clamp(p))
        // u128 of abs_diff: coordinates near i32::MIN/MAX would overflow i64 squares.
        .min_by_key(|q| u128::from(q.0.abs_diff(p.0)).pow(2) + u128::from(q.1.abs_diff(p.1)).pow(2))
        .map_or((x, y), |q| (q.0 as i32, q.1 as i32))
}

/// How far a local cursor at `pos` pushed by `delta` leaves the `size` box, as the delta
/// to feed `Switcher::move_by`, per axis (0 = stays).
///
/// Rule: moving off the visible edge of the monitor under the cursor, towards the box
/// edge on that side, leaves the screen when no monitor lies ahead in that direction on
/// the cursor's row (or column). The cursor is carried along that line to the box edge,
/// so the position along the other axis is kept and the neighbour is picked as usual.
/// An edge facing a hole therefore counts as the box edge extended; an edge facing
/// another monitor does not. A single monitor equal to the box gives the plain rule:
/// leave when at the box edge and pushing out.
///
/// No monitors (an empty slice) means the box itself is the one monitor.
pub fn exit_push(monitors: &[Rect], size: (u32, u32), pos: (i32, i32), delta: (i32, i32)) -> (i32, i32) {
    let whole = [Rect::whole(size.0, size.1)];
    let monitors = if monitors.is_empty() { &whole[..] } else { monitors };
    let to_i32 = |v: i64| i32::try_from(v).unwrap_or(i32::MAX);
    let along = |horizontal: bool| {
        let (d, extent, a, c) = if horizontal {
            (delta.0, size.0, pos.0, pos.1)
        } else {
            (delta.1, size.1, pos.1, pos.0)
        };
        let (a, c, extent) = (i64::from(a), i64::from(c), i64::from(extent));
        // A monitor's span (lo..hi) along the push and (clo..chi) across it.
        let blocked = monitors.iter().any(|m| {
            let ((lo, hi), (clo, chi)) = if horizontal {
                ((i64::from(m.x), m.right()), (i64::from(m.y), m.bottom()))
            } else {
                ((i64::from(m.y), m.bottom()), (i64::from(m.x), m.right()))
            };
            (clo..chi).contains(&c) && if d > 0 { hi > a + 1 } else { lo < a }
        });
        match d {
            0 => 0,
            _ if blocked => 0,
            // Carry the cursor on to the box edge, then the push itself.
            _ if d > 0 => d.saturating_add(to_i32((extent - 1 - a).max(0))),
            _ => d.saturating_sub(to_i32(a.max(0))),
        }
    };
    (along(true), along(false))
}

/// Result of a relative cursor move. Coordinates are local to the screen that now holds the cursor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Move {
    /// The cursor stayed on its screen, possibly clamped against an edge with no neighbour.
    Within {
        /// New x.
        x: i32,
        /// New y.
        y: i32,
    },
    /// The cursor crossed an edge onto the other screen.
    Switched {
        /// Entry x.
        x: i32,
        /// Entry y.
        y: i32,
    },
}

/// Tracks which of the two screens holds the cursor, driven by relative mouse deltas.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Switcher {
    /// This computer's screen.
    mine: Rect,
    /// The peer's screen.
    theirs: Rect,
    /// Whether the cursor is on the peer's screen.
    on_peer: bool,
    /// Cursor position in global logical coordinates; always inside the screen that holds it.
    pos: (i32, i32),
}

impl Switcher {
    /// Starts at the center of `mine`.
    ///
    /// # Errors
    /// A [`LayoutError`] if a screen has no size or does not fit `i32` coordinates, or they overlap.
    pub fn new(mine: Rect, theirs: Rect) -> Result<Self, LayoutError> {
        check_rect(&mine)?;
        check_rect(&theirs)?;
        if mine.overlaps(&theirs) {
            return Err(LayoutError::Overlap);
        }
        let pos = (mine.x + (mine.w / 2) as i32, mine.y + (mine.h / 2) as i32);
        Ok(Self {
            mine,
            theirs,
            on_peer: false,
            pos,
        })
    }

    /// This computer's screen.
    pub fn mine(&self) -> Rect {
        self.mine
    }

    /// Re-syncs to where the OS says the cursor is (`x`, `y` local to this computer's screen), clamped.
    pub fn set_mine(&mut self, x: i32, y: i32) {
        let r = self.mine;
        let p = r.clamp((r.x as i64 + x as i64, r.y as i64 + y as i64));
        self.on_peer = false;
        self.pos = (p.0 as i32, p.1 as i32);
    }

    /// The cursor position, local to the screen that holds it.
    pub fn local(&self) -> (i32, i32) {
        let r = if self.on_peer { self.theirs } else { self.mine };
        // Saturating: a position in the other screen's coordinates must not overflow.
        (self.pos.0.saturating_sub(r.x), self.pos.1.saturating_sub(r.y))
    }

    /// Moves the cursor by a relative delta in logical pixels. Crossing an edge that
    /// touches the other screen switches to it; an edge with no neighbour clamps the cursor.
    pub fn move_by(&mut self, dx: i32, dy: i32) -> Move {
        let (cur, other) = if self.on_peer {
            (self.theirs, self.mine)
        } else {
            (self.mine, self.theirs)
        };
        let target = (self.pos.0 as i64 + dx as i64, self.pos.1 as i64 + dy as i64);
        if cur.contains(target) {
            return self.settle(target, false);
        }
        let edge = cur.clamp(target);
        // Exit direction per axis: -1, 0 or 1, from how far the target overshot the edge.
        let (sx, sy) = ((target.0 - edge.0).signum(), (target.1 - edge.1).signum());
        // Straight exit across a shared edge: map the position along the edge
        // proportionally, so screens of different sizes have no dead zones.
        if (sx == 0) != (sy == 0) && touches(&cur, &other, sx, sy) {
            let landing = edge_landing(&cur, &other, edge, target, (sx, sy));
            return self.settle(landing, true);
        }
        // Otherwise probe the pixel just past the edge; for corner exits try each axis alone.
        for (px, py) in [(sx, sy), (sx, 0), (0, sy)] {
            if (px, py) != (0, 0) && other.contains((edge.0 + px, edge.1 + py)) {
                return self.settle(other.clamp(target), true);
            }
        }
        self.settle(edge, false)
    }

    /// Stores `p` (inside the screen the cursor ends on) and reports it in local coordinates;
    /// `switch` moves the cursor to the other screen first.
    fn settle(&mut self, p: (i64, i64), switch: bool) -> Move {
        self.on_peer ^= switch;
        self.pos = (p.0 as i32, p.1 as i32);
        let (x, y) = self.local();
        if switch {
            Move::Switched { x, y }
        } else {
            Move::Within { x, y }
        }
    }
}

/// Maps a HID key usage typed on a `from` keyboard to the usage the `to` OS should see.
/// Mac <-> PC swaps Command and Control so Cmd+C on a Mac keyboard copies on Windows,
/// and Ctrl+C on a PC keyboard copies on the Mac.
pub(crate) fn remap_key(code: u32, from: Os, to: Os) -> u32 {
    if (from == Os::MacOs) == (to == Os::MacOs) {
        return code;
    }
    match code {
        0xE0 => 0xE3, // left Control -> left GUI (Command)
        0xE3 => 0xE0,
        0xE4 => 0xE7, // right Control -> right GUI
        0xE7 => 0xE4,
        _ => code,
    }
}

#[cfg(test)]
mod tests;
