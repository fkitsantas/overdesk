// SPDX-License-Identifier: AGPL-3.0-only
//! The Quartz event tap: capture on its own run-loop thread, swallowing, and the escape chord.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2_app_kit::{NSEvent, NSEventPhase, NSEventSubtype, NSEventType};
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, CFString, CFType, kCFBooleanTrue, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapCallBack, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

use super::display::desktop_bounds;
use super::{Captured, INJECTED_TAG, MacError, permissions};
use crate::input::{
    EscapeChord, Held, LocalDowns, Rect, Sink, Subpixel, UNITS_PER_NOTCH, Warning, passes_unforwarded, to_local,
};
use crate::mac::events::{
    DockSample, DockSwipe, HID_DOCK_SWIPE, ModChange, forget_generic_downs, modifier_change, phase_from_cg,
};
use crate::mac::keymap::vk_to_code;

/// The callback's real signature: the event is a raw pointer, since it may be null for tap-disabled types.
type TapCallback = unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, *mut CGEvent, *mut c_void) -> *mut CGEvent;

/// The same, as [`CGEventTapCallBack`] declares it.
type TapCallbackC =
    unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, NonNull<CGEvent>, *mut c_void) -> *mut CGEvent;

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
    /// Logs the raw fields of gesture events (`OVERDESK_GESTURE_PROBE`), to confirm them on hardware.
    probe: bool,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Whether any app holds Secure Event Input (a password field, Terminal's Secure
    /// Keyboard Entry): while it does, key events never reach an event tap.
    fn IsSecureEventInputEnabled() -> u8;
}

/// How often the tap re-checks Secure Event Input while swallowing.
const SECURE_CHECK_EVERY: Duration = Duration::from_millis(250);

/// How long the tap thread sleeps while not swallowing; [`Capture::set_swallow`] wakes it sooner.
/// Rare wakes keep an idle app off the CPU; this bounds how long a lost stop or a silently
/// disabled tap goes unnoticed.
const IDLE_TICK: Duration = Duration::from_secs(5);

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

/// Whether Secure Event Input is on now.
fn secure_input_enabled() -> bool {
    // SAFETY: a plain query with no arguments and no preconditions; callable from any thread.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

unsafe extern "C" {
    /// The C library's symbol lookup; `RTLD_DEFAULT` searches everything already loaded.
    fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
}

/// `RTLD_DEFAULT` on macOS: search every image already loaded in the process.
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

/// `_CGSDefaultConnection`: this process's connection id to the WindowServer.
type CgsDefaultConnection = unsafe extern "C" fn() -> i32;
/// `CGSSetConnectionProperty`: sets a property on WindowServer connection `target` on
/// behalf of `cid`; returns a `CGError` (0 on success).
type CgsSetConnectionProperty = unsafe extern "C" fn(cid: i32, target: i32, key: &CFString, value: &CFType) -> i32;

/// Looks up a private SkyLight/CoreGraphics symbol by name; `None` if this macOS lacks it.
fn private_symbol(name: &std::ffi::CStr) -> Option<NonNull<c_void>> {
    // SAFETY: `name` is a valid NUL-terminated string and `RTLD_DEFAULT` a valid handle.
    NonNull::new(unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) })
}

/// Lets this background process hide the cursor. Called once per tap.
///
/// PRIVATE API: a background process cannot hide the cursor (or stop it moving) through any
/// public API; Deskflow, Barrier and Synergy rely on this property for the same reason. The
/// two functions are looked up at run time, not linked, so a macOS release that removes them
/// only leaves the cursor visible while on another device; it never stops the app starting.
fn allow_background_cursor_hiding() {
    let (Some(connection), Some(set)) = (
        private_symbol(c"_CGSDefaultConnection"),
        private_symbol(c"CGSSetConnectionProperty"),
    ) else {
        return;
    };
    // SAFETY: both symbols were just resolved by name from the system frameworks and have
    // exactly these C signatures (they are what Deskflow and Barrier call).
    let (connection, set) = unsafe {
        (
            std::mem::transmute::<*mut c_void, CgsDefaultConnection>(connection.as_ptr()),
            std::mem::transmute::<*mut c_void, CgsSetConnectionProperty>(set.as_ptr()),
        )
    };
    // SAFETY: plain C calls with a valid connection id and live CF objects.
    unsafe {
        let cid = connection();
        if let Some(t) = kCFBooleanTrue {
            set(cid, cid, &CFString::from_static_str("SetsCursorInBackground"), t);
        }
    }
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

/// The installed tap on the tap thread; dropping it (also on a panic) disables the tap, takes
/// its source off the run loop and invalidates the port, so Quartz never calls into a dropped
/// `TapCtx`. Declare it after the context so it drops first.
struct TapGuard {
    /// The tap's mach port.
    port: CFRetained<CFMachPort>,
    /// The port's run-loop source.
    source: CFRetained<CFRunLoopSource>,
    /// The run loop the source was added to.
    run_loop: CFRetained<CFRunLoop>,
    /// The mode the source was added in.
    mode: Option<&'static CFString>,
}

impl Drop for TapGuard {
    fn drop(&mut self) {
        CGEvent::tap_enable(&self.port, false);
        self.run_loop.remove_source(Some(&self.source), self.mode);
        self.port.invalidate();
    }
}

/// The tap thread's run loop, handed to [`Capture`] so dropping it can stop the loop.
struct RunLoop(CFRetained<CFRunLoop>);

// SAFETY: `CFRunLoopStop` may be called from any thread (CFRunLoop is thread-safe for it), and it is the only
// thing done with this handle off the tap thread.
unsafe impl Send for RunLoop {}
// SAFETY: as above; `stop` takes `&self` and CoreFoundation synchronises it.
unsafe impl Sync for RunLoop {}

/// A running event tap. Dropping it stops the tap thread.
pub struct Capture {
    /// Asks the tap thread to leave its run loop; set on drop.
    stop: Arc<AtomicBool>,
    /// The tap thread's run loop, stopped on drop.
    run_loop: RunLoop,
    /// Shared with the tap callback; see [`Capture::set_swallow`].
    swallow: Arc<AtomicBool>,
    /// Where the escape and warning go when a swallow is refused.
    tx: Sink,
    /// The tap thread; `None` only after it has been joined.
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// Starts the tap on its own run-loop thread, delivering every event to `tx` on it.
    /// Events reach local apps unmodified until [`Capture::set_swallow`] is turned on.
    pub fn start_with(tx: Sink) -> Result<Self, MacError> {
        // An active (event-consuming) tap needs Accessibility as well as Input Monitoring.
        match permissions() {
            (false, _) => return Err(MacError::NoListenPermission),
            (_, false) => return Err(MacError::NoPostPermission),
            _ => {}
        }
        super::detect_keyboard_layout();
        let (ready_tx, ready_rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let swallow = Arc::new(AtomicBool::new(false));
        let (stop_t, swallow_t, tx_t) = (stop.clone(), swallow.clone(), tx.clone());
        let thread = std::thread::Builder::new()
            .name("overdesk-mac-tap".into())
            .spawn(move || run_tap(tx_t, swallow_t, stop_t, ready_tx))
            .map_err(|_| MacError::TapCreateFailed)?;
        // Wait for the thread to report: the outer `?` covers a thread that died before
        // answering, the inner one a tap it could not create.
        let run_loop = ready_rx.recv().map_err(|_| MacError::TapCreateFailed)??;
        Ok(Self {
            stop,
            run_loop,
            swallow,
            tx,
            thread: Some(thread),
        })
    }

    /// While on, captured input is consumed instead of reaching local apps
    /// (focus is on another peer). Refused, with a warning and [`Captured::Escape`], while
    /// Secure Event Input is on, since the peer's keys would then land in a local field.
    pub fn set_swallow(&self, on: bool) {
        self.swallow.store(on, Ordering::Relaxed);
        if on {
            end_swallow_if_secure(&self.tx, &self.swallow, secure_input_enabled());
        }
        // Wakes the tap thread, which hides or shows the cursor (keeping the counts balanced) and
        // picks the poll rate for the new state.
        self.run_loop.0.stop();
    }
}

impl Capture {
    /// Whether the tap thread still runs; a tap that died (its port went invalid) is dead for good.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            // Stopping a run loop that has not started yet does nothing, so repeat it until
            // the thread has left; once it runs, one call is enough and it never polls.
            while !t.is_finished() {
                self.run_loop.0.stop();
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
    }
}

/// The events the tap listens to, as a `CGEventMask` (bit n set: events of type n are delivered).
/// One tap serves keys, buttons and moves alike, and macOS cannot narrow a tap's mask while it
/// runs, so moves cannot be dropped at the source when no session exists; they are filtered in
/// [`translate`] before anything is sent.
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

/// Body of the tap thread: creates an active `kCGHIDEventTap` tap at the head of the
/// queue for every mouse, key, modifier and scroll event, attaches it to this thread's
/// run loop, reports the run loop (or the failure) on `ready`, then runs the loop until `stop`.
fn run_tap(tx: Sink, swallow: Arc<AtomicBool>, stop: Arc<AtomicBool>, ready: Sender<Result<RunLoop, MacError>>) {
    // Lives until this thread ends; only this thread's run loop touches it.
    let ctx = Box::new(TapCtx {
        tx,
        swallow,
        port: OnceCell::new(),
        local: RefCell::new(LocalDowns::default()),
        sub: RefCell::new(Subpixel::default()),
        chord: RefCell::new(EscapeChord::default()),
        cursor: HiddenCursor::default(),
        dock: RefCell::new(DockSwipe::default()),
        secure_checked: Cell::new(Instant::now()),
        disabled_logged: Cell::new(None),
        probe: std::env::var_os("OVERDESK_GESTURE_PROBE").is_some(),
    });
    let ctx_ptr = &*ctx as *const TapCtx as *mut c_void;
    // SAFETY: `NonNull<CGEvent>` and `*mut CGEvent` are ABI-compatible, so `tap_callback` matches
    // the C signature; it takes the raw pointer because Quartz may pass null for tap-disabled events.
    let callback: CGEventTapCallBack = Some(unsafe { std::mem::transmute::<TapCallback, TapCallbackC>(tap_callback) });
    // SAFETY: `ctx_ptr` outlives the tap
    // because the tap and run-loop source are dropped before `ctx` at function exit.
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::HIDEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            TAP_MASK,
            callback,
            ctx_ptr,
        )
    };
    let Some(port) = port else {
        let _ = ready.send(Err(MacError::TapCreateFailed));
        return;
    };
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
        port.invalidate();
        let _ = ready.send(Err(MacError::TapCreateFailed));
        return;
    };
    let _ = ctx.port.set(port.clone());
    let Some(run_loop) = CFRunLoop::current() else {
        port.invalidate();
        let _ = ready.send(Err(MacError::TapCreateFailed));
        return;
    };
    // SAFETY: reading an immutable CoreFoundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    CGEvent::tap_enable(&port, true);
    let tap = TapGuard {
        port,
        source,
        run_loop: run_loop.clone(),
        mode,
    };
    allow_background_cursor_hiding();
    let _ = ready.send(Ok(RunLoop(run_loop.clone())));

    // Runs the loop in slices (`IDLE_TICK`, 250 ms while swallowing) until `Capture::drop` stops it
    // or the port goes invalid.
    // A dead port leaves the loop with no sources, so `run` would return at once forever: end
    // the thread instead. `Capture` keeps its own sink, so the receiver is told with an escape.
    // Whether the last look found the tap disabled (a revoked permission keeps it so).
    let mut deaf = false;
    let _end = EndGuard { ctx: &ctx, stop: &stop };
    while !stop.load(Ordering::Relaxed) {
        // While swallowing it wakes on a timer: Secure Event Input hides keys from the tap, so a
        // swallow it makes unsafe has to be noticed without an event arriving. Otherwise it sleeps
        // long, and `set_swallow` stops the loop to change that.
        // A `set_swallow` that stops the loop in the instant before it runs wakes nothing; the next
        // tick (at most `IDLE_TICK`) then applies it. A re-read cannot close that gap, only a signalled source could.
        let wait = if ctx.swallow.load(Ordering::Relaxed) {
            SECURE_CHECK_EVERY
        } else {
            IDLE_TICK
        };
        CFRunLoop::run_in_mode(mode, wait.as_secs_f64(), false);
        if ctx.swallow.load(Ordering::Relaxed) {
            end_swallow_if_secure(&ctx.tx, &ctx.swallow, secure_input_enabled());
        }
        // The cursor follows the swallow flag even when no event arrives to do it.
        ctx.cursor.set(ctx.swallow.load(Ordering::Relaxed));
        if !tap.port.is_valid() {
            break;
        }
        // macOS can disable a tap without telling the callback (no event arrives to carry the
        // notice): turn it back on and forget what it missed.
        let enabled = CGEvent::tap_is_enabled(&tap.port);
        if !enabled {
            CGEvent::tap_enable(&tap.port, true);
        }
        if went_deaf(&mut deaf, enabled) {
            overdesk_proto::log::warn("macOS capture: the event tap was disabled; turned it back on");
            recover_after_disable(&ctx);
        }
    }
}

/// Tells the engine when the tap thread ends without [`Capture`] asking (a dead port, a panic in
/// the loop): control goes back to this Mac, and the escape is sent even when not swallowing,
/// as a driven Mac's engine would otherwise never learn the capture is gone.
struct EndGuard<'a> {
    /// The tap's context, which holds the sink and the swallow flag.
    ctx: &'a TapCtx,
    /// Set by [`Capture`]'s drop: the end is wanted.
    stop: &'a AtomicBool,
}

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        if !self.stop.load(Ordering::Relaxed) {
            self.ctx.tx.capture_lost(&self.ctx.swallow);
        }
    }
}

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
        ctx.tx.hand_back(&ctx.swallow);
        overdesk_proto::log::warn("macOS capture: the event tap callback panicked; input handed back");
        raw
    })
}

/// Whether `enabled` (what the last look found) is a fresh loss: true once when the tap goes from
/// enabled to disabled, not on every look while it stays so.
fn went_deaf(deaf: &mut bool, enabled: bool) -> bool {
    let fresh = !enabled && !*deaf;
    *deaf = !enabled;
    fresh
}

/// Forgets what the tap could not have seen while it was off: key edges missed in that gap
/// would leave the escape chord wrong. The "pressed locally" set is kept: a stale entry is
/// harmless, while clearing it could leave a local key stuck down. If input was being swallowed, the peer that has it cannot be trusted to hand it
/// back, so give it back now and tell the engine.
fn recover_after_disable(ctx: &TapCtx) {
    *ctx.chord.borrow_mut() = EscapeChord::default();
    ctx.dock.borrow_mut().reset();
    forget_generic_downs();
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

/// Body of [`tap_callback`]: re-enables a disabled tap, skips our own injected
/// events, forwards the rest, checks the escape chord and decides whether `raw` reaches
/// local apps (returned as is) or is consumed (null).
fn handle(ctx: &TapCtx, ty: CGEventType, raw: *mut CGEvent) -> *mut CGEvent {
    if ty == CGEventType::TapDisabledByTimeout || ty == CGEventType::TapDisabledByUserInput {
        // macOS disables slow taps; turn ourselves back on immediately.
        if ctx
            .disabled_logged
            .get()
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            ctx.disabled_logged.set(Some(Instant::now()));
            overdesk_proto::log::warn(
                "macOS capture: the event tap was disabled and re-enabled (lost permission if repeated)",
            );
        }
        if let Some(port) = ctx.port.get() {
            CGEvent::tap_enable(port, true);
        }
        recover_after_disable(ctx);
        return raw;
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
        end_swallow_if_secure(&ctx.tx, &ctx.swallow, secure_input_enabled());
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
            // The double fields keep sub-pixel motion that the integer fields round away.
            let (dx, dy) = ctx.sub.borrow_mut().feed(
                CGEvent::double_value_field(Some(ev), CGEventField::MouseEventDeltaX),
                CGEvent::double_value_field(Some(ev), CGEventField::MouseEventDeltaY),
            );
            let swallowing = ctx.swallow.load(Ordering::Relaxed);
            if (dx, dy) != (0, 0) && !ctx.tx.skips_move(dx, dy, swallowing) {
                let Rect { x: ox, y: oy, .. } = desktop_bounds();
                let origin = (ox, oy);
                let at = CGEvent::location(Some(ev));
                let (x, y) = (to_local(at.x as i32, origin.0), to_local(at.y as i32, origin.1));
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
mod tests {
    use super::*;

    #[test]
    fn a_tap_that_stays_disabled_is_recovered_once() {
        let mut deaf = false;
        assert!(!went_deaf(&mut deaf, true));
        assert!(went_deaf(&mut deaf, false));
        assert!(!went_deaf(&mut deaf, false), "still disabled: nothing new");
        assert!(!went_deaf(&mut deaf, true));
        assert!(went_deaf(&mut deaf, false), "a new loss counts again");
    }

    /// A tap context with an empty port, delivering into a channel.
    fn ctx(swallowing: bool) -> (TapCtx, std::sync::mpsc::Receiver<Captured>) {
        let (tx, rx) = Sink::channel();
        let ctx = TapCtx {
            tx,
            swallow: Arc::new(AtomicBool::new(swallowing)),
            port: OnceCell::new(),
            local: RefCell::new(LocalDowns::default()),
            sub: RefCell::new(Subpixel::default()),
            chord: RefCell::new(EscapeChord::default()),
            cursor: HiddenCursor::default(),
            dock: RefCell::new(DockSwipe::default()),
            secure_checked: Cell::new(Instant::now()),
            disabled_logged: Cell::new(None),
            probe: false,
        };
        (ctx, rx)
    }

    #[test]
    fn secure_input_ends_a_swallow_with_a_warning_and_an_escape() {
        let (ctx, rx) = ctx(true);
        assert!(!end_swallow_if_secure(&ctx.tx, &ctx.swallow, false));
        assert!(ctx.swallow.load(Ordering::Relaxed));
        assert!(end_swallow_if_secure(&ctx.tx, &ctx.swallow, true));
        assert!(!ctx.swallow.load(Ordering::Relaxed));
        assert_eq!(rx.try_recv(), Ok(Captured::Escape));
        // Not swallowing: nothing to refuse.
        assert!(!end_swallow_if_secure(&ctx.tx, &ctx.swallow, true));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_disabled_tap_forgets_held_keys_and_hands_swallowed_input_back() {
        let (ctx, rx) = ctx(true);
        // Ctrl+Alt+Cmd held, then the tap goes deaf and misses their release.
        for code in [0xE0, 0xE2, 0xE3] {
            ctx.chord.borrow_mut().key(code, true);
        }
        ctx.local.borrow_mut().deliver_locally(Held::Key(4), true, false);
        recover_after_disable(&ctx);
        assert!(!ctx.swallow.load(Ordering::Relaxed));
        assert_eq!(rx.try_recv(), Ok(Captured::Escape));
        // The chord starts from nothing: Esc alone is not the chord any more.
        assert!(!ctx.chord.borrow_mut().key(0x29, true));
        // `Held::Key(4)` was pressed locally and stays known, so its release still goes local.
        assert!(ctx.local.borrow_mut().deliver_locally(Held::Key(4), false, true));
        // Not swallowing: nothing to announce.
        let (ctx, rx) = self::ctx(false);
        recover_after_disable(&ctx);
        assert!(rx.try_recv().is_err());
    }
}
