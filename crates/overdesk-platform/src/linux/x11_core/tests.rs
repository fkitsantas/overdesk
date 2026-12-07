use std::ffi::OsStr;

use overdesk_proto::Button;
use x11rb::protocol::xinput::{
    DeviceClass, DeviceClassData, DeviceClassDataValuator, DeviceType, ValuatorMode, XIDeviceInfo,
};

use super::*;

fn fixed(integral: i32, frac: u32) -> Fp3232 {
    Fp3232 { integral, frac }
}

fn device(id: u16, name: &str, classes: Vec<DeviceClass>) -> XIDeviceInfo {
    XIDeviceInfo {
        deviceid: id,
        type_: DeviceType::SLAVE_POINTER,
        attachment: 2,
        enabled: true,
        name: name.as_bytes().to_vec(),
        classes,
    }
}

fn axis(number: u16, min: i32, max: i32, mode: ValuatorMode) -> DeviceClass {
    DeviceClass {
        len: 0,
        sourceid: 0,
        data: DeviceClassData::Valuator(DeviceClassDataValuator {
            number,
            label: 0,
            min: fixed(min, 0),
            max: fixed(max, 0),
            value: fixed(0, 0),
            resolution: 0,
            mode,
        }),
    }
}

#[test]
fn absolute_positions_scale_to_the_screen() {
    assert_eq!(scaled(0.0, (0.0, 32767.0), 1920.0), 0.0);
    assert_eq!(scaled(32767.0, (0.0, 32767.0), 1920.0), 1920.0);
    assert_eq!(scaled(50.0, (0.0, 100.0), 200.0), 100.0);
    assert_eq!(scaled(5.0, (7.0, 7.0), 200.0), 0.0);
}

#[test]
fn xtest_override_needs_exactly_one() {
    assert!(capture_xtest(Some(OsStr::new("1"))));
    assert!(!capture_xtest(Some(OsStr::new("0"))));
    assert!(!capture_xtest(Some(OsStr::new(""))));
    assert!(!capture_xtest(None));
}

#[test]
fn fixed_point_values_read_as_floats() {
    assert_eq!(fp(&fixed(3, 0)), 3.0);
    assert_eq!(fp(&fixed(2, 1 << 31)), 2.5);
    assert_eq!(fp(&fixed(-1, 0)), -1.0);
}

#[test]
fn a_valuator_is_read_by_counting_only_the_axes_that_are_present() {
    let values = [fixed(10, 0), fixed(20, 0)];
    // Axes 0 and 2 present: the second value belongs to axis 2.
    let mask = [0b101];
    assert_eq!(
        (valuator(&mask, &values, 0), valuator(&mask, &values, 2)),
        (Some(10.0), Some(20.0))
    );
    assert_eq!(valuator(&mask, &values, 1), None, "absent axis");
    assert_eq!(valuator(&mask, &values, 40), None, "beyond the mask");
    assert_eq!(valuator(&[0b1], &[], 0), None, "present but no value sent");
}

#[test]
fn the_xtest_devices_are_found_by_name_and_nothing_else() {
    let infos = [
        device(2, "Virtual core pointer", vec![]),
        device(4, "Virtual core XTEST pointer", vec![]),
        device(5, "Virtual core XTEST keyboard", vec![]),
        device(9, "Logitech mouse", vec![]),
    ];
    assert_eq!(xtest_devices(&infos), [4, 5].into_iter().collect());
}

#[test]
fn only_a_device_with_absolute_x_and_y_is_a_tablet() {
    let abs = ValuatorMode::ABSOLUTE;
    let infos = [
        device(7, "usb-tablet", vec![axis(0, 0, 32767, abs), axis(1, 0, 32767, abs)]),
        device(
            8,
            "mouse",
            vec![
                axis(0, 0, 0, ValuatorMode::RELATIVE),
                axis(1, 0, 0, ValuatorMode::RELATIVE),
            ],
        ),
        device(10, "x only", vec![axis(0, 0, 100, abs)]),
        device(
            11,
            "pad axis",
            vec![axis(5, 0, 100, abs), axis(0, 0, 10, abs), axis(1, 0, 20, abs)],
        ),
        device(12, "no valuators", vec![]),
    ];
    let tablets = absolute_devices(&infos);
    assert_eq!(tablets.len(), 2);
    assert_eq!(tablets[&7], [(0.0, 32767.0), (0.0, 32767.0)]);
    assert_eq!(tablets[&11], [(0.0, 10.0), (0.0, 20.0)], "an axis beyond Y is ignored");
}

#[test]
fn raw_buttons_are_buttons_or_wheel_clicks_that_count_only_while_driving() {
    let button = |button, pressed| Some(Captured::Button { button, pressed });
    assert_eq!(button_event(1, true, false), button(Button::Left, true));
    assert_eq!(button_event(3, false, true), button(Button::Right, false));
    let click = Some(Captured::Scroll {
        dx: 0,
        dy: 120,
        unit: ScrollUnit::Notch120,
        phase: Phase::None,
    });
    assert_eq!(button_event(4, true, true), click);
    assert_eq!(button_event(4, true, false), None, "local mode ignores the wheel");
    assert_eq!(
        button_event(4, false, true),
        None,
        "only the press of a wheel click counts"
    );
    assert_eq!(button_event(30, true, true), None, "a button nobody knows");
}

#[test]
fn a_tablet_reports_the_change_since_its_last_position_and_a_mouse_its_delta() {
    let tablet = [(0.0, 100.0), (0.0, 100.0)];
    let mut m = RawMotion::new([(7, tablet)].into(), (200.0, 400.0));
    let at = |x, y| (&[0b11][..], vec![fixed(x, 0), fixed(y, 0)]);
    let (mask, v) = at(10, 10);
    assert_eq!(m.feed(7, mask, &v), (0, 0), "the first report only says where it is");
    let (mask, v) = at(60, 20);
    assert_eq!(m.feed(7, mask, &v), (100, 40), "50% of 200 and 10% of 400");
    m.forget_positions();
    let (mask, v) = at(70, 20);
    assert_eq!(m.feed(7, mask, &v), (0, 0), "after a forget it starts over");
    let (mask, v) = at(3, -2);
    assert_eq!(m.feed(9, mask, &v), (3, -2), "a mouse's raw values are deltas");
}

#[test]
fn a_wheel_tick_or_a_single_axis_of_a_tablet_never_reads_as_a_jump_to_the_corner() {
    let tablet = [(0.0, 100.0), (0.0, 100.0)];
    let mut m = RawMotion::new([(7, tablet)].into(), (100.0, 100.0));
    let one = |v| [fixed(v, 0)];
    assert_eq!(m.feed(7, &[0b01], &one(50)), (0, 0), "half a position is none");
    assert_eq!(
        m.feed(7, &[0b11], &[fixed(60, 0), fixed(80, 0)]),
        (0, 0),
        "the first position"
    );
    assert_eq!(m.feed(7, &[0b1000], &one(15)), (0, 0), "a wheel tick moves nothing");
    assert_eq!(m.feed(7, &[0b01], &one(65)), (5, 0), "X alone");
    assert_eq!(m.feed(7, &[0b10], &one(70)), (0, -10), "Y alone");
    assert_eq!(
        m.feed(9, &[0b10], &one(3)),
        (0, 3),
        "a mouse's absent axis did not move"
    );
}

#[test]
fn a_grab_asks_for_every_raw_event_so_the_escape_chord_is_heard_through_it() {
    assert!(grab_events().contains(raw_events()));
    assert!(raw_events().contains(XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE));
    assert!(grab_events().contains(XIEventMask::KEY_PRESS), "auto-repeat");
}

#[test]
fn only_the_auto_repeat_of_a_real_held_key_is_forwarded() {
    let mut held = Pressed::default();
    held.set(22, true);
    let repeat = KeyEventFlags::KEY_REPEAT;
    assert!(is_repeat(&held, 22, repeat));
    assert!(
        !is_repeat(&held, 22, KeyEventFlags::from(0u32)),
        "the press itself came as a raw event"
    );
    assert!(!is_repeat(&held, 38, repeat), "a key only XTest holds");
    held.set(22, false);
    assert!(!is_repeat(&held, 22, repeat), "released");
}

#[test]
fn a_device_that_goes_away_or_a_screen_that_resizes_changes_the_scale() {
    let tablet = [(0.0, 100.0), (0.0, 100.0)];
    let mut m = RawMotion::new([(7, tablet)].into(), (100.0, 100.0));
    let v = [fixed(0, 0), fixed(0, 0)];
    m.feed(7, &[0b11], &v);
    m.set_screen((200.0, 200.0));
    let v = [fixed(50, 0), fixed(50, 0)];
    assert_eq!(m.feed(7, &[0b11], &v), (100, 100));
    m.set_devices(HashMap::new());
    assert_eq!(
        m.feed(7, &[0b11], &v),
        (50, 50),
        "no longer a tablet: raw values are deltas"
    );
}

#[test]
fn a_move_while_swallowing_warps_the_cursor_back_and_is_always_wanted() {
    let (tx, _rx) = Sink::channel();
    let warped = std::cell::Cell::new(None);
    let got = move_report(
        &tx,
        Some((10, 20)),
        (3, -1),
        &Map::empty(),
        |x, y| warped.set(Some((x, y))),
        || unreachable!(),
    );
    assert_eq!(
        got,
        Some(Captured::Moved {
            dx: 3,
            dy: -1,
            x: 10,
            y: 20
        })
    );
    assert_eq!(warped.get(), Some((10, 20)));
}

#[test]
fn a_local_move_asks_where_the_cursor_is_and_no_move_says_nothing() {
    let (tx, _rx) = Sink::channel();
    let got = move_report(&tx, None, (2, 2), &Map::empty(), |_, _| unreachable!(), || (30, 40));
    assert_eq!(
        got,
        Some(Captured::Moved {
            dx: 2,
            dy: 2,
            x: 30,
            y: 40
        })
    );
    assert_eq!(
        move_report(
            &tx,
            None,
            (0, 0),
            &Map::empty(),
            |_, _| unreachable!(),
            || unreachable!()
        ),
        None
    );
}

#[test]
fn nobody_listening_drops_local_moves_before_the_cursor_is_read() {
    let (tx, _rx) = Sink::channel();
    tx.filter().set_idle(true);
    assert_eq!(
        move_report(
            &tx,
            None,
            (5, 5),
            &Map::empty(),
            |_, _| unreachable!(),
            || unreachable!()
        ),
        None
    );
}

#[test]
fn a_key_is_forwarded_unless_it_only_feeds_the_chord_or_has_no_code() {
    let _set = crate::linux::keymap::KEYCODE_SET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut chord = EscapeChord::default();
    let a = keycode_to_code(38).unwrap();
    assert_eq!(
        key_report(&mut chord, 38, true, true),
        KeyReport::Event(Captured::Key { code: a, pressed: true })
    );
    assert_eq!(key_report(&mut chord, 38, false, false), KeyReport::Nothing);
    assert_eq!(
        key_report(&mut chord, 0, true, true),
        KeyReport::Nothing,
        "no such keycode"
    );
}

#[test]
fn ctrl_alt_super_escape_completes_the_chord_even_when_not_forwarding() {
    let _set = crate::linux::keymap::KEYCODE_SET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut chord = EscapeChord::default();
    // evdev-based X11 keycodes: Left Ctrl 37, Left Alt 64, Left Super 133, Escape 9.
    for k in [37, 64, 133] {
        assert!(matches!(key_report(&mut chord, k, true, false), KeyReport::Nothing));
    }
    assert_eq!(key_report(&mut chord, 9, true, false), KeyReport::Escape);
}

#[test]
fn a_scaled_desktop_reports_the_cursor_in_logical_units() {
    let (tx, _rx) = Sink::channel();
    let map = Map::single(overdesk_proto::Rect::whole(3840, 2160), 144);
    let got = move_report(&tx, None, (2, 2), &map, |_, _| unreachable!(), || (3000, 1500));
    assert_eq!(
        got,
        Some(Captured::Moved {
            dx: 2,
            dy: 2,
            x: 2000,
            y: 1000
        })
    );
    // Held while swallowing: warped back in pixels, reported in logical units.
    let warped = std::cell::Cell::new(None);
    let got = move_report(
        &tx,
        Some((300, 150)),
        (3, 3),
        &map,
        |x, y| warped.set(Some((x, y))),
        || unreachable!(),
    );
    assert_eq!(warped.get(), Some((300, 150)));
    assert!(matches!(got, Some(Captured::Moved { x: 200, y: 100, .. })));
}

#[test]
fn raw_motion_is_scaled_to_logical_units_and_the_rest_carries_over() {
    let mut m = RawMotion::new(HashMap::new(), (1.0, 1.0));
    m.set_dpi(144);
    let v = [fixed(1, 0), fixed(-1, 0)];
    let total = (0..300).fold((0, 0), |t, _| {
        let (x, y) = m.feed(9, &[0b11], &v);
        (t.0 + x, t.1 + y)
    });
    assert_eq!(total, (200, -200), "300 pixels at 150% are 200 logical units");
    m.set_dpi(0);
    assert_eq!(
        m.feed(9, &[0b11], &v),
        (1, -1),
        "a broken dpi is not a division by zero"
    );
}
