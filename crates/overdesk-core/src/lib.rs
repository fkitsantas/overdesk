// SPDX-License-Identifier: AGPL-3.0-only
//! Platform-free Overdesk logic: the layout of this computer's screen and its one peer's,
//! cursor handoff between them, held-key tracking.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
pub mod arrange;
pub mod engine;
pub mod synergy;

pub use overdesk_proto::Rect;
use overdesk_proto::{Desk, MAX_MONITORS, Os, PeerId};

/// Why a Desk is not a valid pair of screens: this computer's and its peer's.
#[derive(Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// A screen has zero width or height.
    ZeroSize,
    /// A screen's size or far edge does not fit in `i32` coordinates.
    OutOfRange,
    /// The two screens overlap.
    Overlap,
    /// The Desk has a screen of a third computer, or none for this computer or its peer.
    NotThisPair,
    /// A computer has more monitors than [`MAX_MONITORS`].
    TooManyScreens,
}

/// A plain sentence for a person.
impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ZeroSize => "a screen has no width or height",
            Self::OutOfRange => "a screen is too large",
            Self::Overlap => "the two screens overlap",
            Self::NotThisPair => "the layout is not this computer and the other one",
            Self::TooManyScreens => "a computer has too many screens",
        })
    }
}

impl std::error::Error for LayoutError {}

/// The screens of `desk` as `(this computer's, the peer's)`: each side is the set of that
/// computer's monitors, in Desk coordinates. The Desk holds this computer and its one peer
/// and nobody else, so the free tier cannot place a third.
///
/// # Errors
/// [`LayoutError::NotThisPair`] if a screen belongs to anyone else or a side has none;
/// [`LayoutError::TooManyScreens`] if a side has more than [`MAX_MONITORS`].
pub fn desk_sides(desk: &Desk, me: PeerId, peer: PeerId) -> Result<(Vec<Rect>, Vec<Rect>), LayoutError> {
    let (mut mine, mut theirs) = (Vec::new(), Vec::new());
    for s in &desk.screens {
        match s.peer {
            p if p == me => mine.push(s.into()),
            p if p == peer => theirs.push(s.into()),
            _ => return Err(LayoutError::NotThisPair),
        }
    }
    if mine.is_empty() || theirs.is_empty() {
        Err(LayoutError::NotThisPair)
    } else if mine.len() > MAX_MONITORS || theirs.len() > MAX_MONITORS {
        Err(LayoutError::TooManyScreens)
    } else {
        Ok((mine, theirs))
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

/// The pixel of any of `rects` nearest to `p`: `p` itself when it is on one. `None` without a
/// rectangle that has a size.
fn nearest(rects: &[Rect], p: (i64, i64)) -> Option<(i64, i64)> {
    rects
        .iter()
        .filter(|m| m.w > 0 && m.h > 0)
        .map(|m| m.clamp(p))
        // u128 of abs_diff: coordinates near i32::MIN/MAX would overflow i64 squares.
        .min_by_key(|q| u128::from(q.0.abs_diff(p.0)).pow(2) + u128::from(q.1.abs_diff(p.1)).pow(2))
}

/// A device's screen is its bounding box on the Desk, but its monitors may cover only part
/// of it (an L-shaped layout: a laptop beside a taller display leaves a hole). `monitors`
/// are the real rectangles, local to the box.
///
/// The nearest pixel of any monitor to `(x, y)`: the point itself when it is on a monitor.
/// Where the cursor enters from a peer is a point of the box, which may fall in a hole the
/// OS would clamp somewhere arbitrary. `(x, y)` is returned unchanged without monitors.
pub fn snap_to_monitors(monitors: &[Rect], x: i32, y: i32) -> (i32, i32) {
    nearest(monitors, (i64::from(x), i64::from(y))).map_or((x, y), |q| (q.0 as i32, q.1 as i32))
}

/// How far a local cursor at `pos` pushed by `delta` leaves its monitors, as the delta to feed
/// `Switcher::move_by`, per axis (0 = stays).
///
/// Rule: the OS cursor stops at the edge of a monitor, so a push can carry the cursor onto the peer
/// only where the next pixel that way is on no monitor of this computer. The delta is then returned
/// as it is, from where the cursor is: [`walk`] finds the peer's monitor directly across that edge, if
/// there is one, and an edge facing a hole or a wall stays a wall. A monitor of ours further along
/// does not matter: the peer may sit in the gap before it.
///
/// No monitors means nothing is ahead, so every push passes; an engine always has at least its box.
pub fn exit_push(monitors: &[Rect], pos: (i32, i32), delta: (i32, i32)) -> (i32, i32) {
    let ours = |dx: i32, dy: i32| {
        let next = (i64::from(pos.0) + i64::from(dx), i64::from(pos.1) + i64::from(dy));
        monitors.iter().any(|m| m.contains(next))
    };
    (
        if ours(delta.0.signum(), 0) { 0 } else { delta.0 },
        if ours(0, delta.1.signum()) { 0 } else { delta.1 },
    )
}

/// Where a cursor at `pos`, on one of a computer's monitors `cur`, ends when moved by `delta`, and what
/// it crossed onto, if anything. `across` says whose monitor holds a pixel that none of `cur` does, and
/// which one: the cursor lands on it at the same global coordinate. `None` is a wall, which clamps
/// the cursor.
#[doc(hidden)]
pub fn walk<T>(
    cur: &[Rect],
    pos: (i32, i32),
    delta: (i32, i32),
    across: impl Fn((i64, i64)) -> Option<(T, Rect)>,
) -> ((i32, i32), Option<T>) {
    // A monitor's far edges fit `i32` (see `check_rect`), so every point on one does.
    let at = |p: (i64, i64)| (p.0 as i32, p.1 as i32);
    let here = (i64::from(pos.0), i64::from(pos.1));
    let target = (here.0 + i64::from(delta.0), here.1 + i64::from(delta.1));
    let holding = |p| cur.iter().find(|m| m.contains(p));
    // Corners count: a small diagonal move between monitors that touch never leaves this computer.
    let touch = |a: &Rect, b: &Rect| {
        i64::from(a.x) <= b.right()
            && i64::from(b.x) <= a.right()
            && i64::from(a.y) <= b.bottom()
            && i64::from(b.y) <= a.bottom()
    };
    let landing = holding(target);
    let start = holding(here);
    // Where the straight path from `here` to the target first leaves `from`, through the side it
    // reaches first.
    let exit = |from: &Rect| {
        let (dx, dy) = (i128::from(target.0 - here.0), i128::from(target.1 - here.1));
        // Pixels to step on each axis to leave `from`; both are at least 1 here.
        let gx = i128::from(if dx > 0 {
            from.right() - here.0
        } else {
            here.0 - i64::from(from.x) + 1
        });
        let gy = i128::from(if dy > 0 {
            from.bottom() - here.1
        } else {
            here.1 - i64::from(from.y) + 1
        });
        // i128: a step times a delta can pass `i64` at the far ends of the `i32` plane.
        let out = if gx * dy.abs() <= gy * dx.abs() {
            (gx * dx.signum(), dy * gx / dx.abs())
        } else {
            (dx * gy / dy.abs(), gy * dy.signum())
        };
        (here.0 + out.0 as i64, here.1 + out.1 as i64)
    };
    // Further away, another computer may sit in between, and a flick must not jump over it.
    if let Some(to) = landing {
        match start {
            Some(from) if !touch(from, to) => {}
            // Monitors that meet at a corner or along part of an edge leave a notch beside them: the
            // path leaves `from` through the side it reaches first, and another computer on that side
            // is entered as a slow push would.
            Some(from) if from != to => {
                let p = exit(from);
                if holding(p).is_none()
                    && let Some((who, m)) = across(p)
                {
                    return (at(m.clamp(target)), Some(who));
                }
                return (at(target), None);
            }
            _ => return (at(target), None),
        }
    }
    // The exit is across the edge of the monitor that holds the cursor, not of the one nearest
    // the target: a fast flick must not reach another computer past a wall a slow push stops at.
    // A flick starts, and goes on from each monitor it crosses, where its path leaves, so it meets
    // what a slow push along the same path would, whether or not it lands on a monitor.
    let Some(mut edge) = start
        .map(|from| from.clamp(exit(from)))
        .or_else(|| nearest(cur, target))
    else {
        return (pos, None);
    };
    // The monitor the cursor stops on at a wall.
    let mut last = start;
    // Each hop crosses onto another monitor of this computer; a layout has at most this many.
    'hop: for _ in 0..MAX_MONITORS {
        // Exit direction per axis: -1, 0 or 1, from how far the target overshot the edge.
        let (sx, sy) = ((target.0 - edge.0).signum(), (target.1 - edge.1).signum());
        // Probe the pixel just past the edge, one axis at a time: a monitor that meets ours only
        // at a corner is no neighbour (as in the engines' `neighbours`), so the diagonal pixel is never tried.
        for (px, py) in [(sx, 0), (0, sy)] {
            if (px, py) == (0, 0) {
                continue;
            }
            let probe = (edge.0 + px, edge.1 + py);
            if let Some(next) = cur.iter().find(|m| m.contains(probe)) {
                // Still on the monitor that holds the edge: the path leaves along the other axis.
                if Some(next) == last {
                    continue;
                }
                // With no start there is no path to follow, only the target.
                edge = next.clamp(if start.is_some() { exit(next) } else { target });
                last = Some(next);
                continue 'hop;
            }
            if let Some((to, m)) = across(probe) {
                return (at(m.clamp(target)), Some(to));
            }
        }
        break;
    }
    // No other computer on the way: a gap between two monitors of this one is crossed, and a wall
    // stops the cursor at the point of its last monitor nearest the target, not where the path left.
    let wall = last.map_or(edge, |m| m.clamp(target));
    (at(if landing.is_some() { target } else { wall }), None)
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

/// Tracks which of the two computers holds the cursor, driven by relative mouse deltas. Each
/// computer is a set of monitors on the shared Desk plane, and the cursor crosses only where a
/// monitor of the other computer lies directly across the edge, at the same global coordinate.
#[derive(Debug, Clone)]
pub(crate) struct Switcher {
    /// This computer's monitors, in Desk coordinates.
    mine: Vec<Rect>,
    /// The peer's monitors, in Desk coordinates.
    theirs: Vec<Rect>,
    /// The bounding box of `mine`: its origin makes local coordinates.
    mine_box: Rect,
    /// The bounding box of `theirs`.
    theirs_box: Rect,
    /// Whether the cursor is on the peer's screen.
    on_peer: bool,
    /// Cursor position in global logical coordinates; always on a monitor of the computer that holds it.
    pos: (i32, i32),
}

impl Switcher {
    /// Starts at the center of `mine`.
    ///
    /// # Errors
    /// A [`LayoutError`] if a side has no screen, a screen has no size or does not fit `i32`
    /// coordinates, or a screen of one side overlaps one of the other.
    pub fn new(mine: Vec<Rect>, theirs: Vec<Rect>) -> Result<Self, LayoutError> {
        if mine.is_empty() || theirs.is_empty() {
            return Err(LayoutError::NotThisPair);
        }
        mine.iter().chain(&theirs).try_for_each(check_rect)?;
        if mine.iter().any(|m| theirs.iter().any(|t| m.overlaps(t))) {
            return Err(LayoutError::Overlap);
        }
        // Each screen fits i32 coordinates, but two far apart can make a box wider than i32::MAX.
        let bounds = |rects: &[Rect]| {
            Rect::bounding(rects)
                .filter(|b| i32::try_from(b.w).is_ok() && i32::try_from(b.h).is_ok())
                .ok_or(LayoutError::OutOfRange)
        };
        let (mine_box, theirs_box) = (bounds(&mine)?, bounds(&theirs)?);
        let centre = (
            i64::from(mine_box.x) + i64::from(mine_box.w / 2),
            i64::from(mine_box.y) + i64::from(mine_box.h / 2),
        );
        let pos = nearest(&mine, centre).map_or((0, 0), |p| (p.0 as i32, p.1 as i32));
        Ok(Self {
            mine,
            theirs,
            mine_box,
            theirs_box,
            on_peer: false,
            pos,
        })
    }

    /// The edges of this computer's monitors (left, right, top, bottom) that have a monitor of the
    /// peer directly across them.
    pub fn neighbours(&self) -> [bool; 4] {
        [(-1, 0), (1, 0), (0, -1), (0, 1)].map(|(sx, sy)| {
            self.mine
                .iter()
                .any(|m| self.theirs.iter().any(|t| m.adjacent(t, sx, sy)))
        })
    }

    /// The bounding box of this computer's monitors.
    pub fn mine(&self) -> Rect {
        self.mine_box
    }

    /// Re-syncs to where the OS says the cursor is (`x`, `y` local to this computer's screen),
    /// moved onto the nearest monitor.
    pub fn set_mine(&mut self, x: i32, y: i32) {
        self.on_peer = false;
        self.pos = snap_to_monitors(
            &self.mine,
            self.mine_box.x.saturating_add(x),
            self.mine_box.y.saturating_add(y),
        );
    }

    /// The cursor position, local to the screen that holds it.
    pub fn local(&self) -> (i32, i32) {
        let r = if self.on_peer { self.theirs_box } else { self.mine_box };
        // Saturating: a position in the other screen's coordinates must not overflow.
        (self.pos.0.saturating_sub(r.x), self.pos.1.saturating_sub(r.y))
    }

    /// Moves the cursor by a relative delta in logical pixels. Leaving a monitor for a monitor of
    /// the other computer directly across the edge switches to it, at the same global coordinate;
    /// an edge with nothing across it clamps the cursor.
    pub fn move_by(&mut self, dx: i32, dy: i32) -> Move {
        let (cur, other) = self.sides();
        let (p, crossed) = walk(cur, self.pos, (dx, dy), |p| {
            other.iter().find(|m| m.contains(p)).map(|m| ((), *m))
        });
        self.pos = p;
        self.on_peer ^= crossed.is_some();
        let (x, y) = self.local();
        if crossed.is_some() {
            Move::Switched { x, y }
        } else {
            Move::Within { x, y }
        }
    }

    /// [`Switcher::move_by`] with a button held: every edge clamps the cursor, the ones facing the
    /// other computer too, so a drag reaches the edge and never crosses. Returns the new
    /// [`Switcher::local`] position.
    pub fn drag_by(&mut self, dx: i32, dy: i32) -> (i32, i32) {
        self.pos = walk(self.sides().0, self.pos, (dx, dy), |_| None::<((), Rect)>).0;
        self.local()
    }

    /// The monitors of the computer that holds the cursor, then the other's.
    fn sides(&self) -> (&[Rect], &[Rect]) {
        if self.on_peer {
            (&self.theirs, &self.mine)
        } else {
            (&self.mine, &self.theirs)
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
