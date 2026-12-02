use super::*;
use crate::text::{KeyChar, Typist};

/// TIS is not safe to call from several threads at once, and the test threads are not the
/// main queue; tests that read it take this lock (production reads only on the main queue).
static TIS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Types HID usage `code` once, with Shift/Option held as asked.
fn type_key(t: &mut Typist<MacLayout>, code: u32, shift: bool, option: bool) -> Option<KeyChar> {
    for (m, on) in [(0xE1, shift), (0xE2, option)] {
        if on {
            t.key(m, true, true);
        }
    }
    let out = t.key(code, true, true);
    t.key(code, false, true);
    for (m, on) in [(0xE1, shift), (0xE2, option)] {
        if on {
            t.key(m, false, true);
        }
    }
    out
}

#[test]
fn os_flags_become_modifiers() {
    assert_eq!(mods_from_flags(0), OsMods::default());
    let m = mods_from_flags(FLAG_CAPS | FLAG_SHIFT | FLAG_CONTROL | FLAG_COMMAND);
    assert!(m.caps && m.shift && m.ctrl && m.gui && !m.alt && !m.alt_gr);
    assert!(mods_from_flags(FLAG_OPTION).alt && !mods_from_flags(FLAG_OPTION).alt_gr);
    assert!(mods_from_flags(FLAG_OPTION | DEV_RALT).alt_gr);
    assert_eq!(
        mods_from_flags(DEV_RALT),
        OsMods::default(),
        "a device bit alone is nothing"
    );
}

#[test]
fn a_layout_blob_shorter_than_its_header_is_refused() {
    assert!(aligned_copy(&[]).is_none());
    assert!(aligned_copy(&[0; MIN_UCHR_LEN - 1]).is_none());
    let copy = aligned_copy(&[7; MIN_UCHR_LEN + 3]).expect("long enough");
    assert_eq!(copy.len(), (MIN_UCHR_LEN + 3).div_ceil(8));
    assert_eq!(copy[0], u64::from_ne_bytes([7; 8]));
}

#[test]
fn a_named_layout_from_a_non_main_thread_never_hangs() {
    // The test harness's main thread is not servicing the main queue: no layout, in bounded time.
    let started = std::time::Instant::now();
    let l = MacLayout::new(Source::Id("com.apple.keylayout.German".into()));
    assert!(started.elapsed() < MAIN_QUEUE_WAIT + std::time::Duration::from_secs(5));
    assert!(l.fixed.is_none());
}

#[test]
fn no_cached_layout_means_no_character() {
    // A fixed lookup over a source that does not exist answers None, never garbage.
    let _tis = TIS.lock().unwrap();
    let mut t = Typist::new(MacLayout::new(Source::Id("no.such.layout".into())));
    assert_eq!(type_key(&mut t, 0x04, false, false), None);
}

fn text(s: &str) -> Option<KeyChar> {
    Some(KeyChar::Text(s.into()))
}

#[test]
fn the_current_layout_translates_letters() {
    // Whatever layout the machine has, the A key (usage 0x04) is a letter and Shift changes its case.
    // The test thread is not the main queue; reading TIS here is tolerated in tests only.
    let _tis = TIS.lock().unwrap();
    let fresh = read_current();
    *CURRENT.write().unwrap() = fresh;
    let mut t = Typist::new(MacLayout::default());
    let a = type_key(&mut t, 0x04, false, false);
    let big = type_key(&mut t, 0x04, true, false);
    assert!(matches!(a, Some(KeyChar::Text(_))), "{a:?}");
    assert_ne!(a, big);
}

#[test]
fn a_named_german_layout_types_german() {
    // Skipped where German is not installed (it ships with macOS); never changes the active layout.
    let german = Source::Id("com.apple.keylayout.German".into());
    let _tis = TIS.lock().unwrap();
    let Source::Id(id) = german else { unreachable!() };
    // The test thread is not the main thread; reading TIS here is tolerated in tests only.
    let Some(fixed) = read_named(&id) else { return };
    let mut t = Typist::new(MacLayout {
        fixed: Some(fixed),
        follows_current: false,
        dead: 0,
    });
    assert_eq!(type_key(&mut t, 0x1C, false, false), text("z"), "Y position is z");
    assert_eq!(type_key(&mut t, 0x1D, false, false), text("y"), "Z position is y");
    assert_eq!(type_key(&mut t, 0x33, false, false), text("ö"), "semicolon position");
    assert_eq!(type_key(&mut t, 0x2D, false, false), text("ß"));
    assert_eq!(type_key(&mut t, 0x0F, false, true), text("@"), "Option+L is @");
    assert_eq!(
        type_key(&mut t, 0x08, false, true),
        text("€"),
        "Option+E is the euro sign"
    );
    // Dead acute (the key left of Backspace) then e composes to é.
    assert_eq!(type_key(&mut t, 0x2E, false, false), Some(KeyChar::Pending));
    assert_eq!(type_key(&mut t, 0x08, false, false), text("é"));
    // A dead key then a letter that does not compose gives the accent and the letter.
    assert_eq!(type_key(&mut t, 0x2E, false, false), Some(KeyChar::Pending));
    assert_eq!(type_key(&mut t, 0x0E, false, false), text("´k"));
}

#[test]
fn the_main_queue_hook_fills_the_cache_and_a_layout_change_refreshes_it() {
    let _tis = TIS.lock().unwrap();
    *CURRENT.write().unwrap() = None;
    on_main(null_mut());
    assert_eq!(
        *CURRENT.read().unwrap(),
        read_current(),
        "the cache holds the active layout"
    );
    *CURRENT.write().unwrap() = None;
    // SAFETY: the callback ignores all its arguments.
    unsafe { layout_changed(null_mut(), null_mut(), null(), null(), null()) };
    assert_eq!(
        *CURRENT.read().unwrap(),
        read_current(),
        "a layout change reads it again"
    );
}

#[test]
fn refreshing_returns_at_once_and_only_a_following_lookup_waits_for_the_main_queue() {
    let started = std::time::Instant::now();
    let mut l = MacLayout::new(Source::Current);
    assert!(l.follows_current && l.fixed.is_none());
    l.refresh();
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    let mut fixed = MacLayout::new(Source::Id("no.such.layout".into()));
    fixed.refresh(); // a fixed layout has nothing to refresh
    assert!(!fixed.follows_current);
}

#[test]
fn caps_lock_shifts_a_letter() {
    let _tis = TIS.lock().unwrap();
    *CURRENT.write().unwrap() = read_current();
    let mut l = MacLayout::default();
    let plain = l.translate(0x04, &Mods::default());
    let caps = l.translate(
        0x04,
        &Mods::from_os(OsMods {
            caps: true,
            ..OsMods::default()
        }),
    );
    let Raw::Text(plain) = plain else {
        panic!("no letter on the A key: {plain:?}")
    };
    assert_eq!(caps, Raw::Text(plain.to_uppercase()));
}

#[test]
fn without_a_layout_a_key_is_nothing_and_a_pending_dead_key_is_forgotten() {
    let mut l = MacLayout {
        fixed: None,
        follows_current: false,
        dead: 3,
    };
    assert_eq!(l.translate(0x04, &Mods::default()), Raw::None);
    assert_eq!(l.dead, 0);
    l.dead = 5;
    l.reset();
    assert_eq!(l.dead, 0);
    assert_eq!(
        l.translate(0xFFFF_FFFF, &Mods::default()),
        Raw::None,
        "a code with no Mac key"
    );
}

#[test]
fn the_modifiers_the_os_holds_are_readable() {
    assert_eq!(MacLayout::default().os_mods(), Some(os_mods()));
}

#[test]
fn dispatched_work_runs_once_and_is_freed() {
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = ran.clone();
    let context = into_context(Box::new(move || {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    assert_eq!(
        ran.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing runs until dispatched"
    );
    run_context(context);
    assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        std::sync::Arc::strong_count(&ran),
        1,
        "the work and what it captured are freed"
    );
}

#[test]
fn a_named_layout_is_read_here_on_the_main_thread_and_through_the_main_queue_elsewhere() {
    const US: &str = "com.apple.keylayout.US";
    let _tis = TIS.lock().unwrap();
    assert!(read_named_with(US, true, |_| panic!("on the main thread nothing is dispatched")).is_some());
    assert!(
        read_named_with(US, false, |work| work()).is_some(),
        "the main queue ran the work"
    );
    assert!(read_named_with("com.apple.keylayout.NoSuchLayout", false, |work| work()).is_none());
    // A main queue that drops the work (or never runs it) gives no layout, without waiting the full time.
    let started = std::time::Instant::now();
    assert!(read_named_with(US, false, drop).is_none());
    assert!(started.elapsed() < MAIN_QUEUE_WAIT);
}
