use super::*;
use crate::keymap_check;

#[test]
fn table_is_bijective() {
    let pairs: Vec<_> = KEYS.iter().map(|&(e, c)| (u32::from(e) + EVDEV_OFFSET, c)).collect();
    keymap_check::bijective(&pairs, keycode_to_code, |c| code_to_keycode(c).map(u32::from));
    keymap_check::basics_covered(code_to_keycode);
}

#[test]
fn xfree86_table_is_bijective_and_leaves_the_shared_block_alone() {
    let pairs: Vec<_> = XFREE86_KEYS.iter().map(|&(k, c)| (u32::from(k), c)).collect();
    keymap_check::bijective(
        &pairs,
        |k| xfree86_to_code(k, true),
        |c| code_to_xfree86(c, true).map(u32::from),
    );
    assert!(XFREE86_KEYS.iter().all(|k| u32::from(k.0) > XFREE86_SHARED_MAX));
    assert_eq!(xfree86_to_code(38, true), Some(0x04), "A is shared");
    assert_eq!(xfree86_to_code(96, true), Some(0x45), "F12 is shared");
    assert_eq!(code_to_xfree86(0x04, true), Some(38));
}

#[test]
fn the_x11_lookups_follow_the_keycode_set_the_server_reported() {
    let _set = KEYCODE_SET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    set_xfree86_keycodes(false);
    assert_eq!(
        (x11_keycode_to_code(114), x11_code_to_keycode(0x4F)),
        (Some(0x4F), Some(114))
    );
    set_xfree86_keycodes(true);
    assert_eq!(
        (x11_keycode_to_code(98), x11_code_to_keycode(0x4F)),
        (Some(0x52), Some(102))
    );
    set_xfree86_keycodes(false);
}

#[test]
fn xfree86_navigation_differs_from_evdev() {
    assert_eq!(xfree86_to_code(98, true), Some(0x52), "Up");
    assert_eq!(xfree86_to_code(98, false), None, "unmapped evdev KEY_KATAKANA");
    assert_eq!(xfree86_to_code(101, false), Some(0x88), "evdev JIS kana (93 + 8)");
    assert_eq!(
        xfree86_to_code(114, true),
        None,
        "xfree86 Break is not mapped, not evdev Right"
    );
    assert_eq!(xfree86_to_code(114, false), Some(0x4F), "evdev Right");
    assert_eq!(code_to_xfree86(0x4F, true), Some(102));
    assert_eq!(code_to_xfree86(0x4F, false), Some(114));
    assert_eq!(
        code_to_xfree86(PAGE_CONSUMER | 0xE2, true),
        None,
        "no xfree86 media keycodes"
    );
}

#[test]
fn well_known_keycodes() {
    assert_eq!(keycode_to_code(9), Some(0x29)); // Escape
    assert_eq!(keycode_to_code(38), Some(0x04)); // A
    assert_eq!(keycode_to_code(50), Some(0xE1)); // left Shift
    assert_eq!(keycode_to_code(62), Some(0xE5)); // right Shift
    assert_eq!(keycode_to_code(133), Some(0xE3)); // left Super
    assert_eq!(code_to_keycode(0x2C), Some(65)); // Space
}

#[test]
fn media_keys_use_consumer_page_with_mac_aliases() {
    assert_eq!(keycode_to_code(121), Some(PAGE_CONSUMER | 0xE2)); // mute
    assert_eq!(code_to_keycode(0x80), Some(123), "Mac keyboard-page volume up");
}

#[test]
fn jis_and_korean_keys_map() {
    for (evdev, code) in [(92, 0x8A), (94, 0x8B), (122, 0x90), (123, 0x91)] {
        assert_eq!(keycode_to_code(evdev + 8), Some(code));
        assert_eq!(code_to_keycode(code), u8::try_from(evdev + 8).ok());
    }
}

#[test]
fn unmapped_keys_are_none() {
    assert_eq!(
        code_to_keycode(overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03),
        None,
        "Fn/Globe"
    );
    assert_eq!(keycode_to_code(3), None, "below the evdev range");
    assert_eq!(keycode_to_code(255), None);
}
