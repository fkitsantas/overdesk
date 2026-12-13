use super::*;

#[test]
fn the_group_and_num_lock_come_from_the_state_report() {
    assert_eq!(group_and_num_lock(0, 0), (0, false));
    assert_eq!(group_and_num_lock(1, MOD2), (1, true));
    assert_eq!(
        group_and_num_lock(1, 0x02),
        (1, false),
        "another locked modifier is not Num Lock"
    );
}

#[test]
fn base_and_latched_modifiers_are_held_and_locked_ones_toggle() {
    assert_eq!(held_mods(0, 0, 0), OsMods::default());
    assert!(held_mods(0x01, 0, 0).shift);
    assert!(held_mods(0, 0x01, 0).shift, "a latched Shift counts");
    assert!(held_mods(0, 0, 0x02).caps, "Lock locked is Caps Lock");
    assert!(!held_mods(0, 0, 0x01).shift, "a locked Shift is not held");
}

#[test]
fn a_failed_connect_blocks_new_attempts_until_its_time() {
    let now = Instant::now();
    assert!(!backing_off(None, now));
    assert!(backing_off(Some(now + RETRY_AFTER), now));
    assert!(!backing_off(Some(now), now), "the moment itself is due");
}

#[test]
fn keysyms_become_text_dead_keys_or_nothing_and_a_dead_key_composes_with_the_next() {
    let mut pending = None;
    assert_eq!(key_for(&mut pending, 0x61), Raw::Text("a".into()));
    assert_eq!(key_for(&mut pending, 0), Raw::None);
    assert_eq!(key_for(&mut pending, 0xFE51), Raw::Dead, "dead acute");
    assert_eq!(pending, Some('\u{b4}'));
    assert_eq!(key_for(&mut pending, 0x65), Raw::Text("\u{e9}".into()));
    assert_eq!(pending, None);
}

#[test]
fn the_same_dead_key_twice_types_its_accent_and_a_different_one_waits_instead() {
    let mut pending = None;
    assert_eq!(key_for(&mut pending, 0xFE51), Raw::Dead);
    assert_eq!(key_for(&mut pending, 0xFE51), Raw::Text("\u{b4}".into()), "´ ´ types ´");
    assert_eq!(pending, None, "and the next letter is plain");
    assert_eq!(key_for(&mut pending, 0x61), Raw::Text("a".into()));
    assert_eq!(key_for(&mut pending, 0xFE51), Raw::Dead);
    assert_eq!(key_for(&mut pending, 0xFE52), Raw::Dead, "another accent replaces it");
    assert_eq!(pending, Some('^'));
}

#[test]
fn without_a_server_a_lookup_answers_nothing_and_reset_forgets_the_accent() {
    let mut l = X11Layout {
        pending: Some('^'),
        ..X11Layout::default()
    };
    l.reset();
    assert_eq!(l.pending, None);
    assert_eq!(
        l.translate(0xFFFF_FFFF, &Mods::default()),
        Raw::None,
        "no X keycode for it"
    );
}

#[test]
fn a_live_server_types_its_letters_and_without_one_nothing_is_typed() {
    let mut l = X11Layout::default();
    assert_eq!(l.translate(0xFFFF_FFFF, &Mods::default()), Raw::None, "no such key");
    let a = l.translate(0x04, &Mods::default());
    if l.live.is_none() {
        // No X server (or Wayland): the receiver's own key map takes over.
        assert_eq!(a, Raw::None);
        assert!(l.os_mods().is_none());
        assert!(l.alt_gr_types(), "the default holds");
        l.refresh();
        assert!(l.live.is_none(), "refreshing never connects");
        return;
    }
    assert!(
        matches!(&a, Raw::Text(t) if !t.is_empty()),
        "a letter on the A key: {a:?}"
    );
    assert!(l.os_mods().is_some());
    let _ = l.alt_gr_types();
    l.refresh();
    assert!(l.live.is_some(), "draining keeps the connection");
    assert_eq!(l.with_live(|_| Err::<(), ()>(())), None);
    assert!(l.live.is_none(), "a failed request drops the connection");
}

#[test]
fn a_layout_backing_off_after_a_failed_connect_does_not_try_again() {
    let mut l = X11Layout {
        retry_at: Some(Instant::now() + RETRY_AFTER),
        ..X11Layout::default()
    };
    assert_eq!(l.translate(0x04, &Mods::default()), Raw::None);
    assert!(l.live.is_none(), "no connection while backing off");
}
