use super::*;
use overdesk_proto::MAX_KEY_TEXT_CHARS;

/// Pretends: usage 0x04 types `a`/`A`, 0x05 is a dead acute, 0x28 is Enter (a control char).
#[derive(Default)]
struct Fake {
    dead: bool,
    resets: u32,
    dead_presses: u32,
    alt_gr_types: bool,
}

impl Layout for Fake {
    const OPTION_TYPES: bool = false;
    fn translate(&mut self, code: u32, mods: &Mods) -> Raw {
        let base = match code {
            0x05 => {
                self.dead_presses += 1;
                self.dead = true;
                return Raw::Dead;
            }
            0x04 => {
                if mods.shifted() {
                    'A'
                } else {
                    'a'
                }
            }
            0x28 => '\r',
            _ => return Raw::None,
        };
        let out = if std::mem::take(&mut self.dead) {
            compose('´', base)
        } else {
            base.to_string()
        };
        Raw::Text(out)
    }
    fn reset(&mut self) {
        self.dead = false;
        self.resets += 1;
    }
    fn alt_gr_types(&mut self) -> bool {
        self.alt_gr_types
    }
}

fn typist() -> Typist<Fake> {
    Typist::new(Fake {
        alt_gr_types: true,
        ..Fake::default()
    })
}

#[test]
fn syncing_a_layout_that_cannot_read_the_os_forgets_held_modifiers() {
    let mut t = typist();
    t.key(0xE1, true, true); // Shift goes down; the OS can't say whether it still is
    let resets = t.layout.resets;
    t.sync();
    assert_eq!(t.layout.resets, resets + 1, "a dead key is dropped too");
    assert_eq!(
        t.key(0x04, true, true),
        Some(KeyChar::Text("a".into())),
        "Shift is forgotten"
    );
}

#[test]
fn keys_off_the_keyboard_page_are_not_text() {
    let mut t = typist();
    assert_eq!(t.key(overdesk_proto::PAGE_CONSUMER | 0xE9, true, true), None);
}

#[test]
fn letters_follow_shift_and_releases_are_not_text() {
    let mut t = typist();
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
    assert_eq!(t.key(0x04, false, true), None);
    assert_eq!(t.key(0xE1, true, true), None, "a modifier is a plain key");
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("A".into())));
    t.key(0xE1, false, true);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
}

#[test]
fn shortcuts_and_control_keys_stay_keys() {
    let mut t = typist();
    assert_eq!(t.key(0x28, true, true), None, "Enter");
    assert_eq!(t.key(0x4F, true, true), None, "arrow: no character");
    t.key(0xE0, true, true);
    assert_eq!(t.key(0x04, true, true), None, "Ctrl+A");
    t.key(0xE0, false, true);
    t.key(0xE3, true, true);
    assert_eq!(t.key(0x04, true, true), None, "Cmd+A");
    t.key(0xE3, false, true);
    t.key(0xE2, true, true);
    assert_eq!(t.key(0x04, true, true), None, "Alt+A where Alt does not type");
    t.key(0xE2, false, true);
    // AltGr arrives as Ctrl+Alt on Windows: still typing.
    t.key(0xE0, true, true);
    t.key(0xE6, true, true);
    assert!(t.key(0x04, true, true).is_some());
}

#[test]
fn a_dead_key_sends_nothing_and_composes_with_the_next() {
    let mut t = typist();
    assert_eq!(t.key(0x05, true, true), Some(KeyChar::Pending));
    assert_eq!(t.key(0x05, false, true), None);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("á".into())));
    assert_eq!(
        t.key(0x04, true, true),
        Some(KeyChar::Text("a".into())),
        "state is consumed"
    );
}

#[test]
fn compose_rows_pair_up() {
    for (accent, from, to) in TABLE {
        assert_eq!(from.chars().count(), to.chars().count(), "{accent}");
    }
}

#[test]
fn dead_keys_compose_greek_and_czech() {
    assert_eq!(compose('΄', 'α'), "ά");
    assert_eq!(compose('´', 'Ω'), "Ώ");
    assert_eq!(compose('¨', 'ι'), "ϊ");
    assert_eq!(compose('΅', 'υ'), "ΰ");
    assert_eq!(compose('ˇ', 'c'), "č");
    assert_eq!(compose('ˇ', 'z'), "ž");
    assert_eq!(compose('ˇ', 'R'), "Ř");
    assert_eq!(compose('˘', 'g'), "ğ");
    assert_eq!(compose('˝', 'o'), "ő");
    assert_eq!(
        compose('΄', 'x'),
        "΄x",
        "no such accented letter: the accent and the letter"
    );
}

#[test]
fn leaving_the_receiver_drops_a_pending_dead_key() {
    let mut t = typist();
    t.key(0x05, true, true);
    t.key(0x04, true, false);
    assert_eq!(t.layout.resets, 1);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
}

#[test]
fn compose_falls_back_to_accent_then_letter() {
    assert_eq!(compose('´', 'e'), "é");
    assert_eq!(compose('¨', 'U'), "Ü");
    assert_eq!(compose('´', ' '), "´");
    assert_eq!(compose('´', 'k'), "´k");
    assert!(key_text_is_valid(&compose('~', 'n')) && "é".chars().count() <= MAX_KEY_TEXT_CHARS);
}

#[test]
fn a_pending_accent_is_used_once() {
    let mut p = Some('´');
    assert_eq!(compose_pending(&mut p, "e".into()), "é");
    assert_eq!(compose_pending(&mut p, "e".into()), "e");
}

#[test]
fn caps_toggles_on_each_press() {
    let mut m = Mods::default();
    m.track(0x39, true);
    m.track(0x39, false);
    assert!(m.caps);
    m.track(0x39, true);
    assert!(!m.caps);
}

#[test]
fn many_shift_downs_and_one_up_leave_shift_released() {
    let mut t = typist();
    for _ in 0..30 {
        t.key(0xE1, true, true);
    }
    t.key(0xE1, false, true);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
}

#[test]
fn both_shifts_held_stay_shifted_until_both_are_up() {
    let mut t = typist();
    t.key(0xE1, true, true);
    t.key(0xE5, true, true);
    t.key(0xE1, false, true);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("A".into())));
    t.key(0xE5, false, true);
    t.key(0x04, false, true);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
}

#[test]
fn caps_toggles_once_however_long_it_is_held() {
    let mut m = Mods::default();
    for _ in 0..5 {
        m.track(0x39, true);
    }
    assert!(m.caps, "five auto-repeats toggled once");
    m.track(0x39, false);
    m.track(0x39, true);
    assert!(!m.caps);
}

#[test]
fn holding_a_letter_repeats_it_but_holding_a_dead_key_arms_once() {
    let mut t = typist();
    for _ in 0..3 {
        assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())), "repeats type");
    }
    t.key(0x04, false, true);
    assert_eq!(t.key(0x05, true, true), Some(KeyChar::Pending));
    assert_eq!(t.key(0x05, true, true), Some(KeyChar::Pending), "repeat");
    assert_eq!(t.key(0x05, true, true), Some(KeyChar::Pending), "repeat");
    assert_eq!(t.layout.dead_presses, 1, "the layout saw the dead key once");
    t.key(0x05, false, true);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("á".into())));
    t.key(0x04, false, true);
    // Released and pressed again: a new press arms again.
    assert_eq!(t.key(0x05, true, true), Some(KeyChar::Pending));
    assert_eq!(t.layout.dead_presses, 2);
}

#[test]
fn syncing_seeds_what_the_os_holds_and_a_release_takes_over() {
    let mut t = typist();
    t.seed(OsMods {
        shift: true,
        caps: true,
        ..OsMods::default()
    });
    assert!(t.mods.caps && t.mods.shifted());
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("A".into())));
    t.key(0xE5, false, true); // the user lets go of (right) Shift
    assert!(!t.mods.shifted(), "a seeded modifier cannot stick");
    assert!(t.mods.caps, "Caps Lock stays on");
}

#[test]
fn syncing_forgets_a_diverged_caps_and_stale_keys() {
    let mut t = typist();
    t.key(0x39, true, true); // Caps pressed while driving: the OS never saw it
    t.key(0x39, false, true);
    t.key(0x04, true, true); // 'a' never released
    t.seed(OsMods::default());
    assert!(!t.mods.caps);
    assert_eq!(t.key(0x04, true, true), Some(KeyChar::Text("a".into())));
    assert!(t.down.as_slice() == [0x04]);
}

#[test]
fn right_alt_is_a_shortcut_only_without_an_altgr_level() {
    let mut m = Mods::default();
    m.track(0xE6, true);
    assert!(!m.shortcut(false, true), "AltGr types");
    assert!(m.shortcut(false, false), "no AltGr level: it is Alt");
    m.track(0xE0, true);
    assert!(!m.shortcut(false, true), "Ctrl+AltGr is how Windows sends AltGr");
    assert!(m.shortcut(false, false));
}

#[test]
fn a_dead_key_pressed_twice_types_its_accent_and_another_accent_replaces_it() {
    let mut pending = None;
    assert_eq!(press_dead(&mut pending, '\u{b4}'), Raw::Dead);
    assert_eq!(press_dead(&mut pending, '\u{b4}'), Raw::Text("\u{b4}".into()));
    assert_eq!(pending, None);
    assert_eq!(press_dead(&mut pending, '\u{b4}'), Raw::Dead);
    assert_eq!(press_dead(&mut pending, '^'), Raw::Dead);
    assert_eq!(pending, Some('^'));
}

/// A layout that keeps every default of [`Layout`] (the Mac's has no AltGr to look at).
struct Plain;

impl Layout for Plain {
    const OPTION_TYPES: bool = false;
    fn translate(&mut self, _: u32, _: &Mods) -> Raw {
        Raw::None
    }
    fn reset(&mut self) {}
}

#[test]
fn a_layout_by_default_types_with_right_alt_and_cannot_read_the_os() {
    let mut l = Plain;
    l.refresh();
    assert!(l.alt_gr_types());
    assert!(l.os_mods().is_none());
}
