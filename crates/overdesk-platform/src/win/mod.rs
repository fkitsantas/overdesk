// SPDX-License-Identifier: AGPL-3.0-only
//! Windows adapter. `keymap` and `events` are pure translation; `ffi` talks to Win32.

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))] // tested here, used only by its own OS
pub(crate) mod events;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))] // tested here, used only by its own OS
pub(crate) mod keymap;

#[cfg(windows)]
pub mod ffi;
#[cfg(windows)]
pub mod layout;
