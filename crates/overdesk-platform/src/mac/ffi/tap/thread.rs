// SPDX-License-Identifier: AGPL-3.0-only
//! The tap thread: creating the Quartz tap, its run loop, and the private WindowServer calls. Only
//! raw OS calls that need Input Monitoring and Accessibility live here; what the tap does with an
//! event is in the parent module.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, CFString, CFType, kCFBooleanTrue,
    kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventTapCallBack, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy,
    CGEventType,
};

use crate::input::{EscapeChord, IdleGuard, LocalDowns, Sink, Subpixel};
use crate::mac::events::DockSwipe;

use super::super::{MacError, detect_keyboard_layout, permissions};
use super::{
    HiddenCursor, SECURE_CHECK_EVERY, TAP_MASK, TapCtx, end_swallow_if_secure, forget_missed, recover_after_disable,
    seed_held, tap_callback, tap_wanted, went_deaf,
};

/// The callback's real signature: the event is a raw pointer, since it may be null for tap-disabled types.
type TapCallback = unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, *mut CGEvent, *mut c_void) -> *mut CGEvent;

/// The same, as [`CGEventTapCallBack`] declares it.
type TapCallbackC =
    unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, NonNull<CGEvent>, *mut c_void) -> *mut CGEvent;

/// How long the tap thread sleeps while not swallowing; [`Capture::set_swallow`] and an idle change
/// wake it sooner. Rare wakes keep an idle app off the CPU; this bounds how long a lost wake or a
/// silently disabled tap goes unnoticed.
const IDLE_TICK: Duration = Duration::from_secs(5);

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Whether any app holds Secure Event Input (a password field, Terminal's Secure
    /// Keyboard Entry): while it does, key events never reach an event tap.
    fn IsSecureEventInputEnabled() -> u8;
}

/// Whether Secure Event Input is on now.
pub(super) fn secure_input_enabled() -> bool {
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
    /// The mode the sources were added in.
    mode: Option<&'static CFString>,
    /// The wake source added next to the port's (see [`RunLoop`]).
    wake: CFRetained<CFRunLoopSource>,
}

impl Drop for TapGuard {
    fn drop(&mut self) {
        CGEvent::tap_enable(&self.port, false);
        self.run_loop.remove_source(Some(&self.source), self.mode);
        self.run_loop.remove_source(Some(&self.wake), self.mode);
        self.wake.invalidate();
        self.port.invalidate();
    }
}

/// The tap thread's run loop and its wake source, handed to [`Capture`] so dropping it (or a swallow
/// change) can end the loop's current slice.
///
/// `CFRunLoopStop` alone is lost when the loop is not yet inside `run_in_mode`. A signalled source
/// stays pending until the loop runs, and its `perform` then stops the loop from inside, so a wake
/// sent early is never lost.
#[derive(Clone)]
struct RunLoop {
    /// The tap thread's run loop.
    run_loop: CFRetained<CFRunLoop>,
    /// Version-0 source on that loop whose `perform` is [`stop_current`].
    wake: CFRetained<CFRunLoopSource>,
}

impl RunLoop {
    /// Wakes the loop out of its current slice, or out of the next one if it has not started.
    fn stop(&self) {
        self.wake.signal();
        self.run_loop.wake_up();
    }
}

/// The wake source's `perform`: runs on the tap thread inside the loop, and ends that run slice.
extern "C-unwind" fn stop_current(_info: *mut c_void) {
    if let Some(run_loop) = CFRunLoop::current() {
        run_loop.stop();
    }
}

/// A source that [`RunLoop::stop`] signals.
fn wake_source() -> Option<CFRetained<CFRunLoopSource>> {
    let mut context = CFRunLoopSourceContext {
        version: 0,
        info: std::ptr::null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: Some(stop_current),
    };
    // SAFETY: `context` is a valid, initialised version-0 context for the call (CoreFoundation
    // copies it); a null allocator is the default one and `info` is never read.
    unsafe { CFRunLoopSource::new(None, 0, &mut context) }
}

// SAFETY: `CFRunLoopSourceSignal`, `CFRunLoopWakeUp`, CFRetain and CFRelease are thread-safe (Apple
// documents the run loop and a source's signal as callable from any thread); they are all that is
// done with this handle off the tap thread (`stop`, `clone`, drop).
unsafe impl Send for RunLoop {}
// SAFETY: as above; every method takes `&self` and CoreFoundation synchronises it.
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
    /// Keeps the idle wake (and the run loop it holds) only as long as this capture lives.
    _idle: IdleGuard,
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
        detect_keyboard_layout();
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
        // The tap runs only while a session exists (or input is swallowed): an idle change wakes
        // the thread. A newer capture replaces this watch, and this one's guard leaves the newer alone.
        let waker = run_loop.clone();
        let idle = tx.filter().watch_idle(Box::new(move || waker.stop()));
        run_loop.stop(); // a change between the thread's start and the watch
        Ok(Self {
            stop,
            run_loop,
            swallow,
            tx,
            _idle: idle,
            thread: Some(thread),
        })
    }

    /// While on, captured input is consumed instead of reaching local apps
    /// (focus is on another peer). Refused, with a warning and `Captured::Escape`, while
    /// Secure Event Input is on, since the peer's keys would then land in a local field.
    pub fn set_swallow(&self, on: bool) {
        self.swallow.store(on, Ordering::Relaxed);
        if on {
            end_swallow_if_secure(&self.tx, &self.swallow, secure_input_enabled());
        }
        // Wakes the tap thread, which hides or shows the cursor (keeping the counts balanced) and
        // picks the poll rate for the new state.
        self.run_loop.stop();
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
            // The wake source stays signalled until the loop runs, so one call would do; repeating
            // it also covers a thread that is busy and costs nothing once the loop is on its way.
            while !t.is_finished() {
                self.run_loop.stop();
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
    }
}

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
        wanted: Cell::new(false),
        ours: Cell::default(),
        #[cfg(test)]
        asked: Cell::new(None),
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
    let Some(wake) = wake_source() else {
        port.invalidate();
        let _ = ready.send(Err(MacError::TapCreateFailed));
        return;
    };
    run_loop.add_source(Some(&source), mode);
    run_loop.add_source(Some(&wake), mode);
    // Off until the loop finds a session or a swallow, which also seeds what is held then.
    ctx.choose(false);
    let tap = TapGuard {
        port,
        source,
        run_loop: run_loop.clone(),
        mode,
        wake: wake.clone(),
    };
    allow_background_cursor_hiding();
    let _ = ready.send(Ok(RunLoop { run_loop, wake }));

    // Runs the loop in slices (`IDLE_TICK`, 250 ms while swallowing) until `Capture::drop` stops it
    // or the port goes invalid.
    // A dead port leaves the loop with no sources, so `run` would return at once forever: end
    // the thread instead. `Capture` keeps its own sink, so the receiver is told with an escape.
    // Whether the last look found the tap disabled (a revoked permission keeps it so).
    let mut deaf = false;
    // Whether the tap is enabled by choice (see `tap_wanted`), not by macOS.
    let mut on = false;
    let _end = EndGuard { ctx: &ctx, stop: &stop };
    while !stop.load(Ordering::Relaxed) {
        let want = tap_wanted(ctx.swallow.load(Ordering::Relaxed), ctx.tx.filter().is_idle());
        if want != on {
            on = want;
            deaf = false;
            ctx.choose(want);
            if want {
                // Enabled first: the events this reads past are then delivered to the callback.
                forget_missed(&ctx);
                seed_held(&ctx);
            }
        }
        // While swallowing it wakes on a timer: Secure Event Input hides keys from the tap, so a
        // swallow it makes unsafe has to be noticed without an event arriving. Otherwise it sleeps
        // long, and `set_swallow` stops the loop to change that.
        // A `set_swallow` that lands just before the loop runs leaves the wake source signalled, so
        // the slice ends at once; the flag read above cannot be stale for a full `IDLE_TICK`.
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
        if !on {
            // A disable notice queued before the tap went off can have turned it back on.
            if enabled {
                ctx.choose(false);
            }
            continue;
        }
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

#[cfg(test)]
mod tests;
