// SPDX-License-Identifier: AGPL-3.0-only
//! X11 keycodes to and from Overdesk key codes (`page | HID usage`). An X11 keycode is the
//! Linux evdev code plus 8 on every modern server, so the table is keyed by evdev code:
//! layout-independent, like the scan codes of the Windows adapter.

use std::sync::atomic::{AtomicBool, Ordering};

use overdesk_proto::PAGE_CONSUMER;

/// X11 keycodes are evdev codes shifted up by 8 (the core protocol reserves 0..=7).
const EVDEV_OFFSET: u32 = 8;

/// `(evdev code, overdesk code)`, bijective.
const KEYS: &[(u16, u32)] = &[
    (1, 0x29),                   // Escape
    (2, 0x1E),                   // 1
    (3, 0x1F),                   // 2
    (4, 0x20),                   // 3
    (5, 0x21),                   // 4
    (6, 0x22),                   // 5
    (7, 0x23),                   // 6
    (8, 0x24),                   // 7
    (9, 0x25),                   // 8
    (10, 0x26),                  // 9
    (11, 0x27),                  // 0
    (12, 0x2D),                  // Minus
    (13, 0x2E),                  // Equal
    (14, 0x2A),                  // Backspace
    (15, 0x2B),                  // Tab
    (16, 0x14),                  // Q
    (17, 0x1A),                  // W
    (18, 0x08),                  // E
    (19, 0x15),                  // R
    (20, 0x17),                  // T
    (21, 0x1C),                  // Y
    (22, 0x18),                  // U
    (23, 0x0C),                  // I
    (24, 0x12),                  // O
    (25, 0x13),                  // P
    (26, 0x2F),                  // Left bracket
    (27, 0x30),                  // Right bracket
    (28, 0x28),                  // Enter
    (29, 0xE0),                  // Left Ctrl
    (30, 0x04),                  // A
    (31, 0x16),                  // S
    (32, 0x07),                  // D
    (33, 0x09),                  // F
    (34, 0x0A),                  // G
    (35, 0x0B),                  // H
    (36, 0x0D),                  // J
    (37, 0x0E),                  // K
    (38, 0x0F),                  // L
    (39, 0x33),                  // Semicolon
    (40, 0x34),                  // Quote
    (41, 0x35),                  // Grave
    (42, 0xE1),                  // Left Shift
    (43, 0x31),                  // Backslash
    (44, 0x1D),                  // Z
    (45, 0x1B),                  // X
    (46, 0x06),                  // C
    (47, 0x19),                  // V
    (48, 0x05),                  // B
    (49, 0x11),                  // N
    (50, 0x10),                  // M
    (51, 0x36),                  // Comma
    (52, 0x37),                  // Period
    (53, 0x38),                  // Slash
    (54, 0xE5),                  // Right Shift
    (55, 0x55),                  // Keypad *
    (56, 0xE2),                  // Left Alt
    (57, 0x2C),                  // Space
    (58, 0x39),                  // Caps Lock
    (59, 0x3A),                  // F1
    (60, 0x3B),                  // F2
    (61, 0x3C),                  // F3
    (62, 0x3D),                  // F4
    (63, 0x3E),                  // F5
    (64, 0x3F),                  // F6
    (65, 0x40),                  // F7
    (66, 0x41),                  // F8
    (67, 0x42),                  // F9
    (68, 0x43),                  // F10
    (69, 0x53),                  // Num Lock
    (70, 0x47),                  // Scroll Lock
    (71, 0x5F),                  // Keypad 7
    (72, 0x60),                  // Keypad 8
    (73, 0x61),                  // Keypad 9
    (74, 0x56),                  // Keypad -
    (75, 0x5C),                  // Keypad 4
    (76, 0x5D),                  // Keypad 5
    (77, 0x5E),                  // Keypad 6
    (78, 0x57),                  // Keypad +
    (79, 0x59),                  // Keypad 1
    (80, 0x5A),                  // Keypad 2
    (81, 0x5B),                  // Keypad 3
    (82, 0x62),                  // Keypad 0
    (83, 0x63),                  // Keypad .
    (86, 0x64),                  // ISO extra key
    (87, 0x44),                  // F11
    (88, 0x45),                  // F12
    (89, 0x87),                  // JIS ro
    (92, 0x8A),                  // JIS henkan
    (93, 0x88),                  // JIS kana (KEY_KATAKANAHIRAGANA, HID 0x88)
    (94, 0x8B),                  // JIS muhenkan
    (96, 0x58),                  // Keypad Enter
    (97, 0xE4),                  // Right Ctrl
    (98, 0x54),                  // Keypad /
    (99, 0x46),                  // Print Screen
    (100, 0xE6),                 // Right Alt / AltGr
    (102, 0x4A),                 // Home
    (103, 0x52),                 // Up
    (104, 0x4B),                 // Page Up
    (105, 0x50),                 // Left
    (106, 0x4F),                 // Right
    (107, 0x4D),                 // End
    (108, 0x51),                 // Down
    (109, 0x4E),                 // Page Down
    (110, 0x49),                 // Insert
    (111, 0x4C),                 // Delete
    (113, PAGE_CONSUMER | 0xE2), // Mute
    (114, PAGE_CONSUMER | 0xEA), // Volume down
    (115, PAGE_CONSUMER | 0xE9), // Volume up
    (117, 0x67),                 // Keypad =
    (119, 0x48),                 // Pause
    (121, 0x85),                 // Keypad comma
    (122, 0x90),                 // Hangul (LANG1)
    (123, 0x91),                 // Hanja (LANG2)
    (124, 0x89),                 // JIS yen
    (125, 0xE3),                 // Left Super
    (126, 0xE7),                 // Right Super
    (127, 0x65),                 // Application (menu)
    (163, PAGE_CONSUMER | 0xB5), // Next track
    (164, PAGE_CONSUMER | 0xCD), // Play / Pause
    (165, PAGE_CONSUMER | 0xB6), // Previous track
    (166, PAGE_CONSUMER | 0xB7), // Stop
    (183, 0x68),                 // F13
    (184, 0x69),                 // F14
    (185, 0x6A),                 // F15
    (186, 0x6B),                 // F16
    (187, 0x6C),                 // F17
    (188, 0x6D),                 // F18
    (189, 0x6E),                 // F19
    (190, 0x6F),                 // F20
    (191, 0x70),                 // F21
    (192, 0x71),                 // F22
    (193, 0x72),                 // F23
    (194, 0x73),                 // F24
];

/// Keycodes up to this are scancode + 8 in both the evdev and the xfree86 keycode sets; the
/// xfree86 set moves the navigation, right-hand and extra keys above it.
const XFREE86_SHARED_MAX: u32 = 96;

/// `(keycode, overdesk code)` for the keys whose X keycode differs in the xfree86 set
/// (xkeyboard-config `keycodes/xfree86`), which FreeBSD and OpenBSD Xorg use with the kbd and
/// wskbd drivers. Everything above [`XFREE86_SHARED_MAX`] is looked up here only.
const XFREE86_KEYS: &[(u8, u32)] = &[
    (97, 0x4A),  // Home
    (98, 0x52),  // Up
    (99, 0x4B),  // Page Up
    (100, 0x50), // Left
    (102, 0x4F), // Right
    (103, 0x4D), // End
    (104, 0x51), // Down
    (105, 0x4E), // Page Down
    (106, 0x49), // Insert
    (107, 0x4C), // Delete
    (108, 0x58), // Keypad Enter
    (109, 0xE4), // Right Ctrl
    (110, 0x48), // Pause
    (111, 0x46), // Print Screen
    (112, 0x54), // Keypad /
    (113, 0xE6), // Right Alt / AltGr
    (115, 0xE3), // Left Super
    (116, 0xE7), // Right Super
    (117, 0x65), // Application (menu)
    (118, 0x68), // F13
    (119, 0x69), // F14
    (120, 0x6A), // F15
    (121, 0x6B), // F16
    (122, 0x6C), // F17
    (123, 0x85), // Keypad comma
    (126, 0x67), // Keypad =
    (129, 0x8A), // JIS henkan
    (131, 0x8B), // JIS muhenkan
    (133, 0x89), // JIS yen
    (208, 0x88), // JIS kana
    (209, 0x90), // Hangul (LANG1)
    (210, 0x91), // Hanja (LANG2)
    (211, 0x87), // JIS ro
];

/// Whether the X server numbers keys with the xfree86 keycode set; see [`set_xfree86_keycodes`].
static XFREE86: AtomicBool = AtomicBool::new(false);

/// Records which keycode set the X server uses, read once from its XKB keycodes name
/// (`xfree86...` against `evdev...`). Only the X11 lookups follow it; the Wayland ones are
/// always evdev.
#[cfg_attr(not(free_unix), allow(dead_code))]
pub(crate) fn set_xfree86_keycodes(on: bool) {
    XFREE86.store(on, Ordering::Relaxed);
}

/// [`keycode_to_code`] for an X server, following the keycode set it uses.
#[cfg_attr(not(free_unix), allow(dead_code))]
pub(crate) fn x11_keycode_to_code(keycode: u32) -> Option<u32> {
    xfree86_to_code(keycode, XFREE86.load(Ordering::Relaxed))
}

/// [`code_to_keycode`] for an X server, following the keycode set it uses.
#[cfg_attr(not(free_unix), allow(dead_code))]
pub(crate) fn x11_code_to_keycode(code: u32) -> Option<u8> {
    code_to_xfree86(code, XFREE86.load(Ordering::Relaxed))
}

/// The keycode lookup for a keycode set.
fn xfree86_to_code(keycode: u32, xfree86: bool) -> Option<u32> {
    if !xfree86 || keycode <= XFREE86_SHARED_MAX {
        return keycode_to_code(keycode);
    }
    XFREE86_KEYS.iter().find(|k| u32::from(k.0) == keycode).map(|k| k.1)
}

/// The inverse lookup for a keycode set. Keys with no xfree86 keycode (media keys) are
/// reported as having none.
fn code_to_xfree86(code: u32, xfree86: bool) -> Option<u8> {
    if !xfree86 {
        return code_to_keycode(code);
    }
    XFREE86_KEYS
        .iter()
        .find(|k| k.1 == code)
        .map(|k| k.0)
        .or_else(|| code_to_keycode(code).filter(|&k| u32::from(k) <= XFREE86_SHARED_MAX))
}

/// One-way, for injection only: keyboard-page media keys a Mac sends that have a
/// consumer-page twin here (captured as consumer page).
const INJECT_ALIASES: &[(u32, u16)] = &[
    (0x7F, 113), // Mute
    (0x80, 115), // Volume up
    (0x81, 114), // Volume down
];

/// Translates an X11 keycode to its Overdesk code, or `None` for keys Overdesk does not map.
pub(crate) fn keycode_to_code(keycode: u32) -> Option<u32> {
    let evdev = keycode.checked_sub(EVDEV_OFFSET)?;
    KEYS.iter().find(|k| u32::from(k.0) == evdev).map(|k| k.1)
}

/// Translates an Overdesk code to the X11 keycode to inject, or `None` when Linux has no
/// such key. Falls back to `INJECT_ALIASES` so Mac keyboard-page media keys still work.
pub fn code_to_keycode(code: u32) -> Option<u8> {
    let evdev = KEYS
        .iter()
        .find(|k| k.1 == code)
        .map(|k| k.0)
        .or_else(|| INJECT_ALIASES.iter().find(|a| a.0 == code).map(|a| a.1))?;
    u8::try_from(u32::from(evdev) + EVDEV_OFFSET).ok()
}

#[cfg(test)]
mod tests {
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
}
