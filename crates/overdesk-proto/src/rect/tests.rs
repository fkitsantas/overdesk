use super::*;

const R: Rect = Rect {
    x: -10,
    y: 5,
    w: 20,
    h: 10,
};

#[test]
fn whole_starts_at_the_origin() {
    assert_eq!(Rect::whole(3, 4), Rect { x: 0, y: 0, w: 3, h: 4 });
}

#[test]
fn edges_cannot_overflow() {
    let r = Rect {
        x: i32::MAX,
        y: i32::MIN,
        w: u32::MAX,
        h: u32::MAX,
    };
    assert_eq!(r.right(), i32::MAX as i64 + u32::MAX as i64);
    assert_eq!(r.bottom(), i32::MIN as i64 + u32::MAX as i64);
    assert_eq!((R.right(), R.bottom()), (10, 15));
}

#[test]
fn contains_is_exclusive_on_right_and_bottom() {
    assert!(R.contains((-10, 5)));
    assert!(R.contains((9, 14)));
    assert!(!R.contains((10, 14)));
    assert!(!R.contains((9, 15)));
    assert!(!R.contains((-11, 5)));
    assert!(!R.contains((-10, 4)));
}

#[test]
fn clamp_gives_the_nearest_pixel_inside() {
    assert_eq!(R.clamp((0, 10)), (0, 10));
    assert_eq!(R.clamp((-100, -100)), (-10, 5));
    assert_eq!(R.clamp((100, 100)), (9, 14));
    assert_eq!(R.clamp((i64::MAX, i64::MIN)), (9, 5));
}

#[test]
fn rectangles_that_only_touch_do_not_overlap() {
    let at = |x, y| Rect { x, y, w: 20, h: 10 };
    assert!(R.overlaps(&at(0, 10)));
    assert!(R.overlaps(&R));
    assert!(!R.overlaps(&at(10, 5)), "touching right edge");
    assert!(!R.overlaps(&at(-30, 5)), "touching left edge");
    assert!(!R.overlaps(&at(-10, 15)), "touching bottom edge");
    assert!(!R.overlaps(&at(-10, -5)), "touching top edge");
}

#[test]
fn adjacent_needs_a_shared_edge_segment_in_one_straight_direction() {
    let a = Rect::whole(100, 100);
    let at = |x, y| Rect { x, y, w: 50, h: 50 };
    assert!(a.adjacent(&at(100, 90), 1, 0) && a.adjacent(&at(-50, 0), -1, 0));
    assert!(a.adjacent(&at(0, 100), 0, 1) && a.adjacent(&at(99, -50), 0, -1));
    assert!(!a.adjacent(&at(100, 100), 1, 0), "corner only");
    assert!(!a.adjacent(&at(101, 0), 1, 0), "a gap apart");
    assert!(!a.adjacent(&at(100, 0), -1, 0), "wrong side");
    assert!(!a.adjacent(&at(100, 0), 1, 1) && !a.adjacent(&at(100, 0), 0, 0));
}

#[test]
fn clamp_of_a_zero_size_rectangle_goes_to_its_corner() {
    let r = Rect { x: 3, y: 4, w: 0, h: 0 };
    assert_eq!(r.clamp((100, -100)), (3, 4));
}
