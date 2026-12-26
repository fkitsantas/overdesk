use std::sync::mpsc::channel;

use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GA_PARENT, GetAncestor, GetDesktopWindow, IsWindowVisible, PostMessageW, SendMessageW, WM_APP,
    WM_ENDSESSION, WM_QUERYENDSESSION,
};

use super::*;

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: default handling with the arguments Windows gave us.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[test]
fn a_message_window_is_created_and_a_pump_ends_when_its_thread_is_told_to_quit() {
    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let thread = std::thread::spawn(move || {
        let window = message_window("OverdeskWindowTest", proc_);
        // SAFETY: a plain query.
        tx.send((!window.0.is_null(), unsafe { GetCurrentThreadId() }, window.0 as usize))
            .unwrap();
        let mut seen = Vec::new();
        pump(|m| {
            seen.push(m.message);
            m.message == WM_APP // consumed, not dispatched
        });
        done_tx.send(seen.contains(&WM_APP)).unwrap();
    });
    let (created, id, hwnd) = rx.recv().unwrap();
    assert!(created);
    // SAFETY: a message to a window of the other thread, which Windows queues for it.
    unsafe { PostMessageW(hwnd as HWND, WM_APP, 0, 0) };
    quit_thread(thread, id);
    assert!(done_rx.recv().unwrap(), "the pump showed the message to its caller");
}

#[test]
fn quitting_a_thread_that_already_ended_only_joins_it() {
    // A bystander with a live message loop stands for the thread that may have been given the
    // ended thread's id.
    let (tx, rx) = channel();
    let (saw_tx, saw_rx) = channel();
    let bystander = std::thread::spawn(move || {
        let _window = message_window("OverdeskBystanderTest", proc_); // gives the thread its queue
        // SAFETY: a plain query.
        tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        let mut got_app = false;
        pump(|m| {
            got_app |= m.message == WM_APP;
            true
        });
        saw_tx.send(got_app).unwrap();
    });
    let bystander_id = rx.recv().unwrap();
    let ended = std::thread::spawn(|| {});
    while !ended.is_finished() {
        std::thread::yield_now();
    }
    quit_thread(ended, bystander_id); // must not post WM_QUIT to the bystander
    // The queue is in order: a stray WM_QUIT would end the pump before it saw this message.
    // SAFETY: posting to one of our own threads, which has a queue.
    unsafe { PostThreadMessageW(bystander_id, WM_APP, 0, 0) };
    quit_thread(bystander, bystander_id);
    assert!(saw_rx.recv().unwrap(), "the ended thread's quit reached a live thread");
}

/// How many `WM_APP + 1` messages [`counting`] was dispatched.
static DISPATCHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "system" fn counting(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_APP + 1 {
        DISPATCHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return 0;
    }
    // SAFETY: default handling with the arguments Windows gave us.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[test]
fn a_message_the_pump_does_not_take_reaches_its_window() {
    let (tx, rx) = channel();
    let thread = std::thread::spawn(move || {
        let window = message_window("OverdeskDispatchTest", counting);
        // SAFETY: a plain query.
        tx.send((unsafe { GetCurrentThreadId() }, window.0 as usize)).unwrap();
        pump(|_| false);
    });
    let (id, hwnd) = rx.recv().unwrap();
    // SAFETY: a message to a window of the other thread, which Windows queues for it.
    unsafe { PostMessageW(hwnd as HWND, WM_APP + 1, 0, 0) };
    quit_thread(thread, id);
    assert_eq!(DISPATCHED.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn a_guard_without_a_window_destroys_nothing() {
    drop(WindowGuard(std::ptr::null_mut())); // no DestroyWindow on a null handle
}

#[test]
fn a_hidden_top_level_window_runs_the_quit_only_when_the_session_really_ends() {
    let ran = std::rc::Rc::new(Cell::new(0));
    let count = ran.clone();
    let window = session_end_window(move || count.set(count.get() + 1));
    assert!(!window.0.is_null());
    // SAFETY: plain queries about our own window.
    unsafe {
        assert_eq!(
            GetAncestor(window.0, GA_PARENT),
            GetDesktopWindow(),
            "a message-only window hears nothing"
        );
        assert_eq!(IsWindowVisible(window.0), 0);
    }
    // SAFETY: sent to a window of this thread, which runs its procedure before returning.
    let send = |msg, wparam| unsafe { SendMessageW(window.0, msg, wparam, 0) };
    assert_ne!(send(WM_QUERYENDSESSION, 0), 0, "the session is never held up");
    send(WM_ENDSESSION, 0); // cancelled
    assert_eq!(ran.get(), 0);
    send(WM_ENDSESSION, 1);
    assert_eq!(ran.get(), 1);
}
