// SPDX-License-Identifier: AGPL-3.0-only
//! Posting input as if from Apple hardware: pointer, buttons, keys, scroll and gestures.

use std::time::Instant;

use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType, CGMouseButton,
    CGScrollEventUnit,
};
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

use super::display::{desktop_bounds, displays};
use super::{INJECTED_TAG, MacError, permissions};
use crate::input::{Notches, Pressed, Rect, cap_scroll, clamp_to_zones, cursor_after, tracked_injector};
use crate::mac::events::{ClickCounter, FLAG_CAPS, MoveKind, flags_for, key_flags, move_kind, phase_to_cg};
use crate::mac::keymap::code_to_vk;
use crate::typing::{typed, utf16_chunks};

/// Most UTF-16 units one keyboard event may carry.
const UNICODE_UNITS: usize = 20;

/// Fallback double-click interval when the system value is unreadable.
const DEFAULT_DOUBLE_CLICK_MS: u64 = 500;

/// The user's double-click interval in ms (System Settings › Mouse).
fn double_click_ms() -> u64 {
    interval_ms(NSEvent::doubleClickInterval())
}

/// A double-click interval of `seconds` in ms; the default for one that is not a positive number.
fn interval_ms(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1000.0) as u64
    } else {
        DEFAULT_DOUBLE_CLICK_MS
    }
}

/// Quartz button number: 0 left, 1 right, 2 middle, 3 back, 4 forward.
fn button_number(b: Button) -> i64 {
    match b {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::Back => 3,
        Button::Forward => 4,
    }
}

/// Builds a synthetic trackpad gesture event.
///
/// PRIVATE, UNDOCUMENTED API (like the CGS calls in `tap/thread.rs`): macOS has no public way to post
/// a pinch or rotate, so this writes the event type (`kCGSEventGesture`, 29) and the
/// gesture fields that WindowServer itself uses. It rules out the Mac App Store and may
/// break in any future macOS release; the only effect then is that gestures do nothing.
/// The numbers come from Apple's open-source WebKit test SPI header
/// (Tools/TestRunnerShared/spi/CoreGraphicsTestSPI.h: `kCGSEventGesture` 29,
/// `kCGEventGestureHIDType` 110, `kCGEventGestureZoomValue` 113,
/// `kCGEventGestureRotationValue` 114, `kCGEventGesturePhase` 132), WebKitTestRunner's
/// use of HID type 8 (`kIOHIDEventTypeZoom`), IOKit's `IOHIDEventTypes.h` (rotation = 5) and
/// the public `CGGesturePhase` values in CoreGraphics' CGEventTypes.h; smart zoom is HID type 22
/// (`kIOHIDEventTypeZoomToggle`) in Mac Mouse Fix's TouchSimulator.
pub(super) fn private_gesture_event(
    source: &CGEventSource,
    gesture: Gesture,
    phase: Phase,
) -> Option<CFRetained<CGEvent>> {
    const GESTURE_TYPE: u32 = 29; // kCGSEventGesture
    const HID_TYPE: CGEventField = CGEventField(110);
    const ZOOM_VALUE: CGEventField = CGEventField(113);
    /// A peer's zoom is limited to about 64 times, so a hostile value cannot hand apps a wild magnification.
    const MAX_MAGNIFY: i32 = 64_000;
    const ROTATION_VALUE: CGEventField = CGEventField(114);
    /// Likewise a rotation step is limited to one full turn.
    const MAX_ROTATE: i32 = 360_000;
    const PHASE: CGEventField = CGEventField(132);
    let ev = CGEvent::new(Some(source))?;
    CGEvent::set_type(Some(&ev), CGEventType(GESTURE_TYPE));
    let (hid, value) = match gesture {
        Gesture::Magnify { milli } => (
            8,
            Some((ZOOM_VALUE, f64::from(milli.clamp(-MAX_MAGNIFY, MAX_MAGNIFY)) / 1000.0)),
        ),
        Gesture::Rotate { millideg } => (
            5,
            Some((
                ROTATION_VALUE,
                f64::from(millideg.clamp(-MAX_ROTATE, MAX_ROTATE)) / 1000.0,
            )),
        ),
        // kIOHIDEventTypeZoomToggle (22), as Mac Mouse Fix's TouchSimulator posts a smart zoom.
        Gesture::SmartZoom => (22, None),
        // shortcut: the neutral gestures have no event shape here; `chord_for` types the Mac's own shortcuts instead
        Gesture::TwoFingerDoubleTap | Gesture::TwoFingerSwipe { .. } => return None,
    };
    CGEvent::set_integer_value_field(Some(&ev), HID_TYPE, hid);
    if let Some((field, v)) = value {
        CGEvent::set_double_value_field(Some(&ev), field, v);
    }
    // Same bit values as the public CGGesturePhase scroll phases.
    CGEvent::set_integer_value_field(Some(&ev), PHASE, phase_to_cg(phase).0);
    Some(ev)
}

/// Posts `ev` at the HID level, where real hardware events enter. Tests swap in their own `deliver`
/// (see `tests`): they must never type or click on the machine that runs them.
#[cfg(not(test))]
fn deliver(ev: &CGEvent) {
    CGEvent::post(objc2_core_graphics::CGEventTapLocation::HIDEventTap, Some(ev));
}
#[cfg(test)]
use tests::deliver;

/// Where the system cursor is (global points); `None` if macOS does not say. Tests swap in their own,
/// as the person at the machine that runs them moves the real one.
#[cfg(not(test))]
fn system_cursor() -> Option<CGPoint> {
    // A fresh null event carries the current cursor location.
    CGEvent::new(None).map(|e| CGEvent::location(Some(&e)))
}
#[cfg(test)]
use tests::system_cursor;

/// Posts input that apps cannot tell apart from real Apple hardware.
pub struct Injector {
    /// `kCGEventSourceStateHIDSystemState` source, so posted events update the same
    /// global key and button state as real hardware.
    source: CFRetained<CGEventSource>,
    /// Overdesk codes this injector holds down, in press order; they decide the
    /// modifier flags of every posted event.
    keys: Pressed<u32>,
    /// Buttons this injector holds down; they make moves into drags.
    buttons: Pressed<Button>,
    /// Computes the multi-click count of each press.
    clicks: ClickCounter,
    /// Click count of the latest press, also stamped on its release as macOS expects.
    last_click_count: i64,
    /// Last position this injector moved the pointer to (global points), or the cursor when it was
    /// created. The user's own mouse moves the cursor too: see [`Injector::at`].
    pos: CGPoint,
    /// When this injector last moved the pointer.
    moved: Option<Instant>,
    /// A magnify gesture begun but not yet ended, and a rotate one: a pinch-twist has both open at
    /// once, and `release_all` ends each.
    open_gesture: [bool; 2],
    /// The end a scroll's touch phases still need, and its momentum phases: `release_all` posts each.
    open_scroll: [Option<Phase>; 2],
    /// Time origin for the click counter's millisecond timestamps.
    epoch: Instant,
    /// Double-click interval in ms, read once at creation.
    double_click_ms: u64,
    /// Sub-notch wheel remainders carried between scroll events.
    notches: Notches,
}

impl Injector {
    /// Creates an injector, starting from wherever the cursor is now. Fails without
    /// Accessibility permission, since posted events would be silently dropped.
    pub fn new() -> Result<Self, MacError> {
        Self::with_permission(permissions().1)
    }

    /// [`Self::new`] where `may_post` says whether Accessibility permission is granted.
    fn with_permission(may_post: bool) -> Result<Self, MacError> {
        if !may_post {
            return Err(MacError::NoPostPermission);
        }
        super::detect_keyboard_layout();
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok_or(MacError::SourceCreateFailed)?;
        Ok(Self::with_source(source))
    }

    /// An injector posting from `source`, starting from wherever the cursor is now.
    fn with_source(source: CFRetained<CGEventSource>) -> Self {
        Self {
            source,
            keys: Pressed::default(),
            buttons: Pressed::default(),
            clicks: ClickCounter::default(),
            last_click_count: 1,
            pos: system_cursor().unwrap_or(CGPoint { x: 0.0, y: 0.0 }),
            moved: None,
            open_gesture: [false; 2],
            open_scroll: [None; 2],
            epoch: Instant::now(),
            double_click_ms: double_click_ms(),
            notches: Notches::default(),
        }
    }

    /// Tags `ev` as ours, gives it the flags of the held modifiers and `own` (keeping the system's
    /// Caps Lock state) and posts it at the HID level, where real hardware events enter. Of the flags
    /// the event was made with only Caps Lock is kept: they also hold whatever the last events left down.
    fn post(&self, ev: &CGEvent, own: u64) {
        CGEvent::set_integer_value_field(Some(ev), CGEventField::EventSourceUserData, INJECTED_TAG);
        let caps = CGEvent::flags(Some(ev)).0 & FLAG_CAPS;
        CGEvent::set_flags(Some(ev), CGEventFlags(flags_for(self.keys.as_slice()) | own | caps));
        deliver(ev);
    }

    /// Moves the pointer to desktop-box coordinates (points, top-left origin).
    pub fn pointer(&mut self, x: f64, y: f64) {
        let Rect { x: ox, y: oy, w, h } = desktop_bounds();
        // The system cursor stops at the displays' edge, so the stored position must too, or
        // clicks and drags would be posted at a point the cursor can never be at. shortcut: the
        // bounding box, not each display's shape; refine for L-shaped layouts.
        let (x, y) = (x + f64::from(ox), y + f64::from(oy));
        let clamp = |v: f64, lo: i32, len: u32| v.clamp(f64::from(lo), f64::from(lo) + f64::from(len.max(1) - 1));
        let (x, y) = (clamp(x, ox, w), clamp(y, oy, h));
        let (dx, dy) = (x - self.pos.x, y - self.pos.y);
        (self.pos, self.moved) = (CGPoint { x, y }, Some(Instant::now()));
        let (ty, button) = match move_kind(self.buttons.as_slice()) {
            MoveKind::Moved => (CGEventType::MouseMoved, CGMouseButton::Left),
            MoveKind::LeftDragged => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            MoveKind::RightDragged => (CGEventType::RightMouseDragged, CGMouseButton::Right),
            MoveKind::OtherDragged => {
                let held = self
                    .buttons
                    .as_slice()
                    .iter()
                    .find(|b| !matches!(b, Button::Left | Button::Right));
                (
                    CGEventType::OtherMouseDragged,
                    CGMouseButton(held.map_or(2, |b| button_number(*b)) as u32),
                )
            }
        };
        if let Some(ev) = CGEvent::new_mouse_event(Some(&self.source), ty, self.pos, button) {
            // Games, 3D tools and some AppKit drags read relative deltas, not position.
            CGEvent::set_double_value_field(Some(&ev), CGEventField::MouseEventDeltaX, dx);
            CGEvent::set_double_value_field(Some(&ev), CGEventField::MouseEventDeltaY, dy);
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventButtonNumber, button.0 as i64);
            self.post(&ev, 0);
        }
    }

    /// Where the cursor is now (global points), see [`cursor_after`].
    fn at(&self) -> CGPoint {
        cursor_after(self.moved.map(|t| (self.pos, t)), Instant::now(), || {
            system_cursor().unwrap_or(self.pos)
        })
    }

    /// Moves the pointer by a step from where the cursor is, stopping at the displays' edges.
    pub fn pointer_by(&mut self, dx: f64, dy: f64) {
        // Also what `pointer` takes the event's deltas from, so apps that read those see this step.
        self.pos = self.at();
        let Rect { x: ox, y: oy, .. } = desktop_bounds();
        // Each display's shape and not only the box: steps into a gap would add up unseen, and the
        // cursor would stand still until as many came back.
        let (x, y) = clamp_to_zones(&displays(), (self.pos.x + dx, self.pos.y + dy));
        self.pointer(x - f64::from(ox), y - f64::from(oy));
    }

    /// Where the system cursor actually is now (desktop-box points).
    pub fn cursor() -> (f64, f64) {
        let p = system_cursor().unwrap_or(CGPoint { x: 0.0, y: 0.0 });
        let Rect { x: ox, y: oy, .. } = desktop_bounds();
        (p.x - f64::from(ox), p.y - f64::from(oy))
    }

    /// Ends the gestures and the scroll left open, if any. An end carries no movement: the last Changed
    /// value would apply a second time.
    fn end_gesture(&mut self) {
        let [magnify, rotate] = self.open_gesture;
        if magnify {
            self.gesture(Gesture::Magnify { milli: 0 }, Phase::Ended);
        }
        if rotate {
            self.gesture(Gesture::Rotate { millideg: 0 }, Phase::Ended);
        }
        for end in self.open_scroll.into_iter().flatten() {
            // In pixels: a wheel scroll of nothing is not posted.
            self.scroll(0, 0, ScrollUnit::Pixel, end);
        }
    }

    /// Presses or releases `button` at the current cursor position, with the
    /// click count and button number real hardware would report.
    pub fn button(&mut self, button: Button, pressed: bool) {
        // Not kept in `pos`: an app that holds the cursor in place (a game) would make the next
        // move's deltas jump.
        let at = self.at();
        let (ty, cg_button, number) = match (button, pressed) {
            (Button::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left, 0),
            (Button::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left, 0),
            (Button::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right, 1),
            (Button::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right, 1),
            (b, p) => {
                let n = button_number(b);
                let ty = if p {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                };
                (ty, CGMouseButton(n as u32), n)
            }
        };
        if pressed {
            let t_ms = self.epoch.elapsed().as_millis() as u64;
            self.last_click_count = self
                .clicks
                .press(button, t_ms, at.x as i32, at.y as i32, self.double_click_ms);
        }
        // Tracked only once the event exists, so a failed press is never "held" for release_all.
        if let Some(ev) = CGEvent::new_mouse_event(Some(&self.source), ty, at, cg_button) {
            self.buttons.set(button, pressed);
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventClickState, self.last_click_count);
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventButtonNumber, number);
            self.post(&ev, 0);
        }
    }

    /// Returns `false` for codes with no macOS key (media keys are not posted yet).
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        let Some(vk) = code_to_vk(code) else { return false };
        // A press of a key already down is a repeat, and apps expect it marked as one.
        // Update held state first: a modifier's own event carries its new flag state.
        let repeat = pressed && self.keys.contains(&code);
        match CGEvent::new_keyboard_event(Some(&self.source), vk, pressed) {
            Some(ev) => {
                self.keys.set(code, pressed);
                CGEvent::set_integer_value_field(Some(&ev), CGEventField::KeyboardEventAutorepeat, repeat as i64);
                self.post(&ev, key_flags(code));
                true
            }
            None => false,
        }
    }

    /// Types `text` (see `typing::typed`) as Unicode keyboard events, so the layout does not matter.
    /// Modifiers are left as they are. The text is never logged.
    pub fn text(&mut self, text: &str) {
        for chunk in utf16_chunks(typed(text), UNICODE_UNITS) {
            for pressed in [true, false] {
                let Some(ev) = CGEvent::new_keyboard_event(Some(&self.source), 0, pressed) else {
                    continue;
                };
                // SAFETY: `chunk` is a live slice of `chunk.len()` (at most 20) units,
                // and the call copies it.
                unsafe { CGEvent::keyboard_set_unicode_string(Some(&ev), chunk.len() as _, chunk.as_ptr()) };
                self.post(&ev, 0);
            }
        }
    }

    /// Posts a trackpad magnify, rotate or smart-zoom gesture event (see `private_gesture_event`),
    /// remembering an unfinished gesture so [`Self::release_all`] can end it.
    pub fn gesture(&mut self, gesture: Gesture, phase: Phase) {
        let open = matches!(phase, Phase::Began | Phase::Changed | Phase::MayBegin);
        match gesture {
            Gesture::Magnify { .. } => self.open_gesture[0] = open,
            Gesture::Rotate { .. } => self.open_gesture[1] = open,
            _ => {}
        }
        if let Some(ev) = private_gesture_event(&self.source, gesture, phase) {
            self.post(&ev, 0);
        }
    }

    /// Posts one scroll event with its gesture/momentum phase, so trackpad scrolling
    /// with inertia and rubber-banding looks native. Pixel deltas are marked continuous
    /// like trackpad input; notch deltas become line scrolls like a wheel mouse. An unfinished
    /// scroll is remembered so [`Self::release_all`] can end it.
    pub fn scroll(&mut self, dx: i32, dy: i32, unit: ScrollUnit, phase: Phase) {
        let (dx, dy) = cap_scroll(dx, dy, unit);
        let (cg_unit, dx, dy) = match unit {
            ScrollUnit::Pixel => (CGScrollEventUnit::Pixel, dx, dy),
            ScrollUnit::Notch120 => {
                let (nx, ny) = self.notches.feed(dx, dy, ScrollUnit::Notch120);
                (CGScrollEventUnit::Line, nx, ny)
            }
        };
        if cg_unit == CGScrollEventUnit::Line && (dx, dy) == (0, 0) {
            return;
        }
        // Two axes: axis 1 vertical, axis 2 horizontal with Quartz's positive-left sign.
        let Some(ev) = CGEvent::new_scroll_wheel_event2(Some(&self.source), cg_unit, 2, dy, -dx, 0) else {
            return;
        };
        let [touch, momentum] = &mut self.open_scroll;
        match phase {
            Phase::None => {}
            // Fingers that rest and never scroll are cancelled. A scroll that began must be ended
            // instead: WebKit lets a stretched page spring back on an end, not on a cancel.
            Phase::MayBegin => *touch = Some(Phase::Cancelled),
            Phase::Began | Phase::Changed => *touch = Some(Phase::Ended),
            Phase::Ended | Phase::Cancelled => *touch = None,
            Phase::MomentumBegan | Phase::Momentum => *momentum = Some(Phase::MomentumEnded),
            Phase::MomentumEnded => *momentum = None,
        }
        let (scroll_phase, momentum_phase) = phase_to_cg(phase);
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::ScrollWheelEventScrollPhase, scroll_phase);
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::ScrollWheelEventMomentumPhase, momentum_phase);
        if unit == ScrollUnit::Pixel {
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::ScrollWheelEventIsContinuous, 1);
        }
        self.post(&ev, 0);
    }
}

tracked_injector!(Injector, drop, pre = end_gesture);

#[cfg(test)]
mod tests;
