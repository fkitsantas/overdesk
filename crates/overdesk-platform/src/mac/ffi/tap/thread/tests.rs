use super::*;
use crate::input::Captured;

#[test]
fn a_tap_that_ends_unasked_tells_the_engine_even_when_not_swallowing() {
    let (tx, rx) = Sink::channel();
    let ctx = TapCtx {
        tx,
        swallow: Arc::new(AtomicBool::new(false)),
        port: OnceCell::new(),
        local: RefCell::new(LocalDowns::default()),
        sub: RefCell::new(Subpixel::default()),
        chord: RefCell::new(EscapeChord::default()),
        cursor: HiddenCursor::default(),
        dock: RefCell::new(DockSwipe::default()),
        secure_checked: Cell::new(Instant::now()),
        disabled_logged: Cell::new(None),
        wanted: Cell::new(false),
        ours: Cell::new(None),
        asked: Cell::new(None),
        probe: false,
    };
    let stop = AtomicBool::new(true);
    drop(EndGuard { ctx: &ctx, stop: &stop });
    assert!(rx.try_recv().is_err(), "an asked-for stop is silent");
    stop.store(false, Ordering::Relaxed);
    drop(EndGuard { ctx: &ctx, stop: &stop });
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
}

#[test]
fn starting_a_capture_without_permission_names_the_missing_one() {
    let _flag = crate::mac::keymap::tests::ansi(); // a started tap reads the keyboard type
    let (tx, _rx) = Sink::channel();
    // Only a refused start is tried: a granted one would put a real tap on this Mac's input.
    let started = (permissions() != (true, true)).then(|| Capture::start_with(tx));
    let kind = |e: MacError| matches!(e, MacError::NoListenPermission | MacError::NoPostPermission);
    assert!(started.is_none_or(|r| r.err().is_none_or(kind)));
    crate::mac::keymap::set_iso_keyboard(false);
}

#[test]
fn private_symbols_are_found_by_name_and_unknown_ones_are_not() {
    assert!(private_symbol(c"CGEventCreate").is_some());
    assert!(private_symbol(c"overdesk_no_such_symbol").is_none());
}
