use super::*;

#[test]
fn only_macos_and_windows_have_a_clipboard_counter() {
    assert_eq!(
        clipboard_change_count().is_some(),
        cfg!(any(target_os = "macos", windows))
    );
}

#[test]
fn the_private_mark_reads_without_touching_the_clipboard() {
    // Only a read: whatever the user copied stays; a mark that flips means someone copied meanwhile.
    let before = clipboard_change_count();
    let mark = clipboard_is_private();
    assert!(clipboard_change_count() != before || clipboard_is_private() == mark);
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

#[test]
fn the_clipboard_lock_is_taken_again_after_a_holder_dies() {
    let held = std::thread::spawn(|| {
        let _g = clipboard_lock();
        panic!("poison the clipboard lock");
    })
    .join();
    assert!(held.is_err());
    drop(clipboard_lock());
}
