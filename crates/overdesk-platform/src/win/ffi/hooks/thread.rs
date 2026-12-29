// SPDX-License-Identifier: AGPL-3.0-only
//! The capture thread: installing and removing the low-level hooks and Raw Input, its timer and
//! message loop. Only raw OS calls that change what the whole session sees live here, so no test
//! runs them; what a hook does with an event is in the parent module.

use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostQuitMessage, WM_QUIT};

/// A running capture thread. Dropping it unhooks and stops the thread.
pub struct Capture {
    /// Shared with the hooks; see [`Capture::set_swallow`].
    swallow: Arc<AtomicBool>,
    /// Win32 id of the capture thread, the target of the `WM_QUIT` sent on drop.
    thread_id: u32,
    /// The capture thread; `None` only after it has been joined.
    thread: Option<JoinHandle<()>>,
    /// Set before the quit message on drop, so a thread that ends any other way hands control back.
    stop: Arc<AtomicBool>,
    /// Keeps the idle wake only as long as this capture lives.
    _idle: IdleGuard,
}

impl Capture {
    /// Starts capture on its own message-loop thread, delivering every event to `tx` on it.
    /// Input reaches local apps unmodified until [`Capture::set_swallow`] is turned on.
    /// Waits until the hooks and Raw Input are in place, so an error is reported here
    /// rather than lost on the thread.
    pub fn start_with(tx: Sink) -> Result<Self, WinError> {
        if let Some(w) = ensure_dpi_aware() {
            tx.warnings().raise(w);
        }
        let (ready_tx, ready_rx) = channel();
        let swallow = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (swallow_t, stop_t) = (swallow.clone(), stop.clone());
        let moves = tx.filter().clone();
        // Held by the capture thread's guard: once the thread has ended nothing may post to its id.
        let alive = Arc::new(());
        let (alive_t, gone) = (alive.clone(), Arc::downgrade(&alive));
        let thread = std::thread::Builder::new()
            .name("overdesk-win-capture".into())
            .spawn(move || run_capture(tx, swallow_t, stop_t, alive_t, ready_tx))
            .map_err(|_| WinError::HookFailed)?;
        drop(alive);
        let thread_id = ready_rx.recv().map_err(|_| WinError::HookFailed)??;
        // The keyboard and mouse are listened to only while a session exists (or swallowing): follow
        // the flag. A newer capture replaces this watch, and this one's guard leaves the newer alone.
        let idle = moves.watch_idle(Box::new(move || wake_while(&gone, thread_id)));
        wake(thread_id); // a change between the thread's start and the watch
        Ok(Self {
            swallow,
            thread_id,
            thread: Some(thread),
            stop,
            _idle: idle,
        })
    }

    /// Whether the capture thread still runs; one that ended (a failed message loop, a panic) is
    /// dead for good and the caller builds a new capture.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// While on, input is consumed instead of reaching local apps, and the cursor stays put.
    ///
    /// The mouse hook exists only while swallowing: turning it on posts a message and the hook
    /// is installed a moment later, on the capture thread (a low-level hook must be installed
    /// by the thread whose message loop runs it). Until then a first click or move can still
    /// reach this PC's apps; turning it off removes the hook the same way.
    pub fn set_swallow(&self, on: bool) {
        self.swallow.store(on, Ordering::Relaxed);
        // A thread that ended has an id Windows may give to another one: post to a live one only.
        if self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            wake(self.thread_id);
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            quit_thread(t, self.thread_id);
        }
    }
}

/// An installed low-level hook (never null); unhooked when dropped. A missing hook is `None`.
struct HookGuard(HHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        // SAFETY: the handle came from `SetWindowsHookExW` on this thread and is removed once.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

/// Clears the capture thread's [`CTX`] and [`CAPS`] however the thread ends, and hands control
/// back to this PC when it ends without [`Capture`] asking (a failed message loop, a panic).
struct CtxGuard {
    /// Where the escape goes.
    tx: Sink,
    /// The swallow flag the hooks obey.
    swallow: Arc<AtomicBool>,
    /// Set by [`Capture`]'s drop: the end is wanted.
    stop: Arc<AtomicBool>,
    /// Dies with the thread, which tells the idle watch to stop posting to its id.
    _alive: Arc<()>,
    /// Set once the capture reported ready: only a capture that was running can announce its loss.
    armed: bool,
}

impl Drop for CtxGuard {
    fn drop(&mut self) {
        // Escape even when not swallowing: a driven PC's engine must learn its capture is gone.
        if self.armed && !self.stop.load(Ordering::Relaxed) {
            self.tx.capture_lost(&self.swallow);
        }
        CAPS.store(-1, Ordering::Relaxed);
        let _ = CTX.try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                *c = None;
            }
        });
    }
}

/// How often the low-level hooks are checked. Windows silently removes a low-level hook whose
/// callback ever ran past its time limit (and gives no notification), after which capture and
/// swallowing would quietly stop. Raw Input keeps arriving, so a hook that has not run while
/// its device reported (see [`hook_is_dead`]) is reinstalled, within about this long.
const CHECK_EVERY_MS: u32 = 1_000;
/// The id of the hook check timer on the Raw Input window.
const CHECK_TIMER: usize = 1;

/// Replaces `hook` with a fresh installation of `procedure` and restarts `clock` from now. The
/// old one is removed first: two live hooks would deliver every event twice. A failure leaves
/// `None`, which [`recheck`] tries again on its next tick.
fn reinstall(
    hook: &mut Option<HookGuard>,
    id: i32,
    procedure: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT,
    clock: &'static std::thread::LocalKey<HookClock>,
) {
    clock.with(|c| c.hook.set(Instant::now()));
    *hook = None;
    // SAFETY: `procedure` has the hook signature; a null module with thread id 0 is valid
    // for the low-level hooks, which run in the installing thread's message loop.
    let new = unsafe { SetWindowsHookExW(id, Some(procedure), GetModuleHandleW(null()), 0) };
    if new.is_null() {
        // SAFETY: a plain query, read before anything else can overwrite the thread's error.
        let err = unsafe { GetLastError() };
        clock.with(|c| {
            c.failing.warn_once(format_args!(
                "a low-level hook (id {id}) could not be installed: error {err}"
            ));
        });
    } else {
        clock.with(|c| c.failing.clear());
        *hook = Some(HookGuard(new));
    }
}

/// Reinstalls `hook` if it is missing or [`hook_is_dead`]; a live hook is left alone, so no
/// event slips past it.
fn recheck(
    hook: &mut Option<HookGuard>,
    id: i32,
    procedure: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT,
    clock: &'static std::thread::LocalKey<HookClock>,
) {
    let dead = hook.is_some() && clock.with(|c| hook_is_dead(c.hook.get(), c.raw.get()));
    if dead {
        // Edges missed meanwhile leave the chord wrong. While swallowing, the peer may also hold
        // keys whose release this hook never saw: hand control back so the engine lets them go.
        escape_locally();
        forget_held();
    }
    if hook.is_none() || dead {
        reinstall(hook, id, procedure, clock);
    }
}

/// Brings the mouse hook in line with `swallowing`: installed (or checked, and reinstalled if
/// Windows removed it) while swallowing, removed otherwise, and [`MOUSE_HOOK_ON`] told which.
/// Without the hook while swallowing, clicks would land on both machines: control goes back.
/// Capture thread only. Moves and buttons that arrive before the install reach local apps: a
/// short window when swallowing starts, which Raw Input still reports to the engine. On the way
/// out a report that arrives between the drain and the unhook can still be seen as local: a rare
/// edge the next press or release puts right.
fn sync_mouse_hook(mouse: &mut Option<HookGuard>, swallowing: bool) {
    if swallowing {
        recheck(mouse, WH_MOUSE_LL, mouse_hook, &MOUSE_CLOCK);
    } else if mouse.is_some() {
        // Reports the hook already handled are still queued: skip them with the flag on, or they
        // would be taken as local presses once it is off.
        drain_raw_input();
        *mouse = None;
    }
    if mouse.is_some() && !MOUSE_HOOK_ON.get() {
        drain_raw_input();
    }
    MOUSE_HOOK_ON.set(mouse.is_some());
    if swallowing && mouse.is_none() {
        escape_locally();
    }
}

/// Handles the Raw Input reports already queued while [`MOUSE_HOOK_ON`] is still false, so a press
/// that came before the hook existed is sent from here: left in the queue it would be skipped once the
/// hook is on, and its release (seen by the hook, unmatched locally) would be swallowed, sticking the button.
/// `PeekMessageW` hands out `WM_QUIT` whatever the filter, so it is posted again for the pump.
fn drain_raw_input() {
    // SAFETY: MSG is plain data for which all-zero bytes are valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: `msg` is writable; a null window takes this thread's windows, and each message is
    // dispatched to the window it names, on the thread that owns it.
    while unsafe { PeekMessageW(&mut msg, null_mut(), WM_INPUT, WM_INPUT, PM_REMOVE) } != 0 {
        if msg.message == WM_QUIT {
            // SAFETY: only marks this thread's own queue to quit.
            unsafe { PostQuitMessage(msg.wParam as i32) };
            break;
        }
        // SAFETY: `msg` was just filled in by `PeekMessageW`.
        unsafe { DispatchMessageW(&msg) };
    }
}

/// Registers (`add`) or unregisters the HID generic-desktop devices with `usages` (2 mouse, 6
/// keyboard) for Raw Input on `window`. `RIDEV_INPUTSINK` delivers input although the window
/// never has focus. False if Windows refused.
fn raw_devices(window: HWND, usages: &[u16], add: bool) -> bool {
    let devices: Vec<RAWINPUTDEVICE> = usages
        .iter()
        .map(|&usage| RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: usage,
            dwFlags: if add { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
            hwndTarget: if add { window } else { null_mut() },
        })
        .collect();
    // SAFETY: `devices` holds valid RAWINPUTDEVICEs and the count and size match.
    unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
        ) != 0
    }
}

/// Usage of the keyboard for [`raw_devices`].
const KEYBOARD: u16 = 0x06;
/// Usage of the mouse for [`raw_devices`].
const MOUSE: u16 = 0x02;

/// Brings the listeners (the keyboard hook, Raw Input for keyboard and mouse, and the hook check
/// timer) in line with `want`: while nobody listens and nothing is swallowed they are removed, so no
/// keystroke or mouse movement of the system passes through this program. Installing starts from
/// a forgotten chord and a fresh Caps Lock reading, as keys went unseen. Capture thread only.
fn sync_listeners(kb: &mut Option<HookGuard>, window: HWND, want: bool) {
    if want {
        if kb.is_none() {
            forget_held(); // the hook was off or its install failed: keys went unseen meanwhile
            seed_held(); // keys and buttons already down must still release locally
            seed_caps(); // and so may Caps Lock; no hook runs yet, so nothing changes it before this
        }
        if !RAW_ON.get() {
            RAW_ON.set(raw_devices(window, &[KEYBOARD, MOUSE], true));
        }
        if !TIMER_ON.get() {
            // SAFETY: the window is ours and the timer is killed with it or below.
            TIMER_ON.set(unsafe { SetTimer(window, CHECK_TIMER, CHECK_EVERY_MS, None) } != 0);
        }
        recheck(kb, WH_KEYBOARD_LL, keyboard_hook, &KB_CLOCK);
    } else {
        *kb = None;
        CAPS.store(-1, Ordering::Relaxed); // keys go unseen now, so the tracker no longer knows
        if TIMER_ON.replace(false) {
            // SAFETY: the timer was set on this window above.
            unsafe { KillTimer(window, CHECK_TIMER) };
        }
        if RAW_ON.replace(false) {
            raw_devices(window, &[KEYBOARD, MOUSE], false);
        }
    }
}

/// The first [`sync_listeners`], whose failure to put them in place refuses to start. Without the
/// timer a hook Windows removed is never reinstalled.
fn start_listeners(kb: &mut Option<HookGuard>, window: HWND, want: bool) -> Result<(), WinError> {
    sync_listeners(kb, window, want);
    match (want, RAW_ON.get(), kb.is_some(), TIMER_ON.get()) {
        (true, false, ..) => Err(WinError::RawInputFailed),
        (true, _, false, _) | (true, _, _, false) => Err(WinError::HookFailed),
        _ => Ok(()),
    }
}

/// Body of the capture thread: installs [`CTX`], creates the Raw Input window, starts the listeners
/// if anyone listens (they and the mouse hook come and go, see [`sync_listeners`] and
/// [`sync_mouse_hook`]), reports its thread id (or the first failure) on `ready`, then pumps
/// messages until `WM_QUIT`. Low-level hooks only run while their installing thread pumps messages.
/// Whatever way it returns, the hooks are removed, the window destroyed and the context cleared.
fn run_capture(
    tx: Sink,
    swallow: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    alive: Arc<()>,
    ready: Sender<Result<u32, WinError>>,
) {
    let mut ctx_guard = CtxGuard {
        tx: tx.clone(),
        swallow: swallow.clone(),
        stop,
        _alive: alive,
        armed: false,
    };
    let moves = tx.filter().clone();
    install_ctx(tx, swallow.clone());
    let window = message_window("OverdeskRawInput", raw_input_window);
    if window.0.is_null() {
        let _ = ready.send(Err(WinError::WindowFailed));
        return;
    }
    let (mut kb, mut mouse) = (None, None);
    // The mouse hook waits for the first swallow; see `sync_mouse_hook`.
    if let Err(e) = start_listeners(&mut kb, window.0, swallow.load(Ordering::Relaxed) || !moves.is_idle()) {
        let _ = ready.send(Err(e));
        return;
    }
    // SAFETY: plain Win32 call.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
    ctx_guard.armed = true;
    // Low-level hooks are called through this thread's message loop.
    pump(|msg| {
        let check = msg.message == WM_TIMER && msg.wParam == CHECK_TIMER;
        let changed = msg.message == WM_SWALLOW_CHANGED && msg.hwnd.is_null();
        if check || changed {
            let want = swallow.load(Ordering::Relaxed);
            // Keys first: they must be back before the first swallow takes effect.
            sync_listeners(&mut kb, window.0, want || !moves.is_idle());
            // Without the keyboard hook, keys meant for the peer would reach this PC's apps.
            if want && kb.is_none() {
                escape_locally();
            }
            refresh_ctx(want, changed);
            sync_mouse_hook(&mut mouse, want);
        }
        if check {
            escape_if_secure_desktop();
        }
        check || changed
    });
    // `mouse`, `kb`, `window` and `ctx_guard` drop here, in that order (reverse of declaration).
}

/// Reads one `SmoothMouse*Curve` value from the registry; `None` if absent or malformed.
pub(super) fn read_curve(name: &str) -> Option<[u32; 5]> {
    let key = wide("Control Panel\\Mouse");
    let name = wide(name);
    let mut buf = [0u8; 40];
    let mut len = buf.len() as u32;
    // SAFETY: both strings are NUL-terminated; `buf` has `len` writable bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (rc == 0).then(|| curve_points(&buf[..len as usize])).flatten()
}

/// The user's pointer speed, "Enhance pointer precision" and curves. Falls back to speed 10 (no scaling) when a setting cannot be read.
pub(super) fn read_ballistics() -> Ballistics {
    let mut speed: i32 = 0;
    let mut accel = [0i32; 3]; // threshold1, threshold2, acceleration
    // SAFETY: SPI_GETMOUSESPEED writes one i32 and SPI_GETMOUSE three, matching the buffers.
    let (ok_speed, ok_accel) = unsafe {
        (
            SystemParametersInfoW(SPI_GETMOUSESPEED, 0, (&mut speed as *mut i32).cast(), 0),
            SystemParametersInfoW(SPI_GETMOUSE, 0, accel.as_mut_ptr().cast(), 0),
        )
    };
    let curve = read_curve("SmoothMouseXCurve").zip(read_curve("SmoothMouseYCurve"));
    ballistics_from(
        (ok_speed != 0).then_some(speed),
        (ok_accel != 0).then_some(accel),
        curve,
    )
}
