// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the Desk engine.

use super::*;
use crate::tests::r;
use overdesk_proto::DeskScreen;

const MAC: PeerId = PeerId([1; 16]);
const PC: PeerId = PeerId([2; 16]);
const OTHER: PeerId = PeerId([3; 16]);

/// A screen of `peer` at (`x`, 0), named after it.
fn ds(peer: PeerId, x: i32, w: u32, h: u32) -> DeskScreen {
    DeskScreen {
        peer,
        name: format!("{:?}", peer.0[0]),
        x,
        y: 0,
        w,
        h,
    }
}

/// A local cursor move by (`dx`, `dy`), with the OS cursor now at (`x`, `y`).
fn mv(dx: i32, dy: i32, x: i32, y: i32) -> Event {
    Event::Local(Local::Move { dx, dy, x, y })
}

/// The peer hands focus to `peer`, entering at (`x`, `y`) with motion sequence `seq`.
fn focus(peer: PeerId, x: i32, y: i32, seq: u32) -> Event {
    Event::Peer(Control::Focus { peer, x, y, seq })
}

/// A local button press or release.
fn btn(button: Button, pressed: bool) -> Event {
    Event::Local(Local::Button { button, pressed })
}

/// Mac 1440x900 on the left, PC 1920x1080 on the right.
fn engine(me: PeerId) -> Engine {
    engine_on(me, vec![])
}

/// Like [`engine`], on a screen whose real monitors are `monitors` (the Mac's screens in the Desk).
fn engine_on(me: PeerId, monitors: Vec<Rect>) -> Engine {
    let mut screens = vec![ds(PC, 1440, 1920, 1080)];
    let macs = if monitors.is_empty() {
        vec![r(0, 0, 1440, 900)]
    } else {
        monitors
    };
    screens.splice(
        0..0,
        macs.iter().map(|m| DeskScreen {
            x: m.x,
            y: m.y,
            w: m.w,
            h: m.h,
            ..ds(MAC, 0, 1, 1)
        }),
    );
    let desk = Desk {
        version: 1,
        author: MAC,
        screens,
    };
    let (mac, pc) = ((MAC, Os::MacOs), (PC, Os::Windows));
    let (me, peer) = if me == MAC { (mac, pc) } else { (pc, mac) };
    Engine::new(me, peer, &desk).unwrap()
}

/// Who the first focus message in `actions` says holds focus, and where.
fn focus_of(actions: &[Action]) -> Option<(PeerId, i32, i32)> {
    actions.iter().find_map(|a| match a {
        Action::Send(Control::Focus { peer, x, y, .. }) => Some((*peer, *x, *y)),
        _ => None,
    })
}

/// Mac engine with the cursor pushed across its right edge onto the PC at y = 450.
fn driving() -> Engine {
    let mut e = engine(MAC);
    e.handle(mv(5, 0, 1439, 450), 0);
    assert_eq!(e.mode(), Mode::Driving);
    e
}

fn driven(now: u64) -> Engine {
    let mut e = engine(PC);
    e.handle(focus(PC, 0, 450, 10), now);
    assert_eq!(e.mode(), Mode::Driven);
    e
}

#[test]
fn rejects_a_desk_that_is_not_this_device_and_its_peer() {
    let desk = Desk {
        version: 1,
        author: MAC,
        screens: vec![],
    };
    let new = |d: &Desk| Engine::new((MAC, Os::MacOs), (PC, Os::Windows), d).err();
    assert_eq!(new(&desk), Some(LayoutError::NotThisPair));
    let ok = vec![ds(MAC, 0, 10, 10), ds(PC, 10, 10, 10)];
    let with = |screens| Desk {
        screens,
        ..desk.clone()
    };
    assert_eq!(new(&with(ok.clone())), None);
    assert_eq!(new(&with(vec![ok[0].clone()])), Some(LayoutError::NotThisPair));
    assert_eq!(
        new(&with(vec![ok[0].clone(), ds(OTHER, 10, 10, 10)])),
        Some(LayoutError::NotThisPair)
    );
    assert_eq!(
        new(&with(vec![ok[0].clone(), ds(PC, 5, 10, 10)])),
        Some(LayoutError::Overlap)
    );
}

#[test]
fn local_motion_inside_screen_does_nothing() {
    let mut e = engine(MAC);
    assert_eq!(e.handle(mv(5, 0, 700, 450), 0), vec![]);
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn pushing_past_the_edge_starts_driving_the_neighbour() {
    let mut e = engine(MAC);
    let a = e.handle(mv(5, 0, 1439, 450), 0);
    assert_eq!(focus_of(&a), Some((PC, 4, 450)), "the same global y");
    assert!(a.contains(&Action::Swallow(true)));
}

#[test]
fn a_peer_between_two_of_our_monitors_is_reached_from_both() {
    // Our third monitor is above the PC. This computer's box starts at (0, -900), so the PC's row 450 is our 1350.
    let ours = vec![r(0, 0, 1440, 900), r(1440, -900, 1920, 900), r(3360, 0, 1440, 900)];
    for (push, x, entry) in [(5, 1439, 4), (-5, 3360, 1915)] {
        let mut e = engine_on(MAC, ours.clone());
        let out = e.handle(mv(push, 0, x, 1350), 0);
        assert_eq!(focus_of(&out), Some((PC, entry, 450)), "{push}");
        assert_eq!(e.mode(), Mode::Driving);
    }
}

#[test]
fn a_position_reported_just_off_our_monitors_crosses_only_at_the_edge() {
    // Two monitors of uneven height with the PC on their left; y = 540 is one row below the short one.
    let mac = |x, w, h| ds(MAC, x, w, h);
    let desk = Desk {
        version: 1,
        author: MAC,
        screens: vec![ds(PC, -1920, 1920, 1080), mac(0, 960, 540), mac(960, 1280, 720)],
    };
    let mut e = Engine::new((MAC, Os::MacOs), (PC, Os::Windows), &desk).unwrap();
    assert_eq!(e.handle(mv(-300, 0, 200, 540), 0), vec![], "200 short of the edge");
    let a = e.handle(mv(-5, 0, 0, 540), 1);
    assert_eq!(focus_of(&a).map(|f| f.0), Some(PC), "{a:?}");
}

#[test]
fn never_switches_while_a_local_button_is_held() {
    let mut e = engine(MAC);
    e.handle(btn(Button::Left, true), 0);
    assert_eq!(e.handle(mv(5, 0, 1439, 450), 0), vec![]);
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn driving_sends_motion_with_rising_seq_and_input_to_the_peer() {
    let mut e = driving();
    let a = e.handle(mv(10, 1, 1439, 450), 1);
    let b = e.handle(mv(10, 1, 1439, 450), 2);
    let seq = |v: &[Action]| match v {
        [Action::SendMotion(motion)] => (motion.seq, motion.x, motion.y),
        other => panic!("{other:?}"),
    };
    let (s1, x1, y1) = seq(&a);
    let (s2, x2, _) = seq(&b);
    assert_eq!((x1, y1, x2), (14, 451, 24));
    assert!(s2 > s1);
    assert_eq!(
        e.handle(
            Event::Local(Local::Key {
                code: 0xE3,
                pressed: true
            }),
            3
        ),
        vec![Action::Send(Control::Key {
            code: 0xE3,
            pressed: true
        })],
        "sender never remaps; the receiver does, exactly once"
    );
    let click = e.handle(btn(Button::Left, true), 4);
    assert_eq!(
        click,
        vec![Action::Send(Control::Button {
            button: Button::Left,
            pressed: true,
            x: 24,
            y: 452
        })]
    );
}

#[test]
fn crossing_back_releases_remote_keys_and_returns_input() {
    let mut e = driving();
    e.handle(
        Event::Local(Local::Key {
            code: 0xE1,
            pressed: true,
        }),
        1,
    );
    let a = e.handle(mv(-20, 0, 1439, 450), 2);
    assert!(a.contains(&Action::Send(Control::Key {
        code: 0xE1,
        pressed: false
    })));
    assert_eq!(focus_of(&a).map(|f| f.0), Some(MAC), "PC is told focus left it");
    assert!(a.contains(&Action::Swallow(false)));
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn leaving_and_arriving_on_an_l_shaped_screen_use_the_real_monitors() {
    // Mac 1440x900 whose laptop panel is low-left and display high-right: hole top-left.
    let m = r;
    let mut e = engine_on(MAC, vec![m(0, 100, 700, 800), m(700, 0, 740, 900)]);
    // Pushing up off the panel's top edge leaves the screen, but no device is above.
    assert_eq!(e.handle(mv(0, -5, 300, 100), 1), vec![]);
    // Pushing right off the display (box right edge) drives the PC as before.
    let a = e.handle(mv(5, 0, 1439, 400), 2);
    assert!(matches!(e.mode(), Mode::Driving), "{a:?}");
    // A peer entering at the top-left hole lands on the laptop panel.
    let mut e = engine_on(MAC, vec![m(0, 100, 700, 800), m(700, 0, 740, 900)]);
    let a = e.handle(focus(MAC, 0, 0, 0), 3);
    assert_eq!(
        a,
        [
            Action::Inject(Inject::ReleaseAll),
            Action::Inject(Inject::Move { x: 0, y: 100 })
        ]
    );
}

#[test]
fn escape_and_peer_loss_both_end_driving_safely() {
    let mut e = driving();
    e.handle(
        Event::Local(Local::Key {
            code: 0x04,
            pressed: true,
        }),
        1,
    );
    let a = e.handle(Event::Escape, 2);
    assert!(a.contains(&Action::Swallow(false)));
    assert!(a.contains(&Action::Send(Control::Key {
        code: 0x04,
        pressed: false
    })));
    assert_eq!(e.mode(), Mode::Local);

    assert!(
        a.contains(&Action::Inject(Inject::Move { x: 720, y: 450 })),
        "escape lands mid-screen, not on the edge"
    );

    let mut e = driving();
    assert!(e.handle(Event::PeerLost, 1).contains(&Action::Swallow(false)));
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn peer_taking_over_ends_our_driving() {
    let mut e = driving();
    let a = e.handle(focus(PC, 5, 5, 0), 500);
    assert!(a.contains(&Action::Swallow(false)));
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn driven_device_types_valid_key_text_only() {
    let mut e = engine(PC);
    e.handle(focus(PC, 0, 450, 10), 0);
    let mut text = |t: &str| {
        e.handle(
            Event::Peer(Control::KeyText {
                code: 4,
                text: t.into(),
            }),
            1,
        )
    };
    assert_eq!(text("é"), vec![Action::Inject(Inject::Text { text: "é".into() })]);
    assert!(text("").is_empty() && text("\n").is_empty() && text("123456789").is_empty());
    assert!(
        text("\u{202E}").is_empty(),
        "a bidi override from the driver is dropped"
    );
}

#[test]
fn key_text_while_local_types_nothing() {
    let key_text = || {
        Event::Peer(Control::KeyText {
            code: 4,
            text: "a".into(),
        })
    };
    let mut e = engine(PC);
    assert!(e.handle(key_text(), 0).is_empty(), "Local: nobody is driving");
    e.handle(focus(PC, 0, 450, 10), 1);
    assert_eq!(
        e.handle(key_text(), 3),
        vec![Action::Inject(Inject::Text { text: "a".into() })]
    );
}

#[test]
fn driven_device_injects_with_one_remap() {
    let mut e = engine(PC);
    let a = e.handle(focus(PC, 0, 450, 10), 0);
    assert_eq!(
        a,
        [
            Action::Inject(Inject::ReleaseAll),
            Action::Inject(Inject::Move { x: 0, y: 450 })
        ]
    );
    let k = e.handle(
        Event::Peer(Control::Key {
            code: 0xE3,
            pressed: true,
        }),
        1,
    );
    assert_eq!(
        k,
        vec![Action::Inject(Inject::Key {
            code: 0xE0,
            pressed: true
        })],
        "Mac Cmd lands as Ctrl on Windows"
    );
    let b = e.handle(
        Event::Peer(Control::Button {
            button: Button::Left,
            pressed: true,
            x: 30,
            y: 40,
        }),
        2,
    );
    assert_eq!(
        b,
        vec![
            Action::Inject(Inject::Move { x: 30, y: 40 }),
            Action::Inject(Inject::Button {
                button: Button::Left,
                pressed: true
            })
        ]
    );
}

#[test]
fn driven_motion_honours_the_focus_period() {
    let mut e = driven(0);
    let m = |seq| Event::PeerMotion(Motion { seq, x: 7, y: 8 });
    assert_eq!(e.handle(m(9), 1), vec![], "from before this focus period");
    assert_eq!(e.handle(m(10), 1), vec![Action::Inject(Inject::Move { x: 7, y: 8 })]);
    assert_eq!(e.handle(m(10), 1), vec![], "duplicate");
}

#[test]
fn peer_input_is_ignored_unless_it_is_driving_us() {
    let mut idle = engine(PC);
    assert_eq!(
        idle.handle(Event::Peer(Control::Key { code: 4, pressed: true }), 1),
        vec![]
    );
    assert_eq!(idle.handle(Event::PeerMotion(Motion { seq: 1, x: 1, y: 1 }), 1), vec![]);
}

#[test]
fn touching_the_driven_device_takes_over_after_the_hold() {
    let mut e = driven(0);
    assert_eq!(
        e.handle(Event::Local(Local::Key { code: 4, pressed: true }), 100),
        vec![],
        "inside the 300 ms hold"
    );
    assert_eq!(e.handle(mv(1, 0, 5, 5), 400), vec![], "jitter");
    let a = e.handle(mv(4, 0, 5, 5), 400);
    assert!(a.contains(&Action::Inject(Inject::ReleaseAll)));
    assert_eq!(focus_of(&a), Some((PC, 5, 5)), "the Mac learns the cursor is here now");
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn a_button_that_takes_over_keeps_the_drag_guard_until_released() {
    let mut e = driven(0);
    e.handle(btn(Button::Left, true), 400); // past the hold: takes over, button still down
    assert_eq!(e.mode(), Mode::Local);
    let push = || {
        Event::Local(Local::Move {
            dx: -5,
            dy: 0,
            x: 0,
            y: 450,
        })
    };
    assert_eq!(
        e.handle(push(), 401),
        vec![],
        "no crossing while the takeover button is held"
    );
    assert_eq!(e.mode(), Mode::Local);
    e.handle(btn(Button::Left, false), 402);
    e.handle(push(), 403);
    assert_eq!(e.mode(), Mode::Driving, "crosses once released");
}

#[test]
fn driven_ends_cleanly_when_the_driver_leaves_or_vanishes() {
    let mut e = driven(0);
    let a = e.handle(focus(MAC, 1439, 450, 11), 5);
    assert_eq!(a, vec![Action::Inject(Inject::ReleaseAll)]);
    assert_eq!(e.mode(), Mode::Local);

    let mut e = driven(0);
    assert_eq!(e.handle(Event::PeerLost, 5), vec![Action::Inject(Inject::ReleaseAll)]);
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn gestures_are_pro_only_and_never_sent_or_injected() {
    let g = Gesture::Magnify { milli: 40 };
    let local = Event::Local(Local::Gesture {
        gesture: g,
        phase: Phase::Changed,
    });
    let peer = Event::Peer(Control::Gesture {
        gesture: g,
        phase: Phase::Began,
    });
    assert!(driving().handle(local.clone(), 1).is_empty());
    assert!(driven(0).handle(peer, 1).is_empty());
    assert!(engine(MAC).handle(local, 1).is_empty());
}

/// Mac's only monitor is the top 100 rows of its 900-row box.
fn mac_top_strip() -> Vec<Rect> {
    vec![r(0, 0, 1440, 100)]
}

#[test]
fn crossing_back_announces_the_point_it_injects_and_a_hole_is_a_wall() {
    let mut e = engine_on(MAC, mac_top_strip());
    e.handle(mv(5, 0, 1439, 50), 0);
    assert_eq!(e.mode(), Mode::Driving);
    // At peer y = 450 nothing of the Mac is across: its strip is only 100 tall.
    e.handle(mv(0, 400, 0, 0), 1);
    assert_eq!(focus_of(&e.handle(mv(-5, 0, 0, 0), 2)), None);
    assert_eq!(e.mode(), Mode::Driving);
    e.handle(mv(0, -380, 0, 0), 3);
    let out = e.handle(mv(-5, 0, 0, 0), 4);
    let (who, x, y) = focus_of(&out).expect("focus message");
    assert_eq!((who, y), (MAC, 70), "the same global y, on the strip");
    assert!(out.contains(&Action::Inject(Inject::Move { x, y })), "{out:?}");
}

#[test]
fn focus_on_a_device_that_is_neither_of_us_is_never_taken_as_ours() {
    // Local: ignored. Driving: we stop driving (focus left us), and are not driven.
    let mut e = engine(PC);
    assert_eq!(e.handle(focus(OTHER, 0, 0, 1), 0), vec![]);
    assert_eq!(e.mode(), Mode::Local);
    let mut e = driving();
    let a = e.handle(focus(OTHER, 0, 0, 1), 1);
    assert!(a.contains(&Action::Swallow(false)));
    assert_eq!(e.mode(), Mode::Local);
    // Driven: the driver moved focus elsewhere.
    let mut e = driven(0);
    assert_eq!(
        e.handle(focus(OTHER, 0, 0, 1), 1),
        vec![Action::Inject(Inject::ReleaseAll)]
    );
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn handle_into_appends_to_a_reused_buffer_like_handle() {
    let ev = mv(5, 0, 1439, 450);
    let expected = engine(MAC).handle(ev.clone(), 0);
    let mut e = engine(MAC);
    let mut buf = vec![Action::Inject(Inject::ReleaseAll)];
    e.handle_into(ev, 0, &mut buf);
    assert_eq!(buf[0], Action::Inject(Inject::ReleaseAll));
    assert_eq!(&buf[1..], &expected[..]);
}

#[test]
fn takeover_distance_does_not_overflow_on_extreme_deltas() {
    let mut e = driven(0);
    let out = e.handle(mv(i32::MIN, i32::MIN, 5, 5), 10_000);
    assert_eq!(e.mode(), Mode::Local);
    assert!(out.contains(&Action::Inject(Inject::ReleaseAll)));
}

#[test]
fn a_peer_cannot_refocus_right_after_a_local_press_or_takeover() {
    let key = Event::Local(Local::Key { code: 4, pressed: true });
    // A press in Local mode: Focus{me} is ignored inside the cooldown, accepted after it.
    let mut e = engine(PC);
    e.handle(key.clone(), 5000);
    let refused = e.handle(focus(PC, 0, 450, 1), 5000 + REFOCUS_COOLDOWN_MS - 1);
    assert_eq!(
        focus_of(&refused).map(|f| f.0),
        Some(PC),
        "the refusal says focus stays here"
    );
    assert_eq!(e.mode(), Mode::Local);
    e.handle(focus(PC, 0, 450, 2), 5000 + REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven);
    // A takeover by motion starts the cooldown too.
    e.handle(mv(9, 0, 5, 5), 7000);
    assert_eq!(e.mode(), Mode::Local);
    assert!(focus_of(&e.handle(focus(PC, 0, 450, 3), 7500)).is_some());
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn local_mouse_movement_blocks_a_refocus_inside_the_cooldown() {
    let mut e = engine(PC);
    // Plain motion in Local mode (inside the screen, no edge push) is local activity.
    e.handle(mv(3, 0, 100, 100), 5000);
    assert!(focus_of(&e.handle(focus(PC, 0, 450, 1), 5000 + REFOCUS_COOLDOWN_MS - 1)).is_some());
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn local_sensor_jitter_never_refuses_a_refocus() {
    let mut e = engine(PC);
    for i in 1..20u64 {
        e.handle(mv(1, 0, 100, 100), 5000 + i * 300); // one pixel every 300 ms
    }
    e.handle(focus(PC, 0, 450, 1), 5000 + 19 * 300 + 1);
    assert_eq!(e.mode(), Mode::Driven, "jitter is not the user at the mouse");
}

#[test]
fn a_peer_that_keeps_regrabbing_inside_the_cooldown_meets_a_longer_one_up_to_the_cap() {
    let mut e = engine(PC);
    e.handle(mv(9, 0, 5, 5), 0); // local activity
    e.handle(focus(PC, 0, 450, 1), REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven);
    let mut now = 10_000;
    e.handle(mv(9, 0, 5, 5), now); // the user takes control back
    assert_eq!(e.mode(), Mode::Local);
    let mut last = 0;
    for seq in 2..12 {
        now += 100;
        e.handle(focus(PC, 0, 450, seq), now);
        assert_eq!(e.mode(), Mode::Local, "refused inside the cooldown");
        last = e.guard.refocus_cooldown_ms;
    }
    assert_eq!(last, REFOCUS_COOLDOWN_MAX_MS);
    // Still refused just before the cap passes, taken after it.
    e.handle(focus(PC, 0, 450, 20), 10_000 + REFOCUS_COOLDOWN_MAX_MS - 1);
    assert_eq!(e.mode(), Mode::Local);
    e.handle(focus(PC, 0, 450, 21), 10_000 + REFOCUS_COOLDOWN_MAX_MS);
    assert_eq!(e.mode(), Mode::Driven);
    assert_eq!(
        e.guard.refocus_cooldown_ms, REFOCUS_COOLDOWN_MS,
        "an accepted grab resets it"
    );
}

#[test]
fn a_lengthened_cooldown_returns_to_normal_once_the_fight_is_over() {
    let mut e = engine(PC);
    e.handle(mv(9, 0, 5, 5), 0); // local activity
    e.handle(focus(PC, 0, 450, 1), REFOCUS_COOLDOWN_MS);
    e.handle(mv(9, 0, 5, 5), 10_000); // the user takes control back
    for seq in 2..12 {
        e.handle(focus(PC, 0, 450, seq), 10_000 + u64::from(seq) * 100);
    }
    assert_eq!(e.guard.refocus_cooldown_ms, REFOCUS_COOLDOWN_MAX_MS);
    // The peer gave up; long after, the user types, and a grab past the normal cooldown is taken.
    let key = Event::Local(Local::Key { code: 4, pressed: true });
    e.handle(key, 3_600_000);
    e.handle(focus(PC, 0, 450, 20), 3_600_000 + 2 * REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven);
}

#[test]
fn alternating_crossings_with_local_activity_never_lengthen_the_cooldown() {
    let mut e = engine(PC);
    let mut now = 10_000;
    for seq in 0..20 {
        e.handle(mv(9, 0, 5, 5), now); // local activity (or a takeover once driven)
        now += REFOCUS_COOLDOWN_MS;
        e.handle(focus(PC, 0, 450, seq), now);
        assert_eq!(e.mode(), Mode::Driven);
        assert_eq!(e.guard.refocus_cooldown_ms, REFOCUS_COOLDOWN_MS);
        now += TAKEOVER_HOLD_MS + 1;
    }
}

#[test]
fn sparse_sensor_noise_never_takes_over_but_a_small_push_does() {
    let mut e = driven(0);
    for i in 1..600u64 {
        e.handle(mv(1, 0, 5, 5), i * 400); // one pixel every 400 ms for four minutes
    }
    assert_eq!(e.mode(), Mode::Driven);
    e.handle(mv(1, 1, 5, 5), 300_000);
    e.handle(mv(1, 0, 5, 5), 300_100);
    assert_eq!(e.mode(), Mode::Local, "3 px within a window is deliberate");
}

#[test]
fn a_lost_button_release_blocks_a_refocus_until_a_click_or_escape() {
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 1000); // the release never arrives
    let late = 1000 + HELD_REFUSE_MS - 1;
    e.handle(focus(PC, 0, 450, 1), late);
    assert_eq!(e.mode(), Mode::Local, "a fresh hold is never guessed away");
    e.handle(btn(Button::Left, true), late + 1); // the next click clears it
    e.handle(btn(Button::Left, false), late + 2);
    e.handle(focus(PC, 0, 450, 2), late + 2 + REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven, "a click ends the lost hold");
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 1000);
    e.handle(Event::Escape, 1001);
    e.handle(focus(PC, 0, 450, 1), 1000 + REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven, "escape forgets held buttons");
}

#[test]
fn a_refused_crossing_returns_the_sender_to_local() {
    let mut mac = driving();
    let mut pc = engine(PC);
    pc.handle(Event::Local(Local::Key { code: 4, pressed: true }), 5000);
    let crossing = Event::Peer(Control::Focus {
        peer: PC,
        x: 0,
        y: 450,
        seq: 1,
    });
    let reply = pc.handle(crossing, 5100);
    assert_eq!(pc.mode(), Mode::Local);
    let Some(Action::Send(back)) = reply.into_iter().next() else {
        panic!("no refusal sent");
    };
    let out = mac.handle(Event::Peer(back), 5200);
    assert_eq!(mac.mode(), Mode::Local);
    assert!(out.contains(&Action::Swallow(false)));
}

#[test]
fn normal_edge_handover_still_works_without_local_presses() {
    let mut e = engine(PC);
    e.handle(mv(1, 1, 5, 5), 0); // motion is local activity, but only inside the cooldown
    e.handle(focus(PC, 0, 450, 1), REFOCUS_COOLDOWN_MS);
    assert_eq!(e.mode(), Mode::Driven);
}

/// A held input on the peer: a key code or a button.
#[derive(Clone, Copy, Debug)]
enum Held {
    Key(u32),
    Btn(Button),
}

/// Every way a Driving engine can stop driving, as the event that does it.
const EXITS: [&str; 5] = ["escape", "peer lost", "refused", "takeover", "crossing back"];

/// The key and button releases among `actions`, as sorted debug strings, for set comparison.
fn releases(actions: &[Action]) -> Vec<String> {
    let mut v: Vec<String> = actions
        .iter()
        .filter_map(|a| match a {
            Action::Send(Control::Key { code, pressed: false }) => Some(format!("key {code}")),
            Action::Send(Control::Button {
                button, pressed: false, ..
            }) => Some(format!("btn {button:?}")),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

/// The sorted release strings that exactly undo `held`.
fn expected_releases(held: &[Held]) -> Vec<String> {
    let mut v: Vec<String> = held
        .iter()
        .map(|h| match h {
            Held::Key(c) => format!("key {c}"),
            Held::Btn(b) => format!("btn {b:?}"),
        })
        .collect();
    v.sort();
    v
}

#[test]
fn held_keys_and_buttons_are_released_on_every_way_out_of_driving() {
    let key = |c| Held::Key(c);
    let sets: [Vec<Held>; 5] = [
        vec![],
        vec![key(4)],
        vec![key(4), key(0xE1)],
        vec![Held::Btn(Button::Left)],
        vec![key(0xE3), Held::Btn(Button::Left), Held::Btn(Button::Right)],
    ];
    for held in &sets {
        for exit in EXITS {
            let mut e = driving();
            for h in held {
                match *h {
                    Held::Key(code) => e.handle(Event::Local(Local::Key { code, pressed: true }), 1),
                    Held::Btn(button) => e.handle(btn(button, true), 1),
                };
            }
            let buttons = held.iter().any(|h| matches!(h, Held::Btn(_)));
            let out = match exit {
                "escape" => e.handle(Event::Escape, 2),
                "peer lost" => e.handle(Event::PeerLost, 2),
                "refused" => e.handle(focus(PC, 0, 0, 1), 2),
                "takeover" => e.handle(focus(MAC, 5, 5, 1), 2),
                _ if buttons => {
                    // No screen changes mid-drag: crossing back is held off until the buttons go.
                    let out = e.handle(mv(-20, 0, 1439, 450), 2);
                    assert_eq!(e.mode(), Mode::Driving, "{held:?} crossing back");
                    assert!(releases(&out).is_empty(), "{held:?} crossing back");
                    continue;
                }
                _ => e.handle(mv(-20, 0, 1439, 450), 2),
            };
            let want = if exit == "peer lost" {
                vec![] // nobody left to tell; the held set is just forgotten
            } else {
                expected_releases(held)
            };
            assert_eq!(releases(&out), want, "{held:?} via {exit}");
            assert!(!out.contains(&Action::Swallow(true)), "{held:?} via {exit}");
            let first = out.iter().find(|a| matches!(a, Action::Swallow(_) | Action::Send(_)));
            assert_eq!(
                first,
                Some(&Action::Swallow(false)),
                "local input waits for no send: {held:?} via {exit}"
            );
            assert!(
                e.sent.keys.is_empty() && e.sent.buttons.is_empty(),
                "{held:?} via {exit}"
            );
        }
    }
}

#[test]
fn nothing_stale_is_released_on_the_next_drive_after_peer_loss() {
    let mut e = driving();
    e.handle(Event::Local(Local::Key { code: 4, pressed: true }), 1);
    e.handle(Event::PeerLost, 2);
    e.handle(mv(5, 0, 1439, 450), 3);
    assert_eq!(e.mode(), Mode::Driving);
    assert!(
        releases(&e.handle(Event::Escape, 4)).is_empty(),
        "the lost session's key is forgotten"
    );
}

#[test]
fn escape_chord_keys_held_before_a_crossing_are_never_released_on_the_peer() {
    let mut e = engine(MAC);
    // The chord is partly down locally (Ctrl, Alt) when the cursor crosses.
    for code in [0xE0, 0xE2] {
        e.handle(Event::Local(Local::Key { code, pressed: true }), 0);
    }
    e.handle(mv(5, 0, 1439, 450), 1);
    assert_eq!(e.mode(), Mode::Driving);
    assert!(
        e.sent.keys.is_empty(),
        "keys pressed before the crossing were never sent"
    );
    // The user finishes the chord on the peer's side: that last key was sent, and gets released.
    e.handle(
        Event::Local(Local::Key {
            code: 0x29,
            pressed: true,
        }),
        2,
    );
    let out = e.handle(Event::Escape, 3);
    assert_eq!(releases(&out), ["key 41"]);
    assert_eq!(e.mode(), Mode::Local);
}

#[test]
fn escape_when_not_driving_does_nothing_and_inside_the_hold_still_takes_over() {
    let mut e = engine(MAC);
    assert_eq!(e.handle(Event::Escape, 5), vec![], "Local: nothing to undo");
    assert_eq!(e.mode(), Mode::Local);
    let mut e = driven(0);
    let out = e.handle(Event::Escape, 1);
    assert!(out.contains(&Action::Inject(Inject::ReleaseAll)), "{out:?}");
    assert_eq!(e.mode(), Mode::Local, "even inside the 300 ms hold");
    assert_eq!(e.handle(Event::Escape, 2), vec![], "a second chord is a no-op");
}

#[test]
fn escape_chord_with_key_repeat_releases_each_key_once() {
    let mut e = driving();
    for t in 1..=5 {
        e.handle(
            Event::Local(Local::Key {
                code: 0x29,
                pressed: true,
            }),
            t,
        ); // auto-repeat: down, down, down
    }
    let out = e.handle(Event::Escape, 6);
    assert_eq!(releases(&out), ["key 41"], "one release however many repeats");
    assert_eq!(
        e.handle(Event::Escape, 7),
        vec![],
        "the repeated chord finds nothing to do"
    );
    assert_eq!(
        e.handle(
            Event::Local(Local::Key {
                code: 0x29,
                pressed: false
            }),
            8
        ),
        vec![],
        "late key-up stays local"
    );
}

/// The alphabet of the exhaustive run: edge push, key down, key up, focus to them, focus to me,
/// the escape chord, peer lost, a takeover-sized local move, and the peer's key, text, button and
/// scroll (which may only ever be injected while driven).
fn alphabet() -> [Event; 12] {
    [
        mv(5, 0, 1439, 450),
        Event::Local(Local::Key { code: 4, pressed: true }),
        Event::Local(Local::Key {
            code: 4,
            pressed: false,
        }),
        focus(PC, 3, 3, 1),
        focus(MAC, 0, 450, 2),
        Event::Escape,
        Event::PeerLost,
        mv(10, 0, 5, 5),
        Event::Peer(Control::Key { code: 4, pressed: true }),
        Event::Peer(Control::KeyText {
            code: 4,
            text: "a".into(),
        }),
        Event::Peer(Control::Button {
            button: Button::Left,
            pressed: true,
            x: 30,
            y: 40,
        }),
        Event::Peer(Control::Scroll {
            dx: 0,
            dy: 120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None,
        }),
    ]
}

/// Runs `events` from `start`, checking the engine invariants after every step.
fn check_run(start: Mode, events: &[Event]) {
    let mut e = match start {
        Mode::Local => engine(MAC),
        Mode::Driving => driving(),
        Mode::Driven => driven(0),
    };
    let mut swallowing = start == Mode::Driving;
    let mut peer_keys: Vec<u32> = Vec::new();
    for (step, ev) in events.iter().enumerate() {
        let ctx = format!("{start:?} then {:?} at step {step}", &events[..=step]);
        let was = e.mode();
        let out = e.handle(ev.clone(), (step as u64 + 1) * 400);
        if was == Mode::Driven && e.mode() != Mode::Driven {
            assert!(
                out.contains(&Action::Inject(Inject::ReleaseAll)),
                "leaving Driven releases: {ctx}"
            );
        }
        let typed = |a: &Action| {
            matches!(
                a,
                Action::Inject(
                    Inject::Key { .. } | Inject::Button { .. } | Inject::Scroll { .. } | Inject::Text { .. }
                )
            )
        };
        assert!(
            e.mode() == Mode::Driven || !out.iter().any(typed),
            "input injected outside Driven: {ctx}"
        );
        for a in &out {
            match a {
                Action::Swallow(on) => swallowing = *on,
                Action::Send(Control::Key { code, pressed: true }) => {
                    peer_keys.retain(|c| c != code);
                    peer_keys.push(*code);
                }
                Action::Send(Control::Key { code, pressed: false }) => {
                    peer_keys.retain(|c| c != code);
                }
                _ => {}
            }
        }
        if *ev == Event::PeerLost {
            peer_keys.clear(); // the link is gone: nothing can be sent, nothing is held
        }
        let driving = matches!(e.mode(), Mode::Driving);
        assert_eq!(swallowing, driving, "swallow follows driving: {ctx}");
        assert!(!out.contains(&Action::Swallow(true)) || driving, "{ctx}");
        assert_eq!(e.sent.keys, peer_keys, "held on the peer = presses - releases: {ctx}");
        if !driving {
            assert!(peer_keys.is_empty() && e.sent.buttons.is_empty(), "{ctx}");
        }
    }
}

#[test]
fn every_event_sequence_up_to_four_keeps_the_engine_consistent() {
    let alpha = alphabet();
    let mut seqs: Vec<Vec<usize>> = vec![vec![]];
    for _ in 0..4 {
        let mut next = Vec::new();
        for s in &seqs {
            for i in 0..alpha.len() {
                let mut t = s.clone();
                t.push(i);
                next.push(t);
            }
        }
        for s in &next {
            let events: Vec<Event> = s.iter().map(|&i| alpha[i].clone()).collect();
            check_run(Mode::Local, &events);
            check_run(Mode::Driving, &events);
            check_run(Mode::Driven, &events);
        }
        seqs = next;
    }
}

#[test]
fn a_refusal_after_leaving_driving_names_a_point_on_this_screen() {
    let mut e = driving();
    e.handle(Event::Local(Local::Key { code: 4, pressed: true }), 10);
    // The peer took focus itself; we are Local with the cursor back on our own 1440 x 900 screen.
    e.handle(focus(OTHER, 0, 0, 1), 20);
    assert_eq!(e.mode(), Mode::Local);
    let (_, x, y) = focus_of(&e.handle(focus(MAC, 0, 0, 2), 30)).expect("a refusal");
    assert!(
        (0..1440).contains(&x) && (0..900).contains(&y),
        "({x}, {y}) is on the Mac"
    );
}

#[test]
fn simultaneous_crossings_end_with_both_sides_local() {
    let mut a = driving();
    a.handle(Event::Local(Local::Key { code: 4, pressed: true }), 10);
    let out = a.handle(focus(MAC, 0, 450, 1), 20);
    assert_eq!(a.mode(), Mode::Local, "refused inside the cooldown, like Local");
    assert_eq!(focus_of(&out).map(|f| f.0), Some(MAC));
    assert!(out.contains(&Action::Swallow(false)));
}

#[test]
fn slow_movement_adds_up_to_a_takeover() {
    let mut e = driven(0);
    assert_eq!(e.handle(mv(1, 0, 5, 5), 400), vec![]);
    assert_eq!(e.handle(mv(0, 1, 5, 6), 410), vec![]);
    assert!(
        e.handle(mv(1, 0, 6, 6), 420)
            .contains(&Action::Inject(Inject::ReleaseAll))
    );
    assert_eq!(e.mode(), Mode::Local);
    // The tally restarts with the next period of being driven.
    e.handle(focus(PC, 0, 450, 20), 5000);
    assert_eq!(e.handle(mv(2, 0, 5, 5), 6000), vec![]);
}

#[test]
fn motion_inside_the_hold_is_not_counted_towards_a_takeover() {
    let mut e = driven(0);
    assert_eq!(e.handle(mv(2, 0, 5, 5), 100), vec![], "noise inside the hold");
    assert_eq!(
        e.handle(mv(2, 0, 5, 5), 310),
        vec![],
        "does not add to the noise before it"
    );
    assert!(
        e.handle(mv(3, 0, 5, 5), 320)
            .contains(&Action::Inject(Inject::ReleaseAll))
    );
}

#[test]
fn a_refused_crossing_puts_the_cursor_back_so_further_motion_stays_local() {
    let mut e = driving();
    e.handle(Event::Local(Local::Key { code: 4, pressed: true }), 10);
    let out = e.handle(focus(MAC, 0, 450, 1), 20);
    assert_eq!(e.mode(), Mode::Local);
    assert!(
        out.contains(&Action::Inject(Inject::Move { x: 720, y: 450 })),
        "{out:?}"
    );
    assert_eq!(focus_of(&out), Some((MAC, 720, 450)));
    // The OS cursor is now mid-screen: pushing on outwards no longer reaches the edge.
    for i in 1..20 {
        assert_eq!(e.handle(mv(5, 0, 720 + 5 * i, 450), 30), vec![]);
    }
}

#[test]
fn an_accepted_focus_while_driving_injects_only_the_entry_point() {
    let mut e = driving();
    let out = e.handle(focus(MAC, 7, 8, 1), 5000);
    assert_eq!(e.mode(), Mode::Driven);
    let injects: Vec<_> = out
        .iter()
        .filter(|a| matches!(a, Action::Inject(Inject::Move { .. })))
        .collect();
    assert_eq!(injects, [&Action::Inject(Inject::Move { x: 7, y: 8 })]);
}

#[test]
fn the_users_own_crossings_back_and_forth_never_grow_the_cooldown() {
    let mut e = engine(PC);
    for i in 0..12u32 {
        let now = u64::from(i) * 4000;
        e.handle(focus(PC, 0, 450, i), now);
        assert_eq!(e.mode(), Mode::Driven, "crossing {i}");
        // The peer's user walks back: it announces focus on itself.
        e.handle(focus(MAC, 1439, 450, i), now + 2000);
        assert_eq!(e.mode(), Mode::Local);
    }
    assert_eq!(e.guard.refocus_cooldown_ms, REFOCUS_COOLDOWN_MS);
}

#[test]
fn a_held_local_button_refuses_a_refocus_until_it_is_released() {
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 0);
    assert!(focus_of(&e.handle(focus(PC, 0, 450, 1), HELD_REFUSE_MS - 1)).is_some());
    assert_eq!(e.mode(), Mode::Local);
    e.handle(btn(Button::Left, false), HELD_REFUSE_MS - 1);
    e.handle(focus(PC, 0, 450, 2), HELD_REFUSE_MS + 5000);
    assert_eq!(e.mode(), Mode::Driven);
}

#[test]
fn a_lost_button_release_stops_refusing_a_refocus_once_stale() {
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 0);
    // The release never arrives: past the bound, the peer's hand-off is accepted.
    e.handle(focus(PC, 0, 450, 1), HELD_REFUSE_MS);
    assert_eq!(e.mode(), Mode::Driven);
}

#[test]
fn a_drag_held_still_keeps_guarding_until_released() {
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 0);
    e.handle(mv(1, 0, 100, 100), 100);
    assert!(e.guard.buttons_down(), "a drag in motion is a live hold");
    // Held still for a long time, then moved: still a drag, so it must not cross.
    e.handle(mv(1, 0, 101, 100), 100 + LONG);
    assert!(e.guard.buttons_down(), "a drag held still is still a drag");
    e.handle(Event::Escape, 101 + LONG);
    assert!(!e.guard.buttons_down(), "Escape clears a lost release");
}

#[test]
fn a_long_drag_with_motion_refuses_a_refocus_throughout() {
    let mut e = engine(PC);
    e.handle(btn(Button::Left, true), 0);
    for i in 1..=100u32 {
        let now = u64::from(i) * 100;
        e.handle(mv(1, 0, 100, 100), now);
        e.handle(focus(PC, 0, 450, i), now);
        assert_eq!(e.mode(), Mode::Local, "at {now} ms");
    }
}

#[test]
fn a_drag_along_the_edge_facing_us_stops_at_it_and_keeps_its_other_component() {
    let mut e = driving();
    e.handle(btn(Button::Left, true), 1);
    // Entered at x = 4: a push past the edge reaches its last pixel, as at any wall, and the vertical part goes too.
    let out = e.handle(mv(-5, 10, 0, 0), 2);
    assert_eq!(e.mode(), Mode::Driving);
    assert!(
        matches!(out.as_slice(), [Action::SendMotion(Motion { x: 0, y: 460, .. })]),
        "{out:?}"
    );
    let out = e.handle(mv(-5000, 0, 0, 0), 3);
    assert_eq!(e.mode(), Mode::Driving, "however hard the push");
    assert!(
        matches!(out.as_slice(), [Action::SendMotion(Motion { x: 0, y: 460, .. })]),
        "{out:?}"
    );
}

#[test]
fn a_drag_held_still_while_driving_still_cannot_cross_home() {
    let mut e = driving();
    e.handle(btn(Button::Left, true), 1);
    e.handle(mv(-5, 0, 0, 0), 2);
    assert_eq!(e.mode(), Mode::Driving, "a drag in motion stays on the peer");
    // Held still past the stale time, then pushed home: the drag stays on the peer, undropped.
    let out = e.handle(mv(-5, 0, 0, 0), 2 + LONG);
    assert_eq!(e.mode(), Mode::Driving);
    assert!(releases(&out).is_empty(), "{out:?}");
}

#[test]
fn a_zero_move_while_driving_sends_nothing_and_spends_no_sequence_number() {
    let mut e = driving();
    assert_eq!(e.handle(mv(0, 0, 0, 0), 5), vec![]);
    let out = e.handle(mv(1, 0, 0, 0), 6);
    assert!(matches!(&out[..], [Action::SendMotion(m)] if m.seq == 0), "{out:?}");
}

#[test]
fn inject_for_remaps_keys_and_passes_only_valid_text() {
    let key = Control::Key {
        code: 0xE3,
        pressed: true,
    };
    assert!(matches!(inject_for(key, Os::MacOs, Os::Windows), Some(Inject::Key { code, .. }) if code != 0xE3));
    let text = |t: &str| Control::KeyText {
        text: t.into(),
        code: 0,
    };
    assert!(matches!(
        inject_for(text("a"), Os::Linux, Os::Linux),
        Some(Inject::Text { .. })
    ));
    assert_eq!(inject_for(text("\u{0}"), Os::Linux, Os::Linux), None);
    assert_eq!(
        inject_for(Control::Clipboard { text: "x".into() }, Os::Linux, Os::Linux),
        None
    );
}

#[test]
fn scroll_is_forwarded_while_driving_and_injected_while_driven_and_nowhere_else() {
    let scroll = |dy| Control::Scroll {
        dx: 0,
        dy,
        unit: ScrollUnit::Notch120,
        phase: Phase::None,
    };
    let mut mac = driving();
    let out = mac.handle(
        Event::Local(Local::Scroll {
            dx: 0,
            dy: -120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None,
        }),
        1,
    );
    assert!(out.contains(&Action::Send(scroll(-120))), "{out:?}");
    let mut pc = driven(0);
    let out = pc.handle(Event::Peer(scroll(120)), 1);
    assert!(
        out.contains(&Action::Inject(Inject::Scroll {
            dx: 0,
            dy: 120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None
        })),
        "{out:?}"
    );
    assert!(matches!(
        inject_for(scroll(1), Os::Linux, Os::Linux),
        Some(Inject::Scroll { dy: 1, .. })
    ));
    let mut idle = engine(PC);
    assert!(
        !idle
            .handle(Event::Peer(scroll(120)), 1)
            .iter()
            .any(|a| matches!(a, Action::Inject(_)))
    );
}

#[test]
fn the_engine_reports_the_monitors_it_was_given_or_the_whole_screen() {
    assert_eq!(engine(MAC).monitors(), [r(0, 0, 1440, 900)]);
    let two = vec![r(0, 0, 720, 900), r(720, 0, 720, 900)];
    assert_eq!(engine_on(MAC, two.clone()).monitors(), two);
}

/// The Mac and PC desk with the PC moved to `x`, 300 below the Mac's top (`laid` tells it apart).
fn moved_desk(author: PeerId, mac_x: i32, pc_x: i32) -> Desk {
    Desk {
        version: 2,
        author,
        screens: vec![ds(MAC, mac_x, 1440, 900), ds(PC, pc_x, 1920, 1080)],
    }
}

#[test]
fn a_new_desk_applies_at_once_while_local_and_keeps_the_cursor_on_this_screen() {
    let mut mac = engine(MAC);
    assert_eq!(mac.laid(), 0);
    // The PC now sits on the left: the right edge has nothing across, the left one has.
    mac.set_desk(&moved_desk(MAC, 1920, 0)).unwrap();
    assert_eq!((mac.laid(), mac.neighbours()), (1, [true, false, false, false]));
    mac.handle(mv(0, 0, 700, 300), 0);
    assert!(mac.handle(mv(5, 0, 1439, 450), 1).is_empty(), "a wall now");
    assert_eq!(mac.mode(), Mode::Local);
    assert!(!mac.handle(mv(-5, 0, 0, 450), 2).is_empty());
    assert_eq!(mac.mode(), Mode::Driving);
}

#[test]
fn a_desk_with_other_monitors_of_ours_replaces_them_when_it_is_laid_out() {
    // A display was plugged in: the Mac now has two monitors, announced in a new Desk.
    let two = Desk {
        version: 2,
        author: PC,
        screens: vec![
            ds(MAC, 0, 720, 900),
            DeskScreen {
                name: "1:1".into(),
                ..ds(MAC, 720, 720, 900)
            },
            ds(PC, 1440, 1920, 1080),
        ],
    };
    let mut mac = engine(MAC);
    mac.set_desk(&two).unwrap();
    assert_eq!(mac.monitors(), [r(0, 0, 720, 900), r(720, 0, 720, 900)]);
    // While the cursor is on the peer the old monitors stay until it is home.
    let mut driving = driving();
    driving.set_desk(&two).unwrap();
    assert_eq!(driving.monitors(), [r(0, 0, 1440, 900)]);
    driving.handle(Event::Escape, 10);
    assert_eq!(driving.monitors(), [r(0, 0, 720, 900), r(720, 0, 720, 900)]);
}

#[test]
fn a_desk_whose_origin_moved_keeps_the_local_position() {
    // The author's own computer sits at the origin: ours is placed after it, so our box origin is not 0.
    let mut pc = engine(PC);
    pc.handle(mv(0, 0, 700, 300), 0);
    pc.set_desk(&moved_desk(PC, 1920, 0)).unwrap();
    // 1920 across to the right is the Mac's: pushing the right edge of the PC crosses.
    pc.handle(mv(5, 0, 1919, 450), 1);
    assert_eq!(pc.mode(), Mode::Driving);
}

#[test]
fn a_desk_is_held_while_driving_or_driven_and_applies_after_the_event_that_returns_local() {
    let mut mac = driving();
    mac.set_desk(&moved_desk(MAC, 1920, 0)).unwrap();
    assert_eq!(mac.laid(), 0, "the cursor is on the peer: nothing moves under it");
    // A newer one replaces the held one.
    mac.set_desk(&moved_desk(MAC, 0, 1440)).unwrap();
    assert_eq!(mac.laid(), 0);
    mac.handle(Event::Escape, 10);
    assert_eq!((mac.mode(), mac.laid()), (Mode::Local, 1));
    assert_eq!(mac.neighbours(), [false, true, false, false]);
    let mut driven_pc = driven(0);
    driven_pc.set_desk(&moved_desk(MAC, 1920, 0)).unwrap();
    assert_eq!(driven_pc.laid(), 0);
    driven_pc.handle(Event::PeerLost, 5);
    assert_eq!((driven_pc.mode(), driven_pc.laid()), (Mode::Local, 1));
}

#[test]
fn a_bad_desk_is_refused_and_the_one_in_force_stays() {
    let mut mac = engine(MAC);
    let third = Desk {
        screens: vec![ds(MAC, 0, 10, 10), ds(OTHER, 10, 10, 10)],
        ..moved_desk(MAC, 0, 0)
    };
    assert_eq!(mac.set_desk(&third), Err(LayoutError::NotThisPair));
    assert_eq!(mac.set_desk(&moved_desk(MAC, 0, 100)), Err(LayoutError::Overlap));
    assert_eq!(mac.laid(), 0);
    // A held one that was refused is not held.
    let mut driving = driving();
    assert!(driving.set_desk(&third).is_err());
    driving.handle(Event::Escape, 1);
    assert_eq!(driving.laid(), 0);
}

/// Far longer than any hold a guess could time out: a held button is never guessed away.
const LONG: u64 = 60_000;

#[test]
fn laying_a_held_desk_with_none_held_changes_nothing_and_a_cursor_on_the_peer_keeps_its_own_spot() {
    let mut mac = engine(MAC);
    mac.lay_pending();
    assert_eq!(mac.laid(), 0, "nothing held");
    mac.switcher.on_peer = true;
    mac.set_desk(&Desk {
        version: 2,
        author: MAC,
        screens: vec![ds(MAC, 0, 1440, 900), ds(PC, 1440, 1920, 1080)],
    })
    .unwrap();
    assert_eq!(mac.laid(), 1, "the new desk is in force");
}
