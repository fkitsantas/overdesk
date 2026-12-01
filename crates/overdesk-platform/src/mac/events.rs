// SPDX-License-Identifier: AGPL-3.0-only
//! Pure Quartz event semantics: what makes injected input indistinguishable from real
//! Apple hardware. Constants come from CGEventTypes.h and IOLLEvent.h.

use overdesk_proto::{Button, Gesture, PAGE_APPLE_TOP_CASE, Phase};

use super::keymap::vk_to_code;
use crate::input::CAPS_CODE;

// Generic CGEventFlags.
/// `kCGEventFlagMaskAlphaShift`: Caps Lock state, owned by the system, never by us.
#[cfg(target_os = "macos")]
pub(crate) const FLAG_CAPS: u64 = 0x0001_0000;
/// `kCGEventFlagMaskShift`: set while either Shift key is down.
pub(crate) const FLAG_SHIFT: u64 = 0x0002_0000;
/// `kCGEventFlagMaskControl`: set while either Control key is down.
pub(crate) const FLAG_CONTROL: u64 = 0x0004_0000;
/// `kCGEventFlagMaskAlternate`: set while either Option key is down.
pub(crate) const FLAG_OPTION: u64 = 0x0008_0000;
/// `kCGEventFlagMaskCommand`: set while either Command key is down.
pub(crate) const FLAG_COMMAND: u64 = 0x0010_0000;
/// `kCGEventFlagMaskSecondaryFn`: set while the Fn/Globe key is down.
const FLAG_FN: u64 = 0x0080_0000;
// Device-dependent bits (NX_DEVICE*KEYMASK): tell left from right.
/// `NX_DEVICELCTLKEYMASK`: the left Control key is down.
const DEV_LCTL: u64 = 0x0001;
/// `NX_DEVICELSHIFTKEYMASK`: the left Shift key is down.
const DEV_LSHIFT: u64 = 0x0002;
/// `NX_DEVICERSHIFTKEYMASK`: the right Shift key is down.
const DEV_RSHIFT: u64 = 0x0004;
/// `NX_DEVICELCMDKEYMASK`: the left Command key is down.
const DEV_LCMD: u64 = 0x0008;
/// `NX_DEVICERCMDKEYMASK`: the right Command key is down.
const DEV_RCMD: u64 = 0x0010;
/// `NX_DEVICELALTKEYMASK`: the left Option key is down.
const DEV_LALT: u64 = 0x0020;
/// `NX_DEVICERALTKEYMASK`: the right Option key is down.
pub(crate) const DEV_RALT: u64 = 0x0040;
/// `NX_DEVICERCTLKEYMASK`: the right Control key is down.
const DEV_RCTL: u64 = 0x2000;

/// Overdesk code of the Fn/Globe key: usage 0x03 on Apple's vendor "top case" page.
const CODE_FN: u32 = PAGE_APPLE_TOP_CASE | 0x03;

/// `(overdesk code, bits that mean "this exact key is down", generic flag)`.
const MODIFIERS: &[(u32, u64, u64)] = &[
    (0xE0, DEV_LCTL, FLAG_CONTROL),
    (0xE1, DEV_LSHIFT, FLAG_SHIFT),
    (0xE2, DEV_LALT, FLAG_OPTION),
    (0xE3, DEV_LCMD, FLAG_COMMAND),
    (0xE4, DEV_RCTL, FLAG_CONTROL),
    (0xE5, DEV_RSHIFT, FLAG_SHIFT),
    (0xE6, DEV_RALT, FLAG_OPTION),
    (0xE7, DEV_RCMD, FLAG_COMMAND),
    // Fn has no side bit; its generic flag is the key state.
    (CODE_FN, FLAG_FN, FLAG_FN),
];

thread_local! {
    /// Modifiers pressed by an event that carried only the generic flag, on the tap thread.
    static GENERIC_DOWN: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Forgets which modifiers a generic-flag-only event pressed on this thread (the tap lost events).
pub fn forget_generic_downs() {
    GENERIC_DOWN.with(|d| d.borrow_mut().clear());
}

/// A modifier transition decoded from a `kCGEventFlagsChanged` event.
#[derive(Debug, PartialEq, Eq)]
pub enum ModChange {
    /// The modifier with this Overdesk code went down.
    Press(u32),
    /// The modifier with this Overdesk code came up.
    Release(u32),
    /// Caps Lock reports lock state, not key state; forward as press + release.
    Toggle(u32),
}

/// Decodes which modifier changed. macOS never sends key down/up for modifiers,
/// only `flagsChanged` with the key's `kVK` and the new flag word.
pub fn modifier_change(vk: u16, flags: u64) -> Option<ModChange> {
    let code = vk_to_code(vk)?;
    // Caps Lock's flag bit is the lock state, so it cannot say whether the key went
    // down or up; every flagsChanged for it is treated as one full tap.
    if code == CAPS_CODE {
        return Some(ModChange::Toggle(code));
    }
    // The device-dependent (side) bit decides: the generic flag stays set while the other
    // side's key is still held. Events that carry only the generic flag (some synthetic
    // sources) have no side bit at all: the generic flag alone then means down, except that a
    // key already down through this path is released (both Shifts held, one let go).
    let &(_, down_bit, generic) = MODIFIERS.iter().find(|m| m.0 == code)?;
    let sides = MODIFIERS.iter().filter(|m| m.2 == generic).fold(0, |a, m| a | m.1);
    let generic_only = flags & down_bit == 0 && flags & generic != 0 && flags & sides == 0;
    let was_down = GENERIC_DOWN.with(|d| {
        let mut d = d.borrow_mut();
        let was = d.contains(&code);
        d.retain(|c| *c != code);
        if generic_only && !was {
            d.push(code);
        }
        was
    });
    Some(if flags & down_bit != 0 || (generic_only && !was_down) {
        ModChange::Press(code)
    } else {
        ModChange::Release(code)
    })
}

/// Flag word an injected event must carry while `held` codes are down;
/// without it, Cmd+C typed from another computer arrives as a bare "c".
pub fn flags_for(held: &[u32]) -> u64 {
    MODIFIERS
        .iter()
        .filter(|m| held.contains(&m.0))
        .fold(0, |f, m| f | m.1 | m.2)
}

/// `kCGScrollWheelEventScrollPhase` + `kCGScrollWheelEventMomentumPhase` -> `Phase`.
pub fn phase_from_cg(scroll: i64, momentum: i64) -> Phase {
    match (scroll, momentum) {
        (_, 1) => Phase::MomentumBegan,
        (_, 2) => Phase::Momentum,
        (_, 3) => Phase::MomentumEnded,
        (1, _) => Phase::Began,
        (2, _) => Phase::Changed,
        (4, _) => Phase::Ended,
        (8, _) => Phase::Cancelled,
        (128, _) => Phase::MayBegin,
        _ => Phase::None,
    }
}

/// Inverse of [`phase_from_cg`].
pub fn phase_to_cg(p: Phase) -> (i64, i64) {
    match p {
        Phase::None => (0, 0),
        Phase::Began => (1, 0),
        Phase::Changed => (2, 0),
        Phase::Ended => (4, 0),
        Phase::Cancelled => (8, 0),
        Phase::MayBegin => (128, 0),
        Phase::MomentumBegan => (0, 1),
        Phase::Momentum => (0, 2),
        Phase::MomentumEnded => (0, 3),
    }
}

/// Event type for an injected pointer move. macOS apps only see drags
/// (text selection, window moves) when the move is typed as a drag.
#[derive(Debug, PartialEq, Eq)]
pub enum MoveKind {
    /// `kCGEventMouseMoved`: no button is held.
    Moved,
    /// `kCGEventLeftMouseDragged`: the left button is held.
    LeftDragged,
    /// `kCGEventRightMouseDragged`: the right button is held, but not the left.
    RightDragged,
    /// `kCGEventOtherMouseDragged`: only middle, back or forward buttons are held.
    OtherDragged,
}

/// Picks the Quartz move type for an injected pointer move from the buttons currently
/// held by the injector. The left button wins over the right, and the right over any
/// other, matching how macOS types real drags with several buttons down.
pub fn move_kind(held: &[Button]) -> MoveKind {
    if held.contains(&Button::Left) {
        MoveKind::LeftDragged
    } else if held.contains(&Button::Right) {
        MoveKind::RightDragged
    } else if held.is_empty() {
        MoveKind::Moved
    } else {
        MoveKind::OtherDragged
    }
}

/// Max distance in points between clicks of one multi-click, like real hardware.
const CLICK_SLOP: i32 = 4;

/// Computes `kCGMouseEventClickState`. Injected clicks without it never
/// double-click: Finder will not open files and text will not select words.
#[derive(Debug, Default)]
pub struct ClickCounter {
    /// The previous press as `(button, time in ms, x, y, click count)`, or `None`
    /// before the first press.
    last: Option<(Button, u64, i32, i32, i64)>,
}

impl ClickCounter {
    /// Records a press at `t_ms`; returns its click count (1 = single, 2 = double, ...).
    ///
    /// A press continues the previous multi-click when it is the same button, comes
    /// within `interval_ms` of the previous press and lands within `CLICK_SLOP` points
    /// of it on both axes; otherwise the count restarts at 1. Positions are in global
    /// display points.
    pub fn press(&mut self, button: Button, t_ms: u64, x: i32, y: i32, interval_ms: u64) -> i64 {
        let count = match self.last {
            Some((b, t, lx, ly, n))
                if b == button
                    && t_ms.saturating_sub(t) <= interval_ms
                    && (x - lx).abs() <= CLICK_SLOP
                    && (y - ly).abs() <= CLICK_SLOP =>
            {
                n + 1
            }
            _ => 1,
        };
        self.last = Some((button, t_ms, x, y, count));
        count
    }
}

/// `kCGEventGestureHIDType` (field 110) of a Dock swipe (`kIOHIDEventTypeDockSwipe`).
pub const HID_DOCK_SWIPE: i64 = 23;
/// `kCGEventGestureSwipeMotion` (field 123) of a sideways Dock swipe (between Spaces or pages).
const MOTION_HORIZONTAL: i64 = 1;
/// `kCGGesturePhaseBegan` (field 132; CGEventTypes.h `CGGesturePhase`).
const PHASE_BEGAN: i64 = 1;
/// `kCGGesturePhaseEnded`.
const PHASE_ENDED: i64 = 4;
/// `kCGGesturePhaseCancelled`.
const PHASE_CANCELLED: i64 = 8;
/// Swipe progress (field 124, about 1.0 for a full swipe) at which a swipe commits instead of springing back.
const COMMIT_PROGRESS: f64 = 0.1;

/// The raw fields of one Dock swipe event, as the tap reads them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockSample {
    /// `kCGEventGestureSwipeMotion` (field 123): 1 sideways, 2 vertical, 3 pinch.
    pub motion: i64,
    /// `kCGEventGesturePhase` (field 132).
    pub phase: i64,
    /// `kCGEventGestureSwipeProgress` (field 124), signed, accumulated since the swipe began.
    pub progress: f64,
}

/// Turns the many events of one Dock swipe into one [`Gesture`], on the swipe's end.
#[derive(Debug, Default)]
pub struct DockSwipe {
    /// The latest non-zero progress of the swipe in flight; `None` outside one.
    progress: Option<f64>,
    /// The latest non-zero motion of the swipe in flight: the first event of a swipe can carry
    /// motion 0 before the direction is known.
    motion: i64,
}

impl DockSwipe {
    /// Forgets a swipe in flight (the tap was off and may have missed its end).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds one event; returns the gesture when a sideways swipe ends past a tenth of a full swipe.
    pub fn feed(&mut self, s: DockSample) -> Option<Gesture> {
        match s.phase {
            PHASE_BEGAN => {
                self.progress = Some(0.0);
                self.motion = s.motion;
            }
            PHASE_CANCELLED => self.reset(),
            PHASE_ENDED => {
                let last = self.progress.take()?;
                let motion = if s.motion != 0 { s.motion } else { self.motion };
                self.motion = 0;
                // shortcut: vertical (Mission Control) and pinch swipes are not forwarded yet
                if motion != MOTION_HORIZONTAL {
                    return None;
                }
                let p = if s.progress == 0.0 { last } else { s.progress };
                // shortcut: positive progress is taken as "the Space on the right" (fingers moved
                // left, natural scrolling), after the open ISS project; macOS 27 and a Magic Mouse
                // are unverified, so flip here if the hand test shows it reversed.
                return (p.abs() >= COMMIT_PROGRESS).then_some(Gesture::TwoFingerSwipe { right: p < 0.0 });
            }
            _ => {
                if s.motion != 0 {
                    self.motion = s.motion;
                }
                if let (Some(last), true) = (self.progress.as_mut(), s.progress != 0.0) {
                    *last = s.progress;
                }
            }
        }
        None
    }
}

/// Which Apple pointing devices a HID device is: `(Magic Mouse, trackpad)`. Ids are from the Linux
/// kernel's `hid-ids.h` (Magic Mouse 0x030d, 0x0269, 0x0323; Magic Trackpad 0x030e, 0x0265,
/// 0x0324) under Apple's USB (0x05ac) and Bluetooth (0x004c) vendor ids; a built-in trackpad is
/// the "Apple Internal Keyboard / Trackpad" product.
pub fn pointing_kind(vendor: i64, product: i64, name: &str) -> (bool, bool) {
    let apple = matches!(vendor, 0x05ac | 0x004c);
    let mouse = apple && matches!(product, 0x030d | 0x0269 | 0x0323);
    let pad = (apple && matches!(product, 0x030e | 0x0265 | 0x0324)) || name == "Apple Internal Keyboard / Trackpad";
    (mouse, pad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Held, LocalDowns};

    const VK_LCMD: u16 = 0x37;
    const VK_RCMD: u16 = 0x36;
    const VK_LSHIFT: u16 = 0x38;
    const VK_RSHIFT: u16 = 0x3C;
    const VK_CAPS: u16 = 0x39;
    const VK_FN: u16 = 0x3F;

    #[test]
    fn left_command_press_and_release() {
        assert_eq!(
            modifier_change(VK_LCMD, FLAG_COMMAND | DEV_LCMD),
            Some(ModChange::Press(0xE3))
        );
        assert_eq!(modifier_change(VK_LCMD, 0), Some(ModChange::Release(0xE3)));
    }

    #[test]
    fn releasing_left_command_while_right_held_is_a_release() {
        // Generic Command flag stays set because right Command is still down.
        assert_eq!(
            modifier_change(VK_LCMD, FLAG_COMMAND | DEV_RCMD),
            Some(ModChange::Release(0xE3))
        );
        assert_eq!(
            modifier_change(VK_RCMD, FLAG_COMMAND | DEV_RCMD),
            Some(ModChange::Press(0xE7))
        );
    }

    #[test]
    fn fn_globe_and_caps_lock() {
        let fn_code = overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03;
        assert_eq!(modifier_change(VK_FN, FLAG_FN), Some(ModChange::Press(fn_code)));
        assert_eq!(modifier_change(VK_FN, 0), Some(ModChange::Release(fn_code)));
        assert_eq!(modifier_change(VK_CAPS, 0), Some(ModChange::Toggle(0x39)));
    }

    #[test]
    fn non_modifier_key_is_not_a_mod_change() {
        assert_eq!(modifier_change(0x00, FLAG_SHIFT | DEV_LSHIFT), None);
        let _ = VK_LSHIFT;
    }

    #[test]
    fn flags_carry_generic_and_side_bits() {
        assert_eq!(flags_for(&[]), 0);
        assert_eq!(flags_for(&[0xE3, 0x06]), FLAG_COMMAND | DEV_LCMD);
        assert_eq!(flags_for(&[0xE1, 0xE5]), FLAG_SHIFT | DEV_LSHIFT | DEV_RSHIFT);
        assert_eq!(
            flags_for(&[0xE4, 0xE6]),
            FLAG_CONTROL | DEV_RCTL | FLAG_OPTION | DEV_RALT
        );
        assert_eq!(flags_for(&[overdesk_proto::PAGE_APPLE_TOP_CASE | 0x03]), FLAG_FN);
    }

    #[test]
    fn scroll_phases_round_trip() {
        use Phase::*;
        for p in [
            None,
            Began,
            Changed,
            Ended,
            Cancelled,
            MayBegin,
            MomentumBegan,
            Momentum,
            MomentumEnded,
        ] {
            let (s, m) = phase_to_cg(p);
            assert_eq!(phase_from_cg(s, m), p, "{p:?}");
        }
        assert_eq!(phase_to_cg(Began), (1, 0));
        assert_eq!(phase_to_cg(MayBegin), (128, 0));
        assert_eq!(phase_to_cg(Momentum), (0, 2));
        assert_eq!(phase_from_cg(77, 0), None);
    }

    #[test]
    fn moves_with_buttons_held_are_drags() {
        assert_eq!(move_kind(&[]), MoveKind::Moved);
        assert_eq!(move_kind(&[Button::Right, Button::Left]), MoveKind::LeftDragged);
        assert_eq!(move_kind(&[Button::Right]), MoveKind::RightDragged);
        assert_eq!(move_kind(&[Button::Middle]), MoveKind::OtherDragged);
    }

    #[test]
    fn double_and_triple_click() {
        let mut c = ClickCounter::default();
        assert_eq!(c.press(Button::Left, 1000, 10, 10, 500), 1);
        assert_eq!(c.press(Button::Left, 1300, 12, 9, 500), 2);
        assert_eq!(c.press(Button::Left, 1700, 12, 9, 500), 3);
    }

    #[test]
    fn slow_far_or_other_button_resets_count() {
        let mut c = ClickCounter::default();
        c.press(Button::Left, 0, 0, 0, 500);
        assert_eq!(c.press(Button::Left, 501, 0, 0, 500), 1, "too slow");
        assert_eq!(c.press(Button::Left, 600, CLICK_SLOP + 1, 0, 500), 1, "too far");
        assert_eq!(c.press(Button::Right, 700, CLICK_SLOP + 1, 0, 500), 1, "other button");
    }

    #[test]
    fn release_of_locally_pressed_key_passes_while_swallowing() {
        let mut l = LocalDowns::default();
        assert!(l.deliver_locally(Held::Key(0xE3), true, false));
        assert!(
            l.deliver_locally(Held::Key(0xE3), false, true),
            "Cmd would stick on the Mac"
        );
    }

    #[test]
    fn input_while_swallowing_stays_off_this_mac() {
        let mut l = LocalDowns::default();
        assert!(!l.deliver_locally(Held::Button(Button::Left), true, true));
        assert!(!l.deliver_locally(Held::Button(Button::Left), false, true));
    }

    #[test]
    fn local_input_flows_when_not_swallowing() {
        let mut l = LocalDowns::default();
        // Release of a key pressed before capture started.
        assert!(l.deliver_locally(Held::Key(0x04), false, false));
        assert!(l.deliver_locally(Held::Key(0x04), true, false));
        assert!(l.deliver_locally(Held::Key(0x04), false, false));
        // Already released: a later release while swallowing is not local.
        assert!(!l.deliver_locally(Held::Key(0x04), false, true));
    }
    /// A recorded-style sideways swipe: began, a few changes, ended.
    fn swipe(steps: &[(i64, f64)]) -> Vec<Option<Gesture>> {
        let mut d = DockSwipe::default();
        steps
            .iter()
            .map(|&(phase, progress)| {
                d.feed(DockSample {
                    motion: 1,
                    phase,
                    progress,
                })
            })
            .collect()
    }

    #[test]
    fn a_committed_sideways_swipe_fires_once_at_its_end() {
        let out = swipe(&[(1, 0.0), (2, 0.04), (2, 0.31), (4, 0.31)]);
        assert_eq!(&out[..3], [None, None, None]);
        assert_eq!(out[3], Some(Gesture::TwoFingerSwipe { right: false }));
        let out = swipe(&[(1, 0.0), (2, -0.2), (4, 0.0)]);
        assert_eq!(
            out[2],
            Some(Gesture::TwoFingerSwipe { right: true }),
            "end without progress uses the last"
        );
    }

    #[test]
    fn a_short_cancelled_or_unbegun_swipe_fires_nothing() {
        assert_eq!(swipe(&[(1, 0.0), (2, 0.05), (4, 0.05)])[2], None);
        assert_eq!(swipe(&[(1, 0.0), (2, 0.5), (8, 0.5), (4, 0.5)]), vec![None; 4]);
        assert_eq!(swipe(&[(4, 0.9)]), vec![None], "an end with no begin (tap was off)");
    }

    #[test]
    fn vertical_and_pinch_swipes_are_ignored_and_reset_forgets() {
        let mut d = DockSwipe::default();
        for motion in [2, 3] {
            for phase in [1, 2, 4] {
                assert_eq!(
                    d.feed(DockSample {
                        motion,
                        phase,
                        progress: 0.9
                    }),
                    None
                );
            }
        }
        d.feed(DockSample {
            motion: 1,
            phase: 1,
            progress: 0.0,
        });
        d.reset();
        assert_eq!(
            d.feed(DockSample {
                motion: 1,
                phase: 4,
                progress: 0.9
            }),
            None
        );
    }

    #[test]
    fn a_swipe_whose_first_event_has_no_motion_still_fires() {
        let mut d = DockSwipe::default();
        let mut feed = |motion, phase, progress| {
            d.feed(DockSample {
                motion,
                phase,
                progress,
            })
        };
        assert_eq!(feed(0, 1, 0.0), None);
        assert_eq!(feed(1, 2, 0.3), None);
        assert_eq!(feed(0, 4, 0.3), Some(Gesture::TwoFingerSwipe { right: false }));
    }

    #[test]
    fn a_generic_flag_alone_means_the_modifier_is_down() {
        assert_eq!(modifier_change(VK_LCMD, FLAG_COMMAND), Some(ModChange::Press(0xE3)));
        assert_eq!(modifier_change(VK_LSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE1)));
        assert_eq!(modifier_change(VK_LCMD, FLAG_SHIFT), Some(ModChange::Release(0xE3)));
    }

    #[test]
    fn a_side_bit_less_source_with_both_shifts_down_releases_each() {
        let m = |vk, f| modifier_change(vk, f);
        assert_eq!(m(VK_LSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE1)));
        assert_eq!(m(VK_RSHIFT, FLAG_SHIFT), Some(ModChange::Press(0xE5)));
        assert_eq!(
            m(VK_LSHIFT, FLAG_SHIFT),
            Some(ModChange::Release(0xE1)),
            "right still holds the flag"
        );
        assert_eq!(m(VK_RSHIFT, 0), Some(ModChange::Release(0xE5)));
        assert_eq!(
            m(VK_LSHIFT, FLAG_SHIFT),
            Some(ModChange::Press(0xE1)),
            "tracking was cleared"
        );
    }

    #[test]
    fn apple_pointing_devices_are_told_by_id_and_name() {
        assert_eq!(pointing_kind(0x004c, 0x0269, "Magic Mouse"), (true, false));
        assert_eq!(pointing_kind(0x05ac, 0x0324, ""), (false, true));
        assert_eq!(pointing_kind(0, 0, "Apple Internal Keyboard / Trackpad"), (false, true));
        assert_eq!(
            pointing_kind(0x046d, 0x0269, "Other"),
            (false, false),
            "not Apple's vendor id"
        );
        assert_eq!(pointing_kind(0x05ac, 0x0267, "Magic Keyboard"), (false, false));
    }
}
