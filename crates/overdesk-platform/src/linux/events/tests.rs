use super::*;

#[test]
fn buttons_round_trip_and_wheel_is_not_a_button() {
    for b in [
        Button::Left,
        Button::Middle,
        Button::Right,
        Button::Back,
        Button::Forward,
    ] {
        assert_eq!(button_from_x(u32::from(x_button(b))), Some(b));
    }
    assert_eq!(button_from_x(4), None);
    assert_eq!(wheel_from_x(5), Some((0, -120)));
    assert_eq!(wheel_from_x(6), Some((-120, 0)));
    assert_eq!(wheel_from_x(1), None);
}

#[test]
fn every_wheel_button_is_one_notch_in_its_direction() {
    let n = UNITS_PER_NOTCH;
    assert_eq!(
        [4, 5, 6, 7, 3, 8].map(wheel_from_x),
        [Some((0, n)), Some((0, -n)), Some((-n, 0)), Some((n, 0)), None, None]
    );
}

#[test]
fn overlapping_monitors_become_the_box_around_them_and_the_rest_stay() {
    let r = |x, y, w, h| Rect { x, y, w, h };
    let beside = r(1920, 0, 1280, 1024);
    let side_by_side = vec![r(0, 0, 1920, 1080), beside];
    assert_eq!(
        merge_overlapping(side_by_side.clone()),
        side_by_side,
        "touching is no overlap"
    );
    let mirrored = vec![r(0, 0, 1920, 1080), r(0, 0, 1920, 1080), beside];
    assert_eq!(merge_overlapping(mirrored), side_by_side);
    let smaller_mirror = vec![r(0, 0, 1024, 768), beside, r(0, 0, 1920, 1080)];
    assert_eq!(merge_overlapping(smaller_mirror), side_by_side);
    // The first overlaps neither of the others, only the box around the two.
    let chained = vec![r(0, 900, 100, 100), r(0, 0, 500, 500), r(400, 400, 600, 600)];
    assert_eq!(merge_overlapping(chained), [r(0, 0, 1000, 1000)]);
    assert!(merge_overlapping(Vec::new()).is_empty());
}
