// SPDX-License-Identifier: AGPL-3.0-only
//! VoiceOver: AccessKit's macOS adapter on the NSView iced's window already has.

use accesskit_macos::{QueuedEvents, SubclassingAdapter};
use iced::window::raw_window_handle::RawWindowHandle;

use super::super::{Item, tree};
use super::{Actions, Activation};

/// The adapter.
pub(super) struct Native(SubclassingAdapter);

impl Native {
    /// Attaches to the window's view.
    pub(super) fn new(handle: RawWindowHandle) -> Result<Self, &'static str> {
        let RawWindowHandle::AppKit(view) = handle else {
            return Err("the screen reader could not be attached: the window is not an AppKit view");
        };
        // SAFETY: `view` is the live NSView of the window iced owns: this runs inside iced's window
        // callback, on the main thread, while the window exists; the adapter retains the view itself.
        #[allow(unsafe_code)]
        let adapter = unsafe { SubclassingAdapter::new(view.ns_view.as_ptr(), Activation, Actions) };
        Ok(Self(adapter))
    }

    /// Gives the adapter the screen; the returned call tells VoiceOver, and must run once no borrow is held.
    /// The adapter reads where the window is from the view itself.
    pub(super) fn update(
        &mut self,
        focused: bool,
        items: &[Item],
        scale: f32,
        _: Option<accesskit::Rect>,
    ) -> Box<dyn FnOnce()> {
        let moved = self.0.update_view_focus_state(focused);
        let updated = self.0.update_if_active(|| tree(items, scale));
        Box::new(move || moved.into_iter().chain(updated).for_each(QueuedEvents::raise))
    }
}
