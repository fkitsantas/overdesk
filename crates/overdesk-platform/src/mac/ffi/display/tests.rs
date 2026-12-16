use super::*;

#[test]
fn every_display_is_at_least_its_points_in_pixels_and_the_box_starts_at_zero() {
    let main = display(objc2_core_graphics::CGMainDisplayID()).0;
    assert_eq!(
        (main.x, main.y),
        (0, 0),
        "the main display sits at the origin of the plane"
    );
    let monitors = monitors();
    assert!(!monitors.is_empty(), "the main display stands in for an empty list");
    assert_eq!(monitors.iter().map(|m| m.x).min(), Some(0));
    assert_eq!(monitors.iter().map(|m| m.y).min(), Some(0));
    let (w, h) = main_display_size();
    for m in &monitors {
        assert!(m.right() <= i64::from(w) && m.bottom() <= i64::from(h), "{m:?}");
    }
    assert!(
        monitors.iter().any(|m| m.w >= main.w && m.h >= main.h),
        "the main display is its points or more in pixels"
    );
}

#[test]
fn the_cached_map_matches_a_fresh_reading() {
    assert_eq!(map(), read_map());
    assert_eq!(map(), map());
}
