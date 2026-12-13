// SPDX-License-Identifier: AGPL-3.0-only
//! Injection: `SendInput` for pointer, buttons, keys and scroll.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};
use windows_sys::Win32::Foundation::GetLastError;
#[cfg(not(test))]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SendInput;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    VK_NUMLOCK, VK_PAUSE,
};
#[cfg(not(test))]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

use super::display::{Screens, cursor_local, screens};
use super::{INJECTED_TAG, WinError, XBUTTON1, XBUTTON2};
use crate::input::{
    CTRL_KEY, Notches, Pressed, UNITS_PER_NOTCH, cap_scroll, cursor_after, pinch_notches, to_units, tracked_injector,
};
use crate::typing::typed;
use crate::win::events::{absolute, swap_buttons};
use crate::win::keymap::{BREAK_SCAN, code_to_scan};

/// The Overdesk code of the Pause key.
const PAUSE_KEY: u32 = 0x48;
/// The Overdesk code of the right Ctrl key.
const RIGHT_CTRL_KEY: u32 = 0xE4;

/// Posts input that apps cannot tell apart from a real keyboard and mouse.
pub struct Injector {
    /// Overdesk codes this injector has pressed and not yet released.
    keys: Pressed<u32>,
    /// Buttons this injector has pressed and not yet released.
    buttons: Pressed<Button>,
    /// Carries the fraction of a Ctrl+wheel step between pinch events.
    pinch: Notches,
    /// Where (logical, desktop-box-relative) and when this injector last moved the pointer.
    moved: Option<((i32, i32), Instant)>,
}

/// Builds one `SendInput` mouse record tagged with [`INJECTED_TAG`]. `dx`/`dy` are
/// absolute (0..=65535) or relative depending on `flags`; `data` is the X button
/// number or the wheel delta.
fn mouse_input(dx: i32, dy: i32, data: u32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_TAG,
            },
        },
    }
}

/// One keyboard record for `code` (see [`scan_input`]), or `None` for codes Windows has no key for.
fn key_input(code: u32, pressed: bool) -> Option<INPUT> {
    code_to_scan(code).map(|scan| scan_input(scan, pressed))
}

/// One keyboard record for `scan`, so the active layout maps it like a physical key; the `0xE0`
/// prefix becomes a flag. Num Lock and Pause go by virtual key: they share scan code 0x45, which
/// `SendInput` does not resolve to the form the hook reports.
fn scan_input(scan: u16, pressed: bool) -> INPUT {
    let extended = scan & 0xE000 == 0xE000;
    let (vk, mut flags) = match (scan & 0xFF, extended) {
        (0x45, true) => (VK_NUMLOCK, 0),
        (0x45, false) => (VK_PAUSE, 0),
        _ => (0, KEYEVENTF_SCANCODE),
    };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !pressed {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan & 0xFF,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_TAG,
            },
        },
    }
}

/// The record that presses or releases the character of one UTF-16 `unit`; a surrogate pair is two.
fn unicode_input(unit: u16, pressed: bool) -> INPUT {
    let up = if pressed { 0 } else { KEYEVENTF_KEYUP };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | up,
                time: 0,
                dwExtraInfo: INJECTED_TAG,
            },
        },
    }
}

/// The vertical then horizontal wheel records for a scroll, and how many of the two are used.
fn wheel_inputs(dx: i32, dy: i32, unit: ScrollUnit) -> ([INPUT; 2], usize) {
    let mut out = [mouse_input(0, 0, 0, 0); 2];
    let mut n = 0;
    // `mouseData` is a DWORD, but Windows reads the wheel delta as signed.
    for (d, flag) in [(dy, MOUSEEVENTF_WHEEL), (dx, MOUSEEVENTF_HWHEEL)] {
        if d != 0 {
            out[n] = mouse_input(0, 0, to_units(d, unit) as u32, flag);
            n += 1;
        }
    }
    (out, n)
}

/// The `SendInput` call: how many records Windows injected. Tests swap in their own `raw_send`
/// (see `tests`): they must never type or click on the machine that runs them.
#[cfg(not(test))]
fn raw_send(inputs: &[INPUT]) -> u32 {
    // SAFETY: `inputs` is a valid slice of INPUT structs for the duration of the call.
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    }
}
#[cfg(test)]
use tests::keep as raw_send;

/// Whether the user made the right mouse button the primary one. `SendInput` and Raw Input deal in
/// physical buttons; windows and hooks see what they mean. Tests swap in their own.
#[cfg(not(test))]
pub(super) fn buttons_swapped() -> bool {
    // SAFETY: a plain query.
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}
#[cfg(test)]
pub(super) use tests::buttons_swapped;

/// Injects `inputs` in one `SendInput` call, so Windows keeps them together and in
/// order. True only when every record was injected; a blocked injection (for example into an
/// elevated window, under UIPI) returns 0, so callers keep a failed release tracked.
fn send_inputs(inputs: &[INPUT]) -> bool {
    // Before the call: the report can reach the capture thread while it still runs.
    if inputs.iter().any(|i| i.r#type == INPUT_MOUSE) {
        INJECTED.store(true, Ordering::Relaxed);
    }
    let sent = raw_send(inputs);
    let ok = sent as usize == inputs.len();
    // Log on the first failure only; a success re-arms it.
    if ok {
        FAILING.clear();
    } else {
        // SAFETY: a plain query, read straight after the failing call.
        let err = unsafe { GetLastError() };
        FAILING.warn_once(format_args!(
            "SendInput injected {sent} of {} events: error {err}",
            inputs.len()
        ));
    }
    ok
}

/// The absolute report (`x << 16 | y`, 0..=65535 each) of the app's own last warp in `pointer`,
/// or `u64::MAX`; an absolute device that echoes it back is not the user moving (see `hooks`).
pub(super) static LAST_WARP: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether mouse input was ever injected; see [`is_touchpad_report`](crate::win::events::is_touchpad_report).
pub(super) static INJECTED: AtomicBool = AtomicBool::new(false);

/// Whether the last `SendInput` fell short, so a blocked target logs once.
static FAILING: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();

impl Injector {
    /// Creates an injector for the virtual screen. Never fails on Windows; the
    /// `Result` matches the macOS adapter.
    pub fn new() -> Result<Self, WinError> {
        Ok(Self {
            keys: Pressed::default(),
            buttons: Pressed::default(),
            pinch: Notches::default(),
            moved: None,
        })
    }

    /// Where the system cursor is now (logical, desktop-box-relative).
    pub fn cursor() -> (f64, f64) {
        let (x, y) = cursor_local();
        (f64::from(x), f64::from(y))
    }

    /// Moves the pointer to a logical, desktop-box-relative position. The monitor that holds it
    /// gives its pixel; `MOUSEEVENTF_VIRTUALDESK` maps 0..=65535 across the whole virtual screen.
    pub fn pointer(&mut self, x: f64, y: f64) {
        let Screens { virt, map } = screens(); // cached for about a second, so a hot-plugged monitor is picked up within that
        let (px, py) = map.physical_point((x as i32, y as i32));
        let (ax, ay) = absolute(px.saturating_sub(virt.x), py.saturating_sub(virt.y), virt.w, virt.h);
        LAST_WARP.store((u64::from(ax as u16) << 16) | u64::from(ay as u16), Ordering::Relaxed);
        let sent = send_inputs(&[mouse_input(
            ax,
            ay,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )]);
        // The pixel's own point: past the monitors' edges the cursor stops there.
        self.moved = sent.then(|| (map.logical_point((px, py)), Instant::now()));
    }

    /// Moves the pointer by a step from where the cursor is (see `cursor_after`), stopping at the
    /// monitors' edges. Sent as a position: Windows puts its pointer speed and acceleration on a
    /// relative move.
    pub fn pointer_by(&mut self, dx: f64, dy: f64) {
        let (x, y) = cursor_after(self.moved, Instant::now(), cursor_local);
        self.pointer(f64::from(x) + dx, f64::from(y) + dy);
    }

    /// Presses or releases `button` at the current cursor position, tracking it so
    /// [`Injector::release_all`] can release it later.
    pub fn button(&mut self, button: Button, pressed: bool) {
        // Windows swaps injected buttons like physical ones: undo that first, or a left-handed PC
        // would answer the peer's left click with a right one.
        let (flags, data) = match (swap_buttons(button, buttons_swapped()), pressed) {
            (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (Button::Back, p) => (if p { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, XBUTTON1),
            (Button::Forward, p) => (if p { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, XBUTTON2),
        };
        // Windows counts double-clicks itself from timing and position. Tracked only once
        // sent, so a failed release stays held and `release_all` retries it.
        if send_inputs(&[mouse_input(0, 0, data, flags)]) {
            self.buttons.set(button, pressed);
        }
    }

    /// Returns `false` for codes Windows has no key for (e.g. Fn/Globe).
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        let Some(input) = key_input(code, pressed) else {
            return false;
        };
        // Pause with Ctrl held is Break. Pressed and released at once, as a keyboard sends it, so
        // letting go of Ctrl first cannot leave it down.
        if code == PAUSE_KEY && pressed && [CTRL_KEY, RIGHT_CTRL_KEY].iter().any(|c| self.keys.contains(c)) {
            let _ = send_inputs(&[scan_input(BREAK_SCAN, true), scan_input(BREAK_SCAN, false)]);
            return true;
        }
        // Tracked only once sent, so a failed release stays held and `release_all` retries it.
        if send_inputs(&[input]) {
            self.keys.set(code, pressed);
        }
        true
    }

    /// Types `text` (see `typing::typed`) as Unicode key events, so the layout does not matter. The
    /// text is never logged.
    pub fn text(&mut self, text: &str) {
        let inputs: Vec<INPUT> = typed(text)
            .encode_utf16()
            .flat_map(|u| [unicode_input(u, true), unicode_input(u, false)])
            .collect();
        if !inputs.is_empty() {
            let _ = send_inputs(&inputs);
        }
    }

    /// Windows has no scroll phases; the Mac's momentum events already carry the inertia.
    pub fn scroll(&mut self, dx: i32, dy: i32, unit: ScrollUnit, _phase: Phase) {
        let (dx, dy) = cap_scroll(dx, dy, unit);
        let (inputs, n) = wheel_inputs(dx, dy, unit);
        // A trackpad's scroll may begin and end with no distance, and an empty send counts as one that worked.
        if n > 0 {
            let _ = send_inputs(&inputs[..n]);
        }
    }

    /// Replays a pinch as Ctrl+mouse wheel, the zoom shortcut of browsers, editors and
    /// Office. Rotate and smart zoom have no public Windows equivalent and are ignored.
    pub fn gesture(&mut self, gesture: Gesture, _phase: Phase) {
        let Some(steps) = pinch_notches(&mut self.pinch, gesture) else {
            return;
        };
        let (Some(down), Some(up)) = (key_input(CTRL_KEY, true), key_input(CTRL_KEY, false)) else {
            return;
        };
        // `steps` is never 0, so the first record is the vertical wheel.
        let (wheel, _) = wheel_inputs(0, steps * UNITS_PER_NOTCH, ScrollUnit::Notch120);
        // Ctrl stays held only for this wheel, unless the remote user already holds it; one call
        // keeps the three together.
        if self.keys.contains(&CTRL_KEY) {
            let _ = send_inputs(&wheel[..1]);
        } else if !send_inputs(&[down, wheel[0], up]) {
            // Unknown how far it got: track Ctrl so `release_all` lets go of it.
            self.keys.set(CTRL_KEY, true);
        }
    }
}

tracked_injector!(Injector, drop);

#[cfg(test)]
pub(super) mod tests;
