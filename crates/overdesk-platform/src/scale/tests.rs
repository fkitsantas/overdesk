use super::*;
use crate::input::Subpixel;

/// A rectangle of OS pixels.
fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// A 1080p monitor at 100% and a 4K monitor at 150% to its right.
fn side_by_side() -> Map {
    Map::tiled(&[(r(0, 0, 1920, 1080), 96), (r(1920, 0, 3840, 2160), 144)])
}

fn logical(m: &Map) -> Vec<Rect> {
    m.rects().collect()
}

#[test]
fn a_hundred_and_a_hundred_and_fifty_percent_side_by_side_sit_flush_in_logical_units() {
    let m = side_by_side();
    assert_eq!(logical(&m), [r(0, 0, 1920, 1080), r(1920, 0, 2560, 1440)]);
    assert_eq!(m.size(), (4480, 1440));
}

#[test]
fn the_primary_may_be_the_scaled_one() {
    let m = Map::tiled(&[(r(3840, 0, 1920, 1080), 96), (r(0, 0, 3840, 2160), 144)]);
    assert_eq!(logical(&m), [r(2560, 0, 1920, 1080), r(0, 0, 2560, 1440)]);
}

#[test]
fn a_point_maps_by_the_monitor_that_holds_it() {
    let m = side_by_side();
    assert_eq!(m.logical_point((100, 50)), (100, 50));
    assert_eq!(m.logical_point((1920, 0)), (1920, 0));
    assert_eq!(m.logical_point((1920 + 300, 150)), (1920 + 200, 100));
    assert_eq!(
        m.logical_point((5759, 2159)),
        (4479, 1439),
        "the last pixel of the 4K monitor"
    );
    assert_eq!(m.physical_point((1920 + 200, 100)), (1920 + 300, 150));
    assert_eq!(m.physical_point((4479, 1439)), (5759, 2159));
}

#[test]
fn a_monitor_above_goes_above_and_the_corner_returns_to_zero() {
    // A 150% 1440p monitor (1707 x 960 logical) above a 100% one, flush left.
    let m = Map::tiled(&[(r(0, 0, 1920, 1080), 96), (r(0, -1440, 2560, 1440), 144)]);
    assert_eq!(logical(&m), [r(0, 960, 1920, 1080), r(0, 0, 1707, 960)]);
    assert_eq!(m.size(), (1920, 2040));
    assert_eq!(m.logical_point((10, -1)), (7, 959), "just above the primary's top edge");
    assert_eq!(m.logical_point((10, 0)), (10, 960));
}

#[test]
fn a_monitor_below_goes_below_and_slides_by_the_offset_in_the_placed_ones_scale() {
    // A 100% monitor 600 px right of the left edge of a 150% primary, under it.
    let m = Map::tiled(&[(r(0, 0, 3840, 2160), 144), (r(600, 2160, 1920, 1080), 96)]);
    assert_eq!(logical(&m), [r(0, 0, 2560, 1440), r(400, 1440, 1920, 1080)]);
}

#[test]
fn a_monitor_hangs_off_the_one_it_touches_not_off_the_primary() {
    let m = Map::tiled(&[
        (r(0, 0, 1920, 1080), 96),
        (r(1920, 0, 3840, 2160), 144),
        (r(2520, 2160, 1920, 1080), 96),
    ]);
    assert_eq!(logical(&m)[2], r(2320, 1440, 1920, 1080));
}

#[test]
fn two_monitors_sharing_an_edge_above_a_scaled_one_never_overlap() {
    // C also sits over the scaled A, whose own scale would put it on top of B.
    let m = Map::tiled(&[
        (r(0, 0, 2880, 1800), 144),
        (r(0, -1080, 1920, 1080), 96),
        (r(1920, -1080, 1920, 1080), 96),
    ]);
    assert_eq!(
        logical(&m),
        [r(0, 1080, 1920, 1200), r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080)]
    );
    let all = logical(&m);
    assert!(
        all.iter()
            .enumerate()
            .all(|(i, a)| all[i + 1..].iter().all(|b| !a.overlaps(b)))
    );
}

#[test]
fn a_monitor_left_of_the_primary_has_a_negative_origin_in_pixels_only() {
    let m = Map::tiled(&[(r(-1920, 0, 1920, 1080), 96), (r(0, 0, 1920, 1080), 96)]);
    assert_eq!(logical(&m), [r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080)]);
    assert_eq!(m.logical_point((-1, 5)), (1919, 5));
    assert_eq!(m.physical_point((0, 5)), (-1920, 5));
}

#[test]
fn a_monitor_slides_along_the_shared_edge_by_the_offset_in_the_placed_ones_scale() {
    // A 100% monitor starting 300 px below the top of a 150% one that is left of it.
    let m = Map::tiled(&[(r(0, 0, 3840, 2160), 144), (r(3840, 300, 1920, 1080), 96)]);
    assert_eq!(logical(&m), [r(0, 0, 2560, 1440), r(2560, 200, 1920, 1080)]);
    // The same, placed to the left of a 100% primary.
    let m = Map::tiled(&[(r(0, 0, 1920, 1080), 96), (r(-3840, 300, 3840, 2160), 144)]);
    assert_eq!(logical(&m), [r(2560, 0, 1920, 1080), r(0, 300, 2560, 1440)]);
}

#[test]
fn a_chain_of_monitors_places_each_against_the_one_before() {
    let m = Map::tiled(&[
        (r(3840, 0, 1920, 1080), 96),
        (r(0, 0, 3840, 2160), 144),
        (r(-1920, 0, 1920, 1080), 96),
    ]);
    // The 150% primary at the origin, its right neighbour and the one left of the primary found second.
    assert_eq!(
        logical(&m),
        [r(4480, 0, 1920, 1080), r(1920, 0, 2560, 1440), r(0, 0, 1920, 1080)]
    );
}

#[test]
fn a_monitor_that_touches_no_other_goes_by_its_scaled_offset_from_the_primary() {
    let m = Map::tiled(&[(r(0, 0, 1920, 1080), 96), (r(2400, 120, 1920, 1080), 96)]);
    assert_eq!(logical(&m), [r(0, 0, 1920, 1080), r(2400, 120, 1920, 1080)]);
}

#[test]
fn a_corner_touch_is_not_an_edge() {
    let m = Map::tiled(&[(r(0, 0, 1000, 1000), 96), (r(1000, 1000, 1000, 1000), 96)]);
    assert_eq!(logical(&m)[1], r(1000, 1000, 1000, 1000));
}

#[test]
fn a_point_in_a_hole_goes_to_the_nearest_monitor() {
    // L-shape: the bottom right is empty.
    let m = Map::tiled(&[(r(0, 0, 1000, 1000), 96), (r(1000, 0, 1000, 500), 96)]);
    assert_eq!(m.logical_point((1500, 800)), (1500, 499));
    assert_eq!(m.logical_point((-50, -50)), (0, 0));
    assert_eq!(m.physical_point((1999, 900)), (1999, 499));
}

#[test]
fn no_monitors_leave_points_and_motion_alone() {
    let m = Map::tiled(&[]);
    assert_eq!(
        (m.logical_point((7, -8)), m.physical_point((-9, 10))),
        ((7, -8), (-9, 10))
    );
    assert_eq!(m.delta((0, 0), 3, -4), (3.0, -4.0));
    assert_eq!(m.size(), (0, 0));
}

#[test]
fn a_physical_point_round_trips_within_a_pixel_on_every_monitor() {
    let monitors = [
        (r(0, 0, 1920, 1080), 96),
        (r(1920, -300, 3840, 2160), 144),
        (r(-2560, 200, 2560, 1440), 120),
        (r(1920, 1860, 2560, 1440), 192),
    ];
    let m = Map::tiled(&monitors);
    for (rect, _) in monitors {
        for y in (rect.y..rect.bottom() as i32).step_by(7) {
            for x in (rect.x..rect.right() as i32).step_by(11) {
                let back = m.physical_point(m.logical_point((x, y)));
                assert!(
                    (back.0 - x).abs() <= 1 && (back.1 - y).abs() <= 1,
                    "{x},{y} came back as {back:?}"
                );
            }
        }
    }
}

#[test]
fn a_logical_point_round_trips_exactly() {
    let m = side_by_side();
    for rect in m.rects() {
        for y in (rect.y..rect.bottom() as i32).step_by(13) {
            for x in (rect.x..rect.right() as i32).step_by(17) {
                assert_eq!(m.logical_point(m.physical_point((x, y))), (x, y));
            }
        }
    }
}

#[test]
fn motion_is_scaled_by_the_monitor_the_cursor_is_on() {
    let m = side_by_side();
    assert_eq!(m.delta((10, 10), 30, -30), (30.0, -30.0));
    assert_eq!(m.delta((2000, 10), 30, -30), (20.0, -20.0));
    assert_eq!(
        m.delta((10_000, 10), 3, 3),
        (2.0, 2.0),
        "past the end: the nearest monitor"
    );
}

#[test]
fn motion_in_steps_of_one_pixel_loses_nothing_to_rounding() {
    let m = side_by_side();
    let mut carry = Subpixel::default();
    let mut total = (0, 0);
    for _ in 0..300 {
        let (fx, fy) = m.delta((3000, 100), 1, -1);
        let (x, y) = carry.feed(fx, fy);
        total = (total.0 + x, total.1 + y);
    }
    assert_eq!(total, (200, -200));
}

#[test]
fn one_scale_for_the_whole_desktop() {
    let m = Map::single(r(0, 0, 3840, 2160), 144);
    assert_eq!(m.logical_point((3000, 1500)), (2000, 1000));
    assert_eq!(m.physical_point((2000, 1000)), (3000, 1500));
    assert_eq!(m.logical_point((3839, 2159)), (2559, 1439));
}

#[test]
fn the_last_unit_is_the_last_pixel_at_every_scale() {
    for dpi in [96, 120, 144, 192, 288] {
        let m = Map::single(r(0, 0, 3840, 2160), dpi);
        let (w, h) = m.size();
        let last = (w as i32 - 1, h as i32 - 1);
        assert_eq!(m.physical_point(last), (3839, 2159), "{dpi}");
        assert_eq!(m.logical_point((3839, 2159)), last, "{dpi}");
    }
    let m = Map::single(r(0, 0, 3840, 2160), 192);
    assert_eq!(m.physical_point((1918, 1079)), (3836, 2159), "each axis by itself");
    // Each monitor of a tiled desktop has its own last pixel.
    let m = Map::tiled(&[(r(0, 0, 3840, 2160), 192), (r(3840, 0, 3840, 2160), 288)]);
    assert_eq!(m.physical_point((1919, 0)), (3839, 0));
    assert_eq!(m.physical_point((1920, 0)), (3840, 0));
    assert_eq!(m.physical_point((1920 + 1279, 719)), (7679, 2159));
}

#[test]
fn x11_monitors_stay_flush_after_scaling() {
    let m = Map::single(r(0, 0, 3840, 1080), 144);
    let (a, b) = (m.rect(r(0, 0, 1921, 1080)), m.rect(r(1921, 0, 1919, 1080)));
    assert_eq!((a.x, a.right()), (0, i64::from(b.x)), "no gap, no overlap");
    assert_eq!(b.right(), 2560);
    assert_eq!((a.h, b.h), (720, 720));
}

#[test]
fn a_rectangle_is_mapped_from_the_origin_of_its_piece_on_both_axes() {
    let m = Map::single(r(100, 50, 3840, 2160), 144);
    assert_eq!(m.rect(r(100, 50, 3840, 2160)), r(0, 0, 2560, 1440));
    assert_eq!(m.rect(r(100 + 900, 50 + 600, 300, 150)), r(600, 400, 200, 100));
}

#[test]
fn a_desktop_at_100_percent_maps_to_itself() {
    let m = Map::single(r(0, 0, 1920, 1080), 96);
    assert_eq!(m.logical_point((1234, 567)), (1234, 567));
    assert_eq!(m.rect(r(10, 20, 30, 40)), r(10, 20, 30, 40));
}

#[test]
fn a_broken_dpi_counts_as_100_percent() {
    for dpi in [0, 1, 23, 2049, u32::MAX] {
        assert_eq!(
            Map::single(r(0, 0, 100, 100), dpi).logical_point((50, 50)),
            (50, 50),
            "{dpi}"
        );
    }
    assert_eq!(
        Map::single(r(0, 0, 100, 100), 24).logical_point((50, 50)),
        (200, 200),
        "24 dpi is the smallest: four times larger"
    );
}

#[test]
fn hostile_coordinates_saturate_instead_of_wrapping() {
    let m = side_by_side();
    assert_eq!(m.logical_point((i32::MAX, i32::MIN)), (4479, 0));
    let (x, y) = m.physical_point((i32::MIN, i32::MAX));
    assert!(
        (0..5760).contains(&x) && (0..2160).contains(&y),
        "{x},{y} lies on some monitor"
    );
    let far = Map::tiled(&[
        (r(i32::MAX - 10, i32::MIN, u32::MAX, u32::MAX), 24),
        (r(0, 0, 10, 10), 2048),
    ]);
    let _ = (
        far.size(),
        far.logical_point((1, 1)),
        far.physical_point((1, 1)),
        far.delta((0, 0), i32::MAX, i32::MIN),
    );
}

#[test]
fn only_sixteen_monitors_count() {
    let many: Vec<_> = (0..20).map(|i| (r(i * 100, 0, 100, 100), 96)).collect();
    let m = Map::tiled(&many);
    assert_eq!(m.rects().count(), 16);
    assert_eq!(m.size(), (1600, 100));
}

#[test]
fn rounding_goes_to_the_nearest_with_halves_away_from_zero() {
    assert_eq!(
        [
            mul_div(3, 96, 144),
            mul_div(-3, 96, 144),
            mul_div(1, 96, 192),
            mul_div(-1, 96, 192)
        ],
        [2, -2, 1, -1]
    );
    assert_eq!(mul_div(0, 96, 144), 0);
    assert_eq!(mul_div(5, 96, 144), 3);
}

#[test]
fn the_x11_scale_is_the_last_xft_dpi_line_and_never_below_100_percent() {
    let text = |s: &str| xft_dpi(s.as_bytes());
    assert_eq!(text("Xft.antialias:\t1\nXft.dpi:\t144\nXft.hinting: 1\n"), Some(144));
    assert_eq!(
        text("Xft.dpi: 120\nXft.dpi:\t168.4\n"),
        Some(168),
        "the last wins, rounded"
    );
    assert_eq!(text("  Xft.dpi:96"), Some(96));
    assert_eq!(text("Xft.dpi: 72"), Some(96), "never smaller than 100%");
    assert_eq!(text("Xft.dpi: 99999"), Some(2048));
    assert_eq!(text("*Xft.dpi: 144\nXft.dpix: 144\nXft.dpi: lots\n"), None);
    assert_eq!(text("Xft.dpi: NaN"), None);
    assert_eq!(text("Xft.dpi: -3"), None);
    assert_eq!(text(""), None);
    assert_eq!(xft_dpi(&[0xff, 0xfe]), None, "not UTF-8");
    assert_eq!(
        xft_dpi(b"! caf\xe9\nXft.dpi: 192\n"),
        Some(192),
        "a Latin-1 line elsewhere is skipped"
    );
}

#[test]
fn an_empty_monitor_never_makes_a_point_panic() {
    let map = Map::tiled(&[(r(0, 0, 0, 0), 96)]);
    assert_eq!(map.physical_point((5, 5)), (0, 0));
}

#[test]
fn without_pieces_a_rectangle_passes_through() {
    assert_eq!(Map::empty().rect(r(-5, 7, 30, 40)), r(-5, 7, 30, 40));
}
