// SPDX-License-Identifier: AGPL-3.0-only
//! What X11 input events mean: decoding raw motion, picking out XTest and tablet devices, and the
//! decisions the capture thread makes for a move, a button and a key. Pure over `x11rb`'s plain
//! data, so tests need no X server; `x11` holds the connection and the grabs.

use std::collections::HashMap;
use std::collections::HashSet;

use overdesk_proto::{Phase, ScrollUnit};
use x11rb::protocol::xinput::{self, Fp3232};

use super::events::{button_from_x, wheel_from_x};
use super::keymap::x11_keycode_to_code as keycode_to_code;
use crate::input::{Captured, EscapeChord, Sink, Subpixel};
use crate::scale::Map;

/// Absolute devices by id with their X and Y valuator ranges.
pub(super) type Absolute = HashMap<u16, [(f64, f64); 2]>;

/// Device ids of the XTest virtual pointer and keyboard: the source of every injected event.
pub(super) fn xtest_devices(infos: &[xinput::XIDeviceInfo]) -> HashSet<u16> {
    infos
        .iter()
        .filter(|d| d.name.starts_with(b"Virtual core XTEST"))
        .map(|d| d.deviceid)
        .collect()
}

/// Absolute pointing devices (usb-tablet of a VM, graphics tablets) by device id, with the
/// `(min, max)` range of their X and Y valuators: their raw motion is a position, not a delta.
pub(super) fn absolute_devices(infos: &[xinput::XIDeviceInfo]) -> Absolute {
    infos
        .iter()
        .filter_map(|d| {
            let mut axes = [None; 2];
            for c in &d.classes {
                if let xinput::DeviceClassData::Valuator(v) = &c.data
                    && v.mode == xinput::ValuatorMode::ABSOLUTE
                    && let Some(a) = axes.get_mut(usize::from(v.number))
                {
                    *a = Some((fp(&v.min), fp(&v.max)));
                }
            }
            Some((d.deviceid, [axes[0]?, axes[1]?]))
        })
        .collect()
}

/// Where raw absolute value `v` lies on a screen `extent` pixels wide, given the axis `range`.
pub(super) fn scaled(v: f64, range: (f64, f64), extent: f64) -> f64 {
    let span = range.1 - range.0;
    if span > 0.0 { (v - range.0) / span * extent } else { 0.0 }
}

/// A 32.32 fixed-point number as a float.
pub(super) fn fp(v: &Fp3232) -> f64 {
    f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.0
}

/// Reads `axis` (valuator number) out of a raw event's packed valuators: `mask` says which
/// axes are present and `values` holds those only, in axis order.
pub(super) fn valuator(mask: &[u32], values: &[Fp3232], axis: usize) -> f64 {
    let present = |i: usize| mask.get(i / 32).is_some_and(|w| w >> (i % 32) & 1 == 1);
    if !present(axis) {
        return 0.0;
    }
    let index = (0..axis).filter(|&i| present(i)).count();
    values.get(index).map_or(0.0, fp)
}

/// Whether `OVERDESK_X11_CAPTURE_XTEST` asks to capture XTest input: only the value `1`
/// counts, so `=0` (the natural way to switch it off) does not enable it.
pub(super) fn capture_xtest(v: Option<&std::ffi::OsStr>) -> bool {
    v == Some(std::ffi::OsStr::new("1"))
}

/// What a raw button edge reports: buttons 1-3, 8, 9 as buttons, 4-7 presses as scroll clicks. The
/// open engine only uses scrolling while driving (`swallowing`), so a wheel click is dropped otherwise.
pub(super) fn button_event(n: u32, pressed: bool, swallowing: bool) -> Option<Captured> {
    if let Some(button) = button_from_x(n) {
        return Some(Captured::Button { button, pressed });
    }
    match wheel_from_x(n) {
        Some((dx, dy)) if pressed && swallowing => Some(Captured::Scroll {
            dx,
            dy,
            unit: ScrollUnit::Notch120,
            phase: Phase::None,
        }),
        _ => None,
    }
}

/// Decodes the raw motion events of every pointing device into whole logical units.
pub(super) struct RawMotion {
    /// Absolute source devices and their X and Y valuator ranges (see [`absolute_devices`]).
    absolute: Absolute,
    /// Size of the root window in pixels, to scale absolute positions to.
    screen: (f64, f64),
    /// The last screen-scaled position of each absolute source, to turn positions into deltas.
    last_abs: HashMap<u16, (f64, f64)>,
    /// Carries the fractional part of accelerated motion between events.
    motion: Subpixel,
    /// The desktop's dpi: pixels of motion become logical units of 96 per inch.
    dpi: u32,
}

impl RawMotion {
    /// A decoder for these absolute devices on a screen of `screen` pixels.
    pub(super) fn new(absolute: Absolute, screen: (f64, f64)) -> Self {
        Self {
            absolute,
            screen,
            last_abs: HashMap::new(),
            motion: Subpixel::default(),
            dpi: 96,
        }
    }

    /// Replaces the absolute devices (one came or went), forgetting the positions of those gone.
    pub(super) fn set_devices(&mut self, absolute: Absolute) {
        self.last_abs.retain(|id, _| absolute.contains_key(id));
        self.absolute = absolute;
    }

    /// The desktop's scale changed (see `xft_dpi`).
    pub(super) fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi.max(96); // never below 100%, and 0 is "not read"
    }

    /// The root window was resized.
    pub(super) fn set_screen(&mut self, screen: (f64, f64)) {
        self.screen = screen;
    }

    /// Forgets where each tablet last was: the next report only says where it is.
    pub(super) fn forget_positions(&mut self) {
        self.last_abs.clear();
    }

    /// The whole logical units due after a raw motion of source device `source` carrying `values` for the
    /// axes `mask` marks, keeping the fractional rest.
    pub(super) fn feed(&mut self, source: u16, mask: &[u32], values: &[Fp3232]) -> (i32, i32) {
        let (mut x, mut y) = (valuator(mask, values, 0), valuator(mask, values, 1));
        if let Some(r) = self.absolute.get(&source) {
            // Raw values of a tablet are positions: the delta is the change since its last event
            // (none on the first, which only says where the device is).
            let now = (scaled(x, r[0], self.screen.0), scaled(y, r[1], self.screen.1));
            let last = self.last_abs.insert(source, now).unwrap_or(now);
            (x, y) = (now.0 - last.0, now.1 - last.1);
        }
        let k = 96.0 / f64::from(self.dpi);
        self.motion.feed(x * k, y * k)
    }
}

/// What a raw move of `delta` whole logical units reports, or `None` when the engine has no use for it.
/// While swallowing (`frozen` is where the cursor is held) it first calls `warp` to put the cursor
/// back there (a core warp makes no raw event), so it never reaches a screen edge and stalls; the
/// raw deltas keep flowing regardless. Otherwise `pointer` says where the cursor is.
pub(super) fn move_report(
    tx: &Sink,
    frozen: Option<(i16, i16)>,
    (dx, dy): (i32, i32),
    map: &Map,
    warp: impl FnOnce(i16, i16),
    pointer: impl FnOnce() -> (i16, i16),
) -> Option<Captured> {
    if dx == 0 && dy == 0 {
        return None;
    }
    // Mid-screen and short: no need to ask the server where the pointer is.
    if tx.skips_move(dx, dy, frozen.is_some()) {
        return None;
    }
    let (x, y) = match frozen {
        Some((x, y)) => {
            warp(x, y);
            (x, y)
        }
        None => pointer(),
    };
    // The cursor in logical units, like the motion (`delta`, already scaled).
    let (x, y) = map.logical_point((i32::from(x), i32::from(y)));
    // Far from every edge the engine has no use for a move.
    tx.wants_move(dx, dy, x, y, frozen.is_some())
        .then_some(Captured::Moved { dx, dy, x, y })
}

/// What a raw key edge asks for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyReport {
    /// Nothing: a key Overdesk has no code for, or one that only feeds the chord.
    Nothing,
    /// Send this to the engine.
    Event(Captured),
    /// The escape chord is complete: release the grabs, then tell the engine.
    Escape,
}

/// Checks the escape chord first so it also fires while grabbed. `forward` false feeds the chord
/// only and sends no `Key` event.
pub(super) fn key_report(chord: &mut EscapeChord, keycode: u32, pressed: bool, forward: bool) -> KeyReport {
    let Some(code) = keycode_to_code(keycode) else {
        return KeyReport::Nothing;
    };
    if chord.key(code, pressed) {
        KeyReport::Escape
    } else if forward {
        KeyReport::Event(Captured::Key { code, pressed })
    } else {
        KeyReport::Nothing
    }
}

#[cfg(test)]
mod tests;
