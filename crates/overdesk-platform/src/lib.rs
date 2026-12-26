// SPDX-License-Identifier: AGPL-3.0-only
//! OS adapters: capture and inject input. See `docs/ARCHITECTURE.md` §5.
//!
//! Translation tables are pure and compile on every OS, so CI tests them everywhere;
//! only the thin FFI layers are `cfg`-gated.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
mod folders;
pub mod input;
pub mod linux;
pub mod mac;
mod motion;
#[cfg(any(target_os = "macos", windows, free_unix, test))]
mod scale;
pub mod text;
#[cfg(any(target_os = "macos", windows, free_unix, test))]
mod typing;
mod version;
pub mod win;

pub use folders::downloads_dir;
pub use motion::reduce_motion;
pub use version::os_version;

/// A running clipboard-change watcher; dropping it stops the watcher thread.
pub struct ClipboardWatch {
    /// The platform guard; its `Drop` stops the watcher.
    _guard: Box<dyn Send>,
}

/// Calls `on_change` from a background thread whenever the clipboard changes, for as long as
/// the result lives. `None` where the OS has no change notification (macOS, Wayland) or it
/// could not be set up: the caller polls instead.
pub fn watch_clipboard(on_change: Box<dyn Fn() + Send>) -> Option<ClipboardWatch> {
    #[cfg(windows)]
    let stop = win::ffi::watch_clipboard(on_change).map(|guard| Box::new(guard) as Box<dyn Send>);
    #[cfg(free_unix)]
    let stop = linux::ffi::watch_clipboard(on_change).map(|guard| Box::new(guard) as Box<dyn Send>);
    #[cfg(not(any(windows, free_unix)))]
    let stop = {
        let _ = on_change;
        None
    };
    watching(stop)
}

/// The watcher that owns `guard`, if the platform started one.
fn watching(guard: Option<Box<dyn Send>>) -> Option<ClipboardWatch> {
    guard.map(|_guard| ClipboardWatch { _guard })
}

/// Held around this crate's and the daemons' uses of the clipboard: macOS's pasteboard is not
/// thread-safe (two threads reading types at once corrupt its cache and abort the process).
///
/// shortcut: copy and paste in the app's window go through iced, on its main thread, without this lock,
/// so one could still overlap a read here; closing that needs a lock inside iced's clipboard.
pub fn clipboard_lock() -> std::sync::MutexGuard<'static, ()> {
    use overdesk_proto::sync::Relock as _;
    static CLIPBOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    CLIPBOARD.relock()
}

/// Runs `f` inside an autorelease pool on macOS, and as it is elsewhere: what AppKit autoreleases is
/// otherwise kept until the thread ends.
pub fn autoreleased<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    return objc2::rc::autoreleasepool(|_| f());
    #[cfg(not(target_os = "macos"))]
    f()
}

/// A counter that changes whenever the clipboard's contents do (macOS `changeCount`, Windows
/// clipboard sequence number), so a reader can tell the clipboard moved under it. `None`
/// where the OS has no such counter.
pub fn clipboard_change_count() -> Option<i64> {
    #[cfg(target_os = "macos")]
    return Some(mac::ffi::clipboard_change_count());
    #[cfg(windows)]
    return Some(win::ffi::clipboard_change_count());
    #[cfg(not(any(target_os = "macos", windows)))]
    None
}

/// True when the current clipboard is marked private by the app that set it (password
/// managers do this for copied secrets), so it must not be shared. `false` on other OSes.
pub fn clipboard_is_private() -> bool {
    #[cfg(target_os = "macos")]
    return mac::ffi::clipboard_is_private();
    #[cfg(windows)]
    return win::ffi::clipboard_is_private();
    #[cfg(free_unix)]
    return linux::ffi::clipboard_is_private();
    #[cfg(not(any(target_os = "macos", windows, free_unix)))]
    false
}

#[cfg(test)]
mod tests;

/// Checks every keymap shares: each table is one-to-one and round-trips through its two
/// lookups, and the letters, digits and function row all have a native key.
#[cfg(test)]
mod keymap_check {
    use std::collections::HashSet;
    use std::fmt::Debug;
    use std::hash::Hash;

    /// `pairs` (native key, code) hold no duplicate on either side, and `to_code` and
    /// `from_code` map every pair both ways.
    pub fn bijective<K: Copy + Eq + Hash + Debug>(
        pairs: &[(K, u32)],
        to_code: impl Fn(K) -> Option<u32>,
        from_code: impl Fn(u32) -> Option<K>,
    ) {
        let keys: HashSet<_> = pairs.iter().map(|p| p.0).collect();
        let codes: HashSet<_> = pairs.iter().map(|p| p.1).collect();
        assert_eq!(keys.len(), pairs.len(), "duplicate native key");
        assert_eq!(codes.len(), pairs.len(), "duplicate code");
        for &(key, code) in pairs {
            assert_eq!(to_code(key), Some(code));
            assert_eq!(from_code(code), Some(key));
        }
    }

    /// Every HID usage for letters, digits and the function row has a native key.
    pub fn basics_covered<K>(from_code: impl Fn(u32) -> Option<K>) {
        for usage in (0x04..=0x27).chain(0x3A..=0x45) {
            assert!(from_code(usage).is_some(), "HID usage {usage:#x} has no native key");
        }
    }
}
