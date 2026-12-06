// SPDX-License-Identifier: AGPL-3.0-only
//! NVDA and Narrator: AccessKit's Windows adapter, which subclasses the window iced already has
//! (and so sees its focus changes itself).

use std::ffi::c_void;

use accesskit_windows::{HWND, SubclassingAdapter};
use iced::window::raw_window_handle::RawWindowHandle;

use super::super::{Item, tree};
use super::{Actions, Activation};

/// The adapter.
pub(super) struct Native(SubclassingAdapter);

impl Native {
    /// Subclasses the window; it must not have been shown yet (iced shows it after its first frame).
    pub(super) fn new(handle: RawWindowHandle) -> Result<Self, &'static str> {
        let RawWindowHandle::Win32(h) = handle else {
            return Err("the screen reader could not be attached: the window is not a Win32 window");
        };
        let hwnd = HWND(h.hwnd.get() as *mut c_void);
        Ok(Self(SubclassingAdapter::new(hwnd, Activation, Actions)))
    }

    /// Gives the adapter the screen; the returned call tells the reader, and must run once no borrow is held.
    /// The adapter reads where the window is from the window itself.
    pub(super) fn update(
        &mut self,
        _focused: bool,
        items: &[Item],
        scale: f32,
        _: Option<accesskit::Rect>,
    ) -> Box<dyn FnOnce()> {
        let events = self.0.update_if_active(|| tree(items, scale));
        Box::new(move || events.into_iter().for_each(accesskit_windows::QueuedEvents::raise))
    }
}
