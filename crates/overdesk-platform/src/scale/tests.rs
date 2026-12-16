use super::*;
use crate::input::Subpixel;

/// A rectangle in OS units.
fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// One pixel per unit: Windows and X11.
const ONE: Scale = (1, 1);
/// A Retina display: two pixels per point.
const RETINA: Scale = (3024, 1512);

/// A 14-inch Retina MacBook (1512 x 982 points, 3024 x 1964 pixels) and a 4K display at 1x to its right.
fn mac() -> Map {
    Map::tiled(&[(r(0, 0, 1512, 982), RETINA), (r(1512, 0, 3840, 2160), ONE)])
}

fn desk(m: &Map) -> Vec<Rect> {
    m.rects().collect()
}

#[test]
fn a_retina_display_is_its_backing_pixels_and_a_1x_one_its_points() {
    let m = mac();
    assert_eq!(desk(&m), [r(0, 0, 3024, 1964), r(3024, 0, 3840, 2160)]);
    assert_eq!(m.size(), (6864, 2160));
}

#[test]
fn windows_monitors_keep_their_pixels_and_their_arrangement() {
    // A 1920 x 1080 laptop (whatever its scale: Windows reports pixels) left of a 4K primary, lower down.
    let m = Map::tiled(&[(r(0, 0, 3840, 2160), ONE), (r(-1920, 500, 1920, 1080), ONE)]);
    assert_eq!(desk(&m), [r(1920, 0, 3840, 2160), r(0, 500, 1920, 1080)]);
    assert_eq!(m.size(), (5760, 2160));
    assert_eq!(m.desk_point((-1, 600)), (1919, 600), "the laptop's last column");
    assert_eq!(m.desk_point((0, 0)), (1920, 0));
    assert_eq!(m.os_point((1919, 600)), (-1, 600));
}

#[test]
fn the_primary_may_be_the_scaled_one() {
    let m = Map::tiled(&[(r(1512, 0, 1920, 1080), ONE), (r(0, 0, 1512, 982), RETINA)]);
    assert_eq!(desk(&m), [r(3024, 0, 1920, 1080), r(0, 0, 3024, 1964)]);
}

#[test]
fn a_point_maps_by_the_display_that_holds_it_with_its_fraction() {
    let m = mac();
    assert_eq!(m.desk_of((100.0, 50.0)), (200.0, 100.0));
    assert_eq!(m.desk_of((100.5, 50.25)), (201.0, 100.5), "half a point is a pixel");
    assert_eq!(m.desk_of((1512.0 + 300.0, 150.0)), (3024.0 + 300.0, 150.0));
    assert_eq!(m.os_of((201.0, 100.5)), (100.5, 50.25));
    assert_eq!(m.os_of((3024.0 + 300.0, 150.0)), (1812.0, 150.0));
}

#[test]
fn the_last_point_is_the_last_pixel_both_ways() {
    let m = mac();
    assert_eq!(m.desk_of((1511.0, 981.0)), (3023.0, 1963.0));
    assert_eq!(m.desk_of((1511.6, 981.9)), (3023.0, 1963.0));
    assert_eq!(m.os_of((3023.0, 1963.0)), (1511.0, 981.0));
    assert_eq!(m.os_of((3022.0, 1962.0)), (1511.0, 981.0), "a point covers two pixels");
    assert_eq!(m.desk_of((5351.0, 2159.0)), (6863.0, 2159.0));
}

#[test]
fn crossing_between_displays_of_one_computer_stays_on_the_shared_edge() {
    let m = mac();
    // The Retina's last column and the 1x display's first are neighbours on the pixel plane too.
    let (left, _) = m.desk_of((1511.0, 10.0));
    let (right, _) = m.desk_of((1512.0, 10.0));
    assert_eq!(right - left, 1.0);
}

#[test]
fn a_display_above_goes_above_and_the_corner_returns_to_zero() {
    // A Retina display (1440 x 900 points) above a 1x one, flush left.
    let m = Map::tiled(&[(r(0, 0, 1920, 1080), ONE), (r(0, -900, 1440, 900), (2, 1))]);
    assert_eq!(desk(&m), [r(0, 1800, 1920, 1080), r(0, 0, 2880, 1800)]);
    assert_eq!(m.size(), (2880, 2880));
    assert_eq!(m.desk_point((10, -1)), (20, 1799), "just above the primary's top edge");
    assert_eq!(m.desk_point((10, 0)), (10, 1800));
}

#[test]
fn a_display_below_slides_by_the_offset_in_the_placed_ones_scale() {
    let m = Map::tiled(&[(r(0, 0, 1512, 982), RETINA), (r(300, 982, 1920, 1080), ONE)]);
    assert_eq!(desk(&m), [r(0, 0, 3024, 1964), r(600, 1964, 1920, 1080)]);
}

#[test]
fn a_display_hangs_off_the_one_it_touches_not_off_the_primary() {
    let m = Map::tiled(&[
        (r(0, 0, 1920, 1080), ONE),
        (r(1920, 0, 1440, 900), (2, 1)),
        (r(2220, 900, 1920, 1080), ONE),
    ]);
    assert_eq!(desk(&m)[2], r(2520, 1800, 1920, 1080));
}

#[test]
fn two_monitors_sharing_an_edge_beside_a_smaller_scaled_one_never_overlap() {
    // A scale below one (no OS reports one today; the arithmetic allows it): C also sits over A,
    // whose own scale would put it on top of B.
    let m = Map::tiled(&[
        (r(0, 0, 2880, 1800), (2, 3)),
        (r(0, -1080, 1920, 1080), ONE),
        (r(1920, -1080, 1920, 1080), ONE),
    ]);
    let all = desk(&m);
    assert_eq!(
        all,
        [r(0, 1080, 1920, 1200), r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080)]
    );
    assert!(
        all.iter()
            .enumerate()
            .all(|(i, a)| all[i + 1..].iter().all(|b| !a.overlaps(b)))
    );
}

#[test]
fn a_chain_of_displays_places_each_against_the_one_before() {
    let m = Map::tiled(&[
        (r(1512, 0, 1920, 1080), ONE),
        (r(0, 0, 1512, 982), RETINA),
        (r(-1920, 0, 1920, 1080), ONE),
    ]);
    assert_eq!(
        desk(&m),
        [r(4944, 0, 1920, 1080), r(1920, 0, 3024, 1964), r(0, 0, 1920, 1080)]
    );
}

#[test]
fn a_display_that_touches_no_other_goes_by_its_scaled_offset_from_the_primary() {
    let m = Map::tiled(&[(r(0, 0, 1000, 500), (2, 1)), (r(1200, 100, 800, 600), ONE)]);
    assert_eq!(desk(&m), [r(0, 0, 2000, 1000), r(2400, 200, 800, 600)]);
}

#[test]
fn a_corner_touch_is_not_an_edge() {
    let m = Map::tiled(&[(r(0, 0, 1000, 1000), ONE), (r(1000, 1000, 1000, 1000), ONE)]);
    assert_eq!(desk(&m)[1], r(1000, 1000, 1000, 1000));
}

#[test]
fn a_point_in_a_hole_goes_to_the_nearest_monitor() {
    // L-shape: the bottom right is empty.
    let m = Map::tiled(&[(r(0, 0, 1000, 1000), ONE), (r(1000, 0, 1000, 500), ONE)]);
    assert_eq!(m.desk_point((1500, 800)), (1500, 499));
    assert_eq!(m.desk_point((-50, -50)), (0, 0));
    assert_eq!(m.os_point((1999, 900)), (1999, 499));
}

#[test]
fn no_monitors_leave_points_alone() {
    let m = Map::tiled(&[]);
    assert_eq!((m.desk_point((7, -8)), m.os_point((-9, 10))), ((7, -8), (-9, 10)));
    assert_eq!(m.scale_at((0.0, 0.0)), 1.0);
    assert_eq!(m.size(), (0, 0));
}

#[test]
fn a_point_round_trips_on_every_display() {
    let displays = [
        (r(0, 0, 1512, 982), RETINA),
        (r(1512, -300, 3840, 2160), ONE),
        (r(-1280, 200, 1280, 800), (2, 1)),
        (r(1512, 1860, 1280, 720), (3, 1)),
    ];
    let m = Map::tiled(&displays);
    for (rect, _) in displays {
        for y in (rect.y..rect.bottom() as i32).step_by(7) {
            for x in (rect.x..rect.right() as i32).step_by(11) {
                let p = (f64::from(x) + 0.25, f64::from(y) + 0.5);
                let back = m.os_of(m.desk_of(p));
                let (dx, dy) = ((back.0 - p.0).abs(), (back.1 - p.1).abs());
                // Only the last point of a display moves: it is the last pixel, which is its whole number.
                assert!(dx <= 0.25 && dy <= 0.5, "{p:?} came back as {back:?}");
            }
        }
    }
}

#[test]
fn a_pixel_round_trips_exactly() {
    let m = Map::tiled(&[(r(0, 0, 3840, 2160), ONE), (r(-1920, 500, 1920, 1080), ONE)]);
    for rect in m.rects() {
        for y in (rect.y..rect.bottom() as i32).step_by(13) {
            for x in (rect.x..rect.right() as i32).step_by(17) {
                assert_eq!(m.desk_point(m.os_point((x, y))), (x, y));
            }
        }
    }
}

#[test]
fn motion_is_scaled_by_the_display_the_cursor_is_on() {
    let m = mac();
    assert_eq!(m.scale_at((10.0, 10.0)), 2.0);
    assert_eq!(m.scale_at((2000.0, 10.0)), 1.0);
    assert_eq!(m.scale_at((-500.0, 10.0)), 2.0, "past the edge: the nearest display");
}

#[test]
fn motion_in_half_points_loses_nothing_to_rounding() {
    let m = mac();
    let mut carry = Subpixel::default();
    let k = m.scale_at((100.0, 100.0));
    let total = (0..300).fold((0, 0), |t, _| {
        let (x, y) = carry.feed(0.5 * k, -0.5 * k);
        (t.0 + x, t.1 + y)
    });
    assert_eq!(total, (300, -300), "150 points on a Retina display are 300 pixels");
}

#[test]
fn the_x11_desktop_is_its_pixels_kept_on_the_root() {
    let m = Map::single(r(0, 0, 3840, 2160));
    assert_eq!(m.size(), (3840, 2160));
    assert_eq!(m.desk_point((3000, 1500)), (3000, 1500));
    assert_eq!(m.desk_point((5000, -3)), (3839, 0));
    assert_eq!(m.os_point((3839, 2159)), (3839, 2159));
}

#[test]
fn a_broken_scale_counts_as_one_pixel_per_unit() {
    for scale in [(0, 0), (0, 1), (1, 0), (100, 1), (1, 100), (u32::MAX, 1)] {
        let m = Map::tiled(&[(r(0, 0, 100, 100), scale)]);
        assert_eq!(m.desk_point((50, 50)), (50, 50), "{scale:?}");
    }
    let m = Map::tiled(&[(r(0, 0, 100, 100), (8, 1))]);
    assert_eq!(m.desk_point((50, 50)), (400, 400), "eight is the largest");
}

#[test]
fn hostile_coordinates_saturate_instead_of_wrapping() {
    let m = mac();
    assert_eq!(m.desk_point((i32::MAX, i32::MIN)), (6863, 0));
    let (x, y) = m.os_point((i32::MIN, i32::MAX));
    assert!(
        (0..5352).contains(&x) && (0..2160).contains(&y),
        "{x},{y} lies on some display"
    );
    let far = Map::tiled(&[
        (r(i32::MAX - 10, i32::MIN, u32::MAX, u32::MAX), (8, 1)),
        (r(0, 0, 10, 10), (1, 8)),
    ]);
    let _ = (
        far.size(),
        far.desk_point((1, 1)),
        far.os_point((1, 1)),
        far.desk_of((f64::NAN, f64::INFINITY)),
        far.scale_at((f64::NEG_INFINITY, 0.0)),
    );
}

#[test]
fn only_sixteen_monitors_count() {
    let many: Vec<_> = (0..20).map(|i| (r(i * 100, 0, 100, 100), ONE)).collect();
    let m = Map::tiled(&many);
    assert_eq!(m.rects().count(), 16);
    assert_eq!(m.size(), (1600, 100));
}

#[test]
fn rounding_goes_to_the_nearest_with_halves_away_from_zero() {
    assert_eq!([round(1.5), round(-1.5), round(2.4), round(-2.6)], [2, -2, 2, -3]);
    assert_eq!(
        [round(f64::MAX), round(f64::MIN), round(f64::NAN)],
        [i32::MAX, i32::MIN, 0]
    );
}

#[test]
fn an_empty_monitor_never_makes_a_point_panic() {
    let map = Map::tiled(&[(r(0, 0, 0, 0), ONE)]);
    assert_eq!(map.os_point((5, 5)), (0, 0));
}
