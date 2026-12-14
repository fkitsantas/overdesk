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

/// A switcher over one screen each.
fn sw(a: Rect, b: Rect) -> Switcher {
    Switcher::new(vec![a], vec![b]).unwrap()
}

/// Laptop 1920x1080 on the left, 2560x1440 monitor on the right, tops aligned.
fn pair() -> Switcher {
    sw(r(0, 0, 1920, 1080), r(1920, 0, 2560, 1440))
}

#[test]
fn a_pair_of_screens_must_be_valid() {
    let ok = r(0, 0, 10, 10);
    let new = |a, b| Switcher::new(vec![a], vec![b]).err();
    assert_eq!(new(r(0, 0, 0, 10), ok), Some(LayoutError::ZeroSize));
    assert_eq!(new(ok, r(10, 0, 10, 0)), Some(LayoutError::ZeroSize));
    assert_eq!(new(ok, r(9, 9, 10, 10)), Some(LayoutError::Overlap));
    assert_eq!(new(ok, r(i32::MAX - 5, 0, 10, 10)), Some(LayoutError::OutOfRange));
    // right edge fits i32, but width alone does not: local x would overflow.
    assert_eq!(
        new(r(-2_000_000_000, 0, 3_000_000_000, 10), ok),
        Some(LayoutError::OutOfRange)
    );
    // each screen fits, but two far apart make a box wider than i32::MAX.
    assert_eq!(
        Switcher::new(vec![r(i32::MIN, 0, 100, 10), r(2_147_483_000, 0, 100, 10)], vec![ok]).err(),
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
    assert_eq!(
        desk_sides(&both, A, B),
        Ok((vec![r(0, 0, 10, 10)], vec![r(10, 0, 10, 10)]))
    );
    let c = PeerId([3; 16]);
    for bad in [
        desk(vec![]),
        desk(vec![screen(A, 0)]),
        desk(vec![screen(A, 0), screen(A, 10)]),
        desk(vec![screen(A, 0), screen(c, 10)]),
        desk(vec![screen(A, 0), screen(B, 10), screen(c, 20)]),
    ] {
        assert_eq!(desk_sides(&bad, A, B), Err(LayoutError::NotThisPair));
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
    assert_eq!(s.move_by(1, 0), switched(0, 540));
    assert_eq!(s.local(), (0, 540));
}

#[test]
fn fast_flick_past_neighbour_lands_on_its_far_edge() {
    assert_eq!(pair().move_by(100_000, 0), switched(2559, 540));
}

#[test]
fn edge_without_neighbour_clamps() {
    assert_eq!(pair().move_by(-5000, -5000), within(0, 0));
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
    let mut s = sw(r(0, 0, 100, 100), r(100, 0, 100, 100));
    s.move_by(49, -50); // (99, 0) top-right pixel
    assert_eq!(s.move_by(5, -5), switched(4, 0));
}

#[test]
fn a_monitor_meeting_ours_only_at_a_corner_is_not_crossed_into() {
    // The peer's second monitor touches our top-right corner and nothing else.
    let mut s = Switcher::new(
        vec![r(0, 0, 100, 100)],
        vec![r(-100, 0, 100, 100), r(100, -100, 100, 100)],
    )
    .unwrap();
    s.set_mine(99, 0);
    assert_eq!(s.move_by(5, -5), within(99, 0));
}

#[test]
fn a_diagonal_move_out_through_a_bottom_edge_crosses() {
    // The path leaves through the bottom, so the sideways probe stays on our own monitor.
    let mut s = sw(r(0, 0, 100, 100), r(0, 100, 100, 100));
    s.set_mine(50, 90);
    assert_eq!(s.move_by(20, 30), switched(70, 20));
    s.set_mine(50, 99);
    assert_eq!(s.move_by(1, 3), switched(51, 2));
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

/// Every `exit_push` behaviour, pinned before the 1:1 rewrite, with what 1:1 changed:
/// (monitors, pos, push, result).
///
/// Kept: a push off an edge with no monitor directly across it leaves, and inside the screen or at
/// a seam it stays.
/// Changed: an exit facing a hole used to carry the cursor on to the box edge (the delta grew by
/// the distance) so the box neighbour was picked; with 1:1 the cursor leaves from where it is,
/// the delta is the raw push, and a hole has nothing across it. A monitor further along, across a gap,
/// used to block the push, but the peer may sit in that gap. The no-monitors fallback to the
/// whole box and the carry saturation went with the box size: the engine always has monitors.
#[test]
fn exit_push_table() {
    type Case<'a> = (&'a [Rect], (i32, i32), (i32, i32), (i32, i32));
    let top = l_top_hole();
    let bottom = l_bottom_hole();
    let stacked = [r(0, 0, 1000, 600), r(0, 600, 1000, 600)];
    let gap = [r(0, 0, 100, 100), r(200, 0, 100, 100)];
    let one = [r(0, 0, 100, 50)];
    #[rustfmt::skip]
    let table: Vec<Case> = vec![
        // one monitor: the plain rule
        (&one, (99, 20), (5, 0), (5, 0)),
        (&one, (98, 20), (5, 0), (0, 0)),
        (&one, (50, 0), (0, -3), (0, -3)),
        (&one, (0, 20), (3, 0), (0, 0)),
        (&one, (0, 20), (-3, 0), (-3, 0)),
        (&one, (50, 20), (0, 0), (0, 0)),
        // a diagonal push at a corner leaves on both axes
        (&one, (99, 0), (4, -4), (4, -4)),
        // hole above the laptop: CHANGED, was (0, -184), the carry to the box top
        (&top, (500, 180), (0, -4), (0, -4)),
        (&top, (500, 300), (0, -4), (0, 0)),
        (&top, (0, 500), (-4, 0), (-4, 0)),
        (&top, (1439, 500), (4, 0), (0, 0)),
        (&top, (2000, 0), (0, -4), (0, -4)),
        (&top, (3359, 500), (4, 0), (4, 0)),
        (&top, (500, 1079), (0, 4), (0, 4)),
        // the display's left edge above the laptop faces the hole: CHANGED, was (-1444, 0)
        (&top, (1440, 100), (-4, 0), (-4, 0)),
        // hole below the laptop: CHANGED, was (0, 184)
        (&bottom, (500, 899), (0, 4), (0, 4)),
        (&bottom, (1439, 500), (4, 0), (0, 0)),
        (&bottom, (0, 500), (-4, 0), (-4, 0)),
        // stacked monitors: the seam is no exit
        (&stacked, (10, 599), (0, 5), (0, 0)),
        (&stacked, (10, 600), (0, -5), (0, 0)),
        (&stacked, (10, 0), (0, -5), (0, -5)),
        (&stacked, (10, 1199), (0, 5), (0, 5)),
        // a monitor further along, across a gap, does not block: the peer may be in the gap
        (&gap, (99, 50), (5, 0), (5, 0)),
        (&gap, (200, 50), (-5, 0), (-5, 0)),
    ];
    for (m, pos, push, want) in table {
        assert_eq!(exit_push(m, pos, push), want, "{m:?} {pos:?} {push:?}");
    }
}

#[test]
fn an_edge_across_nothing_is_a_wall() {
    // The peer is 1440 tall, this laptop 1080: below y = 1080 the peer's left edge has nothing
    // across it, a dead zone as on Windows, where it used to map proportionally onto the laptop.
    let mut s = pair();
    s.move_by(1000, 0); // onto the peer
    s.move_by(0, 600); // peer y = 1140
    assert_eq!(s.move_by(-5000, 0), within(0, 1140));
    s.move_by(0, -400); // peer y = 740, beside the laptop
    assert_eq!(
        s.move_by(-5000, 0),
        switched(0, 740),
        "same global y, flicked to the far edge"
    );
}

#[test]
fn tall_mac_beside_short_pc_crosses_only_beside_the_pc() {
    let mut s = sw(r(0, 0, 3840, 2160), r(3840, 0, 1920, 1080));
    s.set_mine(3839, 1959);
    assert_eq!(s.move_by(5, 0), within(3839, 1959), "below the PC: a wall");
    s.set_mine(3839, 979);
    assert_eq!(s.move_by(5, 0), switched(4, 979), "1:1, not scaled");
    assert_eq!(s.move_by(-6, 0), switched(3838, 979));
}

#[test]
fn the_peer_may_sit_above_or_below() {
    let mut s = sw(r(0, 0, 100, 100), r(0, 100, 200, 200));
    s.set_mine(50, 99);
    assert_eq!(s.move_by(0, 1), switched(50, 0), "x is the same global x");
    assert_eq!(s.move_by(0, -1), switched(50, 99));
    s.set_mine(99, 99);
    assert_eq!(s.move_by(1, 0), within(99, 99), "nothing right of the laptop");
}

/// Laptop 1000x600 and the peer's 800x600 screen shifted 200 down against its right edge.
fn offset() -> Switcher {
    sw(r(0, 0, 1000, 600), r(1000, 200, 800, 600))
}

#[test]
fn an_offset_desk_crosses_at_the_same_global_coordinate() {
    let mut s = offset();
    s.set_mine(999, 300);
    assert_eq!(s.move_by(1, 0), switched(0, 100), "global y 300 is peer y 100");
    assert_eq!(s.move_by(-1, 0), switched(999, 300), "and back to the same pixel");
}

#[test]
fn a_wall_outside_the_shared_span_is_a_dead_zone() {
    let mut s = offset();
    // The laptop's right edge above y = 200 and the peer's below y = 600 face nothing.
    s.set_mine(999, 100);
    assert_eq!(s.move_by(1, 0), within(999, 100));
    assert_eq!(s.move_by(50, 0), within(999, 100));
    s.set_mine(999, 199);
    assert_eq!(s.move_by(1, 0), within(999, 199), "the last wall pixel");
    s.set_mine(999, 200);
    assert_eq!(s.move_by(1, 0), switched(0, 0), "the first shared pixel");
    s.set_mine(999, 599);
    assert_eq!(s.move_by(1, 0), switched(0, 399), "the last shared pixel");
    // A diagonal push off the shared span keeps the cursor on its own screen's edge.
    s.set_mine(999, 100);
    assert_eq!(s.move_by(5, 5), within(999, 105));
}

#[test]
fn a_diagonal_exit_beside_the_peer_lands_beside_it() {
    let mut s = offset();
    s.set_mine(999, 590);
    assert_eq!(
        s.move_by(5, 30),
        switched(4, 420),
        "the global point it was heading for"
    );
}

/// The laptop panel low on the left and a display high on the right (a hole above the panel),
/// with a peer to the right of the display.
fn l_beside_peer() -> Switcher {
    Switcher::new(
        vec![r(0, 180, 1440, 900), r(1440, 0, 1920, 1080)],
        vec![r(3360, 0, 800, 1080)],
    )
    .unwrap()
}

#[test]
fn a_hole_has_nothing_across_it() {
    let mut s = l_beside_peer();
    // Over the panel the exit is up into the hole: no peer there, so the cursor stays.
    s.set_mine(500, 180);
    assert_eq!(s.move_by(0, -4), within(500, 180));
    // Through the seam between the panel and the display, the cursor just moves on.
    s.set_mine(1439, 500);
    assert_eq!(s.move_by(1, 0), within(1440, 500));
    // Off the display's right edge the peer is across it.
    s.set_mine(3359, 500);
    assert_eq!(s.move_by(1, 0), switched(0, 500));
    // A cursor placed in the hole lands on the nearest monitor.
    s.set_mine(100, 10);
    assert_eq!(s.local(), (100, 180));
}

#[test]
fn a_fast_flick_stops_at_the_same_wall_as_a_slow_push() {
    // A's right edge faces a hole; only B, below and to the right, touches the peer.
    let mut s = Switcher::new(
        vec![r(0, 0, 100, 100), r(100, 100, 100, 100)],
        vec![r(200, 0, 100, 300)],
    )
    .unwrap();
    s.set_mine(99, 10);
    assert_eq!(s.move_by(200, 0), within(99, 10));
    // Across a seam between two of this computer's monitors, a flick carries on to the peer.
    let mut s = Switcher::new(vec![r(0, 0, 100, 100), r(100, 0, 100, 100)], vec![r(200, 0, 100, 100)]).unwrap();
    s.set_mine(50, 50);
    assert_eq!(s.move_by(300, 0), switched(99, 50));
    // The peer between two of this computer's monitors is not jumped over, except by a drag, which never crosses.
    let mut s = Switcher::new(vec![r(0, 0, 100, 100), r(200, 0, 100, 100)], vec![r(100, 0, 100, 100)]).unwrap();
    s.set_mine(99, 50);
    assert_eq!(s.drag_by(150, 0), (249, 50));
    s.set_mine(99, 50);
    assert_eq!(s.move_by(150, 0), switched(99, 50));
}

#[test]
fn a_diagonal_move_round_a_notch_stays_on_this_computer() {
    // The peer sits in the notch of an L; the move passes below it, from the top monitor to the far one.
    let mut s = Switcher::new(
        vec![r(0, 0, 100, 100), r(0, 100, 100, 100), r(100, 100, 100, 100)],
        vec![r(100, 0, 100, 100)],
    )
    .unwrap();
    s.set_mine(95, 95);
    assert_eq!(s.move_by(10, 30), within(105, 125));
}

#[test]
fn a_diagonal_flick_through_a_notch_the_peer_fills_crosses_like_a_slow_push() {
    // This computer's monitors meet only at a corner; the peer sits in the notch beside it.
    let mut s = Switcher::new(
        vec![r(0, 0, 100, 100), r(100, 100, 100, 100)],
        vec![r(100, 0, 100, 100)],
    )
    .unwrap();
    s.set_mine(99, 50);
    assert_eq!(s.move_by(1, 0), switched(0, 50), "a slow push crosses");
    s.set_mine(99, 50);
    assert_eq!(
        s.move_by(10, 55),
        switched(9, 99),
        "so does a flick whose path passes the peer"
    );
    // A one-pixel step through the corner itself stays on this computer.
    s.set_mine(99, 99);
    assert_eq!(s.move_by(1, 1), within(100, 100));
}

#[test]
fn a_flick_past_part_of_a_shared_edge_crosses_into_the_notch_the_peer_fills() {
    // This computer's monitors share the lower half of an edge; the peer sits beside the upper half.
    let mut s = Switcher::new(
        vec![r(0, 0, 100, 100), r(100, 50, 100, 100)],
        vec![r(100, -50, 100, 100)],
    )
    .unwrap();
    s.set_mine(90, 30);
    assert_eq!(s.move_by(20, 30), switched(10, 99), "the path leaves through the peer");
    // Straight across the shared part stays on this computer.
    s.set_mine(90, 80);
    assert_eq!(s.move_by(20, 0), within(110, 80));
}

#[test]
fn a_flick_that_lands_on_no_monitor_crosses_where_its_path_leaves() {
    // The peer sits beside the upper half of our right edge; the flick ends below it, off every monitor.
    let mut s = sw(r(0, 0, 1920, 1080), r(1920, 0, 1920, 540));
    s.set_mine(1900, 500);
    assert_eq!(s.move_by(40, 60), switched(20, 539), "the path leaves through the peer");
    // Below the peer the same flick stops at the wall, nearest the target.
    s.set_mine(1900, 700);
    assert_eq!(s.move_by(40, 60), within(1919, 760));
}

#[test]
fn a_flick_to_a_far_monitor_crosses_into_the_peer_its_path_passes() {
    // A and B do not touch; C joins them along the top, and the peer sits below C.
    let mine = vec![r(0, 0, 1000, 1000), r(1000, 0, 1000, 500), r(2000, 0, 1000, 1000)];
    let mut s = Switcher::new(mine, vec![r(1000, 500, 1000, 500)]).unwrap();
    s.set_mine(990, 900);
    assert_eq!(s.move_by(11, -8), switched(1, 392), "a slow push crosses");
    s.set_mine(990, 900);
    assert_eq!(s.move_by(1100, -800), switched(999, 0), "so does a flick onto B");
}

#[test]
fn a_flick_across_two_monitors_crosses_into_the_peer_its_path_passes_after_the_first() {
    // A and B meet; C is far to the right, and the peer sits in the gap below the path's start.
    let mine = vec![r(0, 0, 100, 100), r(100, 0, 100, 100), r(400, 0, 100, 100)];
    let mut s = Switcher::new(mine, vec![r(200, 50, 100, 50)]).unwrap();
    s.set_mine(199, 60);
    assert_eq!(
        s.move_by(1, 0),
        switched(0, 10),
        "a slow push from where the path leaves B crosses"
    );
    s.set_mine(50, 90);
    assert_eq!(s.move_by(400, -80), switched(99, 0), "so does a flick onto C");
}

#[test]
fn a_two_monitor_peer_is_entered_by_whichever_monitor_is_across() {
    // This laptop 1000x600; the peer's monitors: 800x300 high at y 0 and 800x300 low at y 300,
    // plus a third monitor beyond the peer's span.
    let mut s = Switcher::new(
        vec![r(0, 0, 1000, 600)],
        vec![r(1000, 0, 800, 300), r(1000, 300, 800, 300), r(1800, 300, 400, 300)],
    )
    .unwrap();
    s.set_mine(999, 100);
    assert_eq!(s.move_by(1, 0), switched(0, 100));
    s.set_mine(999, 450);
    assert_eq!(s.move_by(1, 0), switched(0, 450));
    // Moving on inside the peer crosses the seam between its monitors and its box edge.
    assert_eq!(
        s.move_by(900, 0),
        within(900, 450),
        "into the third monitor, still the peer"
    );
    assert_eq!(s.move_by(-5000, 0), switched(0, 450), "flicked across, on its far edge");
}

#[test]
fn the_round_trip_returns_to_the_same_pixel() {
    for (mine, theirs) in [
        (vec![r(0, 0, 1000, 600)], vec![r(1000, 200, 800, 600)]),
        (vec![r(0, 0, 1000, 600)], vec![r(-300, -400, 300, 700)]),
        (vec![r(0, 0, 1000, 600)], vec![r(100, 600, 500, 500)]),
        (vec![r(0, 0, 500, 500), r(500, 0, 500, 300)], vec![r(1000, 0, 800, 600)]),
    ] {
        let mut s = Switcher::new(mine.clone(), theirs.clone()).unwrap();
        for (x, y, dx, dy) in [
            (999, 250, 1, 0),
            (500, 0, 0, -1),
            (-1, 0, -1, 0),
            (200, 599, 0, 1),
            (499, 100, 1, 0),
        ] {
            s.set_mine(x, y);
            let before = (s.on_peer, s.pos);
            let Move::Switched { .. } = s.move_by(dx, dy) else {
                continue;
            };
            assert_ne!(s.on_peer, before.0);
            assert!(
                matches!(s.move_by(-dx, -dy), Move::Switched { .. }),
                "{mine:?} {theirs:?}"
            );
            assert_eq!(
                (s.on_peer, s.pos),
                before,
                "A to B to A: {mine:?} {theirs:?} from ({x},{y})"
            );
        }
    }
}

#[test]
fn only_this_computer_and_its_peer_are_sides_and_each_may_have_several_monitors() {
    const A: PeerId = PeerId([1; 16]);
    const B: PeerId = PeerId([2; 16]);
    let screens = |n: i32, peer| {
        (0..n).map(move |i| DeskScreen {
            peer,
            name: String::new(),
            x: i * 10 + if peer == B { 1000 } else { 0 },
            y: 0,
            w: 10,
            h: 10,
        })
    };
    let desk = |screens| Desk {
        version: 1,
        author: A,
        screens,
    };
    let two = desk(screens(2, A).chain(screens(3, B)).collect());
    let (m, t) = desk_sides(&two, A, B).unwrap();
    assert_eq!((m.len(), t.len()), (2, 3));
    assert_eq!(
        desk_sides(&desk(screens(17, A).chain(screens(1, B)).collect()), A, B),
        Err(LayoutError::TooManyScreens)
    );
    assert_eq!(
        desk_sides(&two, A, A),
        Err(LayoutError::NotThisPair),
        "a computer is not its own peer"
    );
    assert_eq!(
        Switcher::new(vec![], vec![r(0, 0, 1, 1)]).err(),
        Some(LayoutError::NotThisPair)
    );
}

#[test]
fn every_layout_problem_has_its_own_sentence_and_only_straight_edges_touch() {
    let sentences: Vec<String> = [
        LayoutError::ZeroSize,
        LayoutError::OutOfRange,
        LayoutError::Overlap,
        LayoutError::NotThisPair,
        LayoutError::TooManyScreens,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert!(sentences.iter().all(|t| !t.is_empty()));
    assert_eq!(sentences.iter().collect::<std::collections::HashSet<_>>().len(), 5);
    // A step that is no one of the four straight directions never crosses to the neighbour.
    let (a, b) = (r(0, 0, 10, 10), r(10, 0, 10, 10));
    assert!(a.adjacent(&b, 1, 0));
    assert!(!a.adjacent(&b, 1, 1) && !a.adjacent(&b, 0, 0) && !a.adjacent(&b, 2, 0));
}

#[test]
fn a_computer_with_no_monitor_that_has_a_size_leaves_the_cursor_where_it_is() {
    let nowhere = |_| None::<((), Rect)>;
    assert_eq!(walk(&[], (5, 5), (3, 0), nowhere), ((5, 5), None));
    assert_eq!(walk(&[r(0, 0, 0, 0)], (5, 5), (3, 0), nowhere), ((5, 5), None));
}
