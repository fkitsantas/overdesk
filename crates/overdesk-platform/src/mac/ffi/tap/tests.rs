use super::*;

#[test]
fn a_tap_that_stays_disabled_is_recovered_once() {
    let mut deaf = false;
    assert!(!went_deaf(&mut deaf, true));
    assert!(went_deaf(&mut deaf, false));
    assert!(!went_deaf(&mut deaf, false), "still disabled: nothing new");
    assert!(!went_deaf(&mut deaf, true));
    assert!(went_deaf(&mut deaf, false), "a new loss counts again");
}

/// A tap context with an empty port, delivering into a channel.
fn ctx(swallowing: bool) -> (TapCtx, std::sync::mpsc::Receiver<Captured>) {
    let (tx, rx) = Sink::channel();
    let ctx = TapCtx {
        tx,
        swallow: Arc::new(AtomicBool::new(swallowing)),
        port: OnceCell::new(),
        local: RefCell::new(LocalDowns::default()),
        sub: RefCell::new(Subpixel::default()),
        chord: RefCell::new(EscapeChord::default()),
        cursor: HiddenCursor::default(),
        dock: RefCell::new(DockSwipe::default()),
        secure_checked: Cell::new(Instant::now()),
        disabled_logged: Cell::new(None),
        wanted: Cell::new(false),
        ours: Cell::default(),
        asked: Cell::new(None),
        probe: false,
    };
    (ctx, rx)
}

use std::sync::mpsc::Receiver;

use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGMouseButton, CGScrollEventUnit};

use crate::mac::events::flags_for;
use crate::mac::ffi::inject::private_gesture_event;

fn source() -> CFRetained<objc2_core_graphics::CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::Private).unwrap()
}

/// Runs `ev` through the tap callback's body as Quartz would; true when it reached local apps.
fn passes(ctx: &TapCtx, ty: CGEventType, ev: &CGEvent) -> bool {
    let raw = std::ptr::from_ref(ev).cast_mut();
    let out = handle(ctx, ty, raw);
    assert!(out.is_null() || out == raw, "an event is passed as is or consumed");
    !out.is_null()
}

fn key_event(vk: u16, down: bool) -> CFRetained<CGEvent> {
    CGEvent::new_keyboard_event(Some(&source()), vk, down).unwrap()
}

/// A modifier's flagsChanged with the flag word `held` (Overdesk codes) produces.
fn modifier_event(vk: u16, held: &[u32]) -> CFRetained<CGEvent> {
    let ev = CGEvent::new_keyboard_event(Some(&source()), vk, true).unwrap();
    CGEvent::set_type(Some(&ev), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&ev), objc2_core_graphics::CGEventFlags(flags_for(held)));
    ev
}

fn mouse_event(ty: CGEventType, button: CGMouseButton, at: (f64, f64)) -> CFRetained<CGEvent> {
    CGEvent::new_mouse_event(Some(&source()), ty, CGPoint { x: at.0, y: at.1 }, button).unwrap()
}

/// The Captured values waiting on `rx`.
fn sent(rx: &Receiver<Captured>) -> Vec<Captured> {
    rx.try_iter().collect()
}

#[test]
fn the_mask_listens_to_exactly_the_event_types_the_tap_decodes() {
    // Mouse (1-7, 25-27), keys (10-12), scroll (22), rotate/gesture/magnify/swipe/smart zoom (18, 29-32), system defined (14).
    let wanted: u64 = [1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 14, 18, 22, 25, 26, 27, 29, 30, 31, 32]
        .iter()
        .fold(0, |m, t| m | 1 << t);
    assert_eq!(TAP_MASK, wanted);
}

#[test]
fn our_own_injected_events_pass_unseen() {
    let (ctx, rx) = ctx(true);
    let ev = key_event(0x00, true);
    CGEvent::set_integer_value_field(Some(&ev), CGEventField::EventSourceUserData, INJECTED_TAG);
    assert!(passes(&ctx, CGEventType::KeyDown, &ev), "even while swallowing");
    assert!(sent(&rx).is_empty());
}

#[test]
fn a_null_event_is_handed_back_untouched() {
    let (ctx, rx) = ctx(true);
    assert!(handle(&ctx, CGEventType::KeyDown, null_mut()).is_null());
    assert!(sent(&rx).is_empty());
}

#[test]
fn keys_are_forwarded_and_reach_local_apps_only_while_not_swallowing() {
    let (ctx, rx) = ctx(false);
    let down = key_event(0x00, true);
    assert!(passes(&ctx, CGEventType::KeyDown, &down));
    ctx.swallow.store(true, Ordering::Relaxed);
    // The release of a key pressed locally must still reach the local app, or it sticks.
    let up = key_event(0x00, false);
    assert!(passes(&ctx, CGEventType::KeyUp, &up));
    let other = key_event(0x0B, true);
    assert!(!passes(&ctx, CGEventType::KeyDown, &other), "swallowed");
    assert_eq!(
        sent(&rx),
        [
            Captured::Key {
                code: 0x04,
                pressed: true
            },
            Captured::Key {
                code: 0x04,
                pressed: false
            },
            Captured::Key {
                code: 0x05,
                pressed: true
            },
        ]
    );
}

#[test]
fn a_key_with_no_overdesk_code_is_ignored() {
    let (ctx, rx) = ctx(true);
    let ev = key_event(0x7F, true); // a virtual key outside the table
    let _ = passes(&ctx, CGEventType::KeyDown, &ev);
    assert!(sent(&rx).is_empty());
}

#[test]
fn modifiers_press_and_release_from_their_flag_words() {
    let (ctx, rx) = ctx(false);
    assert!(passes(&ctx, CGEventType::FlagsChanged, &modifier_event(0x38, &[0xE1])));
    assert!(passes(&ctx, CGEventType::FlagsChanged, &modifier_event(0x38, &[])));
    // Caps Lock cannot tell down from up: one tap.
    assert!(passes(&ctx, CGEventType::FlagsChanged, &modifier_event(0x39, &[])));
    assert_eq!(
        sent(&rx),
        [
            Captured::Key {
                code: 0xE1,
                pressed: true
            },
            Captured::Key {
                code: 0xE1,
                pressed: false
            },
            Captured::Key {
                code: 0x39,
                pressed: true
            },
            Captured::Key {
                code: 0x39,
                pressed: false
            },
        ]
    );
    // A flagsChanged for a key that is no modifier says nothing.
    let _ = passes(&ctx, CGEventType::FlagsChanged, &modifier_event(0x00, &[]));
    assert!(sent(&rx).is_empty());
}

#[test]
fn ctrl_alt_cmd_escape_takes_input_back_and_the_escape_goes_nowhere() {
    let (ctx, rx) = ctx(true);
    for (vk, held) in [
        (0x3B, vec![0xE0]),
        (0x3A, vec![0xE0, 0xE2]),
        (0x37, vec![0xE0, 0xE2, 0xE3]),
    ] {
        let _ = passes(&ctx, CGEventType::FlagsChanged, &modifier_event(vk, &held));
    }
    let _ = sent(&rx);
    let esc = key_event(0x35, true);
    assert!(
        !passes(&ctx, CGEventType::KeyDown, &esc),
        "the Esc is not given to local apps"
    );
    assert_eq!(sent(&rx), [Captured::Escape], "and not forwarded as a key either");
    assert!(!ctx.swallow.load(Ordering::Relaxed));
    // Its release stays local too.
    assert!(!passes(&ctx, CGEventType::KeyUp, &key_event(0x35, false)));
}

#[test]
fn buttons_are_forwarded_with_their_edge() {
    let (ctx, rx) = ctx(false);
    let at = (10.0, 10.0);
    for (ty, button, number) in [
        (CGEventType::LeftMouseDown, CGMouseButton::Left, 0),
        (CGEventType::LeftMouseUp, CGMouseButton::Left, 0),
        (CGEventType::RightMouseDown, CGMouseButton::Right, 1),
        (CGEventType::RightMouseUp, CGMouseButton::Right, 1),
        (CGEventType::OtherMouseDown, CGMouseButton::Center, 2),
        (CGEventType::OtherMouseUp, CGMouseButton::Center, 2),
        (CGEventType::OtherMouseDown, CGMouseButton(3), 3),
        (CGEventType::OtherMouseDown, CGMouseButton(4), 4),
        (CGEventType::OtherMouseDown, CGMouseButton(9), 9),
    ] {
        let ev = mouse_event(ty, button, at);
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventButtonNumber, number);
        assert!(passes(&ctx, ty, &ev));
    }
    let b = |button, pressed| Captured::Button { button, pressed };
    assert_eq!(
        sent(&rx),
        [
            b(Button::Left, true),
            b(Button::Left, false),
            b(Button::Right, true),
            b(Button::Right, false),
            b(Button::Middle, true),
            b(Button::Middle, false),
            b(Button::Back, true),
            b(Button::Forward, true),
        ],
        "button 9 has no Overdesk equivalent"
    );
    assert_eq!(other_button(5), None);
}

#[test]
fn a_swallowed_press_stays_out_of_local_apps_but_its_release_after_a_local_press_passes() {
    let (ctx, _rx) = ctx(false);
    let down = mouse_event(CGEventType::LeftMouseDown, CGMouseButton::Left, (1.0, 1.0));
    assert!(passes(&ctx, CGEventType::LeftMouseDown, &down));
    ctx.swallow.store(true, Ordering::Relaxed);
    let up = mouse_event(CGEventType::LeftMouseUp, CGMouseButton::Left, (1.0, 1.0));
    assert!(passes(&ctx, CGEventType::LeftMouseUp, &up));
    let down2 = mouse_event(CGEventType::LeftMouseDown, CGMouseButton::Left, (1.0, 1.0));
    assert!(!passes(&ctx, CGEventType::LeftMouseDown, &down2));
}

#[test]
fn a_move_reports_its_delta_and_desktop_box_position_in_pixels() {
    let (ctx, rx) = ctx(true);
    let at = (40.0, 30.0); // on the main display, at the origin of the global plane
    let (map, k) = (map(), map().scale_at(at));
    let (x, y) = map.desk_of(at);
    let ev = mouse_event(CGEventType::MouseMoved, CGMouseButton::Left, at);
    CGEvent::set_double_value_field(Some(&ev), CGEventField::MouseEventDeltaX, 5.0);
    CGEvent::set_double_value_field(Some(&ev), CGEventField::MouseEventDeltaY, -3.0);
    assert!(
        !passes(&ctx, CGEventType::MouseMoved, &ev),
        "swallowed while on another peer"
    );
    assert_eq!(
        sent(&rx),
        [Captured::Moved {
            dx: (5.0 * k) as i32,
            dy: (-3.0 * k) as i32,
            x: x as i32,
            y: y as i32
        }],
        "points times the display's scale"
    );
    // No movement, nothing to say.
    let still = mouse_event(CGEventType::MouseMoved, CGMouseButton::Left, at);
    let _ = passes(&ctx, CGEventType::MouseMoved, &still);
    assert!(sent(&rx).is_empty());
}

#[test]
fn scrolling_is_forwarded_only_while_swallowing_with_quartzs_axes_flipped() {
    let (ctx, rx) = ctx(false);
    let src = source();
    let wheel = |unit, dy, dx| CGEvent::new_scroll_wheel_event2(Some(&src), unit, 2, dy, dx, 0).unwrap();
    let pixels = wheel(CGScrollEventUnit::Pixel, 7, 3);
    CGEvent::set_integer_value_field(Some(&pixels), CGEventField::ScrollWheelEventIsContinuous, 1);
    assert!(passes(&ctx, CGEventType::ScrollWheel, &pixels));
    assert!(sent(&rx).is_empty(), "Local mode skips the work");
    ctx.swallow.store(true, Ordering::Relaxed);
    assert!(!passes(&ctx, CGEventType::ScrollWheel, &pixels));
    let notches = wheel(CGScrollEventUnit::Line, 2, -1);
    let _ = passes(&ctx, CGEventType::ScrollWheel, &notches);
    let scroll = |dx, dy, unit| Captured::Scroll {
        dx,
        dy,
        unit,
        phase: Phase::None,
    };
    assert_eq!(
        sent(&rx),
        [
            scroll(-3, 7, ScrollUnit::Pixel),
            scroll(UNITS_PER_NOTCH, 2 * UNITS_PER_NOTCH, ScrollUnit::Notch120),
        ]
    );
}

#[test]
fn a_pinch_rotate_and_smart_zoom_are_read_back_through_appkit() {
    let (ctx, rx) = ctx(true);
    let src = source();
    for (g, phase, ty) in [
        (Gesture::Magnify { milli: 250 }, Phase::Began, 29),
        (Gesture::Magnify { milli: -80 }, Phase::Changed, 30),
        (Gesture::Rotate { millideg: 9000 }, Phase::Ended, 18),
        (Gesture::Rotate { millideg: 0 }, Phase::Cancelled, 18),
        (Gesture::SmartZoom, Phase::None, 32),
    ] {
        let ev = private_gesture_event(&src, g, phase).unwrap();
        assert!(!passes(&ctx, CGEventType(ty), &ev), "{g:?} is swallowed");
        assert_eq!(sent(&rx), [Captured::Gesture { gesture: g, phase }]);
    }
}

#[test]
fn gestures_are_ignored_while_input_stays_local() {
    let (ctx, rx) = ctx(false);
    let ev = private_gesture_event(&source(), Gesture::Magnify { milli: 100 }, Phase::Changed).unwrap();
    assert!(passes(&ctx, CGEventType(30), &ev));
    assert!(sent(&rx).is_empty());
}

#[test]
fn an_event_type_apps_never_decode_as_a_gesture_sends_nothing() {
    let (ctx, rx) = ctx(true);
    let ev = CGEvent::new(Some(&source())).unwrap();
    CGEvent::set_type(Some(&ev), CGEventType(31));
    let _ = passes(&ctx, CGEventType(31), &ev);
    assert!(sent(&rx).is_empty());
}

/// A Dock swipe event of CGS type 30 with the fields the Dock sets.
fn dock_event(motion: i64, phase: i64, progress: f64) -> CFRetained<CGEvent> {
    let ev = CGEvent::new(Some(&source())).unwrap();
    CGEvent::set_type(Some(&ev), CGEventType(30));
    CGEvent::set_integer_value_field(Some(&ev), DOCK_HID_TYPE, HID_DOCK_SWIPE);
    CGEvent::set_integer_value_field(Some(&ev), DOCK_MOTION, motion);
    CGEvent::set_integer_value_field(Some(&ev), DOCK_PHASE, phase);
    CGEvent::set_double_value_field(Some(&ev), DOCK_PROGRESS, progress);
    CGEvent::set_double_value_field(Some(&ev), DOCK_VELOCITY_X, 0.7);
    CGEvent::set_double_value_field(Some(&ev), DOCK_VELOCITY_Y, 0.2);
    ev
}

#[test]
fn a_sideways_dock_swipe_becomes_one_gesture_when_it_ends_and_its_end_passes_still() {
    let (ctx, rx) = ctx(true);
    for (phase, progress) in [(1, 0.0), (2, -0.4)] {
        let ev = dock_event(1, phase, progress);
        assert!(!passes(&ctx, CGEventType(30), &ev), "the Dock sees nothing mid-swipe");
    }
    assert!(sent(&rx).is_empty(), "nothing before the swipe ends");
    let end = dock_event(1, 4, 0.0);
    assert!(
        passes(&ctx, CGEventType(30), &end),
        "the Dock needs the end to close its state"
    );
    for f in [DOCK_PROGRESS, DOCK_VELOCITY_X, DOCK_VELOCITY_Y] {
        assert_eq!(CGEvent::double_value_field(Some(&end), f), 0.0, "motion zeroed");
    }
    assert_eq!(
        sent(&rx),
        [Captured::Gesture {
            gesture: Gesture::TwoFingerSwipe { right: true },
            phase: Phase::None
        }]
    );
}

#[test]
fn a_short_or_vertical_dock_swipe_sends_nothing() {
    let (ctx, rx) = ctx(true);
    for (motion, progress) in [(1, 0.01), (2, 0.9)] {
        for (phase, p) in [(1, 0.0), (2, progress), (4, 0.0)] {
            let _ = passes(&ctx, CGEventType(30), &dock_event(motion, phase, p));
        }
    }
    assert!(sent(&rx).is_empty());
}

#[test]
fn the_gesture_probe_logs_and_still_forwards() {
    let (mut ctx, rx) = ctx(true);
    ctx.probe = true;
    let ev = private_gesture_event(&source(), Gesture::Magnify { milli: 10 }, Phase::Began).unwrap();
    assert!(!passes(&ctx, CGEventType(29), &ev));
    assert_eq!(sent(&rx).len(), 1);
}

#[test]
fn a_system_defined_event_that_is_no_media_key_stays_local() {
    let (ctx, rx) = ctx(true);
    let ev = CGEvent::new(Some(&source())).unwrap();
    CGEvent::set_type(Some(&ev), CGEventType(14));
    assert!(!is_media_key(&ev));
    assert!(
        passes(&ctx, CGEventType(14), &ev),
        "power and sleep keys are left to the system"
    );
    assert!(sent(&rx).is_empty());
}

#[test]
fn a_disabled_tap_notice_hands_swallowed_input_back_and_keeps_the_event() {
    let (ctx, rx) = ctx(true);
    let ev = key_event(0, true);
    ctx.wanted.set(true);
    for ty in [CGEventType::TapDisabledByTimeout, CGEventType::TapDisabledByUserInput] {
        ctx.swallow.store(true, Ordering::Relaxed);
        assert!(passes(&ctx, ty, &ev));
        assert!(!ctx.swallow.load(Ordering::Relaxed));
        assert_eq!(sent(&rx), [Captured::Escape]);
        assert_eq!(ctx.asked.take(), Some(true), "the tap was asked to come back on");
    }
    assert!(ctx.disabled_logged.get().is_some(), "the notice was logged");
}

#[test]
fn our_own_disable_notice_is_not_answered() {
    let (ctx, rx) = ctx(true);
    let ev = key_event(0, true);
    for ty in [CGEventType::TapDisabledByTimeout, CGEventType::TapDisabledByUserInput] {
        assert!(passes(&ctx, ty, &ev));
        assert!(
            ctx.swallow.load(Ordering::Relaxed),
            "nothing was lost, so nothing is handed back"
        );
        assert!(sent(&rx).is_empty());
        assert_eq!(ctx.asked.get(), None, "and the tap is not switched back on");
    }
    assert!(ctx.disabled_logged.get().is_none(), "and nothing is logged");
}

/// `n` notices owed since `at`.
fn owed(n: u32, at: Instant) -> Cell<Owed> {
    Cell::new(Owed {
        count: n,
        last: Some(at),
    })
}

#[test]
fn a_disable_notice_is_ours_only_while_the_tap_is_not_wanted() {
    let disables = [CGEventType::TapDisabledByTimeout, CGEventType::TapDisabledByUserInput];
    let now = Instant::now();
    for ty in disables {
        assert_eq!(notice(ty, true, &Cell::default(), now), Notice::Lost);
        assert_eq!(notice(ty, false, &Cell::default(), now), Notice::Ours);
    }
    for wanted in [true, false] {
        assert_eq!(notice(CGEventType::KeyDown, wanted, &owed(1, now), now), Notice::Event);
        assert_eq!(notice(CGEventType(0), wanted, &owed(1, now), now), Notice::Event);
    }
}

#[test]
fn a_notice_owed_by_our_own_disable_is_ours_once_and_lapses() {
    let (ty, then) = (CGEventType::TapDisabledByUserInput, Instant::now());
    let one = owed(1, then);
    assert_eq!(
        notice(ty, true, &one, then),
        Notice::Ours,
        "even when the tap is wanted again"
    );
    assert_eq!(
        notice(ty, true, &one, then),
        Notice::Lost,
        "a real one after is not eaten"
    );
    // A disable that macOS never posted a notice for must not hide a real loss later.
    let skipped = owed(1, then);
    assert_eq!(notice(ty, true, &skipped, then + OWED_FOR * 2), Notice::Lost);
    assert_eq!(skipped.get().count, 0);
}

/// Two of our own disables in flight (with an enable between) owe two notices, both ours, and they
/// all lapse a second after the last disable.
#[test]
fn two_disables_in_flight_owe_two_notices_that_lapse_together() {
    let (ctx, _rx) = ctx(false);
    for want in [false, true, false, true] {
        ctx.choose(want);
    }
    let (ty, now) = (CGEventType::TapDisabledByTimeout, Instant::now());
    assert_eq!(notice(ty, true, &ctx.ours, now), Notice::Ours);
    assert_eq!(notice(ty, true, &ctx.ours, now), Notice::Ours);
    assert_eq!(notice(ty, true, &ctx.ours, now), Notice::Lost, "only two were owed");
    for want in [false, true, false, true] {
        ctx.choose(want);
    }
    assert_eq!(notice(ty, true, &ctx.ours, now + OWED_FOR * 2), Notice::Lost);
    assert_eq!(ctx.ours.get().count, 0, "a lapse owes nothing");
}

#[test]
fn choosing_the_tap_state_sets_wanted_first_and_a_disable_owes_a_notice() {
    let (ctx, _rx) = ctx(false);
    ctx.choose(true);
    assert_eq!(
        (ctx.wanted.get(), ctx.ours.get().count, ctx.asked.get()),
        (true, 0, Some(true))
    );
    ctx.choose(false);
    assert_eq!(
        (ctx.wanted.get(), ctx.ours.get().count, ctx.asked.get()),
        (false, 1, Some(false))
    );
}

#[test]
fn a_late_notice_for_our_idle_disable_does_not_hand_back_a_new_swallow() {
    let (ctx, rx) = ctx(false);
    let ev = key_event(0, true);
    ctx.choose(false);
    ctx.choose(true); // a session starts before the notice for the disable is delivered
    ctx.swallow.store(true, Ordering::Relaxed);
    ctx.asked.set(None);
    assert!(passes(&ctx, CGEventType::TapDisabledByUserInput, &ev));
    assert!(ctx.swallow.load(Ordering::Relaxed), "the swallow just begun stays");
    assert_eq!(
        (sent(&rx), ctx.asked.get()),
        (vec![], None),
        "nothing handed back, no enable"
    );
    // A real loss after that is answered, and the tap asked to come back on.
    assert!(passes(&ctx, CGEventType::TapDisabledByTimeout, &ev));
    assert!(!ctx.swallow.load(Ordering::Relaxed));
    assert_eq!((sent(&rx), ctx.asked.get()), (vec![Captured::Escape], Some(true)));
}

#[test]
fn a_long_swallow_checks_secure_input_and_survives_only_without_it() {
    let (ctx, rx) = ctx(true);
    ctx.secure_checked.set(Instant::now() - SECURE_CHECK_EVERY * 2);
    let ev = key_event(0x00, true);
    let _ = passes(&ctx, CGEventType::KeyDown, &ev);
    assert!(ctx.secure_checked.get().elapsed() < SECURE_CHECK_EVERY, "checked now");
    let secure = thread::secure_input_enabled();
    assert_eq!(ctx.swallow.load(Ordering::Relaxed), !secure);
    assert_eq!(sent(&rx).contains(&Captured::Escape), secure);
}

#[test]
fn the_callback_passes_the_event_through_the_context_pointer() {
    let (ctx, rx) = ctx(false);
    let ev = key_event(0x00, true);
    let raw = std::ptr::from_ref(&*ev).cast_mut();
    let info = std::ptr::from_ref(&ctx).cast_mut().cast();
    // SAFETY: `info` is a live `TapCtx`, `raw` a live event, as Quartz would pass them.
    let out = unsafe { tap_callback(null_mut(), CGEventType::KeyDown, raw, info) };
    assert_eq!(out, raw);
    assert_eq!(
        sent(&rx),
        [Captured::Key {
            code: 0x04,
            pressed: true
        }]
    );
}

#[test]
fn a_panic_in_the_callback_hands_input_back_and_lets_the_event_through() {
    use std::sync::atomic::AtomicBool;
    let first = AtomicBool::new(true);
    let sink = Sink::new(move |c| {
        assert!(!first.swap(false, Ordering::Relaxed), "the engine blew up");
        let _ = c;
        Ok(())
    });
    let (mut ctx, _rx) = ctx(true);
    ctx.tx = sink;
    let ev = key_event(0x00, true);
    let raw = std::ptr::from_ref(&*ev).cast_mut();
    let info = std::ptr::from_ref(&ctx).cast_mut().cast();
    // SAFETY: as above.
    let out = unsafe { tap_callback(null_mut(), CGEventType::KeyDown, raw, info) };
    assert_eq!(out, raw, "an event is never lost to a panic");
    assert!(!ctx.swallow.load(Ordering::Relaxed));
}

#[test]
fn the_cursor_is_hidden_and_shown_once_each() {
    let cursor = HiddenCursor::default();
    cursor.set(false);
    assert!(!cursor.0.get(), "showing a cursor that is not hidden does nothing");
    cursor.set(true);
    cursor.set(true);
    assert!(cursor.0.get());
    cursor.set(false);
    assert!(!cursor.0.get());
    cursor.set(true);
    drop(cursor); // shown again by Drop: the process is left as found
}

#[test]
fn secure_input_ends_a_swallow_with_a_warning_and_an_escape() {
    let (ctx, rx) = ctx(true);
    assert!(!end_swallow_if_secure(&ctx.tx, &ctx.swallow, false));
    assert!(ctx.swallow.load(Ordering::Relaxed));
    assert!(end_swallow_if_secure(&ctx.tx, &ctx.swallow, true));
    assert!(!ctx.swallow.load(Ordering::Relaxed));
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
    // Not swallowing: nothing to refuse.
    assert!(!end_swallow_if_secure(&ctx.tx, &ctx.swallow, true));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_disabled_tap_forgets_held_keys_and_hands_swallowed_input_back() {
    let (ctx, rx) = ctx(true);
    // Ctrl+Alt+Cmd held, then the tap goes deaf and misses their release.
    for code in [0xE0, 0xE2, 0xE3] {
        ctx.chord.borrow_mut().key(code, true);
    }
    ctx.local.borrow_mut().deliver_locally(Held::Key(4), true, false);
    ctx.local.borrow_mut().swallow_until_release(Held::Key(0x29));
    recover_after_disable(&ctx);
    assert!(!ctx.swallow.load(Ordering::Relaxed));
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
    // The chord starts from nothing: Esc alone is not the chord any more.
    assert!(!ctx.chord.borrow_mut().key(0x29, true));
    // The chord's own Esc was let go unseen, so the next one is ordinary.
    assert!(ctx.local.borrow_mut().deliver_locally(Held::Key(0x29), true, false));
    // `Held::Key(4)` was pressed locally and stays known, so its release still goes local.
    assert!(ctx.local.borrow_mut().deliver_locally(Held::Key(4), false, true));
    // Not swallowing: nothing to announce.
    let (ctx, rx) = self::ctx(false);
    recover_after_disable(&ctx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn the_tap_runs_only_while_swallowing_or_a_session_listens() {
    assert!(!tap_wanted(false, true), "idle and local: off");
    assert!(tap_wanted(false, false), "a session listens");
    assert!(tap_wanted(true, true), "swallowing needs it whatever the flag says");
    assert!(tap_wanted(true, false));
}

#[test]
fn the_held_list_has_each_key_and_button_reported_down_and_no_caps_lock() {
    let _flag = crate::mac::keymap::tests::ansi();
    // kVK: Command 0x37, Shift 0x38, Caps Lock 0x39, A 0x00, 0x7F (no key), 0x7E (a key beyond the table's low range).
    let keys = |vk: u16| matches!(vk, 0x37 | 0x38 | 0x39 | 0x00 | 0x7F);
    let held = held_now(keys, |b| matches!(b, 0 | 2 | 4));
    assert!(
        held.contains(&Held::Key(0xE7)) || held.contains(&Held::Key(0xE3)),
        "a Command key"
    );
    assert!(
        held.contains(&Held::Key(0xE1)) || held.contains(&Held::Key(0xE5)),
        "a Shift key"
    );
    assert!(held.contains(&Held::Key(0x04)), "A");
    assert!(!held.contains(&Held::Key(CAPS_CODE)));
    assert!(held.contains(&Held::Button(Button::Left)));
    assert!(held.contains(&Held::Button(Button::Middle)));
    assert!(held.contains(&Held::Button(Button::Forward)));
    assert!(!held.contains(&Held::Button(Button::Right)));
    assert!(held_now(|_| false, |_| false).is_empty());
}

#[test]
fn seeding_records_what_is_held_so_its_release_passes_while_swallowing() {
    let (ctx, _rx) = ctx(true);
    ctx.local.borrow_mut().seed(Held::Key(0xE3));
    assert!(ctx.local.borrow_mut().deliver_locally(Held::Key(0xE3), false, true));
    // The real keyboard state is read, never changed: only that it runs is checked.
    seed_held(&ctx);
    forget_missed(&ctx);
}

#[test]
fn a_held_right_button_is_listed() {
    assert_eq!(held_now(|_| false, |b| b == 1), [Held::Button(Button::Right)]);
}

#[test]
fn seeded_modifiers_count_towards_the_escape_chord_and_their_release_passes() {
    let (ctx, rx) = ctx(true);
    seed(
        &ctx,
        vec![
            Held::Key(0xE0),
            Held::Key(0xE2),
            Held::Key(0xE3),
            Held::Button(Button::Left),
        ],
    );
    assert!(sent(&rx).is_empty(), "seeding sends nothing");
    assert!(!passes(&ctx, CGEventType::KeyDown, &key_event(0x35, true)));
    assert_eq!(
        sent(&rx),
        [Captured::Escape],
        "Esc over the seeded Ctrl, Alt and Cmd is the chord"
    );
    assert!(
        ctx.local
            .borrow_mut()
            .deliver_locally(Held::Button(Button::Left), false, true),
        "a seeded button's release goes to local apps"
    );
}

#[test]
fn a_mid_screen_move_soon_after_another_is_dropped() {
    let (mut ctx, rx) = ctx(false);
    // The main display's centre, in the middle of a 4000-pixel monitor.
    let main = objc2_core_graphics::CGDisplayBounds(objc2_core_graphics::CGMainDisplayID());
    let mid = (main.size.width / 2.0, main.size.height / 2.0);
    let (map, k) = (map(), map().scale_at(mid));
    let (x, y) = map.desk_of(mid);
    let filter = Arc::new(crate::input::MoveFilter::default());
    filter.set(Some(&[crate::input::Rect {
        x: x as i32 - 2000,
        y: y as i32 - 2000,
        w: 4000,
        h: 4000,
    }]));
    ctx.tx = ctx.tx.clone().with_move_filter(filter);
    // `d` pixels, sent as the points that make them.
    let moved = |d: f64| {
        let ev = mouse_event(CGEventType::MouseMoved, CGMouseButton::Left, mid);
        CGEvent::set_double_value_field(Some(&ev), CGEventField::MouseEventDeltaX, d / k);
        let _ = passes(&ctx, CGEventType::MouseMoved, &ev);
        sent(&rx)
    };
    assert_eq!(moved(1.0).len(), 1, "the first mid-screen move goes through");
    // Too long to skip unread, yet it ends mid-screen within 125 ms of the last one.
    assert!(moved(1950.0).is_empty());
}
