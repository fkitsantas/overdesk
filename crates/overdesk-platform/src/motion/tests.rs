use super::*;

#[test]
fn asking_twice_gives_the_same_answer_in_bounded_time() {
    // The setting does not change within a test; the Linux D-Bus path is capped at one second.
    let started = std::time::Instant::now();
    let first = reduce_motion();
    assert_eq!(reduce_motion(), first);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_answers_from_the_workspace_setting() {
    let asked = objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    });
    assert_eq!(reduce_motion(), asked);
}
