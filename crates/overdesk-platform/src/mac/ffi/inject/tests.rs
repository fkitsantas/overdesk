use std::cell::{Cell, RefCell};
use std::time::Duration;

use objc2_app_kit::{NSEventPhase, NSEventType};

use super::*;
use crate::mac::events::{FLAG_COMMAND, FLAG_CONTROL, FLAG_FN, FLAG_KEYPAD, FLAG_SHIFT};

/// Keeps a copy of `ev` instead of posting it.
pub(super) fn deliver(ev: &CGEvent) {
    POSTED.with(|p| p.borrow_mut().extend(CGEvent::new_copy(Some(ev))));
}

/// The cursor [`CURSOR`] stands for, wherever the real one is.
pub(super) fn system_cursor() -> Option<CGPoint> {
    Some(CURSOR.get())
}

thread_local! {
    /// Where this test's cursor is (global points).
    static CURSOR: Cell<CGPoint> = const { Cell::new(CGPoint { x: 0.0, y: 0.0 }) };
    /// What [`deliver`] kept on this test's thread, oldest first.
    pub(super) static POSTED: RefCell<Vec<CFRetained<CGEvent>>> = const { RefCell::new(Vec::new()) };
}

/// An injector over a real event source (which needs no permission), and its posted events so far.
fn injector() -> Injector {
    Injector::with_source(CGEventSource::new(CGEventSourceStateID::HIDSystemState).unwrap())
}

/// Takes the events posted since the last call.
fn posted() -> Vec<CFRetained<CGEvent>> {
    POSTED.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

fn int(ev: &CGEvent, f: CGEventField) -> i64 {
    CGEvent::integer_value_field(Some(ev), f)
}

fn ty(ev: &CGEvent) -> CGEventType {
    CGEvent::r#type(Some(ev))
}

fn flags(ev: &CGEvent) -> u64 {
    CGEvent::flags(Some(ev)).0
}

/// The one event posted since the last call.
fn one() -> CFRetained<CGEvent> {
    let mut all = posted();
    assert_eq!(all.len(), 1, "exactly one event");
    all.remove(0)
}

#[test]
fn buttons_have_quartz_numbers_in_order() {
    let all = [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
    ];
    assert_eq!(all.map(button_number), [0, 1, 2, 3, 4]);
}

#[test]
fn the_double_click_interval_comes_in_milliseconds_with_a_default_for_nonsense() {
    assert_eq!(interval_ms(0.25), 250);
    for nonsense in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(interval_ms(nonsense), DEFAULT_DOUBLE_CLICK_MS);
    }
    assert!(double_click_ms() > 0);
}

#[test]
fn a_new_injector_needs_accessibility_and_says_so() {
    let _flag = crate::mac::keymap::tests::ansi(); // a started injector reads the keyboard type
    // Whether macOS says yes can change between two looks, so only the refusal is checked.
    assert!(Injector::new().err().is_none_or(|e| e == MacError::NoPostPermission));
    crate::mac::keymap::set_iso_keyboard(false);
    assert!(posted().is_empty(), "creating an injector posts nothing");
}

#[test]
fn every_posted_event_is_tagged_as_ours() {
    let mut inj = injector();
    inj.pointer(5.0, 5.0);
    assert_eq!(int(&one(), CGEventField::EventSourceUserData), INJECTED_TAG);
}

#[test]
fn the_pointer_goes_to_the_point_of_its_pixel_and_stops_on_a_display() {
    let map = map();
    let mut inj = injector();
    let (x, y) = map.desk_of((10.0, 20.0));
    inj.pointer(x, y);
    let ev = one();
    assert_eq!(ty(&ev), CGEventType::MouseMoved);
    let at = CGEvent::location(Some(&ev));
    assert_eq!((at.x, at.y), (10.0, 20.0));
    let (px, py) = (at.x, at.y);
    inj.pointer(1.0e9, -1.0e9);
    let ev = one();
    let at = CGEvent::location(Some(&ev));
    assert_eq!((at.x, at.y), map.os_of((1.0e9, -1.0e9)), "kept on the nearest display");
    assert_eq!(
        map.os_of(map.desk_of((at.x, at.y))),
        (at.x, at.y),
        "a point on a display"
    );
    let dx = CGEvent::double_value_field(Some(&ev), CGEventField::MouseEventDeltaX);
    let dy = CGEvent::double_value_field(Some(&ev), CGEventField::MouseEventDeltaY);
    assert_eq!((dx, dy), (at.x - px, at.y - py), "deltas in points, as macOS speaks");
}

#[test]
fn the_cursor_is_read_in_desktop_box_pixels() {
    CURSOR.set(CGPoint { x: 7.0, y: 9.0 });
    assert_eq!(Injector::cursor(), map().desk_of((7.0, 9.0)));
}

/// A point of the main display, whose corner is 0,0 in global points.
fn main_display(x: f64, y: f64) -> CGPoint {
    CGPoint { x, y }
}

/// Lets go of the "only a moment ago" of the last posted move.
fn a_while_later(inj: &mut Injector) {
    inj.moved = Instant::now().checked_sub(Duration::from_secs(1));
}

#[test]
fn a_click_lands_where_the_user_left_the_cursor_and_right_after_a_move_where_that_went() {
    let mut inj = injector();
    CURSOR.set(main_display(50.0, 60.0));
    inj.button(Button::Left, true);
    inj.button(Button::Left, false);
    for ev in posted() {
        assert_eq!(CGEvent::location(Some(&ev)), main_display(50.0, 60.0));
    }
    // The system has not moved its cursor yet when the click follows a move at once.
    let (x, y) = map().desk_of((200.0, 210.0));
    inj.pointer(x, y);
    inj.moved = Some(Instant::now() + Duration::from_secs(60)); // a slow test machine is no pause
    inj.button(Button::Left, true);
    let press = posted().remove(1);
    assert_eq!(CGEvent::location(Some(&press)), main_display(200.0, 210.0));
    a_while_later(&mut inj);
    inj.button(Button::Left, false);
    assert_eq!(CGEvent::location(Some(&one())), main_display(50.0, 60.0));
}

#[test]
fn a_posted_move_is_remembered_with_its_time() {
    let mut inj = injector();
    assert!(inj.moved.is_none());
    inj.pointer(5.0, 5.0);
    assert!(inj.moved.is_some());
}

#[test]
fn a_step_starts_from_the_users_cursor_and_the_next_one_from_there() {
    let mut inj = injector();
    inj.pointer(5.0, 5.0);
    a_while_later(&mut inj);
    posted();
    CURSOR.set(main_display(50.0, 60.0));
    // Steps in pixels are points divided by the display's scale (two on Retina).
    let map = map();
    let k = map.scale_at((50.0, 60.0));
    inj.pointer_by(3.0, -4.0);
    let ev = one();
    assert_eq!(
        CGEvent::location(Some(&ev)),
        main_display(50.0 + 3.0 / k, 60.0 - 4.0 / k)
    );
    assert_eq!(
        CGEvent::double_value_field(Some(&ev), CGEventField::MouseEventDeltaX),
        3.0 / k
    );
    assert_eq!(
        CGEvent::double_value_field(Some(&ev), CGEventField::MouseEventDeltaY),
        -4.0 / k
    );
    inj.moved = Some(Instant::now() + Duration::from_secs(60)); // the system's cursor still lags
    inj.pointer_by(1.0, 1.0);
    assert_eq!(
        CGEvent::location(Some(&one())),
        main_display(50.0 + 4.0 / k, 60.0 - 3.0 / k)
    );
    // Past every display it stops on one, so the way back starts at once.
    inj.pointer_by(1.0e6, 1.0e6);
    let at = CGEvent::location(Some(&one()));
    assert_eq!(
        map.os_of(map.desk_of((at.x, at.y))),
        (at.x, at.y),
        "{at:?} is on a display"
    );
    // One pixel back from a display's last point moves off it.
    inj.pointer_by(-1.0, 0.0);
    assert!(CGEvent::location(Some(&one())).x < at.x);
}

#[test]
fn a_move_with_a_button_held_is_a_drag_of_that_button() {
    for (button, drag, number) in [
        (Button::Left, CGEventType::LeftMouseDragged, 0),
        (Button::Right, CGEventType::RightMouseDragged, 1),
        (Button::Middle, CGEventType::OtherMouseDragged, 2),
        (Button::Forward, CGEventType::OtherMouseDragged, 4),
    ] {
        let mut inj = injector();
        inj.button(button, true);
        posted();
        inj.pointer(30.0, 30.0);
        let ev = one();
        assert_eq!(ty(&ev), drag, "{button:?}");
        assert_eq!(int(&ev, CGEventField::MouseEventButtonNumber), number, "{button:?}");
        inj.button(button, false);
        inj.pointer(31.0, 31.0);
        posted();
    }
}

#[test]
fn presses_and_releases_carry_type_number_and_click_count() {
    let mut inj = injector();
    for (button, down, up, number) in [
        (Button::Left, CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, 0),
        (Button::Right, CGEventType::RightMouseDown, CGEventType::RightMouseUp, 1),
        (Button::Back, CGEventType::OtherMouseDown, CGEventType::OtherMouseUp, 3),
    ] {
        inj.button(button, true);
        let ev = one();
        assert_eq!(
            (ty(&ev), int(&ev, CGEventField::MouseEventButtonNumber)),
            (down, number)
        );
        assert_eq!(int(&ev, CGEventField::MouseEventClickState), 1);
        inj.button(button, false);
        let ev = one();
        assert_eq!((ty(&ev), int(&ev, CGEventField::MouseEventButtonNumber)), (up, number));
    }
}

#[test]
fn a_quick_second_press_is_a_double_click_and_its_release_says_so() {
    let mut inj = injector();
    inj.button(Button::Left, true);
    inj.button(Button::Left, false);
    inj.button(Button::Left, true);
    inj.button(Button::Left, false);
    let clicks: Vec<_> = posted()
        .iter()
        .map(|e| int(e, CGEventField::MouseEventClickState))
        .collect();
    assert_eq!(clicks, [1, 1, 2, 2]);
}

#[test]
fn a_key_posts_its_virtual_key_and_a_second_press_is_an_auto_repeat() {
    let mut inj = injector();
    assert!(inj.key(0x04, true), "A");
    let ev = one();
    assert_eq!(ty(&ev), CGEventType::KeyDown);
    assert_eq!(int(&ev, CGEventField::KeyboardEventKeycode), 0x00);
    assert_eq!(int(&ev, CGEventField::KeyboardEventAutorepeat), 0);
    assert!(inj.key(0x04, true));
    assert_eq!(int(&one(), CGEventField::KeyboardEventAutorepeat), 1);
    assert!(inj.key(0x04, false));
    let ev = one();
    assert_eq!(ty(&ev), CGEventType::KeyUp);
    assert_eq!(int(&ev, CGEventField::KeyboardEventAutorepeat), 0);
}

#[test]
fn a_code_with_no_mac_key_posts_nothing() {
    let mut inj = injector();
    assert!(!inj.key(0xFFFF_FFFF, true));
    assert!(posted().is_empty());
    assert!(inj.keys.as_slice().is_empty(), "and is not tracked as held");
}

#[test]
fn held_modifiers_set_the_flags_of_the_events_that_follow() {
    let mut inj = injector();
    inj.key(0xE1, true); // left Shift
    inj.key(0xE3, true); // left Command
    posted();
    inj.key(0x04, true);
    let ev = one();
    assert_eq!(flags(&ev) & (FLAG_SHIFT | FLAG_COMMAND), FLAG_SHIFT | FLAG_COMMAND);
    inj.key(0x04, false);
    inj.key(0xE1, false);
    posted();
    inj.key(0x04, true);
    let f = flags(&one());
    assert_eq!(f & FLAG_SHIFT, 0, "Shift is up again");
    assert_eq!(f & FLAG_COMMAND, FLAG_COMMAND);
}

#[test]
fn every_key_carries_the_flags_the_system_gives_it() {
    let own = FLAG_FN | FLAG_KEYPAD;
    // A private source knows no held keys, so what it stamps on an event belongs to the key alone.
    let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
    let _flag = crate::mac::keymap::tests::ansi();
    for code in 0x04..=0x91 {
        let Some(vk) = code_to_vk(code) else { continue };
        for pressed in [true, false] {
            let real = CGEvent::new_keyboard_event(Some(&source), vk, pressed).unwrap();
            let mut inj = injector();
            inj.key(code, pressed);
            assert_eq!(flags(&one()) & own, flags(&real) & own, "{code:#x} {pressed}");
            inj.release_all();
            posted();
        }
    }
    let mut inj = injector();
    inj.chord(&[0xE0, 0x52]); // Ctrl+Up, the Mission Control shortcut
    assert_eq!(flags(&posted()[1]) & (own | FLAG_CONTROL), own | FLAG_CONTROL);
    inj.key(0x04, true);
    assert_eq!(flags(&one()) & own, 0, "a letter after it has none");
}

#[test]
fn a_chord_presses_in_order_and_releases_in_reverse() {
    let mut inj = injector();
    inj.chord(&[0xE0, 0x52]); // Ctrl+Up
    let seq: Vec<_> = posted()
        .iter()
        .map(|e| (ty(e), int(e, CGEventField::KeyboardEventKeycode)))
        .collect();
    assert_eq!(
        seq,
        [
            (CGEventType::FlagsChanged, 0x3B), // a modifier is a flags change, not a key edge
            (CGEventType::KeyDown, 0x7E),
            (CGEventType::KeyUp, 0x7E),
            (CGEventType::FlagsChanged, 0x3B),
        ]
    );
}

#[test]
fn release_all_lets_go_of_keys_buttons_and_an_open_gesture_newest_first() {
    let mut inj = injector();
    inj.key(0x04, true);
    inj.key(0x05, true);
    inj.button(Button::Left, true);
    inj.gesture(Gesture::Magnify { milli: 500 }, Phase::Changed);
    posted();
    inj.release_all();
    let evs = posted();
    let kinds: Vec<_> = evs.iter().map(|e| ty(e)).collect();
    assert_eq!(
        kinds,
        [
            CGEventType(29),
            CGEventType::KeyUp,
            CGEventType::KeyUp,
            CGEventType::LeftMouseUp
        ]
    );
    let keycodes: Vec<_> = evs[1..3]
        .iter()
        .map(|e| int(e, CGEventField::KeyboardEventKeycode))
        .collect();
    assert_eq!(keycodes, [0x0B, 0x00], "B before A");
    inj.release_all();
    assert!(posted().is_empty(), "nothing left to release");
}

#[test]
fn an_open_rotation_is_ended_without_movement_and_a_finished_one_is_not_ended_again() {
    let mut inj = injector();
    inj.gesture(Gesture::Rotate { millideg: 9000 }, Phase::Changed);
    posted();
    inj.release_all();
    let ev = one();
    assert_eq!(CGEvent::double_value_field(Some(&ev), CGEventField(114)), 0.0);
    assert_eq!(int(&ev, CGEventField(132)), phase_to_cg(Phase::Ended).0);
    inj.gesture(Gesture::Rotate { millideg: 9000 }, Phase::Ended);
    posted();
    inj.release_all();
    assert!(posted().is_empty());
}

#[test]
fn a_pinch_twist_has_both_gestures_ended_and_one_ending_first_leaves_the_other_open() {
    let mut inj = injector();
    inj.gesture(Gesture::Magnify { milli: 100 }, Phase::Began);
    inj.gesture(Gesture::Rotate { millideg: 500 }, Phase::Began);
    inj.gesture(Gesture::Magnify { milli: 0 }, Phase::Ended);
    posted();
    inj.release_all();
    let evs = posted();
    assert_eq!(evs.len(), 1, "only the rotate was still open");
    assert_eq!(int(&evs[0], CGEventField(132)), phase_to_cg(Phase::Ended).0);
    // Both open: both are ended.
    inj.gesture(Gesture::Magnify { milli: 100 }, Phase::Changed);
    inj.gesture(Gesture::Rotate { millideg: 500 }, Phase::Changed);
    inj.gesture(Gesture::SmartZoom, Phase::Began); // another kind leaves them be
    posted();
    inj.release_all();
    assert_eq!(posted().len(), 2);
}

#[test]
fn release_all_ends_an_open_scroll_once_without_movement() {
    let began = [Phase::MayBegin, Phase::Began, Phase::Changed];
    let coasting = [Phase::Ended, Phase::MomentumBegan, Phase::Momentum];
    for (phases, end) in [
        (&began[..1], Some(Phase::Cancelled)),
        (&began[..2], Some(Phase::Ended)),
        (&began[..], Some(Phase::Ended)),
        (&[Phase::MayBegin, Phase::Cancelled], None),
        (&[Phase::Began, Phase::Ended], None),
        (&coasting[..2], Some(Phase::MomentumEnded)),
        (&coasting[..], Some(Phase::MomentumEnded)),
        (&[Phase::Momentum, Phase::MomentumEnded], None),
        (&[Phase::Changed, Phase::None], Some(Phase::Ended)), // a wheel click ends nothing
        (&[Phase::None], None),
    ] {
        let mut inj = injector();
        for &p in phases {
            inj.scroll(3, 5, ScrollUnit::Pixel, p);
        }
        posted();
        inj.release_all();
        let ends: Vec<_> = posted()
            .iter()
            .map(|e| {
                [
                    CGEventField::ScrollWheelEventScrollPhase,
                    CGEventField::ScrollWheelEventMomentumPhase,
                    CGEventField::ScrollWheelEventPointDeltaAxis1,
                    CGEventField::ScrollWheelEventPointDeltaAxis2,
                    CGEventField::ScrollWheelEventIsContinuous,
                ]
                .map(|f| int(e, f))
            })
            .collect();
        let want = end.map(phase_to_cg).map(|(touch, momentum)| [touch, momentum, 0, 0, 1]);
        assert_eq!(ends, Vec::from_iter(want), "{phases:?}");
        inj.release_all();
        assert!(posted().is_empty(), "{phases:?}: ended once");
    }
}

#[test]
fn dropping_an_injector_releases_what_it_holds() {
    let mut inj = injector();
    inj.key(0x04, true);
    posted();
    drop(inj);
    let ev = one();
    assert_eq!(ty(&ev), CGEventType::KeyUp);
}

#[test]
fn a_pixel_scroll_is_continuous_and_a_wheel_notch_is_a_line() {
    let mut inj = injector();
    inj.scroll(7, -9, ScrollUnit::Pixel, Phase::Changed);
    let ev = one();
    assert_eq!(ty(&ev), CGEventType::ScrollWheel);
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventIsContinuous), 1);
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventPointDeltaAxis1), -9);
    assert_eq!(
        int(&ev, CGEventField::ScrollWheelEventPointDeltaAxis2),
        -7,
        "Quartz is positive-left"
    );
    inj.scroll(0, 120, ScrollUnit::Notch120, Phase::None);
    let ev = one();
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventIsContinuous), 0);
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventDeltaAxis1), 1);
}

#[test]
fn a_fraction_of_a_notch_waits_until_a_whole_one_is_due() {
    let mut inj = injector();
    inj.scroll(0, 60, ScrollUnit::Notch120, Phase::None);
    assert!(posted().is_empty());
    inj.scroll(0, 60, ScrollUnit::Notch120, Phase::None);
    assert_eq!(int(&one(), CGEventField::ScrollWheelEventDeltaAxis1), 1);
}

#[test]
fn a_scroll_carries_its_phase() {
    let mut inj = injector();
    inj.scroll(0, 5, ScrollUnit::Pixel, Phase::Began);
    let ev = one();
    let (scroll, momentum) = phase_to_cg(Phase::Began);
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventScrollPhase), scroll);
    assert_eq!(int(&ev, CGEventField::ScrollWheelEventMomentumPhase), momentum);
}

#[test]
fn gestures_are_posted_and_the_neutral_ones_are_left_to_shortcuts() {
    let mut inj = injector();
    inj.gesture(Gesture::SmartZoom, Phase::None);
    assert_eq!(int(&one(), CGEventField(110)), 22);
    inj.gesture(Gesture::TwoFingerDoubleTap, Phase::None);
    inj.gesture(Gesture::TwoFingerSwipe { right: true }, Phase::None);
    assert!(posted().is_empty());
}

#[test]
fn a_pinch_or_twist_beyond_the_cap_is_limited() {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).unwrap();
    let ev = private_gesture_event(&source, Gesture::Magnify { milli: i32::MAX }, Phase::Changed).unwrap();
    assert_eq!(CGEvent::double_value_field(Some(&ev), CGEventField(113)), 64.0);
    let ev = private_gesture_event(&source, Gesture::Rotate { millideg: i32::MIN }, Phase::Changed).unwrap();
    assert_eq!(CGEvent::double_value_field(Some(&ev), CGEventField(114)), -360.0);
}

/// AppKit must read our synthetic events back as the same gesture.
#[test]
fn gesture_roundtrip() {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).unwrap();
    for (g, ty) in [
        (Gesture::Magnify { milli: 123 }, NSEventType::Magnify),
        (Gesture::Rotate { millideg: -4500 }, NSEventType::Rotate),
    ] {
        let ev = private_gesture_event(&source, g, Phase::Changed).unwrap();
        let ns = NSEvent::eventWithCGEvent(&ev).unwrap();
        assert_eq!(ns.r#type(), ty);
        assert!(ns.phase().contains(NSEventPhase::Changed));
        match g {
            Gesture::Magnify { .. } => assert!((ns.magnification() - 0.123).abs() < 1e-6),
            _ => assert!((f64::from(ns.rotation()) + 4.5).abs() < 1e-3, "{}", ns.rotation()),
        }
    }
}

#[test]
fn without_accessibility_permission_there_is_no_injector() {
    assert_eq!(Injector::with_permission(false).err(), Some(MacError::NoPostPermission));
}

/// The Unicode text an event carries.
fn unicode(ev: &CGEvent) -> String {
    let mut buf = [0u16; 32];
    let mut len = 0;
    // SAFETY: `buf` has room for the 32 units the call may write, and `len` is a live count.
    unsafe { CGEvent::keyboard_get_unicode_string(Some(ev), buf.len() as _, &mut len, buf.as_mut_ptr()) };
    String::from_utf16_lossy(&buf[..len as usize])
}

#[test]
fn text_is_typed_as_unicode_presses_and_releases_of_at_most_20_units() {
    let mut inj = injector();
    let long = "é".repeat(25);
    inj.text(&long);
    let evs = posted();
    let got: Vec<_> = evs.iter().map(|e| (ty(e), unicode(e))).collect();
    let (head, tail) = ("é".repeat(20), "é".repeat(5));
    assert_eq!(
        got,
        [
            (CGEventType::KeyDown, head.clone()),
            (CGEventType::KeyUp, head),
            (CGEventType::KeyDown, tail.clone()),
            (CGEventType::KeyUp, tail)
        ]
    );
    inj.text("");
    assert!(posted().is_empty(), "nothing to type, nothing posted");
}
