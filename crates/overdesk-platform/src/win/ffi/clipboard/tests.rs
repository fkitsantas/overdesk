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
fn a_watcher_calls_back_when_its_window_hears_of_a_change_and_stops_with_its_guard() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE, SendMessageW};
    let called = Arc::new(AtomicUsize::new(0));
    let hits = called.clone();
    let watch = watch_clipboard(Box::new(move || _ = hits.fetch_add(1, Ordering::SeqCst))).expect("a watcher");
    // Tell the watcher's window of a change, as Windows would, without touching the user's clipboard.
    // Another test's watcher may share the class: try each window until ours has called back.
    let class = wide("OverdeskClipboard");
    let mut window = null_mut();
    while called.load(Ordering::SeqCst) == 0 {
        // SAFETY: the class name is NUL-terminated and outlives the call; `window` is null or from the last call.
        window = unsafe { FindWindowExW(HWND_MESSAGE, window, class.as_ptr(), std::ptr::null()) };
        assert!(!window.is_null(), "no watcher window called back");
        // SAFETY: the window belongs to a live watcher thread, which handles the message in its own procedure.
        unsafe { SendMessageW(window, WM_CLIPBOARDUPDATE, 0, 0) };
    }
    drop(watch);
}

#[test]
fn a_clipboard_another_thread_holds_open_reads_as_nothing_after_one_retry() {
    use std::sync::mpsc::channel;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
    let (opened_tx, opened) = channel();
    let (done_tx, done) = channel::<()>();
    // Only opened, never emptied or written: the user's clipboard stays as it is. Opened for a window:
    // with no window the clipboard belongs to this process, and the read below would open it too.
    let holder = std::thread::spawn(move || {
        let owner = super::super::window::message_window(
            "OverdeskClipboardHolderTest",
            windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW,
        );
        // SAFETY: plain Win32 calls; the clipboard is closed on this thread, which opened it.
        let ok = !owner.0.is_null() && unsafe { OpenClipboard(owner.0) } != 0;
        opened_tx.send(ok).unwrap();
        let _ = done.recv();
        if ok {
            // SAFETY: as above.
            unsafe { CloseClipboard() };
        }
    });
    if !opened.recv().unwrap() {
        drop(done_tx);
        holder.join().unwrap();
        eprintln!("skipped: another program holds the clipboard");
        return;
    }
    let start = std::time::Instant::now();
    assert_eq!(clipboard_dword(0xBFFF), None);
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(10),
        "it tried again first"
    );
    drop(done_tx);
    holder.join().unwrap();
}
