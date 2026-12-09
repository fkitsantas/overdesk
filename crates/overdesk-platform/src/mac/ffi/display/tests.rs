use super::*;

#[test]
fn the_desktop_box_encloses_every_display_the_system_lists() {
    let displays = displays();
    let bounds = desktop_bounds();
    assert!(bounds.w > 0 && bounds.h > 0, "{bounds:?}");
    for d in displays.iter() {
        assert!(d.x >= bounds.x && d.y >= bounds.y, "{d:?} in {bounds:?}");
        assert!(
            d.right() <= bounds.right() && d.bottom() <= bounds.bottom(),
            "{d:?} in {bounds:?}"
        );
    }
    assert!(
        !displays.is_empty() || bounds == main_display_rect(),
        "no list: the main display stands in"
    );
}

#[test]
fn the_main_display_sits_at_the_origin_of_the_global_plane() {
    let main = main_display_rect();
    assert_eq!((main.x, main.y), (0, 0));
    assert!(main.w > 0 && main.h > 0);
}

#[test]
fn the_cached_box_and_displays_match_a_fresh_reading() {
    assert_eq!(*displays(), *read_displays());
    let fresh = Rect::bounding(&read_displays()).unwrap_or_else(main_display_rect);
    assert_eq!(desktop_bounds(), fresh);
    assert_eq!(desktop_bounds(), desktop_bounds());
}

#[test]
fn the_size_is_the_box_and_the_monitors_are_relative_to_its_corner() {
    let bounds = desktop_bounds();
    assert_eq!(main_display_size(), (bounds.w, bounds.h));
    let monitors = monitors();
    assert!(monitors.is_empty() || monitors.iter().map(|m| m.x).min() == Some(0));
    assert!(monitors.is_empty() || monitors.iter().map(|m| m.y).min() == Some(0));
    for m in &monitors {
        assert!(
            m.right() <= i64::from(bounds.w) && m.bottom() <= i64::from(bounds.h),
            "{m:?}"
        );
    }
}
