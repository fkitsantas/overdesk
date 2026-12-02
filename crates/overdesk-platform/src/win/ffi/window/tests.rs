use std::sync::mpsc::channel;

use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, PostMessageW, WM_APP};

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
    let thread = std::thread::spawn(|| {});
    while !thread.is_finished() {
        std::thread::yield_now();
    }
    quit_thread(thread, 0);
}
