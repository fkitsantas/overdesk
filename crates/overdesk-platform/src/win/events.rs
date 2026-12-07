// SPDX-License-Identifier: AGPL-3.0-only
//! Pure Win32 input semantics.

/// Whether `scan` is a key Windows injects around the user's real ones: the Ctrl ahead of AltGr
/// (`0x21D`) and the Shift added or removed around numpad and navigation keys with Num Lock
/// on (`0x22A` left, `0x236` right). They carry a bit no physical keyboard sets, and are
/// artefacts, never keys the user pressed.
pub fn is_fake_modifier_scan(scan: u32) -> bool {
    matches!(scan, 0x21D | 0x22A | 0x236)
}

/// The button edges in a Raw Input mouse report's `usButtonFlags` (`RI_MOUSE_*_DOWN` and
/// `_UP`: the bit pairs `0x1`/`0x2` left, `0x4`/`0x8` right, `0x10`/`0x20` middle, `0x40`/`0x80`
/// button 4 (Back) and `0x100`/`0x200` button 5 (Forward)), as `(button, pressed)` in the order
/// of those bits. The wheel flags are not buttons and are left out.
pub fn raw_button_edges(flags: u16) -> impl Iterator<Item = (overdesk_proto::Button, bool)> {
    use overdesk_proto::Button::{Back, Forward, Left, Middle, Right};
    [Left, Right, Middle, Back, Forward]
        .into_iter()
        .enumerate()
        .flat_map(move |(i, b)| {
            [
                (b, flags >> (2 * i) & 1 != 0, true),
                (b, flags >> (2 * i + 1) & 1 != 0, false),
            ]
        })
        .filter_map(|(b, set, down)| set.then_some((b, down)))
}

/// `button` with left and right exchanged when `swapped` (Windows' "primary mouse button" setting is
/// on the right). Turns a physical button into the one it means, and back.
pub fn swap_buttons(button: overdesk_proto::Button, swapped: bool) -> overdesk_proto::Button {
    use overdesk_proto::Button::{Left, Right};
    match (swapped, button) {
        (true, Left) => Right,
        (true, Right) => Left,
        _ => button,
    }
}

/// The mouse buttons held now, by what they mean: `down` says whether a virtual key is
/// (`GetAsyncKeyState`, which reads the physical buttons), `swapped` is as in [`swap_buttons`].
pub fn held_buttons(down: impl Fn(i32) -> bool, swapped: bool) -> impl Iterator<Item = overdesk_proto::Button> {
    use overdesk_proto::Button::{Back, Forward, Left, Middle, Right};
    // VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1 and VK_XBUTTON2; 3 is Ctrl+Break.
    [(1, Left), (2, Right), (4, Middle), (5, Back), (6, Forward)]
        .into_iter()
        .filter(move |&(vk, _)| down(vk))
        .map(move |(_, button)| swap_buttons(button, swapped))
}

/// Whether a Raw Input mouse report with no device handle is the user's. Precision touchpads may
/// send those, but so does `SendInput`, and our own input taken for the user's would take control
/// back from the peer on every move and click. Ours is `tagged` and its moves are `absolute`, unlike a
/// touchpad's. Microsoft does not promise that the tag reaches Raw Input, so once we have `injected`
/// anything, an untagged report counts as the user's only if the tag has been seen to arrive (`tag_seen`).
pub fn is_touchpad_report(tagged: bool, absolute: bool, injected: bool, tag_seen: bool) -> bool {
    !tagged && !absolute && (!injected || tag_seen)
}

/// Follows the Caps Lock toggle from the keys that actually reached the OS, because the OS
/// cannot be asked from a thread without a message queue: `GetKeyState` there is a stale
/// snapshot. Seed it from a live read on the capture thread, then feed every Caps Lock edge.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CapsTracker {
    /// Whether Caps Lock is believed on.
    on: bool,
    /// Whether the key is currently down (auto-repeat must not toggle again).
    down: bool,
}

impl CapsTracker {
    /// A tracker that starts with Caps Lock `on`.
    pub fn new(on: bool) -> Self {
        Self { on, down: false }
    }

    /// Feeds one Caps Lock edge. `delivered` is whether it reached the OS (a swallowed press
    /// toggles nothing). Returns the belief after the edge.
    pub fn feed(&mut self, down: bool, delivered: bool) -> bool {
        if down && !self.down && delivered {
            self.on = !self.on;
        }
        self.down = down;
        self.on
    }
}

/// `MOUSEEVENTF_ABSOLUTE` coordinates: 0..=65535 across the virtual screen
/// (pair with `MOUSEEVENTF_VIRTUALDESK`); `x`/`y` are relative to its origin.
pub fn absolute(x: i32, y: i32, width: u32, height: u32) -> (i32, i32) {
    let scale = |v: i32, size: u32| {
        let size = i64::from(size.max(2));
        // Windows maps back with floor(norm * size / 65536), so round the other way.
        ((i64::from(v).clamp(0, size - 1) * 65536 + size - 1) / size).min(65535) as i32
    };
    (scale(x, width), scale(y, height))
}

/// Windows pointer-speed slider (1..=20, default 10) as a multiplier: 1/32, 1/16, 1/8,
/// then 2/8..8/8 for 4..10, then 1.25 up to 3.5 for 11..20 (Microsoft's documented table).
pub fn speed_factor(speed: i32) -> f64 {
    match speed.clamp(1, 20) {
        1 => 1.0 / 32.0,
        2 => 1.0 / 16.0,
        3 => 1.0 / 8.0,
        s @ 4..=10 => f64::from(s - 2) / 8.0,
        s => 1.0 + 0.25 * f64::from(s - 10),
    }
}

/// One `SmoothMouse*Curve` registry entry: the low DWORD of each 8-byte point, 16.16
/// fixed point.
pub fn fixed_16_16(raw: u32) -> f64 {
    f64::from(raw) / 65536.0
}

/// The user's pointer settings, applied to Raw Input deltas that bypass them.
#[derive(Debug, Clone, PartialEq)]
pub struct Ballistics {
    /// Slider multiplier from [`speed_factor`] times the DPI factor (96 / actual DPI).
    scale: f64,
    /// `(speed, output speed)` points of "Enhance pointer precision", in counts per ms;
    /// `None` when it is off or the curve could not be read.
    curve: Option<[(f64, f64); 5]>,
    /// Sub-pixel remainder carried to the next event, per axis.
    rest: (f64, f64),
}

impl Ballistics {
    /// Builds the model from `SPI_GETMOUSESPEED`, `SPI_GETMOUSE`'s acceleration flag, the
    /// DPI factor and (only used when `enhance`) the X and Y curve points as 16.16 DWORDs.
    pub fn new(speed: i32, enhance: bool, dpi_factor: f64, curve: Option<([u32; 5], [u32; 5])>) -> Self {
        let curve = curve
            .filter(|_| enhance)
            .map(|(xs, ys)| std::array::from_fn(|i| (fixed_16_16(xs[i]), fixed_16_16(ys[i]))));
        Self {
            scale: speed_factor(speed) * dpi_factor,
            curve,
            rest: (0.0, 0.0),
        }
    }

    /// Pointer gain at `v` counts per ms: piecewise-linear interpolation of the curve
    /// (extending the last segment past its end) divided by the speed, or 1 without a curve.
    fn gain(&self, v: f64) -> f64 {
        let Some(c) = &self.curve else { return 1.0 };
        if v <= 0.0 {
            return 1.0;
        }
        let i = (1..4).find(|&i| v < c[i].0).unwrap_or(4);
        let ((x0, y0), (x1, y1)) = (c[i - 1], c[i]);
        if x1 <= x0 {
            return 1.0;
        }
        (y0 + (v - x0) * (y1 - y0) / (x1 - x0)) / v
    }

    /// Converts one raw delta, `dt_ms` after the previous one, to cursor pixels.
    pub fn apply(&mut self, dx: i32, dy: i32, dt_ms: f64) -> (i32, i32) {
        let v = f64::from(dx).hypot(f64::from(dy)) / dt_ms.max(1.0);
        let k = self.gain(v) * self.scale;
        let axis = |d: i32, rest: f64| {
            let t = f64::from(d) * k + rest;
            (t.trunc(), t.fract())
        };
        let (ox, rx) = axis(dx, self.rest.0);
        let (oy, ry) = axis(dy, self.rest.1);
        self.rest = (rx, ry);
        (ox as i32, oy as i32)
    }
}

/// Whether a clipboard privacy marker present on the clipboard means "keep private".
/// `ExcludeClipboardContentFromMonitorProcessing` excludes by presence alone; the two
/// `Can...` formats carry a DWORD where 0 forbids history or cloud use and 1 allows it.
/// An unreadable value (`None`) counts as private.
pub fn marker_is_private(value_matters: bool, value: Option<u32>) -> bool {
    !value_matters || value.is_none_or(|v| v == 0)
}

/// How long Raw Input may run ahead of a low-level hook's last call before the hook counts as
/// removed. Normally the hook runs just before (or just after) the same device's raw report.
pub const HOOK_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether Windows has silently removed a low-level hook (it does so after a callback times
/// out): Raw Input kept arriving, from a physical device, more than [`HOOK_GRACE`] after the
/// hook last ran. `last_raw` is `None` until a report arrives. Leave `last_hook` at the
/// install time after a reinstall so a quiet device is not reinstalled again and again.
pub fn hook_is_dead(last_hook: std::time::Instant, last_raw: Option<std::time::Instant>) -> bool {
    last_raw.is_some_and(|raw| raw.saturating_duration_since(last_hook) > HOOK_GRACE)
}

#[cfg(test)]
mod tests;
