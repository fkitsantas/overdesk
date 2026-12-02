use super::*;

#[test]
fn the_dpi_answer_is_the_same_every_time() {
    assert_eq!(ensure_dpi_aware(), ensure_dpi_aware());
}

#[test]
fn the_virtual_screen_encloses_every_monitor_and_the_primary_one_is_at_the_origin() {
    let all = virtual_screen();
    assert!(all.w > 0 && all.h > 0);
    assert_eq!(virtual_screen(), virtual_screen(), "cached reading is steady");
    let primary = primary_screen();
    assert_eq!((primary.x, primary.y), (0, 0));
    assert!(primary.w > 0 && primary.w <= all.w && primary.h <= all.h);
    assert_eq!(main_display_size(), (read_virtual_screen().w, read_virtual_screen().h));
}

#[test]
fn monitors_are_relative_to_the_corner_of_the_virtual_screen() {
    let monitors = monitors();
    let (w, h) = main_display_size();
    assert!(!monitors.is_empty());
    assert_eq!(monitors.iter().map(|m| m.x).min(), Some(0));
    assert_eq!(monitors.iter().map(|m| m.y).min(), Some(0));
    assert!(
        monitors
            .iter()
            .all(|m| m.right() <= i64::from(w) && m.bottom() <= i64::from(h))
    );
}

#[test]
fn the_cursor_is_inside_the_virtual_screen() {
    let (x, y) = cursor_local();
    let Rect { w, h, .. } = virtual_screen();
    assert!((0..=w as i32).contains(&x) && (0..=h as i32).contains(&y), "{x},{y}");
}
