// SPDX-License-Identifier: AGPL-3.0-only
//! macOS adapter. `keymap` and `events` are pure translation; `ffi` talks to Quartz.

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // tested here, used only by its own OS
pub(crate) mod events;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // tested here, used only by its own OS
pub(crate) mod keymap;

#[cfg(target_os = "macos")]
pub mod ffi;
#[cfg(target_os = "macos")]
pub mod layout;
