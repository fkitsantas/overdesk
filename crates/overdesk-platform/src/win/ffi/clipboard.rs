// SPDX-License-Identifier: AGPL-3.0-only
//! The clipboard: change notification through a message-only window, the change counter, and
//! the password-manager privacy markers.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::mpsc::{Sender, channel};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_CLIPBOARDUPDATE};

use super::wide;
use super::window::{message_window, pump, quit_thread};
use crate::win::events::marker_is_private;

/// The clipboard sequence number: it increments on every clipboard change.
pub fn clipboard_change_count() -> i64 {
    // SAFETY: plain Win32 call with no arguments.
    i64::from(unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() })
}

thread_local! {
    /// The clipboard watcher thread's callback; `None` on every other thread.
    static ON_CLIPBOARD: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Window procedure of the message-only window that listens for clipboard changes.
///
/// # Safety
///
/// Called only by Windows, on the watcher thread that created the window, with message
/// parameters matching `msg`.
unsafe extern "system" fn clipboard_window(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // The callback is the app's code: a panic in it must not unwind into Windows.
        if catch_unwind(AssertUnwindSafe(|| {
            ON_CLIPBOARD.with_borrow(|f| f.iter().for_each(|f| f()));
        }))
        .is_err()
        {
            overdesk_proto::log::warn("the clipboard change callback panicked");
        }
        return 0;
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Body of the clipboard watcher thread: a message-only window registered with
/// `AddClipboardFormatListener`, pumping messages until `WM_QUIT`. Reports its thread id on
/// `ready`, or `None` if the window or listener could not be created. The window is
/// destroyed on every path out.
fn run_clipboard_watch(on_change: Box<dyn Fn() + Send>, ready: Sender<Option<u32>>) {
    ON_CLIPBOARD.with_borrow_mut(|f| *f = Some(on_change));
    let window = message_window("OverdeskClipboard", clipboard_window);
    // SAFETY: the window is live and owned by this thread.
    if window.0.is_null() || unsafe { AddClipboardFormatListener(window.0) } == 0 {
        let _ = ready.send(None);
        ON_CLIPBOARD.with_borrow_mut(|f| *f = None);
        return;
    }
    // SAFETY: plain Win32 call.
    let _ = ready.send(Some(unsafe { GetCurrentThreadId() }));
    pump(|_| false);
    // SAFETY: registered above on this window, removed once, before the guard destroys it.
    unsafe { RemoveClipboardFormatListener(window.0) };
    drop(window);
    ON_CLIPBOARD.with_borrow_mut(|f| *f = None);
}

/// A running clipboard watcher; dropping it stops and joins the watcher thread, which
/// removes the listener and destroys the window.
pub struct ClipboardGuard {
    /// The watcher thread; taken on drop.
    thread: Option<std::thread::JoinHandle<()>>,
    /// The thread's Win32 id, the target of `WM_QUIT`.
    id: u32,
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            quit_thread(thread, self.id);
        }
    }
}

/// Calls `on_change` on the watcher thread (not the caller's) each time the clipboard
/// changes (`WM_CLIPBOARDUPDATE`), so it must be quick and must not block. `None` if the
/// listener could not be set up. Dropping the guard stops the thread.
pub fn watch_clipboard(on_change: Box<dyn Fn() + Send>) -> Option<ClipboardGuard> {
    let (ready_tx, ready_rx) = channel();
    let thread = std::thread::Builder::new()
        .name("overdesk-win-clipboard".into())
        .spawn(move || run_clipboard_watch(on_change, ready_tx))
        .ok()?;
    let id = ready_rx.recv().ok()??;
    Some(ClipboardGuard {
        thread: Some(thread),
        id,
    })
}

/// Reads the DWORD payload of clipboard `format`. `None` if the clipboard cannot be
/// opened, the format has no data, or the data is shorter than four bytes.
fn clipboard_dword(format: u32) -> Option<u32> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let _one = crate::clipboard_lock();
    // SAFETY: the clipboard is open between OpenClipboard and CloseClipboard, which keeps
    // the HGLOBAL from GetClipboardData valid; it is locked only while the DWORD is copied
    // out, and only after GlobalSize confirms at least four bytes.
    unsafe {
        // Another app may hold the clipboard for a moment: retry once before failing closed.
        if OpenClipboard(null_mut()) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            if OpenClipboard(null_mut()) == 0 {
                return None;
            }
        }
        let mut value = None;
        let handle = GetClipboardData(format);
        if !handle.is_null() && GlobalSize(handle) >= 4 {
            let p = GlobalLock(handle) as *const u32;
            if !p.is_null() {
                value = Some(p.read_unaligned());
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        value
    }
}

/// True when the clipboard carries a marker that password managers set on secrets so
/// clipboard tools skip them. Per Microsoft's clipboard-history docs,
/// `ExcludeClipboardContentFromMonitorProcessing` excludes by presence alone, while
/// `CanIncludeInClipboardHistory` and `CanUploadToCloudClipboard` hold a DWORD where 0
/// forbids and 1 allows. A value that cannot be read, or a marker that cannot be registered, counts
/// as private.
pub fn clipboard_is_private() -> bool {
    use windows_sys::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    /// Marker format name, and whether its DWORD (rather than presence) decides.
    const MARKERS: [(&str, bool); 4] = [
        ("ExcludeClipboardContentFromMonitorProcessing", false),
        // KeePass's legacy format, which other password managers copied; presence-only.
        ("Clipboard Viewer Ignore", false),
        ("CanIncludeInClipboardHistory", true),
        ("CanUploadToCloudClipboard", true),
    ];
    // Registered once; a failed registration is not kept, so it is retried (and fails closed).
    static FORMATS: std::sync::OnceLock<[u32; MARKERS.len()]> = std::sync::OnceLock::new();
    let formats = match FORMATS.get() {
        Some(f) => *f,
        None => {
            // SAFETY: each name is NUL-terminated and outlives the call; no clipboard is needed.
            let f = MARKERS.map(|(name, _)| unsafe { RegisterClipboardFormatW(wide(name).as_ptr()) });
            if f.contains(&0) {
                return true; // a marker that cannot be registered cannot be checked: fail closed
            }
            *FORMATS.get_or_init(|| f)
        }
    };
    MARKERS.iter().zip(formats).any(|(&(_, value_matters), format)| {
        // SAFETY: `format` is a registered format id and the call only reads clipboard state.
        if unsafe { IsClipboardFormatAvailable(format) } == 0 {
            return false;
        }
        marker_is_private(value_matters, value_matters.then(|| clipboard_dword(format)).flatten())
    })
}

#[cfg(test)]
mod tests;
