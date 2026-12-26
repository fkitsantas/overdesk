// SPDX-License-Identifier: AGPL-3.0-only
//! The Linux, FreeBSD and OpenBSD adapter's public API, dispatching at run time to the X11 or the Wayland backend.
//! Same surface as the macOS and Windows adapters.

use std::path::Path;

use crate::input::{Sink, Warnings};

use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

use super::wayland_core::{SessionKind, offers_private_hint, session_kind, wayland_supported_on};
use super::{wayland, x11};
pub use crate::input::Captured;

/// Why the Linux adapter could not start.
#[derive(Debug, PartialEq, Eq)]
pub enum LinuxError {
    /// No `DISPLAY` is set, so there is no X server to talk to.
    NoDisplay,
    /// Connecting to the X server failed, or it lacks a required extension; carries the reason.
    X11(String),
    /// The Wayland portals are unavailable or refused; the text says why and that X11 is not
    /// used as a fallback.
    Wayland(String),
}

impl std::fmt::Display for LinuxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDisplay => f.write_str("no DISPLAY is set"),
            Self::X11(e) | Self::Wayland(e) => f.write_str(e),
        }
    }
}

/// Which backend this session needs.
fn kind() -> SessionKind {
    /// The session cannot change under a running process, so it is worked out once.
    static KIND: std::sync::OnceLock<SessionKind> = std::sync::OnceLock::new();
    *KIND.get_or_init(|| {
        let var = |k: &str| std::env::var(k).ok();
        session_kind(var("WAYLAND_DISPLAY").as_deref(), var("XDG_SESSION_TYPE").as_deref())
    })
}

/// The clear error for a Wayland session on an OS with no input portals (OpenBSD).
fn wayland_allowed() -> Result<(), LinuxError> {
    if wayland_supported_on(std::env::consts::OS) {
        return Ok(());
    }
    Err(LinuxError::Wayland(
        "Wayland sessions are not supported on OpenBSD (no input portals); log in to an X11 session".into(),
    ))
}

/// Whether this session is X11 (not Wayland).
pub(super) fn session_is_x11() -> bool {
    kind() == SessionKind::X11
}

/// Size in pixels (the compositor's units on Wayland) of the whole desk (every monitor's box); `(0, 0)` when none is reachable. On Wayland it is known
/// once [`Capture::start_with`] has read the portal zones.
pub fn main_display_size() -> (u32, u32) {
    match kind() {
        SessionKind::Wayland => wayland::main_display_size(),
        SessionKind::X11 => x11::main_display_size(),
    }
}

/// Each monitor's rectangle relative to the desk box (see [`main_display_size`]); empty when unknown.
pub fn monitors() -> Vec<crate::input::Rect> {
    match kind() {
        SessionKind::Wayland => wayland::monitors(),
        SessionKind::X11 => x11::monitors(),
    }
}

/// Reads the selection's offered MIME types over ext-data-control, else wlr-data-control
/// (KDE, Sway and wlroots, Hyprland). Fails closed (private) when neither protocol exists, as
/// on GNOME/Mutter, or the compositor can't be asked; an empty clipboard has nothing to leak.
fn wayland_private() -> bool {
    use wl_clipboard_rs::paste::{ClipboardType, Error, Seat, get_mime_types_ordered};
    /// Set once the compositor is known to have neither protocol: it never will, so later polls
    /// answer at once instead of connecting to the compositor each time.
    static UNSUPPORTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if UNSUPPORTED.get().is_some() {
        return true;
    }
    match get_mime_types_ordered(ClipboardType::Regular, Seat::Unspecified) {
        Ok(mimes) => offers_private_hint(&mimes),
        Err(Error::ClipboardEmpty | Error::NoMimeType) => false,
        Err(Error::MissingProtocol { .. }) => {
            if UNSUPPORTED.set(()).is_ok() {
                overdesk_proto::log::warn(
                    "Wayland: this desktop (GNOME) offers no clipboard protocol, so the clipboard is not shared",
                );
            }
            true
        }
        Err(_) => true,
    }
}

/// Whether the clipboard is marked private by the app that set it. On GNOME/Mutter (no
/// data-control protocol) Wayland sessions always report private, so nothing is sent outward.
pub fn clipboard_is_private() -> bool {
    match kind() {
        SessionKind::X11 => x11::clipboard_is_private(),
        SessionKind::Wayland => wayland_private(),
    }
}

/// Starts watching CLIPBOARD ownership changes (X11 only; on Wayland the caller polls). Dropping
/// the result stops the watcher.
// shortcut: no data-control selection watcher on Wayland, so each idle poll for images transfers and hashes
// the whole PNG; write one if that traffic or its wakeups show up in a measurement or a report.
pub fn watch_clipboard(on_change: Box<dyn Fn() + Send>) -> Option<x11::ClipboardGuard> {
    match kind() {
        SessionKind::X11 => x11::watch_clipboard(on_change),
        SessionKind::Wayland => None,
    }
}

/// Calls `method` on whichever backend a `Capture` or `Injector` holds.
macro_rules! dispatch {
    ($self:ident, $method:ident($($arg:expr),*)) => {
        match $self {
            Self::X11(b) => b.$method($($arg),*),
            Self::Wayland(b) => b.$method($($arg),*),
        }
    };
}

/// A running capture on whichever backend this session uses. Dropping it stops capturing.
pub enum Capture {
    /// Xorg.
    X11(x11::Capture),
    /// Wayland portals.
    Wayland(wayland::Capture),
}

impl Capture {
    /// Starts capture on whichever backend this session uses, delivering every event to `sink`
    /// on the capture thread.
    pub fn start_with(sink: Sink) -> Result<Self, LinuxError> {
        match kind() {
            SessionKind::X11 => x11::Capture::start_with(sink).map(Self::X11),
            SessionKind::Wayland => {
                wayland_allowed()?;
                wayland::Capture::start_with(sink).map(Self::Wayland)
            }
        }
    }

    /// While on, local apps stop receiving input; see the backend for how.
    pub fn set_swallow(&self, on: bool) {
        dispatch!(self, set_swallow(on))
    }

    /// Tells which edges of the desk have a neighbouring screen, so a backend that guards the edges
    /// (Wayland) leaves the others free. X11 ignores it: it only watches the pointer.
    pub fn set_neighbours(&self, edges: crate::input::Neighbours) {
        match self {
            Self::X11(_) => {}
            Self::Wayland(b) => b.set_neighbours(edges),
        }
    }

    /// False once the backend has ended on its own (Wayland portal or EIS failure); build a new
    /// capture then.
    pub fn is_alive(&self) -> bool {
        dispatch!(self, is_alive())
    }
}

/// Injects input on whichever backend this session uses.
pub enum Injector {
    /// Xorg (XTest).
    X11(Box<x11::Injector>),
    /// Wayland (RemoteDesktop portal).
    Wayland(wayland::Injector),
}

impl Injector {
    /// Creates an injector for the whole desk. On Wayland the portal's restore token
    /// lives in `token_dir` (the store folder), so the consent dialog shows once. Later
    /// trouble on Wayland is reported to `warnings`.
    pub fn new(token_dir: &Path, warnings: Warnings) -> Result<Self, LinuxError> {
        match kind() {
            SessionKind::X11 => x11::Injector::new().map(|i| Self::X11(Box::new(i))),
            SessionKind::Wayland => {
                wayland_allowed()?;
                wayland::Injector::new(token_dir, warnings).map(Self::Wayland)
            }
        }
    }

    /// False once the backend has ended on its own (Wayland portal failure, lost X connection); build a
    /// new injector then.
    pub fn is_alive(&self) -> bool {
        dispatch!(self, is_alive())
    }

    /// Where the system cursor is now, in pixels of the desk (see [`main_display_size`] for Wayland); `(0, 0)` if unknown.
    pub fn cursor() -> (f64, f64) {
        match kind() {
            SessionKind::X11 => x11::Injector::cursor(),
            SessionKind::Wayland => wayland::Injector::cursor(),
        }
    }

    /// Moves the pointer to a desk position in pixels (see [`main_display_size`] for Wayland).
    pub fn pointer(&mut self, x: f64, y: f64) {
        dispatch!(self, pointer(x, y))
    }

    /// Moves the pointer by a step in pixels from where it is (see [`main_display_size`] for Wayland).
    pub fn pointer_by(&mut self, dx: f64, dy: f64) {
        dispatch!(self, pointer_by(dx, dy))
    }

    /// Presses or releases `button`.
    pub fn button(&mut self, button: Button, pressed: bool) {
        dispatch!(self, button(button, pressed))
    }

    /// Presses or releases a key; `false` for codes Linux has no key for.
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        dispatch!(self, key(code, pressed))
    }

    /// Types `text`: see the adapters' `text`.
    pub fn text(&mut self, text: &str) {
        dispatch!(self, text(text))
    }

    /// Scrolls by `dx`, `dy` in `unit`s.
    pub fn scroll(&mut self, dx: i32, dy: i32, unit: ScrollUnit, phase: Phase) {
        dispatch!(self, scroll(dx, dy, unit, phase))
    }

    /// Replays a trackpad gesture where Linux has a public equivalent (pinch as Ctrl+wheel).
    pub fn gesture(&mut self, gesture: Gesture, phase: Phase) {
        dispatch!(self, gesture(gesture, phase))
    }

    /// Types a desktop shortcut: see the adapters' `chord`.
    pub fn chord(&mut self, chord: &[u32]) {
        dispatch!(self, chord(chord))
    }

    /// Releases every key and button this injector holds down.
    pub fn release_all(&mut self) {
        dispatch!(self, release_all())
    }
    /// Puts back the keys typing lent from the keymap once its taps have settled (X11); else how long
    /// until then. `None` when nothing is lent: then no call is needed until the next text.
    pub fn spares_back(&mut self) -> Option<std::time::Duration> {
        match self {
            Self::X11(b) => b.spares_back(),
            Self::Wayland(_) => None,
        }
    }
}

#[cfg(test)]
mod tests;
