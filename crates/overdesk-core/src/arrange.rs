// SPDX-License-Identifier: AGPL-3.0-only
//! Where one computer's monitors sit against another's. A [`Block`] is a computer's monitors, rigid;
//! a [`Placement`] is the one saved form of the arrangement (which monitor of ours, on which side,
//! against which monitor of theirs, shifted by how much), and the Desk is derived from it.
//! Only the other computer is ever moved: a computer's own monitors stay as its OS has them.

use crate::{LayoutError, check_rect};
use overdesk_proto::{Desk, DeskScreen, MAX_MONITORS, PeerId, Rect};

/// Where the peer's screen sits relative to ours (the dialer decides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The peer's screen sits to the left of this device's screen.
    Left,
    /// The peer's screen sits to the right of this device's screen.
    Right,
    /// The peer's screen sits above this device's screen.
    Above,
    /// The peer's screen sits below this device's screen.
    Below,
}

impl Side {
    /// Every side, in a fixed order.
    pub const ALL: [Side; 4] = [Self::Left, Self::Right, Self::Above, Self::Below];

    /// The word the side is saved as.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Above => "above",
            Self::Below => "below",
        }
    }

    /// The side facing this one.
    pub(crate) const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Above => Self::Below,
            Self::Below => Self::Above,
        }
    }

    /// Whether this is `Left` or `Right`: the shared edge then runs along y, else along x.
    const fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Whether this is `Right` or `Below`: towards larger coordinates.
    const fn positive(self) -> bool {
        matches!(self, Self::Right | Self::Below)
    }

    /// The unit step across the edge, in the form [`Rect::adjacent`] takes.
    const fn dir(self) -> (i64, i64) {
        match self {
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::Above => (0, -1),
            Self::Below => (0, 1),
        }
    }
}

/// The text was not `left`, `right`, `above` or `below`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownSide;

impl std::str::FromStr for Side {
    type Err = UnknownSide;

    fn from_str(s: &str) -> Result<Self, UnknownSide> {
        Self::ALL.into_iter().find(|side| side.as_str() == s).ok_or(UnknownSide)
    }
}

/// Why a block or a placement is not usable.
#[derive(Debug, PartialEq, Eq)]
pub enum PlaceError {
    /// A block has no monitor, or more than [`MAX_MONITORS`].
    Monitors,
    /// A monitor index is past the end of its block.
    BadIndex,
    /// The two monitors named do not share any part of an edge on the chosen side.
    NoSharedEdge,
    /// A monitor is empty, too large, or two of a block overlap (or a placed monitor overlaps ours).
    Layout(LayoutError),
}

impl From<LayoutError> for PlaceError {
    fn from(e: LayoutError) -> Self {
        Self::Layout(e)
    }
}

/// A plain sentence for a person.
impl std::fmt::Display for PlaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Monitors => f.write_str("a computer needs between one and sixteen monitors"),
            Self::BadIndex => f.write_str("that monitor does not exist"),
            Self::NoSharedEdge => f.write_str("the two monitors do not touch"),
            Self::Layout(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PlaceError {}

/// One computer's monitors, rigid: valid rectangles that do not overlap, with the top-left corner of
/// the whole at the origin (the form [`overdesk_proto::Control::Monitors`] carries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block(Vec<Rect>);

impl Block {
    /// A block of `monitors`, moved so that its bounding box starts at the origin.
    ///
    /// # Errors
    /// [`PlaceError::Monitors`] for none or more than [`MAX_MONITORS`]; [`PlaceError::Layout`] for
    /// an empty or oversized monitor or two that overlap.
    pub fn new(monitors: Vec<Rect>) -> Result<Self, PlaceError> {
        Self::boxed(monitors).map(|(block, _)| block)
    }

    /// [`Block::new`], with where the top-left corner of the bounding box was before the move.
    ///
    /// # Errors
    /// As [`Block::new`].
    pub fn boxed(monitors: Vec<Rect>) -> Result<(Self, (i32, i32)), PlaceError> {
        if monitors.is_empty() || monitors.len() > MAX_MONITORS {
            return Err(PlaceError::Monitors);
        }
        let (left, top) = monitors
            .iter()
            .fold((i32::MAX, i32::MAX), |(l, t), r| (l.min(r.x), t.min(r.y)));
        let by = (left.checked_neg(), top.checked_neg());
        let by = by.0.zip(by.1).ok_or(LayoutError::OutOfRange)?;
        let monitors = monitors.iter().map(|r| shifted(r, by)).collect::<Result<Vec<_>, _>>()?;
        let overlap = |(i, a): (usize, &Rect)| monitors[i + 1..].iter().any(|b| a.overlaps(b));
        if monitors.iter().enumerate().any(overlap) {
            return Err(LayoutError::Overlap.into());
        }
        Ok((Self(monitors), (left, top)))
    }

    /// The monitors, box-relative.
    pub fn monitors(&self) -> &[Rect] {
        &self.0
    }

    /// Monitor number `i`.
    fn get(&self, i: u8) -> Result<&Rect, PlaceError> {
        self.0.get(usize::from(i)).ok_or(PlaceError::BadIndex)
    }
}

/// `r` moved by `by`, checked.
fn shifted(r: &Rect, (dx, dy): (i32, i32)) -> Result<Rect, LayoutError> {
    let (x, y) =
        r.x.checked_add(dx)
            .zip(r.y.checked_add(dy))
            .ok_or(LayoutError::OutOfRange)?;
    let moved = Rect { x, y, ..*r };
    check_rect(&moved)?;
    Ok(moved)
}

/// Start and length of `r` along the edge shared on `side`.
fn along(r: &Rect, side: Side) -> (i64, i64) {
    if side.horizontal() {
        (i64::from(r.y), i64::from(r.h))
    } else {
        (i64::from(r.x), i64::from(r.w))
    }
}

/// How far out `r` reaches on `side`; the larger, the more outward.
fn reach(r: &Rect, side: Side) -> i64 {
    match side {
        Side::Right => r.right(),
        Side::Below => r.bottom(),
        Side::Left => -i64::from(r.x),
        Side::Above => -i64::from(r.y),
    }
}

/// The index of the first monitor of `b` that reaches furthest on `side`.
fn outermost(b: &Block, side: Side) -> u8 {
    let best = (0..b.0.len()).min_by_key(|&i| -reach(&b.0[i], side));
    best.map_or(0, |i| u8::try_from(i).unwrap_or(0))
}

/// `i64` as `i32`.
fn to_i32(v: i64) -> Result<i32, LayoutError> {
    i32::try_from(v).map_err(|_| LayoutError::OutOfRange)
}

/// Where the other computer sits: its monitor `theirs` is on `side` of our monitor `mine`, and
/// starts `offset` Desk pixels further along the shared edge than ours does (down for `Left` and
/// `Right`, right for `Above` and `Below`). Valid only against the two [`Block`]s it was made for;
/// [`Placement::origin`] says whether it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Index of our monitor the other computer is placed against.
    pub mine: u8,
    /// Which side of that monitor the other computer sits.
    pub side: Side,
    /// Index of the other computer's monitor that faces ours.
    pub theirs: u8,
    /// Their monitor's start along the edge minus ours: any value that keeps at least one pixel shared.
    pub offset: i32,
}

impl Placement {
    /// Where the other block's top-left corner lies in our coordinates, whether or not the block fits there.
    fn corner(self, mine: &Block, theirs: &Block) -> Result<(i32, i32), PlaceError> {
        let (m, t) = (mine.get(self.mine)?, theirs.get(self.theirs)?);
        let off = i64::from(self.offset);
        let (gx, gy) = match self.side {
            Side::Right => (m.right(), i64::from(m.y) + off),
            Side::Left => (i64::from(m.x) - i64::from(t.w), i64::from(m.y) + off),
            Side::Below => (i64::from(m.x) + off, m.bottom()),
            Side::Above => (i64::from(m.x) + off, i64::from(m.y) - i64::from(t.h)),
        };
        Ok((to_i32(gx - i64::from(t.x))?, to_i32(gy - i64::from(t.y))?))
    }

    /// [`Placement::corner`], with the block placed there, if it fits.
    fn place(self, mine: &Block, theirs: &Block) -> Result<((i32, i32), Vec<Rect>), PlaceError> {
        let (m, at) = (mine.get(self.mine)?, self.corner(mine, theirs)?);
        let placed = theirs.0.iter().map(|r| shifted(r, at)).collect::<Result<Vec<_>, _>>()?;
        let (dx, dy) = self.side.dir();
        if !m.adjacent(&placed[usize::from(self.theirs)], dx, dy) {
            return Err(PlaceError::NoSharedEdge);
        }
        if mine.0.iter().any(|a| placed.iter().any(|b| a.overlaps(b))) {
            return Err(LayoutError::Overlap.into());
        }
        Ok((at, placed))
    }

    /// Where the other block's top-left corner goes in our coordinates.
    ///
    /// # Errors
    /// [`PlaceError::BadIndex`], [`PlaceError::NoSharedEdge`] (corner-only counts as none), or
    /// [`PlaceError::Layout`] when a monitor of theirs would overlap one of ours or leave range.
    pub fn origin(self, mine: &Block, theirs: &Block) -> Result<(i32, i32), PlaceError> {
        self.place(mine, theirs).map(|p| p.0)
    }

    /// Every placement of `theirs` against `mine`, in a fixed order.
    fn all(mine: &Block, theirs: &Block) -> impl Iterator<Item = (u8, u8, Side)> {
        let n = |b: &Block| u8::try_from(b.0.len()).unwrap_or(0);
        let (nm, nt) = (n(mine), n(theirs));
        (0..nm).flat_map(move |m| (0..nt).flat_map(move |t| Side::ALL.map(|s| (m, t, s))))
    }

    /// The placement that explains the other block's top-left corner `at`: the one with the longest
    /// shared edge, the first in the fixed order on a tie. `None` if `at` is not a valid layout.
    /// Several placements can explain one corner; this picks one, and `of(origin(p))` is `p` itself
    /// only for that one.
    pub fn of(mine: &Block, theirs: &Block, at: (i32, i32)) -> Option<Placement> {
        let mut best: Option<(i64, Placement)> = None;
        for (mi, ti, side) in Self::all(mine, theirs) {
            let (m, t) = (&mine.0[usize::from(mi)], &theirs.0[usize::from(ti)]);
            let Ok(p) = shifted(t, at) else { continue };
            let (dx, dy) = side.dir();
            if !m.adjacent(&p, dx, dy) {
                continue;
            }
            let ((ms, ml), (ps, pl)) = (along(m, side), along(&p, side));
            let span = (ms + ml).min(ps + pl) - ms.max(ps);
            let Ok(offset) = to_i32(ps - ms) else { continue };
            let cand = Placement {
                mine: mi,
                side,
                theirs: ti,
                offset,
            };
            if best.is_none_or(|(s, _)| span > s) && cand.origin(mine, theirs) == Ok(at) {
                best = Some((span, cand));
            }
        }
        best.map(|b| b.1)
    }

    /// This placement, slid along its edge past every monitor of ours in the way (towards the start of the
    /// edge when `back`): the first offset that way where nothing overlaps. It may be past the shared edge.
    fn slid_clear(mut self, mine: &Block, theirs: &Block, back: bool) -> Option<Placement> {
        loop {
            let at = self.corner(mine, theirs).ok()?;
            let hit = theirs.0.iter().find_map(|b| {
                let b = shifted(b, at).ok()?;
                mine.0.iter().find(|a| a.overlaps(&b)).map(|a| (*a, b))
            });
            let Some((a, b)) = hit else { return Some(self) };
            let ((a, al), (b, bl)) = (along(&a, self.side), along(&b, self.side));
            let by = if back { a - bl - b } else { a + al - b };
            self.offset = to_i32(i64::from(self.offset) + by).ok()?;
        }
    }

    /// The valid placement whose corner is nearest to `want`, the corner a drag asks for: for each
    /// pair of monitors and side the offset is the one that follows the pointer, kept to a shared edge
    /// and slid flush with another of our monitors in the way there.
    /// `None` only if nothing fits (it cannot happen for blocks made by [`Block::new`]).
    pub fn snap(mine: &Block, theirs: &Block, want: (i32, i32)) -> Option<Placement> {
        Self::snap_against(mine, mine.0.len(), theirs, want)
    }

    /// [`Placement::snap`] against one of the first `anchors` monitors of `mine` only, still clear of all
    /// of them. `None` if nothing fits there: the others can cover every edge of the anchors.
    pub fn snap_against(mine: &Block, anchors: usize, theirs: &Block, want: (i32, i32)) -> Option<Placement> {
        // u128 of abs_diff: coordinates near i32::MIN/MAX would overflow the sum of two i64 squares.
        let sq = |a: i32, b: i32| u128::from(a.abs_diff(b)).pow(2);
        let dist = |p: Placement| p.corner(mine, theirs).ok().map(|o| sq(o.0, want.0) + sq(o.1, want.1));
        let mut best: Option<(u128, Placement)> = None;
        for (mi, ti, side) in Self::all(mine, theirs).filter(|p| usize::from(p.0) < anchors) {
            let (m, t) = (&mine.0[usize::from(mi)], &theirs.0[usize::from(ti)]);
            let ((ms, ml), (ts, tl)) = (along(m, side), along(t, side));
            let want_along = if side.horizontal() { want.1 } else { want.0 };
            let Ok(offset) = to_i32((i64::from(want_along) + ts - ms).clamp(1 - tl, ml - 1)) else {
                continue;
            };
            let p = Placement {
                mine: mi,
                side,
                theirs: ti,
                offset,
            };
            let nearer = |d: u128, best: Option<(u128, Placement)>| best.is_none_or(|(b, _)| d < b);
            // Sliding only takes it further from `want`.
            if !dist(p).is_some_and(|d| nearer(d, best)) {
                continue;
            }
            for q in [false, true]
                .into_iter()
                .filter_map(|back| p.slid_clear(mine, theirs, back))
            {
                if let Some(d) = dist(q).filter(|&d| nearer(d, best) && q.origin(mine, theirs).is_ok()) {
                    best = Some((d, q));
                }
            }
        }
        best.map(|b| b.1)
    }

    /// The placement on `side` that lines the other block's top edges up when side by side and its
    /// left edges when stacked: the monitors facing out on that side, offset kept to a shared edge.
    pub fn from_side(side: Side, mine: &Block, theirs: &Block) -> Placement {
        let (mi, ti) = (outermost(mine, side), outermost(theirs, side.opposite()));
        let (m, t) = (&mine.0[usize::from(mi)], &theirs.0[usize::from(ti)]);
        let ((ms, ml), (ts, tl)) = (along(m, side), along(t, side));
        Placement {
            mine: mi,
            side,
            theirs: ti,
            offset: to_i32((ts - ms).clamp(1 - tl, ml - 1)).unwrap_or(0),
        }
    }

    /// One keyboard step towards `dir`, always to a valid placement (or this one when none exists).
    /// Along the edge it slides by an eighth of our monitor (10 pixels when `fine`), stopping flush
    /// against another of our monitors in the way, and at the end of the edge goes round the corner
    /// onto the next side. Across the edge, away from us it moves to our next monitor that way,
    /// and towards us it flips to the other side of the same monitor. When another of our monitors
    /// is in the way of a flip, a move outwards or a turn round the corner, it goes to the far side of all of ours.
    pub fn step(self, mine: &Block, theirs: &Block, dir: Side, fine: bool) -> Placement {
        let valid = |p: Placement| p.origin(mine, theirs).is_ok().then_some(p);
        // With more than one monitor of ours, the same monitor's other side can be covered by another.
        let or_block = |p: Option<Placement>| p.or_else(|| valid(Placement::from_side(dir, mine, theirs)));
        let (Ok(m), Ok(t)) = (mine.get(self.mine), theirs.get(self.theirs)) else {
            return self;
        };
        let ((ms, ml), (_, tl)) = (along(m, self.side), along(t, self.side));
        let moved = if dir.horizontal() != self.side.horizontal() {
            let amount = if fine { 10 } else { (ml / 8).max(1) };
            let to = (i64::from(self.offset) + if dir.positive() { amount } else { -amount }).clamp(1 - tl, ml - 1);
            if to == i64::from(self.offset) {
                // At the end of the edge: onto side `dir`, flush with the edge it came along.
                let ((_, ml2), (_, tl2)) = (along(m, dir), along(t, dir));
                let flush = if self.side.positive() { ml2 - tl2 } else { 0 };
                or_block(to_i32(flush).ok().and_then(|offset| {
                    valid(Placement {
                        side: dir,
                        offset,
                        ..self
                    })
                }))
            } else {
                // Slid back towards here, so a step blocked by another of our monitors stops flush with it,
                // but never past here: that would move against the arrow.
                to_i32(to)
                    .ok()
                    .and_then(|offset| Placement { offset, ..self }.slid_clear(mine, theirs, dir.positive()))
                    .filter(|p| p.offset != self.offset && (p.offset > self.offset) == dir.positive())
                    .and_then(valid)
            }
        } else if dir == self.side.opposite() {
            or_block(valid(Placement { side: dir, ..self }))
        } else {
            // The next monitor of ours that reaches further out on this side.
            let next = (0..mine.0.len())
                .filter(|&j| reach(&mine.0[j], dir) > reach(m, dir))
                .min_by_key(|&j| reach(&mine.0[j], dir));
            let onto = |j: usize| {
                let (js, jl) = along(&mine.0[j], dir);
                let offset = to_i32((i64::from(self.offset) + ms - js).clamp(1 - tl, jl - 1)).ok()?;
                valid(Placement {
                    mine: u8::try_from(j).ok()?,
                    offset,
                    ..self
                })
            };
            next.and_then(|j| or_block(onto(j)))
        };
        moved.unwrap_or(self)
    }
}

/// `peer`'s `i`th screen, at `r`, named by [`screen_name`]. Extension API used by Overdesk Pro.
#[doc(hidden)]
#[must_use]
pub fn desk_screen(peer: PeerId, i: usize, r: &Rect) -> DeskScreen {
    DeskScreen {
        peer,
        name: screen_name(peer, i),
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

/// The name of `peer`'s `i`th screen in a [`Desk`]: the plain id for the first, `id:index` for later ones.
#[must_use]
pub fn screen_name(peer: PeerId, i: usize) -> String {
    if i == 0 {
        peer.to_hex()
    } else {
        format!("{}:{i}", peer.to_hex())
    }
}

/// The Desk for `p`: our monitors where they are, the other computer's placed by `p`. Screens are
/// named by id, the first of a computer's by the plain id and later ones with `:index` after it. The
/// version is one past `prev`'s, authored by `me`.
///
/// # Errors
/// Whatever [`Placement::origin`] says when `p` does not fit the two blocks.
pub fn desk_for(
    me: PeerId,
    peer: PeerId,
    mine: &Block,
    theirs: &Block,
    p: Placement,
    prev: Option<&Desk>,
) -> Result<Desk, PlaceError> {
    let (_, placed) = p.place(mine, theirs)?;
    let screens = [(me, mine.0.as_slice()), (peer, placed.as_slice())]
        .into_iter()
        .flat_map(|(id, rects)| rects.iter().enumerate().map(move |(i, r)| desk_screen(id, i, r)))
        .collect();
    Ok(Desk {
        version: prev.map_or(1, |d| d.version.saturating_add(1)),
        author: me,
        screens,
    })
}

#[cfg(test)]
mod tests;
