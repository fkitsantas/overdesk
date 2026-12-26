// SPDX-License-Identifier: AGPL-3.0-only
//! Message-only windows and the message loop of a helper thread (capture, clipboard watch), and the hidden
//! window that hears the Windows session end.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
    PostThreadMessageW, RegisterClassW, TranslateMessage, WM_ENDSESSION, WM_QUIT, WNDCLASSW,
};

use super::{ensure_dpi_aware, wide};

/// Destroys a window when dropped; must drop on the thread that created it.
pub(super) struct WindowGuard(pub(super) HWND);

impl Drop for WindowGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the window was created on this thread and is destroyed once.
            unsafe { DestroyWindow(self.0) };
        }
    }
}

/// Registers window class `name` with window procedure `proc_` and creates a message-only
/// window of it on this thread. The guard holds a null handle if creation failed.
pub(super) fn message_window(
    name: &str,
    proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> WindowGuard {
    hidden_window(name, proc_, HWND_MESSAGE)
}

/// Registers window class `name` and creates a window of it, never shown, under `parent` (null: top-level).
fn hidden_window(
    name: &str,
    proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    parent: HWND,
) -> WindowGuard {
    // The class name doubles as the window title. Registering a class that already exists (a
    // restarted thread) fails harmlessly: the earlier registration has the same window procedure.
    let class = wide(name);
    // SAFETY: a null module name asks for this program's own handle.
    let instance = unsafe { GetModuleHandleW(null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc_),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        // SAFETY: WNDCLASSW is plain data for which all-zero bytes are valid.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `wc` is fully initialised and its class name outlives the call.
    unsafe { RegisterClassW(&wc) };
    // SAFETY: the class was registered above; the parent is null or `HWND_MESSAGE`, and neither needs other state.
    WindowGuard(unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            instance,
            null(),
        )
    })
}

thread_local! {
    /// What [`session_end_window`]'s window runs. Leaked, not owned: the process may end from inside the call,
    /// and a thread-local with a destructor would then free the closure while it runs.
    static ON_SESSION_END: Cell<Option<&'static dyn Fn()>> = const { Cell::new(None) };
}

/// Runs `quit` on this thread when Windows ends the session (sign-out, restart, shut down) or the Restart
/// Manager closes the app. Windows may end the process as soon as `quit` returns, so it finishes everything
/// before it does. This thread must pump messages from then on; call it once per process.
pub fn on_session_end(quit: impl Fn() + 'static) {
    // Before the window: Windows refuses the change once the process has one.
    let _ = ensure_dpi_aware(); // a refusal is reported to every caller; capture surfaces it
    let window = session_end_window(quit);
    if window.0.is_null() {
        overdesk_proto::log::warn("could not listen for the end of the Windows session");
    }
    std::mem::forget(window); // lives as long as the process
}

/// The window behind [`on_session_end`]. Top-level, not message-only: the session's end is not sent to
/// message-only windows.
fn session_end_window(quit: impl Fn() + 'static) -> WindowGuard {
    ON_SESSION_END.set(Some(Box::leak(Box::new(quit))));
    hidden_window("OverdeskSessionEnd", session_end_proc, null_mut())
}

/// Window procedure of [`session_end_window`].
unsafe extern "system" fn session_end_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_ENDSESSION {
        // Zero: something else refused, and the session goes on.
        if wparam != 0
            && let Some(quit) = ON_SESSION_END.get()
            // The callback is the app's code: a panic in it must not unwind into Windows.
            && catch_unwind(AssertUnwindSafe(quit)).is_err()
        {
            overdesk_proto::log::warn("the session end callback panicked");
        }
        return 0;
    }
    // SAFETY: default handling with the arguments Windows gave us.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Pumps this thread's messages until `WM_QUIT`. `taken` sees each message first and returns
/// `true` to consume it; the rest are dispatched to their windows.
pub(super) fn pump(mut taken: impl FnMut(&MSG) -> bool) {
    // SAFETY: MSG is plain data for which all-zero bytes are valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: standard message loop on the thread that owns the hooks and windows.
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if taken(&msg) {
            continue;
        }
        // SAFETY: `msg` was just filled in by `GetMessageW`.
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Ends the message loop of `thread` (whose Win32 id is `id`) and waits for it.
pub(super) fn quit_thread(thread: JoinHandle<()>, id: u32) {
    // A thread that already ended (a panic) has an id Windows may give to another thread;
    // only post to a live one.
    if !thread.is_finished() {
        // SAFETY: posting WM_QUIT to one of our own threads ends its message loop.
        unsafe { PostThreadMessageW(id, WM_QUIT, 0, 0) };
    }
    let _ = thread.join();
}

#[cfg(test)]
mod tests;
