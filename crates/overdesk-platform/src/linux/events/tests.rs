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
