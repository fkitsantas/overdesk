// SPDX-License-Identifier: AGPL-3.0-only
//! The Quartz event tap: capture on its own run-loop thread, swallowing, and the escape chord.

mod thread;

pub use thread::Capture;

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_app_kit::{NSEvent, NSEventPhase, NSEventSubtype, NSEventType};
use objc2_core_foundation::{CFMachPort, CFRetained};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventSource, CGEventSourceStateID, CGEventTapProxy, CGEventType, CGMouseButton,
};
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

use super::display::map;
use super::{Captured, INJECTED_TAG};
use crate::input::{
    CAPS_CODE, EscapeChord, Held, LocalDowns, Sink, Subpixel, UNITS_PER_NOTCH, Warning, passes_unforwarded,
};
use crate::mac::events::{
    DockSample, DockSwipe, HID_DOCK_SWIPE, ModChange, forget_generic_downs, modifier_change, phase_from_cg,
};
use crate::mac::keymap::vk_to_code;

/// State for the event tap callback, passed to Quartz as the tap's `userInfo` pointer.
/// Owned by the tap thread and only touched from its run loop, hence `Cell`/`RefCell`
/// rather than locks.
struct TapCtx {
    /// Where captured input goes; the receiving end belongs to the engine.
    tx: Sink,
    /// Set while focus is on another peer, so local input is consumed. Shared with
    /// [`Capture::set_swallow`].
    swallow: Arc<AtomicBool>,
    /// The tap's Mach port, so the callback can re-enable a tap macOS disabled. Set
    /// once, right after the tap is created.
    port: OnceCell<CFRetained<CFMachPort>>,
    /// Keeps local apps' press/release pairs balanced across swallow changes.
    local: RefCell<LocalDowns>,
    /// Carries fractional pointer motion between events.
    sub: RefCell<Subpixel>,
    /// Failsafe detector for the escape chord.
    chord: RefCell<EscapeChord>,
    /// The cursor, hidden while input is swallowed; shown again when the context drops.
    cursor: HiddenCursor,
    /// Folds a Dock swipe's events into one gesture.
    dock: RefCell<DockSwipe>,
    /// When Secure Event Input was last checked while swallowing.
    secure_checked: Cell<Instant>,
    /// When a tap-disabled warning was last logged, so a tap macOS keeps disabling logs once a second.
    disabled_logged: Cell<Option<Instant>>,
    /// Whether the tap is meant to be on (see [`tap_wanted`]), set before every enable or disable we
    /// make. Our own disable also makes macOS post a tap-disabled notice, which must not be answered.
    wanted: Cell<bool>,
    /// The notices owed by our own disables. macOS may deliver one after the tap was wanted again, and
    /// it must not be taken for a loss then; but a disable that gets no notice must not hide a real
    /// loss for good, so they all lapse [`OWED_FOR`] after the last disable.
    ours: Cell<Owed>,
    /// The last state asked of the tap, which the tests read since they cannot have a real tap.
    #[cfg(test)]
    asked: Cell<Option<bool>>,
    /// Logs the raw fields of gesture events (`OVERDESK_GESTURE_PROBE`), to confirm them on hardware.
    probe: bool,
}

/// How often the tap re-checks Secure Event Input while swallowing.
const SECURE_CHECK_EVERY: Duration = Duration::from_millis(250);

/// Ends a swallow that Secure Event Input makes unsafe: clears `swallow`, warns, and sends
/// [`Captured::Escape`] so the engine takes input back. Returns whether it did.
fn end_swallow_if_secure(tx: &Sink, swallow: &AtomicBool, secure: bool) -> bool {
    // Swallowing while Secure Event Input hides the keys from the tap would land them in the local field.
    if !(secure && tx.hand_back(swallow)) {
        return false;
    }
    tx.warnings().raise(Warning::SecureInputActive);
    true
}

/// While swallowing, the Mac's cursor is hidden: swallowed moves still move it, and no
/// public API stops that for a background process. macOS counts hide and show calls, so this
/// type keeps them balanced: it hides at most once and its `Drop` shows a hidden cursor.
#[derive(Default)]
struct HiddenCursor(Cell<bool>);

impl HiddenCursor {
    /// Hides (`true`) or shows (`false`) the cursor, if it is not in that state already.
    fn set(&self, hidden: bool) {
        if self.0.replace(hidden) != hidden {
            let display = objc2_core_graphics::CGMainDisplayID();
            let _ = if hidden {
                objc2_core_graphics::CGDisplayHideCursor(display)
            } else {
                objc2_core_graphics::CGDisplayShowCursor(display)
            };
        }
    }
}

impl Drop for HiddenCursor {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// The events the tap listens to, as a `CGEventMask` (bit n set: events of type n are delivered).
/// One tap serves keys, buttons and moves alike, and macOS cannot narrow a tap's mask while it
/// runs. While no session exists and nothing is swallowed the tap is disabled altogether (see
/// [`tap_wanted`]); while it runs, plain moves are filtered in [`translate`] before anything is sent.
const TAP_MASK: u64 = {
    const TYPES: [CGEventType; 20] = [
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::ScrollWheel,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
        // NSEventType rotate (18), magnify (30), smartMagnify (32): public AppKit
        // numbers, which Quartz uses as event types; the tap mask is just a bit per type.
        // Trackpad gestures may also arrive as the private gesture type 29 (kCGSEventGesture),
        // which AppKit decodes to the same magnify/rotate events.
        // shortcut: if a real pinch arrives as both 29 and 30, it is counted twice; drop one
        // type once a hand test shows which the tap receives.
        CGEventType(18),
        CGEventType(29),
        CGEventType(30),
        // 31 (kCGSEventFluidTouchGesture, NSEventTypeSwipe): navigation swipes, seen by
        // the probe and consumed with the rest while input is swallowed.
        CGEventType(31),
        CGEventType(32),
        // NSEventTypeSystemDefined (14): media, volume and brightness keys, consumed while
        // swallowing so this Mac does not react to them (not forwarded: no Overdesk code).
        CGEventType(14),
    ];
    let (mut m, mut i) = (0u64, 0);
    while i < TYPES.len() {
        m |= 1 << TYPES[i].0;
        i += 1;
    }
    m
};

/// The `CGEventTapCallBack` given to Quartz. Returns the event to let it through, or
/// null to consume it.
///
/// # Safety
///
/// Called only by Quartz on the tap thread, with `info` being the `TapCtx` pointer
/// passed to `CGEvent::tap_create` and `raw` valid for the duration of the call, except for the
/// tap-disabled types, which may carry no event at all: it is a raw pointer, not the `NonNull` of
/// [`CGEventTapCallBack`] (see the cast in `run_tap`), and only turned into a reference by `handle`
/// after those types are ruled out.
unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    ty: CGEventType,
    raw: *mut CGEvent,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `info` is the `TapCtx` pointer given to `tap_create`, alive for the tap's life.
    let ctx = unsafe { &*(info as *const TapCtx) };
    // A panic must never unwind into WindowServer code. The event then passes locally, so give
    // input back to this Mac and tell the engine, or swallowed keys would also land here.
    catch_unwind(AssertUnwindSafe(|| handle(ctx, ty, raw))).unwrap_or_else(|_| {
        // Guarded too: a second panic (sink, logger) must not unwind out of this frame either.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            ctx.tx.hand_back(&ctx.swallow);
            overdesk_proto::log::warn("macOS capture: the event tap callback panicked; input handed back");
        }));
        raw
    })
}

/// Whether the tap should be enabled: while input is swallowed or a session listens. Otherwise it
/// is off, so no key, button or move on this Mac runs the callback (idle cost, and nothing seen).
fn tap_wanted(swallowing: bool, idle: bool) -> bool {
    swallowing || !idle
}

impl TapCtx {
    /// Turns the tap on or off (once its port is set).
    fn ask(&self, on: bool) {
        #[cfg(test)]
        self.asked.set(Some(on));
        if let Some(port) = self.port.get() {
            CGEvent::tap_enable(port, on);
        }
    }

    /// Turns the tap on or off by choice (see [`tap_wanted`]). First `wanted` is set, as the notice for
    /// our own disable can arrive before `tap_enable` returns; a disable also owes one such notice.
    fn choose(&self, want: bool) {
        self.wanted.set(want);
        if !want {
            let o = self.ours.get();
            self.ours.set(Owed {
                count: o.count.saturating_add(1),
                last: Some(Instant::now()),
            });
        }
        self.ask(want);
    }
}

/// How long a disable notice is still taken for our own disable.
const OWED_FOR: Duration = Duration::from_secs(1);

/// The disable notices we still wait for: one per disable of ours (two can be in flight), and when
/// the last disable was made.
#[derive(Clone, Copy, Default)]
struct Owed {
    /// How many notices are owed.
    count: u32,
    /// When the last of our disables was made.
    last: Option<Instant>,
}

/// What [`handle`] does with an event type, given whether the tap is [`TapCtx::wanted`].
#[derive(Debug, PartialEq, Eq)]
enum Notice {
    /// An ordinary event.
    Event,
    /// A tap-disabled notice for a disable we made ourselves: nothing was lost, so nothing is undone.
    Ours,
    /// macOS disabled a tap we want on (too slow, or user input): turn it on and recover.
    Lost,
}

/// Sorts `ty` into a [`Notice`]. Both disable types are ours while the tap is not wanted: macOS posts
/// `kCGEventTapDisabledByUserInput` for our own `CGEventTapEnable(false)`, and answering it would
/// switch the idle tap straight back on. A notice owed in `ours` (as of `now`) is ours even when the
/// tap is wanted again by the time it comes; owed ones all lapse [`OWED_FOR`] after the last disable.
fn notice(ty: CGEventType, wanted: bool, ours: &Cell<Owed>, now: Instant) -> Notice {
    match ty {
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            let o = ours.take();
            if o.last.is_some_and(|at| now.saturating_duration_since(at) < OWED_FOR) && o.count > 0 {
                ours.set(Owed {
                    count: o.count - 1,
                    ..o
                });
                Notice::Ours
            } else if wanted {
                Notice::Lost
            } else {
                Notice::Ours
            }
        }
        _ => Notice::Event,
    }
}

/// The keys and buttons that `key_down` and `button_down` report held, as the local record wants
/// them. A modifier held while the tap was off must release locally even if swallowing has begun.
/// Caps Lock is a toggle the tap never records as held. Buttons 0 to 4 are left, right, and the
/// three "other" buttons.
fn held_now(key_down: impl Fn(u16) -> bool, button_down: impl Fn(u32) -> bool) -> Vec<Held> {
    let keys = (0u16..0x80)
        .filter(|&vk| key_down(vk))
        .filter_map(vk_to_code)
        .filter(|&code| code != CAPS_CODE)
        .map(Held::Key);
    let buttons = (0u32..5).filter(|&b| button_down(b)).filter_map(|b| match b {
        0 => Some(Button::Left),
        1 => Some(Button::Right),
        n => other_button(i64::from(n)),
    });
    keys.chain(buttons.map(Held::Button)).collect()
}

/// Records what is held down now (see [`held_now`]) in the local record and the escape chord, as
/// the tap that was off could not see it. Call right after enabling the tap, on the tap thread.
fn seed_held(ctx: &TapCtx) {
    let state = CGEventSourceStateID::CombinedSessionState;
    seed(
        ctx,
        held_now(
            |vk| CGEventSource::key_state(state, vk),
            |b| CGEventSource::button_state(state, CGMouseButton(b)),
        ),
    );
}

/// Records each of `held` in the local record and the escape chord (see [`seed_held`]).
fn seed(ctx: &TapCtx, held: Vec<Held>) {
    for held in held {
        ctx.local.borrow_mut().seed(held);
        if let Held::Key(code) = held {
            // Only to know the key is down; a chord completed by held keys is not acted on.
            let _ = ctx.chord.borrow_mut().key(code, true);
        }
    }
}

/// Whether `enabled` (what the last look found) is a fresh loss: true once when the tap goes from
/// enabled to disabled, not on every look while it stays so.
fn went_deaf(deaf: &mut bool, enabled: bool) -> bool {
    let fresh = !enabled && !*deaf;
    *deaf = !enabled;
    fresh
}

/// Forgets the chord, Dock swipe and modifier state the tap cannot have followed while it was off.
fn forget_missed(ctx: &TapCtx) {
    *ctx.chord.borrow_mut() = EscapeChord::default();
    ctx.local.borrow_mut().forget_swallowed();
    ctx.dock.borrow_mut().reset();
    forget_generic_downs();
}

/// Forgets what the tap could not have seen while it was off: key edges missed in that gap
/// would leave the escape chord wrong and its Esc swallowed. The "pressed locally" set is kept: a stale entry is
/// harmless, while clearing it could leave a local key stuck down. If input was being swallowed, the peer that has it cannot be trusted to hand it
/// back, so give it back now and tell the engine.
fn recover_after_disable(ctx: &TapCtx) {
    forget_missed(ctx);
    ctx.tx.hand_back(&ctx.swallow);
    // No event may arrive to do it, and a hidden cursor would stay hidden.
    ctx.cursor.set(false);
}

/// Whether the system-defined event `ev` is a media key (`NX_SUBTYPE_AUX_CONTROL_BUTTONS`, 8);
/// the other subtypes (power key, sleep) are left to the local system.
fn is_media_key(ev: &CGEvent) -> bool {
    objc2::rc::autoreleasepool(|_| {
        NSEvent::eventWithCGEvent(ev)
            .is_some_and(|ns| ns.r#type() == NSEventType::SystemDefined && ns.subtype() == NSEventSubtype(8))
    })
}

/// Body of [`tap_callback`]: re-enables a tap macOS disabled, skips our own injected
/// events, forwards the rest, checks the escape chord and decides whether `raw` reaches
/// local apps (returned as is) or is consumed (null).
fn handle(ctx: &TapCtx, ty: CGEventType, raw: *mut CGEvent) -> *mut CGEvent {
    match notice(ty, ctx.wanted.get(), &ctx.ours, Instant::now()) {
        Notice::Event => {}
        Notice::Ours => return raw,
        Notice::Lost => {
            if ctx
                .disabled_logged
                .get()
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
            {
                ctx.disabled_logged.set(Some(Instant::now()));
                overdesk_proto::log::warn(format!(
                    "macOS capture: the event tap was disabled by macOS (notice {:#x}) and re-enabled",
                    ty.0
                ));
            }
            ctx.ask(true);
            recover_after_disable(ctx);
            return raw;
        }
    }
    // SAFETY: for every other type Quartz hands us a valid event for the duration of the callback.
    let Some(ev) = (unsafe { raw.as_ref() }) else {
        return raw;
    };
    if CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData) == INJECTED_TAG {
        return raw;
    }
    if ctx.probe && matches!(ty.0, 18 | 29..=32) {
        probe_log(ty, ev);
    }
    let edge = translate(ty, ev, ctx);
    if ctx.swallow.load(Ordering::Relaxed) && ctx.secure_checked.get().elapsed() >= SECURE_CHECK_EVERY {
        ctx.secure_checked.set(Instant::now());
        end_swallow_if_secure(&ctx.tx, &ctx.swallow, thread::secure_input_enabled());
    }
    let swallowing = ctx.swallow.load(Ordering::Relaxed);
    // Reconciled here so every path that ends swallowing (engine, escape chord, dead
    // receiver) also shows the cursor again.
    ctx.cursor.set(swallowing);
    let deliver = match edge {
        Some((held, down)) => ctx.local.borrow_mut().deliver_locally(held, down, swallowing),
        None => {
            passes_unforwarded(matches!(ty, CGEventType::KeyUp | CGEventType::OtherMouseUp), swallowing)
                || (ty.0 == 14 && !is_media_key(ev))
        }
    };
    if !deliver && swallowing && is_dock_swipe(ty, ev) && field(ev, DOCK_PHASE) == 4 {
        // shortcut: on macOS 27 the Dock needs a swipe's end to close its gesture state (as the
        // open ISS project found), so the end passes with its motion zeroed; unverified, hand test.
        for f in [DOCK_PROGRESS, DOCK_VELOCITY_X, DOCK_VELOCITY_Y] {
            CGEvent::set_double_value_field(Some(ev), f, 0.0);
        }
        return raw;
    }
    if deliver { raw } else { null_mut() }
}

/// `kCGEventGestureHIDType`: what kind of gesture a type 29/30 event carries.
const DOCK_HID_TYPE: CGEventField = CGEventField(110);
/// `kCGEventGestureSwipeMotion`: 1 sideways, 2 vertical, 3 pinch.
const DOCK_MOTION: CGEventField = CGEventField(123);
/// `kCGEventGestureSwipeProgress`: signed swipe progress.
const DOCK_PROGRESS: CGEventField = CGEventField(124);
/// `kCGEventGestureSwipeVelocityX`.
const DOCK_VELOCITY_X: CGEventField = CGEventField(129);
/// `kCGEventGestureSwipeVelocityY`.
const DOCK_VELOCITY_Y: CGEventField = CGEventField(130);
/// `kCGEventGesturePhase`.
const DOCK_PHASE: CGEventField = CGEventField(132);
/// `kCGEventGestureSwipeValue`: the direction mask of a navigation swipe.
const SWIPE_VALUE: CGEventField = CGEventField(115);
/// The event's own CGS type (`kCGSEventTypeField`), which can differ from the tap's `type`.
const CGS_TYPE: CGEventField = CGEventField(55);

/// Whether `ev` is a Dock swipe (CGS type 30 is also the public magnify type, told apart by its HID type).
fn is_dock_swipe(ty: CGEventType, ev: &CGEvent) -> bool {
    ty.0 == 30 && field(ev, DOCK_HID_TYPE) == HID_DOCK_SWIPE
}

/// Logs what a gesture event carries, never anything the user typed (see `OVERDESK_GESTURE_PROBE`).
fn probe_log(ty: CGEventType, ev: &CGEvent) {
    let f = |x| CGEvent::double_value_field(Some(ev), x);
    overdesk_proto::log::info(format_args!(
        "gesture probe: type={} cgs={} hid={} motion={} phase={} progress={:.4} vx={:.2} vy={:.2} swipe={}",
        ty.0,
        field(ev, CGS_TYPE),
        field(ev, DOCK_HID_TYPE),
        field(ev, DOCK_MOTION),
        field(ev, DOCK_PHASE),
        f(DOCK_PROGRESS),
        f(DOCK_VELOCITY_X),
        f(DOCK_VELOCITY_Y),
        field(ev, SWIPE_VALUE),
    ));
}

/// Reads integer field `f` of `ev` (`CGEventGetIntegerValueField`).
fn field(ev: &CGEvent, f: CGEventField) -> i64 {
    CGEvent::integer_value_field(Some(ev), f)
}

/// Maps the `kCGMouseEventButtonNumber` of an "other" mouse event to a button.
/// Buttons above 4 have no Overdesk equivalent and are ignored.
fn other_button(n: i64) -> Option<Button> {
    match n {
        2 => Some(Button::Middle),
        3 => Some(Button::Back),
        4 => Some(Button::Forward),
        _ => None,
    }
}

/// Sends captured input to the channel and returns the press/release edge it
/// represents, if any. Sends never block (unbounded channel), keeping the tap well
/// under its timeout.
fn translate(ty: CGEventType, ev: &CGEvent, ctx: &TapCtx) -> Option<(Held, bool)> {
    let send = |c| {
        ctx.tx.send_or_unswallow(&ctx.swallow, c);
    };
    let button = |button, pressed| {
        send(Captured::Button { button, pressed });
        Some((Held::Button(button), pressed))
    };
    let key = |code, pressed| {
        if ctx.chord.borrow_mut().key(code, pressed) {
            // Failsafe: give input back to this Mac before anything else can go wrong. The Esc
            // that completes the chord is not forwarded: the peer never sees it. Always sent, even when
            // not swallowing: on a driven Mac it takes control back, and it clears a lost button release.
            ctx.swallow.store(false, Ordering::Relaxed);
            let _ = ctx.tx.send(Captured::Escape);
            // Nor does the Esc reach this Mac's apps.
            ctx.local.borrow_mut().swallow_until_release(Held::Key(code));
        } else {
            send(Captured::Key { code, pressed });
        }
        Some((Held::Key(code), pressed))
    };
    match ty {
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            // Points to pixels by the display the cursor is on, as the cursor itself moves there; the
            // double fields keep sub-point motion that the integer fields round away.
            let (map, at) = (map(), CGEvent::location(Some(ev)));
            let k = map.scale_at((at.x, at.y));
            let (dx, dy) = ctx.sub.borrow_mut().feed(
                CGEvent::double_value_field(Some(ev), CGEventField::MouseEventDeltaX) * k,
                CGEvent::double_value_field(Some(ev), CGEventField::MouseEventDeltaY) * k,
            );
            let swallowing = ctx.swallow.load(Ordering::Relaxed);
            if (dx, dy) != (0, 0) && !ctx.tx.skips_move(dx, dy, swallowing) {
                let (x, y) = map.desk_of((at.x, at.y));
                let (x, y) = (x as i32, y as i32);
                // Far from every edge the engine has no use for a move: skip the send.
                if ctx.tx.wants_move(dx, dy, x, y, swallowing) {
                    send(Captured::Moved { dx, dy, x, y });
                }
            }
            None
        }
        CGEventType::LeftMouseDown => button(Button::Left, true),
        CGEventType::LeftMouseUp => button(Button::Left, false),
        CGEventType::RightMouseDown => button(Button::Right, true),
        CGEventType::RightMouseUp => button(Button::Right, false),
        CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => {
            other_button(field(ev, CGEventField::MouseEventButtonNumber))
                .and_then(|b| button(b, ty == CGEventType::OtherMouseDown))
        }
        // Repeats are forwarded: an injected key-down does not auto-repeat on the
        // receiving OS, so the source keyboard's own repeat rate is what the user expects.
        CGEventType::KeyDown | CGEventType::KeyUp => vk_to_code(field(ev, CGEventField::KeyboardEventKeycode) as u16)
            .and_then(|code| key(code, ty == CGEventType::KeyDown)),
        CGEventType::FlagsChanged => {
            let vk = field(ev, CGEventField::KeyboardEventKeycode) as u16;
            match modifier_change(vk, CGEvent::flags(Some(ev)).0) {
                Some(ModChange::Press(code)) => key(code, true),
                Some(ModChange::Release(code)) => key(code, false),
                Some(ModChange::Toggle(code)) => {
                    send(Captured::Key { code, pressed: true });
                    send(Captured::Key { code, pressed: false });
                    None
                }
                None => None,
            }
        }
        // The open engine only uses scroll and gestures while driving, so Local mode skips the work.
        CGEventType::ScrollWheel if !ctx.swallow.load(Ordering::Relaxed) => None,
        CGEventType::ScrollWheel => {
            let phase = phase_from_cg(
                field(ev, CGEventField::ScrollWheelEventScrollPhase),
                field(ev, CGEventField::ScrollWheelEventMomentumPhase),
            );
            // Quartz axis 2 is positive leftwards; the wire uses positive = right.
            let (dx, dy, unit) = if field(ev, CGEventField::ScrollWheelEventIsContinuous) != 0 {
                (
                    -field(ev, CGEventField::ScrollWheelEventPointDeltaAxis2),
                    field(ev, CGEventField::ScrollWheelEventPointDeltaAxis1),
                    ScrollUnit::Pixel,
                )
            } else {
                (
                    -field(ev, CGEventField::ScrollWheelEventDeltaAxis2) * i64::from(UNITS_PER_NOTCH),
                    field(ev, CGEventField::ScrollWheelEventDeltaAxis1) * i64::from(UNITS_PER_NOTCH),
                    ScrollUnit::Notch120,
                )
            };
            send(Captured::Scroll {
                dx: dx as i32,
                dy: dy as i32,
                unit,
                phase,
            });
            None
        }
        // A Dock swipe shares type 30 with magnify; AppKit would decode it as a zero magnify.
        CGEventType(18 | 29 | 30 | 31 | 32) if !ctx.swallow.load(Ordering::Relaxed) => None,
        CGEventType(30) if is_dock_swipe(ty, ev) => {
            let progress = CGEvent::double_value_field(Some(ev), DOCK_PROGRESS);
            let sample = DockSample {
                motion: field(ev, DOCK_MOTION),
                phase: field(ev, DOCK_PHASE),
                progress,
            };
            if let Some(gesture) = ctx.dock.borrow_mut().feed(sample) {
                send(Captured::Gesture {
                    gesture,
                    phase: Phase::None,
                });
            }
            None
        }
        CGEventType(18) | CGEventType(29) | CGEventType(30) | CGEventType(31) | CGEventType(32) => {
            gesture(ev, |gesture, phase| send(Captured::Gesture { gesture, phase }));
            None
        }
        _ => None,
    }
}

/// Reads a trackpad gesture through the public AppKit accessors (`+[NSEvent
/// eventWithCGEvent:]`, `magnification`, `rotation`, `phase`) and hands it to `out`.
fn gesture(ev: &CGEvent, out: impl FnOnce(Gesture, Phase)) {
    // The tap thread has no autorelease pool of its own, so the NSEvent would pile up.
    objc2::rc::autoreleasepool(|_| gesture_in_pool(ev, out));
}

/// The body of [`gesture`], run inside its autorelease pool.
fn gesture_in_pool(ev: &CGEvent, out: impl FnOnce(Gesture, Phase)) {
    let Some(ns) = NSEvent::eventWithCGEvent(ev) else {
        return;
    };
    // `magnification` is a fraction (0.01 = 1%), `rotation` degrees, counter-clockwise positive.
    let g = match ns.r#type() {
        NSEventType::Magnify => Gesture::Magnify {
            milli: (ns.magnification() * 1000.0).round() as i32,
        },
        NSEventType::Rotate => Gesture::Rotate {
            millideg: (f64::from(ns.rotation()) * 1000.0).round() as i32,
        },
        NSEventType::SmartMagnify => Gesture::SmartZoom,
        _ => return,
    };
    let p = ns.phase();
    let phase = if p.contains(NSEventPhase::Began) {
        Phase::Began
    } else if p.contains(NSEventPhase::Ended) {
        Phase::Ended
    } else if p.contains(NSEventPhase::Cancelled) {
        Phase::Cancelled
    } else if p.contains(NSEventPhase::Changed) {
        Phase::Changed
    } else {
        Phase::None
    };
    out(g, phase);
}

#[cfg(test)]
mod tests;
