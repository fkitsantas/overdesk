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

#[test]
fn every_layout_problem_has_its_own_sentence_and_only_straight_edges_touch() {
    let sentences: Vec<String> = [
        LayoutError::ZeroSize,
        LayoutError::OutOfRange,
        LayoutError::Overlap,
        LayoutError::NotThisPair,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert!(sentences.iter().all(|t| !t.is_empty()));
    assert_eq!(sentences.iter().collect::<std::collections::HashSet<_>>().len(), 4);
    // A step that is no one of the four straight directions never crosses to the neighbour.
    let (a, b) = (r(0, 0, 10, 10), r(10, 0, 10, 10));
    assert!(touches(&a, &b, 1, 0));
    assert!(!touches(&a, &b, 1, 1) && !touches(&a, &b, 0, 0) && !touches(&a, &b, 2, 0));
}
