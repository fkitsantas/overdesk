use super::*;

#[test]
fn every_startup_error_says_what_failed() {
    assert_eq!(
        WinError::HookFailed.to_string(),
        "the keyboard and mouse hooks could not be installed"
    );
    assert_eq!(
        WinError::WindowFailed.to_string(),
        "the window that receives raw input could not be created"
    );
    assert_eq!(
        WinError::RawInputFailed.to_string(),
        "the mouse and keyboard could not be registered for raw input"
    );
}
