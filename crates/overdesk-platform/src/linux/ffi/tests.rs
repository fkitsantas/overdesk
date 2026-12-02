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
