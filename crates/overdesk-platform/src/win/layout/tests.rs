use super::*;

#[test]
fn an_altgr_level_shows_as_printable_or_dead() {
    assert!(has_alt_gr_level([(1, u16::from(b'@'))]), "German AltGr+Q");
    assert!(has_alt_gr_level([(0, 0), (-1, u16::from(b'`'))]), "a dead key counts");
}

#[test]
fn control_characters_and_nothing_are_not_an_altgr_level() {
    assert!(!has_alt_gr_level([]));
    assert!(
        !has_alt_gr_level([(1, 0x01), (0, 0), (1, 0x7F), (2, 0x1B)]),
        "Ctrl+letter only"
    );
}

fn units(s: &str) -> [u16; 8] {
    let mut buf = [0u16; 8];
    for (slot, u) in buf.iter_mut().zip(s.encode_utf16()) {
        *slot = u;
    }
    buf
}

#[test]
fn a_result_is_text_a_dead_key_or_nothing() {
    let mut l = WinLayout::default();
    assert_eq!(l.decode(1, &units("a")), Raw::Text("a".into()));
    assert_eq!(l.decode(0, &units("")), Raw::None);
    assert_eq!(l.decode(-2, &units("")), Raw::None, "an error code");
    assert_eq!(l.decode(-1, &units("")), Raw::None, "a dead key that wrote no accent");
    assert_eq!(l.decode(-1, &units("\u{b4}")), Raw::Dead);
    assert_eq!(l.pending, Some('\u{b4}'));
    assert_eq!(
        l.decode(1, &units("e")),
        Raw::Text("\u{e9}".into()),
        "the accent composes with the next letter"
    );
    assert_eq!(l.pending, None);
    l.pending = Some('^');
    l.reset();
    assert_eq!(l.pending, None);
}

#[test]
fn the_key_state_follows_shift_altgr_caps_and_always_num_lock() {
    let k = key_state(&Mods::default());
    assert_eq!(
        (k[VK_SHIFT], k[VK_CONTROL], k[VK_MENU], k[VK_CAPITAL], k[VK_NUMLOCK]),
        (0, 0, 0, 0, 1)
    );
    let caps = key_state(&Mods::from_os(OsMods {
        caps: true,
        shift: true,
        ..OsMods::default()
    }));
    assert_eq!((caps[VK_CAPITAL], caps[VK_NUMLOCK]), (1, 1));
    let altgr = key_state(&Mods::from_os(OsMods {
        alt_gr: true,
        ..OsMods::default()
    }));
    assert_eq!((altgr[VK_CONTROL], altgr[VK_MENU]), (0x80, 0x80));
}

#[test]
fn the_layout_types_a_letter_for_the_a_key_and_a_code_with_no_key_is_nothing() {
    let mut l = WinLayout::default();
    let Raw::Text(a) = l.translate(0x04, &Mods::default()) else {
        panic!("no letter on the A key")
    };
    assert!(!a.is_empty());
    assert_eq!(l.translate(0xFFFF_FFFF, &Mods::default()), Raw::None);
}

#[test]
fn the_altgr_answer_is_cached_per_layout_and_modifiers_are_readable() {
    let mut l = WinLayout::default();
    let first = l.alt_gr_types();
    assert_eq!(l.alt_gr_types(), first);
    assert!(l.alt_gr.is_some());
    assert!(l.os_mods().is_some_and(|m| !(m.alt && m.alt_gr)));
}

#[test]
fn a_scan_code_no_key_has_is_nothing_to_type() {
    assert_eq!(to_unicode(foreground_hkl(), 0, &key_state(&Mods::default())), None);
}
