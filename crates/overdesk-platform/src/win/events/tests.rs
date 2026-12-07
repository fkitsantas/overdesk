#[test]
fn windows_injected_ctrl_and_shift_are_recognised() {
    assert!([0x21D, 0x22A, 0x236].into_iter().all(super::is_fake_modifier_scan));
    assert!(![0x1D, 0x2A, 0x36, 0x0].into_iter().any(super::is_fake_modifier_scan));
}

use super::*;

#[test]
fn raw_report_flags_become_button_edges_in_bit_order() {
    use overdesk_proto::Button::{Back, Forward, Left, Middle, Right};
    let edges = |f| raw_button_edges(f).collect::<Vec<_>>();
    assert_eq!(edges(0), vec![]);
    assert_eq!(edges(0x1), vec![(Left, true)]);
    assert_eq!(edges(0x2), vec![(Left, false)]);
    assert_eq!(edges(0x4 | 0x8), vec![(Right, true), (Right, false)]);
    assert_eq!(edges(0x10), vec![(Middle, true)]);
    assert_eq!(edges(0x80), vec![(Back, false)]);
    assert_eq!(edges(0x100), vec![(Forward, true)]);
    assert_eq!(edges(0x200), vec![(Forward, false)]);
    assert_eq!(edges(0x400 | 0x800), vec![], "wheel flags are not buttons");
}

#[test]
fn only_left_and_right_trade_places_and_only_when_swapped() {
    use overdesk_proto::Button::{Back, Forward, Left, Middle, Right};
    let all = [Left, Right, Middle, Back, Forward];
    assert_eq!(all.map(|b| swap_buttons(b, true)), [Right, Left, Middle, Back, Forward]);
    assert_eq!(all.map(|b| swap_buttons(b, false)), all);
}

#[test]
fn the_buttons_held_now_are_read_by_virtual_key_and_named_by_what_they_mean() {
    use overdesk_proto::Button::{Back, Forward, Left, Middle, Right};
    let held = |keys: &'static [i32], swapped| held_buttons(|vk| keys.contains(&vk), swapped).collect::<Vec<_>>();
    assert_eq!(held(&[], false), []);
    assert_eq!(held(&[1, 2, 4, 5, 6], false), [Left, Right, Middle, Back, Forward]);
    assert_eq!(held(&[1], true), [Right], "the left button is the secondary one");
    assert_eq!(held(&[3, 7, 8], false), [], "not mouse buttons");
}

#[test]
fn a_report_without_a_device_is_a_touchpad_only_if_it_cannot_be_our_own() {
    // (tagged, absolute, injected, tag_seen)
    assert!(is_touchpad_report(false, false, false, false), "nothing injected yet");
    assert!(is_touchpad_report(false, false, true, true), "ours would carry the tag");
    assert!(
        !is_touchpad_report(false, false, true, false),
        "ours may have lost the tag"
    );
    for tag_seen in [false, true] {
        assert!(!is_touchpad_report(true, false, true, tag_seen), "our click");
        assert!(
            !is_touchpad_report(false, true, true, tag_seen),
            "a move shaped like ours"
        );
    }
}

#[test]
fn hook_dead_only_when_raw_input_outruns_it() {
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let ms = Duration::from_millis;
    assert!(!hook_is_dead(t, None), "no raw input yet");
    assert!(!hook_is_dead(t, Some(t)), "same instant");
    assert!(!hook_is_dead(t + ms(100), Some(t)), "raw older than the hook");
    assert!(!hook_is_dead(t, Some(t + ms(500))), "exactly the grace");
    assert!(hook_is_dead(t, Some(t + ms(501))), "raw well past the hook");
}

#[test]
fn caps_toggles_once_per_delivered_press() {
    let mut c = CapsTracker::new(false);
    assert!(c.feed(true, true));
    assert!(c.feed(true, true), "auto-repeat does not toggle again");
    assert!(c.feed(false, true));
    assert!(!c.feed(true, true));
    c.feed(false, true);
    assert!(!c.feed(true, false), "a swallowed press never reached the OS");
}

#[test]
fn speed_table_matches_documentation() {
    let want = [
        (1, 1.0 / 32.0),
        (2, 1.0 / 16.0),
        (3, 0.125),
        (4, 0.25),
        (6, 0.5),
        (10, 1.0),
        (11, 1.25),
        (20, 3.5),
    ];
    for (s, f) in want {
        assert_eq!(speed_factor(s), f, "speed {s}");
    }
    assert_eq!(speed_factor(99), 3.5);
}

#[test]
fn precision_off_scales_linearly_and_keeps_remainder() {
    let mut b = Ballistics::new(5, false, 1.0, None); // 3/8
    assert_eq!(b.apply(8, -8, 1.0), (3, -3));
    assert_eq!(b.apply(1, 1, 1.0), (0, 0), "0.375 carried, not lost");
    let total: i32 = (0..8).map(|_| b.apply(1, 0, 1.0).0).sum();
    assert_eq!(total, 3, "8 more counts at 3/8 add 3 pixels");
}

#[test]
fn precision_on_interpolates_the_curve() {
    // Curve y = 2x on every segment: constant gain 2, including past the last point.
    let xs = [0, 0x10000, 0x20000, 0x30000, 0x40000];
    let ys = [0, 0x20000, 0x40000, 0x60000, 0x80000];
    let mut b = Ballistics::new(10, true, 1.0, Some((xs, ys)));
    assert_eq!(b.apply(3, 0, 1.0), (6, 0));
    assert_eq!(b.apply(20, 0, 1.0), (40, 0), "extrapolated beyond the last point");
    assert!((b.gain(0.5) - 2.0).abs() < 1e-9);
    // Off, or unreadable curve: plain speed scaling.
    assert_eq!(Ballistics::new(20, false, 1.0, Some((xs, ys))).apply(2, 0, 1.0), (7, 0));
    assert_eq!(
        Ballistics::new(10, true, 2.0, None).apply(2, 0, 1.0),
        (4, 0),
        "DPI factor"
    );
}

#[test]
fn the_gain_is_one_without_motion_or_with_a_flat_curve_segment() {
    let xs = [0, 0x10000, 0x20000, 0x30000, 0x30000]; // the last segment has no width
    let ys = [0, 0x20000, 0x40000, 0x60000, 0x80000];
    let b = Ballistics::new(10, true, 1.0, Some((xs, ys)));
    assert_eq!(b.gain(0.0), 1.0, "no motion");
    assert_eq!(b.gain(5.0), 1.0, "past a zero-width last segment");
}

#[test]
fn clipboard_markers() {
    assert!(marker_is_private(false, Some(1)), "exclude marker: presence is enough");
    assert!(marker_is_private(true, Some(0)));
    assert!(!marker_is_private(true, Some(1)));
    assert!(marker_is_private(true, None), "fail closed");
}

#[test]
fn absolute_spans_the_screen_and_clamps() {
    assert_eq!(absolute(0, 0, 1920, 1080), (0, 0));
    assert_eq!(absolute(1919, 1079, 1920, 1080), (65502, 65476)); // the last pixel's own slot
    assert_eq!(absolute(960, 540, 1920, 1080), (32768, 32768));
    assert_eq!(absolute(-50, 5000, 1920, 1080), (0, 65476));
}

#[test]
fn absolute_lands_on_every_pixel() {
    for size in [1920u32, 3840, 5120] {
        for v in 0..size as i32 {
            let norm = absolute(v, 0, size, 2).0 as i64;
            assert_eq!(norm * i64::from(size) / 65536, i64::from(v), "{v} of {size}");
        }
    }
}
