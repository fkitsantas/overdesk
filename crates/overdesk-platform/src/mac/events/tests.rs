use super::*;
use crate::input::{Held, LocalDowns};

const VK_LCMD: u16 = 0x37;
const VK_RCMD: u16 = 0x36;
const VK_LSHIFT: u16 = 0x38;
const VK_RSHIFT: u16 = 0x3C;
const VK_CAPS: u16 = 0x39;
const VK_FN: u16 = 0x3F;

#[test]
fn left_command_press_and_release() {
    assert_eq!(
        modifier_change(VK_LCMD, FLAG_COMMAND | DEV_LCMD),
        Some(ModChange::Press(0xE3))
    );
    assert_eq!(modifier_change(VK_LCMD, 0), Some(ModChange::Release(0xE3)));
}

#[test]
fn releasing_left_command_while_right_held_is_a_release() {
    // Generic Command flag stays set because right Command is still down.
    assert_eq!(
        modifier_change(VK_LCMD, FLAG_COMMAND | DEV_RCMD),
        Some(ModChange::Release(0xE3))
    );
    assert_eq!(
        modifier_change(VK_RCMD, FLAG_COMMAND | DEV_RCMD),
        Some(ModChange::Press(0xE7))
    );
}

#[test]
fn fn_globe_and_caps_lock() {
    let fn_code = overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03;
    assert_eq!(modifier_change(VK_FN, FLAG_FN), Some(ModChange::Press(fn_code)));
    assert_eq!(modifier_change(VK_FN, 0), Some(ModChange::Release(fn_code)));
    assert_eq!(modifier_change(VK_CAPS, 0), Some(ModChange::Toggle(0x39)));
}

#[test]
fn non_modifier_key_is_not_a_mod_change() {
    assert_eq!(modifier_change(0x00, FLAG_SHIFT | DEV_LSHIFT), None);
    let _ = VK_LSHIFT;
}

#[test]
fn flags_carry_generic_and_side_bits() {
    assert_eq!(flags_for(&[]), 0);
    assert_eq!(flags_for(&[0xE3, 0x06]), FLAG_COMMAND | DEV_LCMD);
    assert_eq!(flags_for(&[0xE1, 0xE5]), FLAG_SHIFT | DEV_LSHIFT | DEV_RSHIFT);
    assert_eq!(
        flags_for(&[0xE4, 0xE6]),
        FLAG_CONTROL | DEV_RCTL | FLAG_OPTION | DEV_RALT
    );
    assert_eq!(flags_for(&[overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03]), FLAG_FN);
}

#[test]
fn scroll_phases_round_trip() {
    use Phase::*;
    for p in [
        None,
        Began,
        Changed,
        Ended,
        Cancelled,
        MayBegin,
        MomentumBegan,
        Momentum,
        MomentumEnded,
    ] {
        let (s, m) = phase_to_cg(p);
        assert_eq!(phase_from_cg(s, m), p, "{p:?}");
    }
    assert_eq!(phase_to_cg(Began), (1, 0));
    assert_eq!(phase_to_cg(MayBegin), (128, 0));
    assert_eq!(phase_to_cg(Momentum), (0, 2));
    assert_eq!(phase_from_cg(77, 0), None);
}

#[test]
fn moves_with_buttons_held_are_drags() {
    assert_eq!(move_kind(&[]), MoveKind::Moved);
    assert_eq!(move_kind(&[Button::Right, Button::Left]), MoveKind::LeftDragged);
    assert_eq!(move_kind(&[Button::Right]), MoveKind::RightDragged);
    assert_eq!(move_kind(&[Button::Middle]), MoveKind::OtherDragged);
}

#[test]
fn double_and_triple_click() {
    let mut c = ClickCounter::default();
    assert_eq!(c.press(Button::Left, 1000, 10, 10, 500), 1);
    assert_eq!(c.press(Button::Left, 1300, 12, 9, 500), 2);
    assert_eq!(c.press(Button::Left, 1700, 12, 9, 500), 3);
}

#[test]
fn slow_far_or_other_button_resets_count() {
    let mut c = ClickCounter::default();
    c.press(Button::Left, 0, 0, 0, 500);
    assert_eq!(c.press(Button::Left, 501, 0, 0, 500), 1, "too slow");
    assert_eq!(c.press(Button::Left, 600, CLICK_SLOP + 1, 0, 500), 1, "too far");
    assert_eq!(c.press(Button::Right, 700, CLICK_SLOP + 1, 0, 500), 1, "other button");
}

#[test]
fn release_of_locally_pressed_key_passes_while_swallowing() {
    let mut l = LocalDowns::default();
    assert!(l.deliver_locally(Held::Key(0xE3), true, false));
    assert!(
        l.deliver_locally(Held::Key(0xE3), false, true),
        "Cmd would stick on the Mac"
    );
}

#[test]
fn input_while_swallowing_stays_off_this_mac() {
    let mut l = LocalDowns::default();
    assert!(!l.deliver_locally(Held::Button(Button::Left), true, true));
    assert!(!l.deliver_locally(Held::Button(Button::Left), false, true));
}

#[test]
fn local_input_flows_when_not_swallowing() {
    let mut l = LocalDowns::default();
    // Release of a key pressed before capture started.
    assert!(l.deliver_locally(Held::Key(0x04), false, false));
    assert!(l.deliver_locally(Held::Key(0x04), true, false));
    assert!(l.deliver_locally(Held::Key(0x04), false, false));
    // Already released: a later release while swallowing is not local.
    assert!(!l.deliver_locally(Held::Key(0x04), false, true));
}
/// A recorded-style sideways swipe: began, a few changes, ended.
fn swipe(steps: &[(i64, f64)]) -> Vec<Option<Gesture>> {
    let mut d = DockSwipe::default();
    steps
        .iter()
        .map(|&(phase, progress)| {
            d.feed(DockSample {
                motion: 1,
                phase,
                progress,
            })
        })
        .collect()
}

#[test]
fn a_committed_sideways_swipe_fires_once_at_its_end() {
    let out = swipe(&[(1, 0.0), (2, 0.04), (2, 0.31), (4, 0.31)]);
    assert_eq!(&out[..3], [None, None, None]);
    assert_eq!(out[3], Some(Gesture::TwoFingerSwipe { right: false }));
    let out = swipe(&[(1, 0.0), (2, -0.2), (4, 0.0)]);
    assert_eq!(
        out[2],
        Some(Gesture::TwoFingerSwipe { right: true }),
        "end without progress uses the last"
    );
}

#[test]
fn a_short_cancelled_or_unbegun_swipe_fires_nothing() {
    assert_eq!(swipe(&[(1, 0.0), (2, 0.05), (4, 0.05)])[2], None);
    assert_eq!(swipe(&[(1, 0.0), (2, 0.5), (8, 0.5), (4, 0.5)]), vec![None; 4]);
    assert_eq!(swipe(&[(4, 0.9)]), vec![None], "an end with no begin (tap was off)");
}

#[test]
fn vertical_and_pinch_swipes_are_ignored_and_reset_forgets() {
    let mut d = DockSwipe::default();
    for motion in [2, 3] {
        for phase in [1, 2, 4] {
            assert_eq!(
                d.feed(DockSample {
                    motion,
                    phase,
                    progress: 0.9
                }),
                None
            );
        }
    }
    d.feed(DockSample {
        motion: 1,
        phase: 1,
        progress: 0.0,
    });
    d.reset();
    assert_eq!(
        d.feed(DockSample {
            motion: 1,
            phase: 4,
            progress: 0.9
        }),
        None
    );
}

#[test]
fn a_swipe_whose_first_event_has_no_motion_still_fires() {
    let mut d = DockSwipe::default();
    let mut feed = |motion, phase, progress| {
        d.feed(DockSample {
            motion,
            phase,
            progress,
        })
    };
    assert_eq!(feed(0, 1, 0.0), None);
    assert_eq!(feed(1, 2, 0.3), None);
    assert_eq!(feed(0, 4, 0.3), Some(Gesture::TwoFingerSwipe { right: false }));
}

#[test]
fn a_generic_flag_alone_means_the_modifier_is_down() {
    assert_eq!(modifier_change(VK_LCMD, FLAG_COMMAND), Some(ModChange::Press(0xE3)));
    assert_eq!(modifier_change(VK_LSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE1)));
    assert_eq!(modifier_change(VK_LCMD, FLAG_SHIFT), Some(ModChange::Release(0xE3)));
}

#[test]
fn a_side_bit_less_source_with_both_shifts_down_releases_each() {
    let m = |vk, f| modifier_change(vk, f);
    assert_eq!(m(VK_LSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE1)));
    assert_eq!(m(VK_RSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE5)));
    assert_eq!(
        m(VK_LSHIFT, FLAG_SHIFT),
        Some(ModChange::Release(0xE1)),
        "right still holds the flag"
    );
    assert_eq!(m(VK_RSHIFT, 0), Some(ModChange::Release(0xE5)));
    assert_eq!(
        m(VK_LSHIFT, FLAG_SHIFT),
        Some(ModChange::Press(0xE1)),
        "tracking was cleared"
    );
}

#[test]
fn apple_pointing_devices_are_told_by_id_and_name() {
    assert_eq!(pointing_kind(0x004c, 0x0269, "Magic Mouse"), (true, false));
    assert_eq!(pointing_kind(0x05ac, 0x0324, ""), (false, true));
    assert_eq!(pointing_kind(0, 0, "Apple Internal Keyboard / Trackpad"), (false, true));
    assert_eq!(
        pointing_kind(0x046d, 0x0269, "Other"),
        (false, false),
        "not Apple's vendor id"
    );
    assert_eq!(pointing_kind(0x05ac, 0x0267, "Magic Keyboard"), (false, false));
}

#[test]
fn a_swipe_that_learns_its_direction_late_keeps_the_last_progress() {
    let mut d = DockSwipe::default();
    let sample = |motion, phase, progress| DockSample {
        motion,
        phase,
        progress,
    };
    assert_eq!(
        d.feed(sample(0, PHASE_BEGAN, 0.0)),
        None,
        "the first event may not know its direction"
    );
    assert_eq!(d.feed(sample(0, 2, 0.0)), None, "nothing new to remember");
    assert_eq!(d.feed(sample(MOTION_HORIZONTAL, 2, 0.5)), None);
    assert_eq!(
        d.feed(sample(0, 2, 0.0)),
        None,
        "an event without progress keeps the last one"
    );
    assert_eq!(
        d.feed(sample(0, PHASE_ENDED, 0.0)),
        Some(Gesture::TwoFingerSwipe { right: false }),
        "the end uses what was seen before it"
    );
}

#[test]
fn forgetting_generic_downs_makes_the_next_generic_flag_a_press_again() {
    assert_eq!(modifier_change(VK_LSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE1)));
    forget_generic_downs();
    assert_eq!(
        modifier_change(VK_LSHIFT, FLAG_SHIFT),
        Some(ModChange::Press(0xE1)),
        "not a release of a key no longer known to be down"
    );
    forget_generic_downs();
}

#[test]
fn keys_carry_the_fn_and_keypad_flags_macos_gives_them() {
    assert_eq!(key_flags(0x50), FLAG_FN | FLAG_KEYPAD, "left arrow");
    for code in [0x3A, 0x45, 0x49, 0x4E, 0x53, 0x68, 0x6E] {
        assert_eq!(key_flags(code), FLAG_FN, "{code:#x}");
    }
    for code in [0x54, 0x63, 0x67] {
        assert_eq!(key_flags(code), FLAG_KEYPAD, "{code:#x}");
    }
    assert_eq!(key_flags(0x04), 0, "a letter");
    assert_eq!(key_flags(0x6F), 0, "F20");
}
