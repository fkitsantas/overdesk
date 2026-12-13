use super::*;

#[test]
fn every_error_says_why() {
    assert_eq!(LinuxError::NoDisplay.to_string(), "no DISPLAY is set");
    assert_eq!(LinuxError::X11("no XTEST".into()).to_string(), "no XTEST");
    assert_eq!(LinuxError::Wayland("no portal".into()).to_string(), "no portal");
}

#[test]
fn only_openbsd_refuses_wayland_with_a_message_that_says_so() {
    let allowed = wayland_allowed();
    assert_eq!(allowed.is_ok(), std::env::consts::OS != "openbsd");
    assert!(allowed.err().is_none_or(|e| e.to_string().contains("OpenBSD")));
}

#[test]
fn the_session_kind_is_worked_out_once_and_agrees_with_itself() {
    assert_eq!(session_is_x11(), kind() == SessionKind::X11);
    assert_eq!(kind(), kind());
}

/// Whether a throwaway X server is there to type into: CI runs the tests under Xvfb. Never on a
/// developer's desktop, where the keys and clicks below would reach their windows.
fn xvfb() -> bool {
    let ok = std::env::var_os("CI").is_some() && std::env::var_os("DISPLAY").is_some() && session_is_x11();
    if !ok {
        eprintln!("skipped: needs the CI X server (CI and DISPLAY set, an X11 session)");
    }
    ok
}

#[test]
fn on_x11_every_call_goes_to_the_x_backend() {
    if !xvfb() {
        return;
    }
    let (w, h) = main_display_size();
    assert!(w > 0 && h > 0, "the X screen has a size");
    assert!(
        monitors()
            .iter()
            .all(|m| m.right() <= i64::from(w) && m.bottom() <= i64::from(h)),
        "every monitor lies in the desk"
    );
    let _private = clipboard_is_private(); // whatever the clipboard holds: only that X answers
    assert!(
        watch_clipboard(Box::new(|| {})).is_some(),
        "XFixes watches the selection"
    );
    let (sink, _rx) = Sink::channel();
    let cap = Capture::start_with(sink).expect("X11 capture on the CI server");
    cap.set_neighbours(Some([true; 4]));
    cap.set_swallow(false);
    assert!(cap.is_alive());
    let mut inj = Injector::new(Path::new("/nonexistent"), Warnings::default()).expect("XTEST on the CI server");
    assert!(inj.is_alive());
    inj.pointer(5.0, 6.0);
    inj.pointer_by(1.0, 1.0);
    let (x, y) = Injector::cursor();
    assert!(x >= 0.0 && y >= 0.0, "a desk position");
    inj.button(Button::Left, true);
    inj.button(Button::Left, false);
    assert!(inj.key(0x04, true) && inj.key(0x04, false));
    assert!(!inj.key(0xFFFF_FFFF, true), "a code Linux has no key for");
    inj.text("é");
    inj.scroll(0, 120, ScrollUnit::Notch120, Phase::None);
    inj.gesture(Gesture::Magnify { milli: 500 }, Phase::Changed);
    inj.chord(&[0xE0, 0x04]);
    inj.release_all();
    let _ = inj.spares_back(); // lent keys go back once settled, or say when
    assert!(inj.is_alive(), "every request above was taken");
    drop(inj); // releases what it holds
    drop(cap);
}
