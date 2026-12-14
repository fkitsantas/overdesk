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
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, MapVirtualKeyW, VK_PACKET};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWMOUSE, RID_INPUT, RIDEV_INPUTSINK,
    RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DefWindowProcW, DispatchMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED,
    LLKHF_INJECTED, LLKHF_UP, MSG, MSLLHOOKSTRUCT, PM_REMOVE, PeekMessageW, PostThreadMessageW, SPI_GETMOUSE,
    SPI_GETMOUSESPEED, SetTimer, SetWindowsHookExW, SystemParametersInfoW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_APP, WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use super::display::{cursor_local, cursor_pixels, ensure_dpi_aware, primary_screen, screens, virtual_screen};
use super::window::{message_window, pump, quit_thread};
use super::{Captured, INJECTED_TAG, WinError, XBUTTON2, wide};
use crate::input::{
    CAPS_CODE, EscapeChord, Held, IdleGuard, LocalDowns, Sink, Subpixel, abs_delta_unless_own, passes_unforwarded,
    scale_abs,
};
use crate::win::events::{
    Ballistics, CapsTracker, held_buttons, hook_is_dead, is_fake_modifier_scan, is_touchpad_report, raw_button_edges,
    swap_buttons,
};
use crate::win::keymap::scan_to_code;

mod thread;

pub use thread::Capture;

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
    /// ignores the position while driving), so a move does not ask Windows for it. Logical, like
    /// everything this adapter reports.
    pinned: Option<(i32, i32)>,
    /// The fraction of a logical unit a motion's scaling left over, carried to the next one.
    carry: Subpixel,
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
/// swallow flag. A post fails only on a full queue (10,000 messages), which this thread's own
/// loop never lets build up; while listeners run, the periodic check would also catch up within
/// a second.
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
/// An edge another program `injected` is sent only while swallowing: a remapped key or the on-screen
/// keyboard drives the peer, but a text expander must not take a driven PC back from the peer.
fn edge(ctx: &mut HookCtx, held: Held, down: bool, captured: Captured, injected: bool) -> bool {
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
    } else if !injected || ctx.swallow.load(Ordering::Relaxed) {
        send(ctx, captured);
    }
    let swallowing = ctx.swallow.load(Ordering::Relaxed);
    ctx.local.deliver_locally(held, down, swallowing)
}

/// `WH_KEYBOARD_LL` hook procedure. Forwards key edges (another program's only while swallowing,
/// see [`edge`]) and returns a non-zero value to consume the key while swallowing; our own injected
/// keys (tagged with [`INJECTED_TAG`]) and non-`HC_ACTION` calls go straight to the next hook.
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
    // never forward or track them. Nor is text another program types (VK_PACKET), whose scan code
    // field holds a character.
    if k.vkCode == u32::from(VK_PACKET) || is_fake_modifier_scan(k.scanCode) {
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
            let deliver = edge(ctx, Held::Key(code_), down, key, k.flags & LLKHF_INJECTED != 0);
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
            (_, Some((held, down, captured))) => edge(ctx, held, down, captured, false),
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
                mouse_report(unsafe { raw.data.mouse }, raw.header.hDevice.is_null(), now);
            }
        }
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Whether [`INJECTED_TAG`] has been seen in Raw Input; see [`is_touchpad_report`]. For the whole process:
/// a new capture thread need not learn it again.
static TAG_SEEN: AtomicBool = AtomicBool::new(false);

/// Whether `raw` is the user's input, not injected. A device handle says so; without one a key is
/// injected (`SendInput`), and a mouse report may still be a precision touchpad's.
fn is_physical(raw: &RAWINPUT) -> bool {
    if !raw.header.hDevice.is_null() {
        return true;
    }
    if raw.header.dwType != RIM_TYPEMOUSE {
        return false;
    }
    // SAFETY: dwType is RIM_TYPEMOUSE, so the mouse arm of the union is active.
    let mouse = unsafe { raw.data.mouse };
    let tagged = mouse.ulExtraInformation as usize == INJECTED_TAG;
    if tagged {
        TAG_SEEN.store(true, Ordering::Relaxed);
    }
    is_touchpad_report(
        tagged,
        mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0,
        super::inject::INJECTED.load(Ordering::Relaxed),
        TAG_SEEN.load(Ordering::Relaxed),
    )
}

/// The Raw Input report `lparam` (the `HRAWINPUT` of a `WM_INPUT`) names, unless it is unreadable
/// or injected (see [`is_physical`]).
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
    (got != u32::MAX && is_physical(&raw)).then_some(raw)
}

/// Handles one physical mouse report: button edges while the mouse hook is away, then motion.
/// `touchpad`: it came without a device handle.
fn mouse_report(mouse: RAWMOUSE, touchpad: bool, now: Instant) {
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
        // The hook reports what a button means, so the same here; a touchpad's are swapped already.
        let swapped = !touchpad && super::inject::buttons_swapped();
        CTX.with_borrow_mut(|c| {
            if let Some(ctx) = c {
                for (button, pressed) in raw_button_edges(button_flags) {
                    let button = swap_buttons(button, swapped);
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
    // Clearing by compare-exchange: a warp the injector stores meanwhile is never wiped.
    let echo = (u64::from(dx as u16) << 16) | u64::from(dy as u16);
    let own = super::inject::LAST_WARP
        .compare_exchange(echo, u64::MAX, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok();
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
    // Mid-screen and short: no need to read the cursor at all. (A pixel is never larger than a
    // logical unit here, so judging the step in pixels only keeps more, never less.)
    if ctx.tx.skips_move(dx, dy, swallowing) {
        return;
    }
    // One read of the cached map serves both the cursor and the delta: this runs per mouse report.
    let map = screens().map;
    let (x, y) = match ctx.pinned {
        Some(at) if swallowing => at,
        _ => map.logical_point(cursor_pixels()),
    };
    // Pixels to logical units by the monitor the cursor is on, whose remainder rolls over.
    let (fx, fy) = map.delta((x, y), dx, dy);
    let (dx, dy) = ctx.carry.feed(fx, fy);
    if (dx, dy) == (0, 0) {
        return;
    }
    // Far from every edge the engine has no use for a move: skip the send.
    if ctx.tx.wants_move(dx, dy, x, y, swallowing) {
        send(ctx, Captured::Moved { dx, dy, x, y });
    }
}

/// The five 16.16 fixed-point points of a `SmoothMouse*Curve` value: five 8-byte points whose low
/// DWORD counts. `None` unless the value is exactly 40 bytes.
fn curve_points(bytes: &[u8]) -> Option<[u32; 5]> {
    (bytes.len() == 40).then(|| {
        std::array::from_fn(|i| {
            u32::from_le_bytes([bytes[i * 8], bytes[i * 8 + 1], bytes[i * 8 + 2], bytes[i * 8 + 3]])
        })
    })
}

/// The pointer model from what the system reported: the speed slider (`None`: unreadable, so 10, no
/// scaling), `SPI_GETMOUSE`'s `[threshold1, threshold2, acceleration]` (`None`: unreadable) and the
/// curves. No DPI factor: `send_motion` divides by the scale of the monitor the cursor is on, the one
/// DPI division (this model used to divide by the system DPI, which on uniform-DPI PCs is the same).
fn ballistics_from(speed: Option<i32>, accel: Option<[i32; 3]>, curve: Option<([u32; 5], [u32; 5])>) -> Ballistics {
    Ballistics::new(speed.unwrap_or(10), accel.is_some_and(|a| a[2] != 0), curve)
}

/// Forgets what the hooks could not have seen while one was gone: key edges missed in that gap
/// would leave the escape chord wrong and its Esc swallowed. The "pressed locally" set is kept: a stale entry is
/// harmless, while clearing it could leave a local key stuck down (what is down at install is
/// added by [`seed_held`]).
fn forget_held() {
    CTX.with_borrow_mut(|c| {
        if let Some(ctx) = c {
            ctx.chord = EscapeChord::default();
            ctx.local.forget_swallowed();
        }
    });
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
            ctx.ballistics = thread::read_ballistics();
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
            ballistics: thread::read_ballistics(),
            last_move: Instant::now(),
            last_abs: None,
            caps: CapsTracker::new(false), // seeded by `seed_caps`, once the thread has a message queue
            pinned: None,
            carry: Subpixel::default(),
        })
    });
}

/// Records the keys and mouse buttons physically down now as pressed locally: their presses predate
/// the hook, and without this their release, arriving while swallowing, would be hidden and leave
/// Ctrl, Shift or a button down on this PC. Called while no keyboard hook is installed.
fn seed_held() {
    // SAFETY: a plain query by virtual-key code; no pointers involved.
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0;
    seed_held_from(down, super::inject::buttons_swapped());
}

/// [`seed_held`] with `down` telling which virtual keys are held, and `swapped` the button setting.
fn seed_held_from(down: impl Fn(i32) -> bool + Copy, swapped: bool) {
    /// `MAPVK_VK_TO_VSC_EX`: virtual key to scan code, `0xE0` in the high byte when extended.
    const MAPVK_VK_TO_VSC_EX: u32 = 4;
    CTX.with_borrow_mut(|c| {
        let Some(ctx) = c else { return };
        for button in held_buttons(down, swapped) {
            ctx.local.seed(Held::Button(button));
        }
        // 0x08..=0xFE less the generic Shift/Ctrl/Alt (0x10..=0x12): the left/right keys cover them.
        for vk in (0x08u32..=0xFE).filter(|vk| !(0x10..=0x12).contains(vk)) {
            // SAFETY: a plain table query by virtual-key code; no pointers involved.
            let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            if down(vk as i32)
                && let Some(code) = u16::try_from(scan).ok().and_then(scan_to_code)
            {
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

#[cfg(test)]
mod tests;
