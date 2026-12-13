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

/// Keycodes 10..=13 with six columns: `q`, the German-style `q` (AltGr gives `@`), a `1` key
/// padded to six columns, KP_7, and two empty keys at 13 and 14.
fn typing_map() -> KeyMap {
    let mut syms = Vec::new();
    syms.extend([0x71, 0x51, 0, 0, 0x40, 0x51]); // 10: q Q . . @ Q
    syms.extend([0x31, 0x21, 0, 0, 0x20AC, 0]); // 11: 1 ! . . EuroSign
    syms.extend([0xFF95, 0xFFB7, 0, 0, 0, 0]); // 12: KP_Home KP_7
    syms.extend([0, 0, 0, 0, 0, 0]); // 13: unused
    syms.extend([0, 0, 0, 0, 0, 0]); // 14: unused
    KeyMap { min: 10, per: 6, syms }
}

#[test]
fn a_character_is_found_at_its_lowest_level() {
    let m = typing_map();
    assert_eq!(locate(&m, 0, 'q', false, true), Some((10, false, false)));
    assert_eq!(locate(&m, 0, 'Q', false, true), Some((10, true, false)));
    assert_eq!(locate(&m, 0, '!', false, true), Some((11, true, false)));
    assert_eq!(locate(&m, 0, '@', false, true), Some((10, false, true)));
    assert_eq!(locate(&m, 0, '€', false, true), Some((11, false, true)));
}

#[test]
fn a_missing_character_or_a_keypad_key_or_an_unlisted_group_is_not_found() {
    let m = typing_map();
    assert_eq!(locate(&m, 0, 'é', false, true), None);
    assert_eq!(locate(&m, 0, '7', false, true), None, "KP_7 changes with Num Lock");
    assert_eq!(locate(&m, 2, 'q', false, true), None);
    assert_eq!(locate(&m, 0, '\n', false, true), None);
}

#[test]
fn without_altgr_the_altgr_levels_are_not_used() {
    let m = typing_map();
    assert_eq!(locate(&m, 0, '@', false, false), None, "Right Alt would be a plain Alt");
    assert_eq!(locate(&m, 0, 'Q', false, false), Some((10, true, false)));
}

#[test]
fn with_caps_lock_a_letter_flips_shift_only_on_a_case_pair_key() {
    let mut m = typing_map();
    m.syms[18..24].copy_from_slice(&[0xE9, 0x32, 0, 0, 0, 0]); // 13: eacute 2 (AZERTY)
    assert_eq!(locate(&m, 0, 'q', true, true), Some((10, true, false)));
    assert_eq!(locate(&m, 0, 'Q', true, true), Some((10, false, false)));
    assert_eq!(
        locate(&m, 0, '!', true, true),
        Some((11, true, false)),
        "not a letter: Shift as usual"
    );
    assert_eq!(
        locate(&m, 0, '2', true, true),
        Some((13, true, false)),
        "not a pair: Caps Lock picks no level"
    );
    assert_eq!(locate(&m, 0, 'é', true, true), None, "Caps Lock would make it É");
    assert_eq!(locate(&m, 0, '@', true, true), Some((10, false, true)));
}

#[test]
fn the_spare_row_keeps_the_case_under_caps_lock() {
    assert_eq!(spare_syms('é', 4, false), (vec![0xE9; 4], false));
    assert_eq!(spare_syms('é', 4, true), (vec![0xE9, 0xC9, 0xE9, 0xC9], true));
    assert_eq!(spare_syms('É', 3, true), (vec![0xE9, 0xC9, 0xE9], false));
    assert_eq!(spare_syms('€', 2, true), (vec![0x20AC, 0x20AC], false), "no case");
    assert_eq!(
        spare_syms('ß', 2, true),
        (vec![0xDF, 0xDF], false),
        "its uppercase is two letters"
    );
}

#[test]
fn the_spares_are_every_empty_keycode_longest_run_first() {
    let mut m = typing_map();
    assert_eq!(spares(&m), vec![13, 14]);
    m.syms[24] = 1;
    assert_eq!(spares(&m), vec![13]);
    m.syms[18] = 1;
    assert_eq!(spares(&m), Vec::<u8>::new());
    let mut m = typing_map();
    m.syms[0..6].fill(0);
    m.syms[24] = 1;
    assert_eq!(spares(&m), vec![13, 10], "of equal runs the highest");
    m.syms[6..12].fill(0);
    assert_eq!(spares(&m), vec![10, 11, 13], "the longest run");
    let top = KeyMap {
        min: 254,
        per: 2,
        syms: vec![0; 4],
    };
    assert_eq!(spares(&top), vec![254, 255], "keycode 255 counts");
}

#[test]
fn spares_are_mapped_one_run_at_a_time() {
    assert_eq!(
        runs(&[250, 251, 13, 14, 10]).collect::<Vec<_>>(),
        vec![(250, 2), (13, 2), (10, 1)]
    );
    assert_eq!(
        runs(&[255, 8]).collect::<Vec<_>>(),
        vec![(255, 1), (8, 1)],
        "no overflow past 255"
    );
}

#[test]
fn a_batch_maps_each_missing_character_once_in_order() {
    let m = typing_map();
    let text: Vec<char> = "éqéÉ!€ü".chars().collect();
    let b = batch(&m, 0, &text, false, true, false, &spares(&m));
    assert_eq!(b.borrowed, vec!['é', 'É']);
    assert_eq!(
        b.taps,
        vec![
            (13, false, false),
            (10, false, false),
            (13, false, false),
            (14, false, false),
            (11, true, false),
            (11, false, true),
        ]
    );
    assert_eq!((b.used, b.skipped), (6, 0), "ü needs a third spare: the next batch");
    let rest = batch(&m, 0, &text[b.used..], false, true, false, &spares(&m));
    assert_eq!(
        (rest.borrowed, rest.taps, rest.used),
        (vec!['ü'], vec![(13, false, false)], 1)
    );
}

#[test]
fn a_batch_borrows_across_every_run() {
    let mut m = typing_map();
    m.syms[6..12].fill(0); // 11 empty too: runs 13-14 and 11
    let text: Vec<char> = "éÉü".chars().collect();
    let b = batch(&m, 0, &text, false, true, false, &spares(&m));
    assert_eq!(b.borrowed, vec!['é', 'É', 'ü']);
    assert_eq!(b.taps, vec![(13, false, false), (14, false, false), (11, false, false)]);
    assert_eq!(b.used, 3, "one batch, so no wait for the spares to settle");
}

#[test]
fn without_spares_a_missing_character_is_skipped() {
    let m = typing_map();
    let text: Vec<char> = "éqü".chars().collect();
    let b = batch(&m, 0, &text, false, true, false, &[]);
    assert_eq!(
        (b.borrowed.len(), b.taps, b.used, b.skipped),
        (0, vec![(10, false, false)], 3, 2)
    );
}

#[test]
fn a_spare_letter_under_caps_lock_holds_shift_for_lowercase() {
    let m = typing_map();
    let b = batch(&m, 0, &['é'], true, true, false, &spares(&m));
    assert_eq!(b.taps, vec![(13, true, false)]);
}

#[test]
fn only_a_text_a_batch_cannot_finish_wants_the_lent_spares_back() {
    let m = typing_map();
    let all: Vec<char> = "q!€".chars().collect();
    assert!(
        batch(&m, 0, &all, false, true, false, &[]).types_all(all.len()),
        "every key on the layout: no wait"
    );
    assert!(
        !batch(&m, 0, &all, false, true, true, &[]).types_all(all.len()),
        "Shift in effect and every spare lent: they are wanted back"
    );
    let more: Vec<char> = "éÉü".chars().collect();
    assert!(
        !batch(&m, 0, &more, false, true, false, &spares(&m)).types_all(more.len()),
        "a third spare needed"
    );
    let missing: Vec<char> = "qé".chars().collect();
    let b = batch(&m, 0, &missing, false, true, false, &[]);
    assert_eq!(b.used, missing.len());
    assert!(!b.types_all(missing.len()), "no spare: é would be skipped");
}

#[test]
fn with_spare_all_a_character_on_the_layout_borrows_a_spare_too() {
    let m = typing_map();
    let text: Vec<char> = "q!q".chars().collect();
    let b = batch(&m, 0, &text, false, true, true, &spares(&m));
    assert_eq!(b.borrowed, vec!['q', '!']);
    assert_eq!(b.taps, vec![(13, false, false), (14, false, false), (13, false, false)]);
}

#[test]
fn a_lent_keycode_a_reload_has_rebound_is_left_alone() {
    let mut m = typing_map();
    m.syms[18..24].fill(0xE9); // 13: é, as lent
    m.syms[24..30].fill(0xFC); // 14: ü, as lent
    let lent = vec![(14, vec![0xFC; 6]), (13, vec![0xE9; 6])];
    assert_eq!(still_lent(&m, &lent), vec![13, 14], "ascending, so one run");
    m.syms[18..24].copy_from_slice(&[0xE9, 0xE9, 0xE9, 0xE9, 0, 0]); // as XKB reads it back
    m.syms[24..30].copy_from_slice(&[0xFC, 0xDC, 0xFC, 0xDC, 0, 0]); // Caps Lock pairs, reshaped
    let caps = vec![(14, [0xFC, 0xDC].repeat(3)), (13, vec![0xE9; 6])];
    assert_eq!(still_lent(&m, &caps), vec![13, 14], "a reshaped read-back");
    m.syms[18..24].fill(0);
    assert_eq!(still_lent(&m, &caps), vec![14], "already empty: nothing to take back");
    m.syms[18..24].fill(0xE9);
    m.syms[24..30].copy_from_slice(&[0x61, 0x41, 0, 0, 0, 0]); // 14 is now a real `a` key
    assert_eq!(still_lent(&m, &lent), vec![13]);
    assert_eq!(
        still_lent(&m, &[(200, vec![0; 6])]),
        Vec::<u8>::new(),
        "outside the map"
    );
}

#[test]
fn a_spare_still_lent_is_reused_only_while_caps_lock_keeps_its_case() {
    let mut m = typing_map();
    m.syms[18..24].fill(0xE9); // 13: é, lent with Caps Lock off
    assert_eq!(locate(&m, 0, 'é', false, true), Some((13, false, false)));
    assert_eq!(locate(&m, 0, 'é', true, true), None, "Caps Lock would make it É");
    m.syms[18..24].copy_from_slice(&[0xE9, 0xC9].repeat(3)); // 13: é É, lent with Caps Lock on
    assert_eq!(locate(&m, 0, 'é', true, true), Some((13, true, false)));
    assert_eq!(locate(&m, 0, 'é', false, true), Some((13, false, false)));
}

#[test]
fn a_map_of_more_keycodes_than_a_byte_holds_has_no_spares() {
    let huge = KeyMap {
        min: 8,
        per: 1,
        syms: vec![0; 256],
    };
    assert!(spares(&huge).is_empty(), "keycodes are bytes: such a map is not real");
}
