use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::UI::WindowsAndMessaging::WM_NULL;

use super::*;

#[test]
fn the_sequence_number_never_goes_backwards() {
    let first = clipboard_change_count();
    assert!(clipboard_change_count() >= first);
}

#[test]
fn a_format_nobody_put_there_has_no_dword() {
    assert_eq!(clipboard_dword(0xBFFF), None);
}

#[test]
fn the_private_mark_is_steady_while_the_clipboard_does_not_change() {
    let before = clipboard_change_count();
    let mark = clipboard_is_private();
    let after = clipboard_change_count();
    assert!(before != after || clipboard_is_private() == mark);
}

#[test]
fn a_clipboard_update_message_runs_the_callback_and_other_messages_do_not() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    ON_CLIPBOARD.with_borrow_mut(|f| *f = Some(Box::new(move || _ = h.fetch_add(1, Ordering::Relaxed))));
    // SAFETY: the window procedure ignores the window handle for these messages.
    let (update, other) = unsafe {
        (
            clipboard_window(null_mut(), WM_CLIPBOARDUPDATE, 0, 0),
            clipboard_window(null_mut(), WM_NULL, 0, 0),
        )
    };
    assert_eq!((update, other, hits.load(Ordering::Relaxed)), (0, 0, 1));
    ON_CLIPBOARD.with_borrow_mut(|f| *f = Some(Box::new(|| panic!("a bad callback"))));
    // SAFETY: as above.
    let after_panic = unsafe { clipboard_window(null_mut(), WM_CLIPBOARDUPDATE, 0, 0) };
    assert_eq!(after_panic, 0, "a panic stays out of Windows");
    ON_CLIPBOARD.with_borrow_mut(|f| *f = None);
}

#[test]
fn a_watcher_starts_and_stops_with_its_guard() {
    let watch = watch_clipboard(Box::new(|| {}));
    assert!(watch.is_some());
    drop(watch);
}
