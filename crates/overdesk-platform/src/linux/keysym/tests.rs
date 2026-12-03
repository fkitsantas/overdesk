use super::*;

#[test]
fn keymap_slices_one_keycode() {
    let m = KeyMap {
        min: 8,
        per: 2,
        syms: vec![1, 2, 3, 4, 5, 6],
    };
    assert_eq!(m.of(8), Some(&[1, 2][..]));
    assert_eq!(m.of(10), Some(&[5, 6][..]));
    assert_eq!(m.of(11), None, "past the end");
    assert_eq!(m.of(7), None, "below the first keycode");
}

#[test]
fn xkb_masks_become_modifiers() {
    assert_eq!(mods_from_xkb(0, 0), OsMods::default());
    let m = mods_from_xkb(0x01 | 0x04 | 0x08 | 0x40 | 0x80, 0x02);
    assert!(m.shift && m.ctrl && m.alt && m.gui && m.alt_gr && m.caps);
    assert!(!mods_from_xkb(0x02, 0).caps, "caps comes from the locked mask only");
    assert!(mods_from_xkb(0, 0x02).caps && !mods_from_xkb(0, 0x02).shift);
}

/// The German `q` key: q Q @ (AltGr) and the level-4 symbol.
const Q_DE: [u32; 6] = [0x71, 0x51, 0, 0, 0x40, 0x51];
/// The `1` key on a US layout: only two levels.
const ONE_US: [u32; 2] = [0x31, 0x21];

#[test]
fn levels_follow_shift_altgr_and_caps() {
    assert_eq!(pick(&Q_DE, 0, false, false, false, false), 0x71);
    assert_eq!(pick(&Q_DE, 0, true, false, false, false), 0x51);
    assert_eq!(pick(&Q_DE, 0, false, true, false, false), 0x40, "AltGr+Q is @");
    assert_eq!(pick(&Q_DE, 0, false, false, true, false), 0x51, "Caps shifts a letter");
    assert_eq!(pick(&Q_DE, 0, true, false, true, false), 0x71, "Caps+Shift cancels");
    assert_eq!(
        pick(&ONE_US, 0, false, false, true, false),
        0x31,
        "Caps leaves digits alone"
    );
    assert_eq!(
        pick(&ONE_US, 0, false, true, false, false),
        0x31,
        "no AltGr level: base key"
    );
}

#[test]
fn num_lock_makes_the_keypad_type_digits() {
    let kp7 = [0xFF95, 0xFFB7]; // KP_Home, KP_7
    assert_eq!(pick(&kp7, 0, false, false, false, false), 0xFF95);
    assert_eq!(pick(&kp7, 0, false, false, false, true), 0xFFB7);
    assert_eq!(pick(&kp7, 0, true, false, false, true), 0xFF95, "Shift undoes it");
    assert_eq!(
        pick(&ONE_US, 0, false, false, false, true),
        0x31,
        "other keys ignore it"
    );
}

#[test]
fn a_missing_second_group_falls_back_to_the_first() {
    assert_eq!(pick(&ONE_US, 1, false, false, false, false), 0x31);
}

#[test]
fn keysyms_are_characters_dead_keys_or_nothing() {
    assert_eq!(classify(0x65), Sym::Char('e'));
    assert_eq!(classify(0x20AC), Sym::Char('€'), "latin and legacy keysyms");
    assert_eq!(classify(0x6C1), Sym::Char('а'), "Cyrillic_a");
    assert_eq!(classify(0x1000416), Sym::Char('Ж'), "direct Unicode keysym");
    assert_eq!(classify(0xFE51), Sym::Dead('´'));
    assert_eq!(classify(0xFF0D), Sym::Char('\r'), "Return is a control character");
    assert_eq!(classify(0), Sym::None);
}

#[test]
fn columns_follow_group_and_level_and_stop_at_the_list_end() {
    assert_eq!(
        [column(6, 0, 0), column(6, 0, 1), column(6, 1, 0), column(6, 1, 1)],
        [Some(0), Some(1), Some(2), Some(3)]
    );
    assert_eq!(
        column(6, 0, 3),
        Some(5),
        "higher levels of group 1 follow the four core columns"
    );
    assert_eq!(
        column(6, 1, 2),
        Some(2),
        "group 2 has no higher levels: its first two repeat"
    );
    assert_eq!(column(6, 1, 3), Some(3));
    assert_eq!(column(6, 2, 0), None, "there are two groups");
    assert_eq!(column(5, 0, 3), None, "a short list has no such column");
}

#[test]
fn only_a_map_with_iso_level3_shift_in_the_first_group_has_an_alt_gr_level() {
    let map = |per, syms: &[u32]| KeyMap {
        min: 8,
        per,
        syms: syms.to_vec(),
    };
    // A US-like map: <LSGT> has less, greater, bar, brokenbar (level 3 and 4) but no AltGr key.
    let us = map(6, &[0x3c, 0x3e, 0, 0, 0x7c, 0xa6]);
    assert!(!has_alt_gr_level(&us, 0));
    let de = map(6, &[0x3c, 0x3e, 0, 0, 0x7c, 0xa6, 0xFE03, 0, 0, 0, 0, 0]);
    assert!(has_alt_gr_level(&de, 0));
    assert!(!has_alt_gr_level(&de, 1));
    assert!(!has_alt_gr_level(&map(0, &[]), 0));
}
