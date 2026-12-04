// SPDX-License-Identifier: AGPL-3.0-only
//! Orca: AccessKit's Linux adapter, which serves the tree over AT-SPI (D-Bus) from its own thread,
//! so it needs nothing from the window but that it exists.

use std::sync::atomic::Ordering;

use accesskit::DeactivationHandler;
use accesskit_unix::Adapter;
use iced::window::raw_window_handle::RawWindowHandle;

use super::super::{ACTIVE, Item, tree};
use super::{Actions, Activation};

/// Tells the app the reader has gone, so it stops walking the screen until one asks again.
struct Deactivation;

impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// The adapter.
pub(super) struct Native(Adapter);

impl Native {
    /// Registers with AT-SPI; the window handle is not needed.
    pub(super) fn new(_: RawWindowHandle) -> Result<Self, &'static str> {
        Ok(Self(Adapter::new(Activation, Actions, Deactivation)))
    }

    /// Gives the adapter the screen. AT-SPI raises its own events, so there is nothing to do afterwards.
    pub(super) fn update(&mut self, focused: bool, items: &[Item], scale: f32) -> Box<dyn FnOnce()> {
        self.0.update_window_focus_state(focused);
        self.0.update_if_active(|| tree(items, scale));
        Box::new(|| {})
    }
}
