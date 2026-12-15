// SPDX-License-Identifier: AGPL-3.0-only
//! Fake platforms for tests (the `testing` feature): the daemon, the controller and Pro's crates
//! all need a [`Platform`] that touches no real input, and should not each write their own.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_core::engine::Inject;

use crate::{Clipboard, Platform};

/// Polls `cond` every 25 ms for up to five seconds; panics with `what` on timeout.
pub async fn wait_for(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A fresh, empty folder for one test, named `name` and this process. Names must differ between the
/// tests of one binary: they run in parallel. The folder is removed when the test's thread ends
/// (see [`remove_when_test_ends`]).
pub fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("overdesk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    remove_when_test_ends(&dir);
    dir
}

/// Removes `dir` when the calling thread ends, which for a test is when it has finished (the test
/// harness runs each test on a thread of its own). Remembers each folder once, passed or not.
pub fn remove_when_test_ends(dir: &std::path::Path) {
    /// The folders to remove; dropping it at the thread's end does so.
    #[derive(Default)]
    struct Tidy(std::cell::RefCell<Vec<std::path::PathBuf>>);
    impl Drop for Tidy {
        fn drop(&mut self) {
            for dir in self.0.take() {
                // A test may leave a file where the folder should be.
                if std::fs::remove_dir_all(&dir).is_err() {
                    let _ = std::fs::remove_file(dir);
                }
            }
        }
    }
    thread_local!(static TIDY: Tidy = Tidy::default());
    TIDY.with(|t| {
        let mut left = t.0.borrow_mut();
        if !left.iter().any(|d| d == dir) {
            left.push(dir.to_path_buf());
        }
    });
}

/// A platform that does nothing, for tests that only watch what the controller publishes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Silent;

impl Clipboard for Silent {}

impl Platform for Silent {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: Inject) {}
}

/// A platform with a display of the given size and nothing else: its width can be changed under a
/// running session, and reading it can be made slow. Clones share the width.
#[derive(Debug, Clone)]
pub struct Display {
    /// The display's width in pixels, changeable by a test.
    pub width: Arc<AtomicU32>,
    /// The display's height in pixels.
    pub height: u32,
    /// How long every read of the size takes (blocking, as a real read can).
    pub delay: Duration,
    /// How many times the size has been read.
    pub reads: Arc<AtomicUsize>,
    /// The monitors last published through [`Platform::set_move_filter`]; `None` while withdrawn.
    pub move_filter: Arc<Mutex<Option<Vec<overdesk_core::Rect>>>>,
}

impl Display {
    /// A display of `width` by `height` that is read at once.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: Arc::new(width.into()),
            height,
            delay: Duration::ZERO,
            reads: Arc::default(),
            move_filter: Arc::default(),
        }
    }
}

impl Clipboard for Display {}

impl Platform for Display {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: Inject) {}
    fn display_size(&self) -> Option<(u32, u32)> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Some((self.width.load(Ordering::SeqCst), self.height))
    }
    fn set_move_filter(&self, monitors: Option<&[overdesk_core::Rect]>) {
        *self.move_filter.lock().unwrap() = monitors.map(<[_]>::to_vec);
    }
}

/// A platform that remembers what it was asked to do and holds a text clipboard, for tests that
/// assert what a session did. Clones share everything.
#[derive(Debug, Clone, Default)]
pub struct Recording {
    /// Every action injected, in order.
    pub log: Arc<Mutex<Vec<Inject>>>,
    /// Whether local input is being swallowed now.
    pub swallowing: Arc<Mutex<bool>>,
    /// The clipboard's text: written by the session, and by a test to "copy" something.
    pub clipboard: Arc<Mutex<Option<String>>>,
    /// How many times the clipboard text has been read.
    pub reads: Arc<AtomicUsize>,
    /// The monitors last published through [`Platform::set_move_filter`]; `None` while withdrawn.
    pub move_filter: Arc<Mutex<Option<Vec<overdesk_core::Rect>>>>,
}

impl Clipboard for Recording {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Some(self.clipboard.lock().unwrap().clone())
    }
    fn set_clipboard_text(&self, text: &str) {
        *self.clipboard.lock().unwrap() = Some(text.into());
    }
}

impl Platform for Recording {
    fn swallow(&self, on: bool) {
        *self.swallowing.lock().unwrap() = on;
    }
    fn inject(&self, action: Inject) {
        self.log.lock().unwrap().push(action);
    }
    fn set_move_filter(&self, monitors: Option<&[overdesk_core::Rect]>) {
        *self.move_filter.lock().unwrap() = monitors.map(<[_]>::to_vec);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_scratch_folder_is_removed_when_the_thread_that_made_it_ends() {
        let dir = std::thread::spawn(|| {
            let dir = super::scratch("testing-tidy");
            assert!(dir.is_dir());
            dir
        })
        .join()
        .unwrap();
        assert!(!dir.exists());
    }
}
