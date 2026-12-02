// SPDX-License-Identifier: AGPL-3.0-only
//! Capture: the low-level keyboard and mouse hooks, Raw Input for unaccelerated motion, and the
//! thread whose message loop runs them.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::Instant;

use overdesk_proto::{Button, Phase, ScrollUnit};
use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_SWITCHDESKTOP, OpenInputDesktop};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, MapVirtualKeyW};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWMOUSE, RID_INPUT, RIDEV_INPUTSINK,
    RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DefWindowProcW, DispatchMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED,
    LLKHF_UP, MSG, MSLLHOOKSTRUCT, PM_REMOVE, PeekMessageW, PostThreadMessageW, SPI_GETMOUSE, SPI_GETMOUSESPEED,
    SetTimer, SetWindowsHookExW, SystemParametersInfoW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP,
    WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use super::display::{cursor_local, ensure_dpi_aware, primary_screen, virtual_screen};
use super::window::{message_window, pump, quit_thread};
use super::{Captured, INJECTED_TAG, WinError, XBUTTON2, wide};
use crate::input::{
    CAPS_CODE, EscapeChord, Held, LocalDowns, Sink, abs_delta_unless_own, passes_unforwarded, scale_abs,
};
use crate::win::events::{Ballistics, CapsTracker, hook_is_dead, is_fake_modifier_scan, raw_button_edges};
use crate::win::keymap::scan_to_code;

/// Raw Input `usFlags`: absolute pointing devices (pens, RDP, virtual machines) have positions, not deltas.
const MOUSE_MOVE_ABSOLUTE: u16 = 1;
/// Raw Input `usFlags`: an absolute position spans the whole virtual desktop, not just the primary monitor.
const MOUSE_VIRTUAL_DESKTOP: u16 = 2;

/// State shared by the hook procedures and the Raw Input window procedure. Win32 hook
/// callbacks take no user pointer, so it lives in the capture thread's [`CTX`].
struct HookCtx {
    /// Where captured input goes; the receiving end belongs to the engine.
    tx: Sink,
    /// Set while focus is on another peer, so local input is consumed. Shared with
    /// [`Capture::set_swallow`].
    swallow: Arc<AtomicBool>,
    /// Keeps local apps' press/release pairs balanced across swallow changes.
    local: LocalDowns,
    /// Failsafe detector for the escape chord.
    chord: EscapeChord,
    /// The user's pointer-speed and acceleration settings, read when capture starts.
    ballistics: Ballistics,
    /// When the previous mouse report arrived, for the speed the curve is a function of.
    last_move: Instant,
    /// The previous absolute position an absolute device reported, in pixels.
    last_abs: Option<(i32, i32)>,
    /// Caps Lock as the keys that reached the OS leave it; see [`caps_lock_on`].
    caps: CapsTracker,
    /// While swallowing: where the cursor was when that began (it is held there, and the engine
    /// ignores the position while driving), so a move does not ask Windows for it.
    pinned: Option<(i32, i32)>,
}

/// Caps Lock as tracked by the capture thread: 1 on, 0 off, -1 not capturing (unknown).
static CAPS: AtomicI8 = AtomicI8::new(-1);

/// Whether Caps Lock is on. While capture runs this is the tracker the hook thread keeps,
/// because `GetKeyState` from a thread with no message queue (the tokio workers that ask)
/// returns a stale snapshot; without capture it is a plain `GetKeyState`, the best there is.
/// The tracker follows the keys that reached the OS, so a toggle made by other means
/// (an on-screen keyboard, the peer injecting Caps) is picked up only at the next restart.
pub fn caps_lock_on() -> bool {
    match CAPS.load(Ordering::Relaxed) {
        // SAFETY: a plain query; bit 0 is the toggle state.
        -1 => (unsafe { GetKeyState(0x14) } & 1) != 0,
        v => v == 1,
    }
}

/// Whether the swallow flag is set, from a hook; `false` when capture is shutting down.
fn swallowing() -> bool {
    CTX.with_borrow(|c| c.as_ref().is_some_and(|ctx| ctx.swallow.load(Ordering::Relaxed)))
}

thread_local! {
    /// The capture thread's hook state; `None` on every other thread and after
    /// capture ends.
    // Hooks and the Raw Input window procedure all run on the capture thread.
    static CTX: RefCell<Option<HookCtx>> = const { RefCell::new(None) };
}

/// When a device's low-level hook last ran and its Raw Input last reported, to spot a hook
/// Windows has removed (see [`hook_is_dead`]). Capture thread only.
struct HookClock {
    /// The hook's last call, or its installation if it has not run since.
    hook: Cell<Instant>,
    /// The last report from a physical device, `None` until one arrives.
    raw: Cell<Option<Instant>>,
    /// Whether the last installation failed, so a failure that repeats every tick logs once.
    failing: overdesk_proto::log::Latch,
}

impl HookClock {
    /// A clock for a hook installed now.
    fn new() -> Self {
        Self {
            hook: Cell::new(Instant::now()),
            raw: Cell::new(None),
            failing: overdesk_proto::log::Latch::new(),
        }
    }
}

thread_local! {
    /// Whether the keyboard and mouse are registered for Raw Input now. Like the keyboard hook that
    /// is only while someone listens or swallowing; see [`sync_listeners`]. Capture thread only.
    static RAW_ON: Cell<bool> = const { Cell::new(false) };
    /// Whether the hook check timer runs now (only while the hooks are wanted). Capture thread only.
    static TIMER_ON: Cell<bool> = const { Cell::new(false) };
    /// Whether the mouse hook is installed now (it is only while swallowing). While it is not,
    /// the button edges come from Raw Input instead; see [`raw_input_message`]. Capture thread only.
    static MOUSE_HOOK_ON: Cell<bool> = const { Cell::new(false) };
}

/// The message that tells the capture thread the swallow flag changed, so it installs or removes
/// the mouse hook. It carries nothing: the thread reads the flag itself, so a burst of changes
/// cannot be applied out of order.
const WM_SWALLOW_CHANGED: u32 = WM_APP;

/// Asks the capture thread `thread` (a Win32 thread id) to bring the mouse hook in line with the
/// swallow flag. A failed post is harmless: the periodic check does the same within a second.
fn wake(thread: u32) {
    // SAFETY: posting a thread message with no pointer in it to a thread id is always allowed.
    unsafe { PostThreadMessageW(thread, WM_SWALLOW_CHANGED, 0, 0) };
}

/// [`wake`] for `thread` unless its capture thread has ended (`gone` is dead): the id may be reused.
fn wake_while(gone: &Weak<()>, thread: u32) {
    if gone.strong_count() > 0 {
        wake(thread);
    }
}

/// [`wake`] for the calling (capture) thread.
fn wake_self() {
    // SAFETY: a plain query.
    wake(unsafe { GetCurrentThreadId() });
}

thread_local! {
    /// The keyboard hook's clock.
    static KB_CLOCK: HookClock = HookClock::new();
    /// The mouse hook's clock.
    static MOUSE_CLOCK: HookClock = HookClock::new();
}

/// Sends one captured event to the engine, turning swallowing off if the engine has
/// gone so local input can never be lost.
fn send(ctx: &HookCtx, c: Captured) {
    // Wake the thread only on the true-to-false transition, not once per later event.
    if ctx.tx.send_or_unswallow(&ctx.swallow, c) {
        wake_self();
    }
}

/// Hands control back to this PC when capture can no longer be trusted (a hook panicked or is
/// missing): stops swallowing and tells the engine, once per swallow, as if the escape chord ran.
fn escape_locally() {
    let _ = CTX.try_with(|c| {
        if let Ok(c) = c.try_borrow()
            && let Some(ctx) = c.as_ref()
            && ctx.tx.hand_back(&ctx.swallow)
        {
            wake_self();
        }
    });
}

/// While swallowing, hands control back if the input desktop is not ours (UAC, Ctrl+Alt+Del,
/// lock): the hooks are blind there, so keys meant for the peer could reach that prompt.
fn escape_if_secure_desktop() {
    let swallowing = CTX.try_with(|c| {
        c.try_borrow()
            .is_ok_and(|c| c.as_ref().is_some_and(|x| x.swallow.load(Ordering::Relaxed)))
    });
    if swallowing != Ok(true) {
        return;
    }
    // SAFETY: plain Win32 call; the handle is closed right below.
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_SWITCHDESKTOP) };
    if desktop.is_null() {
        overdesk_proto::log::warn(format_args!(
            "the input desktop is not ours; control returned to this PC"
        ));
        escape_locally();
    } else {
        // SAFETY: `desktop` was just opened and is not used again.
        unsafe { CloseDesktop(desktop) };
    }
}

/// Called when a hook procedure panicked: logs it and returns control to this PC.
fn hook_panicked(which: &str) {
    overdesk_proto::log::warn(format_args!("the {which} hook panicked; control returned to this PC"));
    escape_locally();
}

/// Sends `captured` (the edge of `held`) and decides its delivery, with the escape chord checked
/// first: the key that completes the chord goes to the engine as [`Captured::Escape`] instead.
fn edge(ctx: &mut HookCtx, held: Held, down: bool, captured: Captured) -> bool {
    if let Held::Key(code) = held
        && ctx.chord.key(code, down)
    {
        // Always sent, even when not swallowing: on a driven PC it takes control back, and it clears
        // a lost button release.
        ctx.swallow.store(false, Ordering::Relaxed);
        wake_self();
        send(ctx, Captured::Escape);
        // The Esc that completes the chord does not reach local apps either.
        ctx.local.swallow_until_release(held);
    } else {
        send(ctx, captured);
    }
    let swallowing = ctx.swallow.load(Ordering::Relaxed);
    ctx.local.deliver_locally(held, down, swallowing)
}

/// `WH_KEYBOARD_LL` hook procedure. Forwards every physical key edge and returns a
/// non-zero value to consume the key while swallowing; injected keys (tagged with
/// [`INJECTED_TAG`]) and non-`HC_ACTION` calls go straight to the next hook.
///
/// # Safety
///
/// Called only by Windows on the capture thread, with `lparam` pointing to a valid
/// `KBDLLHOOKSTRUCT` whenever `code` is `HC_ACTION`.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must not unwind into Windows; on one, the key goes to the next hook.
    // SAFETY: same contract as this function, passed straight through.
    catch_unwind(AssertUnwindSafe(|| unsafe { keyboard_event(code, wparam, lparam) }))
        // SAFETY: calling the next hook with the arguments Windows gave us is always allowed.
        .unwrap_or_else(|_| {
            hook_panicked("keyboard");
            // SAFETY: as above.
            unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
        })
}

/// The body of [`keyboard_hook`].
///
/// # Safety
///
/// As for [`keyboard_hook`].
unsafe fn keyboard_event(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    KB_CLOCK.with(|c| c.hook.set(Instant::now()));
    // SAFETY: calling the next hook with the arguments Windows gave us is always allowed.
    let pass = || unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return pass();
    }
    // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT valid for this call.
    let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    if k.dwExtraInfo == INJECTED_TAG {
        return pass();
    }
    // The Ctrl ahead of AltGr and the Shift around Num Lock numpad keys are not key presses:
    // never forward or track them.
    if is_fake_modifier_scan(k.scanCode) {
        let up = k.flags & LLKHF_UP != 0;
        return if passes_unforwarded(up, swallowing()) {
            pass()
        } else {
            1
        };
    }
    // Rebuild the `0xE0nn` form the keymap uses: the hook reports the extended prefix
    // as a flag instead of in the scan code.
    let base = k.scanCode as u16 & 0xFF;
    let scan = if k.flags & LLKHF_EXTENDED != 0 {
        0xE000 | base
    } else {
        base
    };
    // An unmapped extended key (Calculator 0xE021, Mail 0xE06C, Browser keys) must not turn
    // into the plain key sharing its low byte (F, M, F14...): it stays unforwarded below.
    let down = k.flags & LLKHF_UP == 0;
    let Some(code_) = scan_to_code(scan) else {
        // Not a key Overdesk knows: it must not leak to this PC while the peer is driven,
        // but its release always passes so it cannot stick.
        return if passes_unforwarded(!down, swallowing()) {
            pass()
        } else {
            1
        };
    };
    // No context means capture is shutting down: always let the key through.
    let deliver = CTX.with_borrow_mut(|c| {
        c.as_mut().is_none_or(|ctx| {
            let key = Captured::Key {
                code: code_,
                pressed: down,
            };
            let deliver = edge(ctx, Held::Key(code_), down, key);
            if code_ == CAPS_CODE {
                CAPS.store(i8::from(ctx.caps.feed(down, deliver)), Ordering::Relaxed);
            }
            deliver
        })
    });
    // A non-zero return from a low-level hook discards the event system-wide.
    if deliver { pass() } else { 1 }
}

/// The button edge a mouse message `msg` is, with `hi` the high word of its `mouseData`.
fn mouse_button_edge(msg: u32, hi: u16) -> Option<(Held, bool, Captured)> {
    let button = |b, down| {
        Some((
            Held::Button(b),
            down,
            Captured::Button {
                button: b,
                pressed: down,
            },
        ))
    };
    let x_button = |down| {
        button(
            if u32::from(hi) == XBUTTON2 {
                Button::Forward
            } else {
                Button::Back
            },
            down,
        )
    };
    match msg {
        WM_LBUTTONDOWN => button(Button::Left, true),
        WM_LBUTTONUP => button(Button::Left, false),
        WM_RBUTTONDOWN => button(Button::Right, true),
        WM_RBUTTONUP => button(Button::Right, false),
        WM_MBUTTONDOWN => button(Button::Middle, true),
        WM_MBUTTONUP => button(Button::Middle, false),
        WM_XBUTTONDOWN => x_button(true),
        WM_XBUTTONUP => x_button(false),
        _ => None,
    }
}

/// `WH_MOUSE_LL` hook procedure. Forwards buttons and wheel steps, and consumes them
/// and cursor moves while swallowing. Motion deltas are not taken from here: they come
/// from Raw Input in [`raw_input_window`].
///
/// # Safety
///
/// Called only by Windows on the capture thread, with `lparam` pointing to a valid
/// `MSLLHOOKSTRUCT` whenever `code` is `HC_ACTION`.
unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must not unwind into Windows; on one, the event goes to the next hook.
    // SAFETY: same contract as this function, passed straight through.
    catch_unwind(AssertUnwindSafe(|| unsafe { mouse_event(code, wparam, lparam) }))
        // SAFETY: calling the next hook with the arguments Windows gave us is always allowed.
        .unwrap_or_else(|_| {
            hook_panicked("mouse");
            // SAFETY: as above.
            unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
        })
}

/// The body of [`mouse_hook`].
///
/// # Safety
///
/// As for [`mouse_hook`].
unsafe fn mouse_event(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    MOUSE_CLOCK.with(|c| c.hook.set(Instant::now()));
    // SAFETY: calling the next hook with the arguments Windows gave us is always allowed.
    let pass = || unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return pass();
    }
    // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT valid for this call.
    let m = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    if m.dwExtraInfo == INJECTED_TAG {
        return pass();
    }
    // The high word of `mouseData` is the X button number for X button messages and
    // the signed wheel delta (multiples of `WHEEL_DELTA`, 120) for wheel messages.
    let hi = (m.mouseData >> 16) as u16;
    let ev = mouse_button_edge(wparam as u32, hi);
    let deliver = CTX.with_borrow_mut(|c| {
        let Some(ctx) = c.as_mut() else { return true };
        match (wparam as u32, ev) {
            (_, Some((held, down, captured))) => edge(ctx, held, down, captured),
            (WM_MOUSEWHEEL | WM_MOUSEHWHEEL, None) => {
                let delta = hi as i16 as i32;
                let (dx, dy) = if wparam as u32 == WM_MOUSEWHEEL {
                    (0, delta)
                } else {
                    (delta, 0)
                };
                send(
                    ctx,
                    Captured::Scroll {
                        dx,
                        dy,
                        unit: ScrollUnit::Notch120,
                        phase: Phase::None,
                    },
                );
                !ctx.swallow.load(Ordering::Relaxed)
            }
            // Motion deltas come from Raw Input; here we only decide whether the cursor
            // may move. Blocking it in this hook keeps it put while driving a peer.
            (WM_MOUSEMOVE, None) => !ctx.swallow.load(Ordering::Relaxed),
            _ => true,
        }
    });
    if deliver { pass() } else { 1 }
}

/// Window procedure of the hidden message-only window registered for Raw Input. Turns
/// `WM_INPUT` mouse reports into [`Captured::Moved`] with unaccelerated device deltas,
/// which keep flowing even when the cursor is pinned or at a screen edge.
///
/// # Safety
///
/// Called only by Windows, on the capture thread that created the window, with
/// message parameters matching `msg`.
unsafe extern "system" fn raw_input_window(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must not unwind into Windows; on one, the message gets default handling.
    // SAFETY: same contract as this function, passed straight through.
    catch_unwind(AssertUnwindSafe(|| unsafe {
        raw_input_message(hwnd, msg, wparam, lparam)
    }))
    // SAFETY: default handling with the arguments Windows gave us is always allowed.
    .unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// The body of [`raw_input_window`].
///
/// # Safety
///
/// As for [`raw_input_window`].
unsafe fn raw_input_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        // SAFETY: lparam is the HRAWINPUT of this WM_INPUT.
        if let Some(raw) = unsafe { physical_report(lparam) } {
            // One clock read serves the whole report.
            let now = Instant::now();
            if raw.header.dwType == RIM_TYPEKEYBOARD {
                KB_CLOCK.with(|c| c.raw.set(Some(now)));
            } else if raw.header.dwType == RIM_TYPEMOUSE {
                // SAFETY: dwType is RIM_TYPEMOUSE, so the mouse arm of the union is active.
                mouse_report(unsafe { raw.data.mouse }, now);
            }
        }
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The Raw Input report `lparam` (the `HRAWINPUT` of a `WM_INPUT`) names, unless it is unreadable
/// or injected (device handle 0 means `SendInput`: never ours to capture).
///
/// # Safety
///
/// `lparam` must be the `HRAWINPUT` of the `WM_INPUT` being handled.
unsafe fn physical_report(lparam: LPARAM) -> Option<RAWINPUT> {
    // SAFETY: RAWINPUT is plain data for which all-zero bytes are valid.
    let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    // SAFETY: lparam is a valid HRAWINPUT (caller); `raw` has `size` bytes.
    let got = unsafe {
        GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            (&mut raw as *mut RAWINPUT).cast(),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    (got != u32::MAX && !raw.header.hDevice.is_null()).then_some(raw)
}

/// Handles one physical mouse report: button edges while the mouse hook is away, then motion.
fn mouse_report(mouse: RAWMOUSE, now: Instant) {
    let absolute = mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0;
    // SAFETY: the button arm of the union is the one Raw Input fills in.
    let button_flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
    // Only buttons and wheel count towards a dead hook: the hook runs for those wherever the cursor
    // is, but it may stay quiet for moves while the cursor is pinned at an edge (see `hook_is_dead`).
    if button_flags != 0 {
        MOUSE_CLOCK.with(|c| c.raw.set(Some(now)));
    }
    // While swallowing the low-level hook reports the buttons; before it is installed (and after
    // it is removed) they come from here, or a drag could cross an edge.
    if button_flags & 0x3FF != 0 && !MOUSE_HOOK_ON.get() {
        CTX.with_borrow_mut(|c| {
            if let Some(ctx) = c {
                for (button, pressed) in raw_button_edges(button_flags) {
                    send(ctx, Captured::Button { button, pressed });
                    // Reaches local apps, as the hook's `edge` would record it.
                    ctx.local.deliver_locally(Held::Button(button), pressed, false);
                }
            }
        });
    }
    let (dx, dy) = if absolute {
        absolute_move(&mouse)
    } else {
        (mouse.lLastX, mouse.lLastY)
    };
    if (dx, dy) != (0, 0) {
        CTX.with_borrow_mut(|c| {
            if let Some(ctx) = c {
                send_motion(ctx, dx, dy, absolute, now);
            }
        });
    }
}

/// The move an absolute device's report amounts to: a position (0..=65535 across the screen),
/// so the change since the last one.
fn absolute_move(mouse: &RAWMOUSE) -> (i32, i32) {
    let (dx, dy) = (mouse.lLastX, mouse.lLastY);
    let screen = if mouse.usFlags & MOUSE_VIRTUAL_DESKTOP != 0 {
        virtual_screen()
    } else {
        primary_screen()
    };
    let now = (scale_abs(dx, screen.x, screen.w), scale_abs(dy, screen.y, screen.h));
    // The raw report equal to the app's own last warp is that warp coming back.
    let own = super::inject::LAST_WARP.load(Ordering::Relaxed) == (u64::from(dx as u16) << 16) | u64::from(dy as u16);
    if own {
        super::inject::LAST_WARP.store(u64::MAX, Ordering::Relaxed);
    }
    CTX.with_borrow_mut(|c| {
        c.as_mut()
            .map_or((0, 0), |ctx| abs_delta_unless_own(&mut ctx.last_abs, now, own))
    })
}

/// Sends a move of `(dx, dy)` reported at `now`, with the user's pointer settings applied.
fn send_motion(ctx: &mut HookCtx, dx: i32, dy: i32, absolute: bool, now: Instant) {
    // Raw deltas skip the user's pointer settings; apply them so a peer moves like the local cursor.
    let dt_ms = now.duration_since(ctx.last_move).as_secs_f64() * 1000.0;
    ctx.last_move = now;
    // Absolute devices already report screen pixels: no pointer curve.
    let (dx, dy) = if absolute {
        (dx, dy)
    } else {
        ctx.ballistics.apply(dx, dy, dt_ms)
    };
    let swallowing = ctx.swallow.load(Ordering::Relaxed);
    // Mid-screen and short: no need to read the cursor at all.
    if ctx.tx.skips_move(dx, dy, swallowing) {
        return;
    }
    let (x, y) = match ctx.pinned {
        Some(at) if swallowing => at,
        _ => cursor_local(),
    };
    // Far from every edge the engine has no use for a move: skip the send.
    if ctx.tx.wants_move(dx, dy, x, y, swallowing) {
        send(ctx, Captured::Moved { dx, dy, x, y });
    }
}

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
        // the flag. A newer capture replaces this watch; it is never cleared, so a successor keeps its own.
        moves.watch_idle(Some(Box::new(move || wake_while(&gone, thread_id))));
        wake(thread_id); // a change between the thread's start and the watch
        Ok(Self {
            swallow,
            thread_id,
            thread: Some(thread),
            stop,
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

/// Reads one `SmoothMouse*Curve` value: five 8-byte points whose low DWORD is 16.16 fixed
/// point. `None` if absent or not exactly 40 bytes.
fn read_curve(name: &str) -> Option<[u32; 5]> {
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
    (rc == 0 && len == 40).then(|| {
        std::array::from_fn(|i| u32::from_le_bytes([buf[i * 8], buf[i * 8 + 1], buf[i * 8 + 2], buf[i * 8 + 3]]))
    })
}

/// The user's pointer speed, "Enhance pointer precision" and curves, plus the system DPI
/// factor. Falls back to speed 10 (no scaling) when a setting cannot be read.
fn read_ballistics() -> Ballistics {
    let mut speed: i32 = 10;
    let mut accel = [0i32; 3]; // threshold1, threshold2, acceleration
    // SAFETY: SPI_GETMOUSESPEED writes one i32 and SPI_GETMOUSE three, matching the buffers.
    let (ok_speed, ok_accel) = unsafe {
        (
            SystemParametersInfoW(SPI_GETMOUSESPEED, 0, (&mut speed as *mut i32).cast(), 0),
            SystemParametersInfoW(SPI_GETMOUSE, 0, accel.as_mut_ptr().cast(), 0),
        )
    };
    if ok_speed == 0 {
        speed = 10;
    }
    // SAFETY: plain Win32 call; the process is DPI aware, so this is the real system DPI.
    let dpi = unsafe { GetDpiForSystem() };
    let dpi_factor = if dpi == 0 { 1.0 } else { 96.0 / f64::from(dpi) };
    let curve = read_curve("SmoothMouseXCurve").zip(read_curve("SmoothMouseYCurve"));
    Ballistics::new(speed, ok_accel != 0 && accel[2] != 0, dpi_factor, curve)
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

/// Forgets what the hooks could not have seen while one was gone: key edges missed in that gap
/// would leave the escape chord wrong. The "pressed locally" set is kept: a stale entry is
/// harmless, while clearing it could leave a local key stuck down (keys down at install are
/// added by [`seed_down_keys`]).
fn forget_held() {
    CTX.with_borrow_mut(|c| {
        if let Some(ctx) = c {
            ctx.chord = EscapeChord::default();
        }
    });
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
fn drain_raw_input() {
    // SAFETY: MSG is plain data for which all-zero bytes are valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: `msg` is writable; a null window takes this thread's windows, and each message is
    // dispatched to the window it names, on the thread that owns it.
    while unsafe { PeekMessageW(&mut msg, null_mut(), WM_INPUT, WM_INPUT, PM_REMOVE) } != 0 {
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
            seed_down_keys(); // keys already down must still release locally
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

/// Updates the context for a swallow change (`changed`) or a periodic check: the next absolute
/// report only says where the device is, and when swallowing starts the pointer settings are read
/// again (the user may have changed them) and the cursor's spot is kept for [`send_motion`].
fn refresh_ctx(want: bool, changed: bool) {
    let starting = want && !MOUSE_HOOK_ON.get();
    let at = starting.then(cursor_local);
    CTX.with_borrow_mut(|c| {
        let Some(ctx) = c else { return };
        if changed {
            ctx.last_abs = None;
        }
        if starting {
            ctx.ballistics = read_ballistics();
            ctx.pinned = at;
        }
        if !want {
            ctx.pinned = None;
        }
    });
}

/// Installs [`CTX`] for the capture thread.
fn install_ctx(tx: Sink, swallow: Arc<AtomicBool>) {
    CTX.with_borrow_mut(|c| {
        *c = Some(HookCtx {
            tx,
            swallow,
            local: LocalDowns::default(),
            chord: EscapeChord::default(),
            ballistics: read_ballistics(),
            last_move: Instant::now(),
            last_abs: None,
            caps: CapsTracker::new(false), // seeded by `seed_caps`, once the thread has a message queue
            pinned: None,
        })
    });
}

/// Records the keys physically down now as pressed locally: their presses predate the hook, and
/// without this their release, arriving while swallowing, would be hidden and leave Ctrl or Shift
/// down on this PC. Called while no keyboard hook is installed.
fn seed_down_keys() {
    /// `MAPVK_VK_TO_VSC_EX`: virtual key to scan code, `0xE0` in the high byte when extended.
    const MAPVK_VK_TO_VSC_EX: u32 = 4;
    CTX.with_borrow_mut(|c| {
        let Some(ctx) = c else { return };
        // 0x08..=0xFE less the generic Shift/Ctrl/Alt (0x10..=0x12): the left/right keys cover them.
        for vk in (0x08u32..=0xFE).filter(|vk| !(0x10..=0x12).contains(vk)) {
            // SAFETY: plain queries by virtual-key code; no pointers involved.
            let (down, scan) = unsafe {
                (
                    GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0,
                    MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX),
                )
            };
            if down && let Some(code) = u16::try_from(scan).ok().and_then(scan_to_code) {
                ctx.local.seed(Held::Key(code));
            }
        }
    });
}

/// Seeds the Caps Lock tracker. Only once this thread has a message queue (its window exists)
/// does `GetKeyState` stop answering from a stale snapshot; called while no keyboard hook is
/// installed, so no key can change Caps Lock between this read and the tracker starting.
fn seed_caps() {
    // SAFETY: a plain query on this thread.
    let caps = unsafe { GetKeyState(0x14) } & 1 != 0;
    CAPS.store(i8::from(caps), Ordering::Relaxed);
    CTX.with_borrow_mut(|c| {
        if let Some(ctx) = c {
            ctx.caps = CapsTracker::new(caps);
        }
    });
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
