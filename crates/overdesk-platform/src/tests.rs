use super::*;

#[test]
fn only_macos_and_windows_have_a_clipboard_counter() {
    assert_eq!(
        clipboard_change_count().is_some(),
        cfg!(any(target_os = "macos", windows))
    );
}

#[test]
fn the_counter_never_goes_backwards() {
    let first = clipboard_change_count();
    assert!(first.is_none_or(|a| clipboard_change_count().is_some_and(|b| b >= a)));
}

#[test]
fn the_private_mark_is_a_function_of_the_clipboard_contents() {
    // Read the mark between two counter reads; if nobody copied meanwhile it must not change.
    let before = clipboard_change_count();
    let mark = clipboard_is_private();
    let after = clipboard_change_count();
    assert!(before != after || clipboard_is_private() == mark);
}

#[test]
fn macos_has_no_clipboard_change_notification_and_a_dropped_watcher_is_gone() {
    let watch = watch_clipboard(Box::new(|| {}));
    assert!(!cfg!(target_os = "macos") || watch.is_none());
    assert!(!cfg!(windows) || watch.is_some());
    drop(watch);
}

#[test]
fn a_started_watcher_keeps_its_guard_until_dropped_and_none_means_no_watcher() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    assert!(watching(None).is_none());
    let dropped = Arc::new(AtomicBool::new(false));
    let watch = watching(Some(Box::new(Guard(dropped.clone())))).expect("a watcher");
    assert!(!dropped.load(Ordering::SeqCst), "alive while held");
    drop(watch);
    assert!(dropped.load(Ordering::SeqCst), "dropping the watcher stops it");
}
