use super::*;
use crate::keymap_check;

#[test]
fn table_is_bijective() {
    keymap_check::bijective(KEYS, scan_to_code, code_to_scan);
    keymap_check::basics_covered(code_to_scan);
}

#[test]
fn modifiers_keep_their_side() {
    assert_eq!(scan_to_code(0x001D), Some(0xE0)); // left Ctrl
    assert_eq!(scan_to_code(0xE01D), Some(0xE4)); // right Ctrl (extended)
    assert_eq!(scan_to_code(0xE05B), Some(0xE3)); // left Windows
    assert_eq!(scan_to_code(0xE038), Some(0xE6)); // right Alt / AltGr
    assert_eq!(scan_to_code(0x0036), Some(0xE5)); // right Shift
    assert_eq!(scan_to_code(0xE036), Some(0xE5)); // right Shift, marked extended
    assert_eq!(code_to_scan(0xE5), Some(0x0036), "injected as the plain key it is");
}

#[test]
fn pause_is_plain_and_num_lock_extended() {
    assert_eq!(scan_to_code(0x0045), Some(0x48)); // Pause
    assert_eq!(scan_to_code(0xE045), Some(0x53)); // Num Lock
    assert_eq!(code_to_scan(0x53), Some(0xE045));
    assert_eq!(code_to_scan(0x48), Some(0x0045));
}

#[test]
fn print_screen_with_alt_and_pause_with_ctrl_are_the_same_keys() {
    assert_eq!(scan_to_code(0x0054), Some(0x46)); // Alt+Print Screen
    assert_eq!(scan_to_code(0xE046), Some(0x48)); // Ctrl+Pause
    assert_eq!(scan_to_code(0x0046), Some(0x47), "plain 0x46 stays Scroll Lock");
}

#[test]
fn jis_and_korean_keys_map() {
    for (scan, code) in [(0x79, 0x8A), (0x7B, 0x8B), (0xF2, 0x90), (0xF1, 0x91)] {
        assert_eq!(scan_to_code(scan), Some(code));
        assert_eq!(code_to_scan(code), Some(scan));
    }
}

#[test]
fn navigation_keys_are_extended() {
    assert_eq!(code_to_scan(0x49), Some(0xE052)); // Insert
    assert_eq!(code_to_scan(0x4C), Some(0xE053)); // Delete
    assert_eq!(code_to_scan(0x52), Some(0xE048)); // Up arrow
    assert_eq!(code_to_scan(0x60), Some(0x0048)); // keypad 8 shares the base code, not extended
}

#[test]
fn media_keys_use_consumer_page_with_mac_aliases() {
    assert_eq!(scan_to_code(0xE022), Some(PAGE_CONSUMER | 0xCD)); // play/pause
    assert_eq!(scan_to_code(0xE030), Some(PAGE_CONSUMER | 0xE9)); // volume up
    assert_eq!(code_to_scan(0x80), Some(0xE030), "Mac keyboard-page volume up");
    assert_eq!(code_to_scan(0x7F), Some(0xE020), "Mac keyboard-page mute");
}

#[test]
fn keys_windows_cannot_type_are_none() {
    assert_eq!(
        code_to_scan(overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03),
        None,
        "Fn/Globe"
    );
    assert_eq!(scan_to_code(0xE0FF), None);
}
