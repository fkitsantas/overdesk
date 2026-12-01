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
mod tests {
    use super::*;
    use overdesk_proto::DeskScreen;

    /// A rectangle, for brevity; shared with the engine tests.
    pub(crate) fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    fn within(x: i32, y: i32) -> Move {
        Move::Within { x, y }
    }

    fn switched(x: i32, y: i32) -> Move {
        Move::Switched { x, y }
    }

    /// Laptop 1920x1080 on the left, 2560x1440 monitor on the right, tops aligned.
    fn pair() -> Switcher {
        Switcher::new(r(0, 0, 1920, 1080), r(1920, 0, 2560, 1440)).unwrap()
    }

    #[test]
    fn a_pair_of_screens_must_be_valid() {
        let ok = r(0, 0, 10, 10);
        let new = |a, b| Switcher::new(a, b).err();
        assert_eq!(new(r(0, 0, 0, 10), ok), Some(LayoutError::ZeroSize));
        assert_eq!(new(ok, r(10, 0, 10, 0)), Some(LayoutError::ZeroSize));
        assert_eq!(new(ok, r(9, 9, 10, 10)), Some(LayoutError::Overlap));
        assert_eq!(new(ok, r(i32::MAX - 5, 0, 10, 10)), Some(LayoutError::OutOfRange));
        // right edge fits i32, but width alone does not: local x would overflow.
        assert_eq!(
            new(r(-2_000_000_000, 0, 3_000_000_000, 10), ok),
            Some(LayoutError::OutOfRange)
        );
        assert_eq!(new(ok, r(10, 0, 10, 10)), None, "touching edges do not overlap");
    }

    #[test]
    fn the_desk_must_be_this_computer_and_its_peer() {
        const A: PeerId = PeerId([1; 16]);
        const B: PeerId = PeerId([2; 16]);
        let screen = |peer, x| DeskScreen {
            peer,
            name: String::new(),
            x,
            y: 0,
            w: 10,
            h: 10,
        };
        let desk = |screens| Desk {
            version: 1,
            author: A,
            screens,
        };
        let both = desk(vec![screen(B, 10), screen(A, 0)]);
        assert_eq!(desk_pair(&both, A, B), Ok((r(0, 0, 10, 10), r(10, 0, 10, 10))));
        let c = PeerId([3; 16]);
        for bad in [
            desk(vec![]),
            desk(vec![screen(A, 0)]),
            desk(vec![screen(A, 0), screen(A, 10)]),
            desk(vec![screen(A, 0), screen(c, 10)]),
            desk(vec![screen(A, 0), screen(B, 10), screen(c, 20)]),
        ] {
            assert_eq!(desk_pair(&bad, A, B), Err(LayoutError::NotThisPair));
        }
    }

    #[test]
    fn starts_at_center_of_this_screen() {
        assert_eq!(pair().move_by(0, 0), within(960, 540));
    }

    #[test]
    fn moving_inside_screen_stays() {
        assert_eq!(pair().move_by(10, -20), within(970, 520));
    }

    #[test]
    fn crossing_right_edge_switches_with_local_entry_point() {
        let mut s = pair();
        s.move_by(959, 0); // x = 1919, last laptop column
        assert_eq!(s.move_by(1, 0), switched(0, 720));
        assert_eq!(s.local(), (0, 720));
    }

    #[test]
    fn fast_flick_past_neighbour_lands_on_its_far_edge() {
        assert_eq!(pair().move_by(100_000, 0), switched(2559, 720));
    }

    #[test]
    fn edge_without_neighbour_clamps() {
        assert_eq!(pair().move_by(-5000, -5000), within(0, 0));
    }

    #[test]
    fn the_edge_maps_proportionally() {
        // The peer is 1440 tall, this laptop 1080: the whole left edge of the peer leads onto
        // the laptop, scaled, instead of a dead zone below y = 1080.
        let mut s = pair();
        s.move_by(1000, 0); // onto the peer
        s.move_by(0, 600); // peer y = 1320
        assert_eq!(s.move_by(-5000, 0), switched(0, 990));
    }

    #[test]
    fn tall_mac_beside_short_pc_has_no_dead_zone() {
        let mut s = Switcher::new(r(0, 0, 3840, 2160), r(3840, 0, 1920, 1080)).unwrap();
        s.set_mine(3839, 1959);
        assert_eq!(s.move_by(5, 0), switched(4, 979));
        assert_eq!(s.move_by(-6, 0), switched(3838, 1958));
    }

    #[test]
    fn the_peer_may_sit_above_or_below() {
        let mut s = Switcher::new(r(0, 0, 100, 100), r(0, 100, 200, 200)).unwrap();
        s.set_mine(50, 99);
        assert_eq!(s.move_by(0, 1), switched(100, 0), "x maps 50 of 100 onto 200");
        assert_eq!(s.move_by(0, -1), switched(50, 99));
    }

    #[test]
    fn round_trip_returns_to_original_screen() {
        let mut s = pair();
        s.move_by(960, 0);
        assert_eq!(s.move_by(-1, 0), switched(1919, 540));
    }

    #[test]
    fn diagonal_corner_exit_still_switches() {
        // The peer sits to the right; leaving the top-right corner diagonally
        // up-right has nothing above, but the peer is to the right.
        let mut s = Switcher::new(r(0, 0, 100, 100), r(100, 0, 100, 100)).unwrap();
        s.move_by(49, -50); // (99, 0) top-right pixel
        assert_eq!(s.move_by(5, -5), switched(4, 0));
    }

    const L_CTRL: u32 = 0xE0;
    const L_ALT: u32 = 0xE2;
    const L_GUI: u32 = 0xE3;
    const R_CTRL: u32 = 0xE4;
    const R_GUI: u32 = 0xE7;
    const KEY_C: u32 = 0x06;

    #[test]
    fn mac_to_pc_swaps_command_and_control() {
        for to in [Os::Windows, Os::Linux] {
            assert_eq!(remap_key(L_GUI, Os::MacOs, to), L_CTRL);
            assert_eq!(remap_key(L_CTRL, Os::MacOs, to), L_GUI);
            assert_eq!(remap_key(R_GUI, Os::MacOs, to), R_CTRL);
            assert_eq!(remap_key(R_CTRL, Os::MacOs, to), R_GUI);
        }
    }

    #[test]
    fn pc_to_mac_swaps_control_and_command() {
        assert_eq!(remap_key(L_CTRL, Os::Windows, Os::MacOs), L_GUI);
        assert_eq!(remap_key(L_GUI, Os::Windows, Os::MacOs), L_CTRL);
    }

    #[test]
    fn same_family_and_other_keys_pass_through() {
        assert_eq!(remap_key(L_GUI, Os::MacOs, Os::MacOs), L_GUI);
        assert_eq!(remap_key(L_CTRL, Os::Windows, Os::Linux), L_CTRL);
        assert_eq!(remap_key(L_ALT, Os::MacOs, Os::Windows), L_ALT);
        assert_eq!(remap_key(KEY_C, Os::MacOs, Os::Windows), KEY_C);
    }

    #[test]
    fn snapping_survives_extreme_coordinates() {
        let m = [r(0, 0, 10, 10), r(20, 0, 10, 10)];
        assert_eq!(snap_to_monitors(&m, i32::MIN, i32::MIN), (0, 0));
        assert_eq!(snap_to_monitors(&m, i32::MAX, i32::MIN), (29, 0));
        assert_eq!(snap_to_monitors(&m, i32::MIN, i32::MAX), (0, 9));
        assert_eq!(snap_to_monitors(&m, i32::MAX, i32::MAX), (29, 9));
    }

    #[test]
    fn exit_push_with_no_monitors_uses_the_whole_box() {
        assert_eq!(exit_push(&[], (100, 100), (99, 50), (5, 0)), (5, 0));
        assert_eq!(
            exit_push(&[], (100, 100), (50, 50), (5, 0)),
            (0, 0),
            "inside the box: stays"
        );
        assert_eq!(exit_push(&[], (100, 100), (0, 50), (-5, 0)), (-5, 0));
    }

    #[test]
    fn exit_push_carry_saturates_instead_of_wrapping() {
        // A small monitor in a box wider than i32::MAX: the carry must not wrap negative.
        let m = [r(0, 0, 10, 10)];
        assert_eq!(exit_push(&m, (u32::MAX, 10), (9, 5), (1, 0)).0, i32::MAX);
    }

    /// Laptop 1440x900 low-left beside a 1920x1080 display: box 3360x1080, hole top-left.
    fn l_top_hole() -> [Rect; 2] {
        [r(0, 180, 1440, 900), r(1440, 0, 1920, 1080)]
    }

    /// The same pair top-aligned: hole bottom-left.
    fn l_bottom_hole() -> [Rect; 2] {
        [r(0, 0, 1440, 900), r(1440, 0, 1920, 1080)]
    }

    #[test]
    fn snapping_moves_a_point_in_a_hole_onto_the_nearest_monitor() {
        let m = l_top_hole();
        assert_eq!(snap_to_monitors(&m, 100, 500), (100, 500), "on a monitor: unchanged");
        assert_eq!(snap_to_monitors(&m, 100, 10), (100, 180), "hole above the laptop");
        assert_eq!(snap_to_monitors(&m, 0, 0), (0, 180));
        assert_eq!(snap_to_monitors(&[], 7, 9), (7, 9), "no monitors: unchanged");
        let m = l_bottom_hole();
        assert_eq!(snap_to_monitors(&m, 1000, 1000), (1000, 899), "hole below the laptop");
    }

    #[test]
    fn a_single_monitor_is_the_plain_box_rule() {
        let b = [r(0, 0, 100, 50)];
        let push = |p, d| exit_push(&b, (100, 50), p, d);
        assert_eq!(push((99, 20), (5, 0)), (5, 0), "at the right edge pushing out");
        assert_eq!(push((98, 20), (5, 0)), (0, 0), "inside the screen");
        assert_eq!(push((50, 0), (0, -3)), (0, -3));
        assert_eq!(push((0, 20), (3, 0)), (0, 0), "at the edge but pushing in");
        assert_eq!(push((0, 20), (-3, 0)), (-3, 0));
    }

    #[test]
    fn l_shape_leaves_over_a_hole_facing_edge_towards_the_box_edge() {
        let m = l_top_hole();
        let push = |p, d| exit_push(&m, (3360, 1080), p, d);
        // Laptop top edge faces the hole: pushing up leaves through the box top.
        assert_eq!(push((500, 180), (0, -4)), (0, -4 - 180));
        // Not at the edge: stays.
        assert_eq!(push((500, 300), (0, -4)), (0, 0));
        // Laptop's left edge is the box edge.
        assert_eq!(push((0, 500), (-4, 0)), (-4, 0));
        // Laptop right edge borders the display: no exit.
        assert_eq!(push((1439, 500), (4, 0)), (0, 0));
        // Display top is the box top; its right edge the box right edge.
        assert_eq!(push((2000, 0), (0, -4)), (0, -4));
        assert_eq!(push((3359, 500), (4, 0)), (4, 0));
        // Laptop bottom (1079) is the box bottom.
        assert_eq!(push((500, 1079), (0, 4)), (0, 4));
    }

    #[test]
    fn l_shape_with_the_hole_below_leaves_over_the_laptop_bottom() {
        let m = l_bottom_hole();
        let push = |p, d| exit_push(&m, (3360, 1080), p, d);
        // Laptop bottom (899) faces the hole: push down carries to the box bottom.
        assert_eq!(push((500, 899), (0, 4)), (0, 4 + 180));
        assert_eq!(push((1439, 500), (4, 0)), (0, 0), "inner edge to the display");
        assert_eq!(push((0, 500), (-4, 0)), (-4, 0));
    }

    #[test]
    fn a_monitor_stacked_above_has_only_the_outer_edges() {
        let m = [r(0, 0, 1000, 600), r(0, 600, 1000, 600)];
        let push = |p, d| exit_push(&m, (1000, 1200), p, d);
        assert_eq!(push((10, 599), (0, 5)), (0, 0), "inner edge between the two");
        assert_eq!(push((10, 600), (0, -5)), (0, 0));
        assert_eq!(push((10, 0), (0, -5)), (0, -5));
        assert_eq!(push((10, 1199), (0, 5)), (0, 5));
    }

    #[test]
    fn a_monitor_ahead_in_line_blocks_leaving_even_across_a_gap() {
        // A gap between two monitors on the same row: the far one is in the way.
        let m = [r(0, 0, 100, 100), r(200, 0, 100, 100)];
        assert_eq!(exit_push(&m, (300, 100), (99, 50), (5, 0)), (0, 0));
    }
}
