use std::sync::mpsc::Receiver;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_INPUT, WM_NULL};

use super::super::XBUTTON1;
use super::*;

/// Installs a hook context on this test's thread; the receiver gets what the hooks send.
fn install(swallowing: bool) -> (Arc<AtomicBool>, Receiver<Captured>) {
    let (tx, rx) = Sink::channel();
    let swallow = Arc::new(AtomicBool::new(swallowing));
    install_ctx(tx, swallow.clone());
    // Plain scaling, whatever the user's pointer settings are.
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().ballistics = Ballistics::new(10, false, None));
    (swallow, rx)
}

fn sent(rx: &Receiver<Captured>) -> Vec<Captured> {
    rx.try_iter().collect()
}

/// What the keyboard hook answers for a key event: 0 passes it on, 1 consumes it.
fn key(code: i32, scan: u32, flags: u32, extra: usize) -> LRESULT {
    key_vk(code, 0, scan, flags, extra)
}

/// [`key`] with virtual key `vk`.
fn key_vk(code: i32, vk: u16, scan: u32, flags: u32, extra: usize) -> LRESULT {
    let k = KBDLLHOOKSTRUCT {
        vkCode: vk.into(),
        scanCode: scan,
        flags,
        time: 0,
        dwExtraInfo: extra,
    };
    // SAFETY: `lparam` points to a live KBDLLHOOKSTRUCT for the call, as for `HC_ACTION`.
    unsafe { keyboard_event(code, 0, (&raw const k) as LPARAM) }
}

/// What the mouse hook answers for message `msg` with `data` in `mouseData`.
fn mouse(code: i32, msg: u32, data: u32, extra: usize) -> LRESULT {
    let m = MSLLHOOKSTRUCT {
        pt: POINT { x: 0, y: 0 },
        mouseData: data,
        flags: 0,
        time: 0,
        dwExtraInfo: extra,
    };
    // SAFETY: `lparam` points to a live MSLLHOOKSTRUCT for the call, as for `HC_ACTION`.
    unsafe { mouse_event(code, msg as WPARAM, (&raw const m) as LPARAM) }
}

/// `CAPS` is process-wide: tests that write it take this one at a time.
static CAPS_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

const ACTION: i32 = HC_ACTION as i32;
/// What a hook returns to let an event go on: whatever `CallNextHookEx` answers outside a chain.
fn pass() -> LRESULT {
    // SAFETY: calling the next hook with no hook installed in this test is always allowed.
    unsafe { CallNextHookEx(null_mut(), 0, 0, 0) }
}
const CONSUME: LRESULT = 1;
const DOWN: u32 = 0;
const UP: u32 = LLKHF_UP;

#[test]
fn a_hook_call_that_is_no_action_or_is_our_own_injection_passes_unseen() {
    let (_swallow, rx) = install(true);
    assert_eq!(key(-1, 0x1E, DOWN, 0), pass());
    assert_eq!(key(ACTION, 0x1E, DOWN, INJECTED_TAG), pass());
    assert_eq!(mouse(-1, WM_LBUTTONDOWN, 0, 0), pass());
    assert_eq!(mouse(ACTION, WM_LBUTTONDOWN, 0, INJECTED_TAG), pass());
    assert!(sent(&rx).is_empty());
}

#[test]
fn consuming_is_told_apart_from_passing_on() {
    assert_ne!(pass(), CONSUME);
}

#[test]
fn with_no_capture_running_everything_passes() {
    assert_eq!(key(ACTION, 0x1E, DOWN, 0), pass());
    assert_eq!(mouse(ACTION, WM_LBUTTONDOWN, 0, 0), pass());
    assert!(!swallowing());
}

#[test]
fn keys_reach_local_apps_only_while_not_swallowing_but_a_release_always_does() {
    let (swallow, rx) = install(false);
    assert_eq!(key(ACTION, 0x1E, DOWN, 0), pass(), "A down, local");
    swallow.store(true, Ordering::Relaxed);
    assert!(swallowing());
    assert_eq!(key(ACTION, 0x1E, UP, 0), pass(), "its release must not stick");
    assert_eq!(key(ACTION, 0x30, DOWN, 0), CONSUME, "B down is for the peer");
    assert_eq!(
        key(ACTION, 0x30, UP, 0),
        CONSUME,
        "a release whose press never reached local apps stays away too"
    );
    let key = |code, pressed| Captured::Key { code, pressed };
    assert_eq!(
        sent(&rx),
        [key(0x04, true), key(0x04, false), key(0x05, true), key(0x05, false)]
    );
}

#[test]
fn keys_windows_invents_or_overdesk_does_not_know_are_not_forwarded() {
    let (swallow, rx) = install(false);
    // The Ctrl ahead of AltGr, and the extended Calculator key (0xE021).
    assert_eq!(key(ACTION, 0x21D, DOWN, 0), pass());
    assert_eq!(key(ACTION, 0x21, LLKHF_EXTENDED, 0), pass());
    swallow.store(true, Ordering::Relaxed);
    assert_eq!(key(ACTION, 0x21D, DOWN, 0), CONSUME);
    assert_eq!(key(ACTION, 0x21D, UP, 0), pass());
    assert_eq!(key(ACTION, 0x21, LLKHF_EXTENDED, 0), CONSUME);
    assert_eq!(key(ACTION, 0x21, LLKHF_EXTENDED | UP, 0), pass());
    assert!(sent(&rx).is_empty());
}

#[test]
fn a_key_another_program_injects_is_sent_only_while_swallowing() {
    let (swallow, rx) = install(false);
    assert_eq!(
        key(ACTION, 0x1E, LLKHF_INJECTED, 0),
        pass(),
        "it still reaches local apps"
    );
    assert_eq!(key(ACTION, 0x1E, LLKHF_INJECTED | UP, 0), pass());
    assert!(sent(&rx).is_empty(), "nobody is at the keyboard");
    swallow.store(true, Ordering::Relaxed);
    assert_eq!(key(ACTION, 0x1E, LLKHF_INJECTED, 0), CONSUME);
    let code = 0x04;
    assert_eq!(sent(&rx), [Captured::Key { code, pressed: true }]);
}

#[test]
fn the_escape_chord_works_with_injected_keys_while_not_swallowing() {
    let (_swallow, rx) = install(false);
    for (scan, flags) in [(0x1D, DOWN), (0x38, DOWN), (0x5B, LLKHF_EXTENDED)] {
        key(ACTION, scan, flags | LLKHF_INJECTED, 0);
    }
    assert_eq!(key(ACTION, 0x01, LLKHF_INJECTED, 0), CONSUME);
    assert_eq!(sent(&rx), [Captured::Escape]);
}

#[test]
fn text_another_program_types_is_not_read_as_scan_codes() {
    let (swallow, rx) = install(false);
    let text = |c, flags| key_vk(ACTION, VK_PACKET, u32::from(c), flags | LLKHF_INJECTED, 0);
    assert_eq!(text('1', DOWN), pass());
    assert_eq!(text('1', UP), pass());
    swallow.store(true, Ordering::Relaxed);
    assert_eq!(text('1', DOWN), CONSUME, "not typed here while the peer is driven");
    assert_eq!(text('1', UP), pass());
    assert!(sent(&rx).is_empty(), "'1' is 0x31, the scan code of N");
}

#[test]
fn extended_keys_use_the_e0_scan_code() {
    let (_swallow, rx) = install(false);
    assert_eq!(key(ACTION, 0x5B, LLKHF_EXTENDED, 0), pass()); // left Windows key
    assert_eq!(
        sent(&rx),
        [Captured::Key {
            code: 0xE3,
            pressed: true
        }]
    );
    assert_eq!(key(ACTION, 0x36, LLKHF_EXTENDED, 0), pass()); // right Shift, which is no extended key
    assert_eq!(
        sent(&rx),
        [Captured::Key {
            code: 0xE5,
            pressed: true
        }]
    );
}

#[test]
fn ctrl_alt_win_escape_takes_input_back_and_the_escape_goes_nowhere() {
    let (swallow, rx) = install(true);
    assert_eq!(key(ACTION, 0x1D, DOWN, 0), CONSUME);
    assert_eq!(key(ACTION, 0x38, DOWN, 0), CONSUME);
    assert_eq!(key(ACTION, 0x5B, LLKHF_EXTENDED, 0), CONSUME);
    sent(&rx);
    assert_eq!(
        key(ACTION, 0x01, DOWN, 0),
        CONSUME,
        "the Esc is not given to local apps"
    );
    assert_eq!(sent(&rx), [Captured::Escape], "and not forwarded as a key either");
    assert!(!swallow.load(Ordering::Relaxed));
    assert_eq!(key(ACTION, 0x01, UP, 0), CONSUME, "its release stays local too");
}

#[test]
fn caps_lock_is_tracked_from_the_keys_that_reached_the_os() {
    let _caps = CAPS_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (swallow, _rx) = install(false);
    key(ACTION, 0x3A, DOWN, 0);
    key(ACTION, 0x3A, UP, 0);
    assert!(caps_lock_on(), "a delivered press toggled it on");
    swallow.store(true, Ordering::Relaxed);
    key(ACTION, 0x3A, DOWN, 0);
    key(ACTION, 0x3A, UP, 0);
    assert!(caps_lock_on(), "a swallowed press toggled nothing");
    CAPS.store(0, Ordering::Relaxed);
    assert!(!caps_lock_on());
    CAPS.store(-1, Ordering::Relaxed);
}

#[test]
fn every_mouse_button_message_is_an_edge_and_others_are_not() {
    let edge = mouse_button_edge;
    assert_eq!(
        edge(WM_LBUTTONDOWN, 0),
        Some((
            Held::Button(Button::Left),
            true,
            Captured::Button {
                button: Button::Left,
                pressed: true
            }
        ))
    );
    for (msg, button, down) in [
        (WM_LBUTTONUP, Button::Left, false),
        (WM_RBUTTONDOWN, Button::Right, true),
        (WM_RBUTTONUP, Button::Right, false),
        (WM_MBUTTONDOWN, Button::Middle, true),
        (WM_MBUTTONUP, Button::Middle, false),
        (WM_XBUTTONDOWN, Button::Back, true),
        (WM_XBUTTONUP, Button::Back, false),
    ] {
        let held = edge(msg, XBUTTON1 as u16).map(|e| (e.0, e.1));
        assert_eq!(held, Some((Held::Button(button), down)), "{msg:#x}");
    }
    assert_eq!(
        edge(WM_XBUTTONDOWN, XBUTTON2 as u16).map(|e| e.0),
        Some(Held::Button(Button::Forward))
    );
    assert!(edge(WM_MOUSEMOVE, 0).is_none() && edge(WM_MOUSEWHEEL, 0).is_none());
}

#[test]
fn buttons_and_wheels_are_forwarded_and_consumed_only_while_swallowing() {
    let (swallow, rx) = install(false);
    assert_eq!(mouse(ACTION, WM_LBUTTONDOWN, 0, 0), pass());
    let up_120 = 120u32 << 16;
    assert_eq!(mouse(ACTION, WM_MOUSEWHEEL, up_120, 0), pass());
    assert_eq!(mouse(ACTION, WM_MOUSEMOVE, 0, 0), pass());
    swallow.store(true, Ordering::Relaxed);
    assert_eq!(
        mouse(ACTION, WM_LBUTTONUP, 0, 0),
        pass(),
        "the release of a local press"
    );
    assert_eq!(mouse(ACTION, WM_RBUTTONDOWN, 0, 0), CONSUME);
    let left_120 = (-120i16 as u16 as u32) << 16;
    assert_eq!(mouse(ACTION, WM_MOUSEHWHEEL, left_120, 0), CONSUME);
    assert_eq!(mouse(ACTION, WM_MOUSEMOVE, 0, 0), CONSUME, "the cursor stays put");
    assert_eq!(mouse(ACTION, WM_NULL, 0, 0), pass(), "a message nobody knows");
    let scroll = |dx, dy| Captured::Scroll {
        dx,
        dy,
        unit: ScrollUnit::Notch120,
        phase: Phase::None,
    };
    let button = |button, pressed| Captured::Button { button, pressed };
    assert_eq!(
        sent(&rx),
        [
            button(Button::Left, true),
            scroll(0, 120),
            button(Button::Left, false),
            button(Button::Right, true),
            scroll(-120, 0),
        ]
    );
}

#[test]
fn the_hook_wrappers_keep_a_panic_out_of_windows_and_hand_control_back() {
    // The plain path: the wrappers return what the bodies do.
    // SAFETY: not an action call, so no structure is read.
    assert_eq!(unsafe { keyboard_hook(-1, 0, 0) }, pass());
    // SAFETY: as above.
    assert_eq!(unsafe { mouse_hook(-1, 0, 0) }, pass());
    // SAFETY: default handling for a message nobody uses.
    assert_eq!(unsafe { raw_input_window(null_mut(), WM_NULL, 0, 0) }, 0);
    // A WM_INPUT whose handle is not one: unreadable, so ignored.
    // SAFETY: GetRawInputData rejects a bad handle.
    assert_eq!(unsafe { raw_input_message(null_mut(), WM_INPUT, 0, 0) }, 0);
    // A panicking body is what `hook_panicked` answers: control comes back to this PC.
    let (swallow, rx) = install(true);
    hook_panicked("keyboard");
    assert!(!swallow.load(Ordering::Relaxed));
    assert_eq!(sent(&rx), [Captured::Escape]);
    hook_panicked("mouse");
    assert!(sent(&rx).is_empty(), "once per swallow");
}

#[test]
fn the_secure_desktop_check_leaves_a_swallow_alone_on_our_own_desktop() {
    let (swallow, rx) = install(false);
    escape_if_secure_desktop();
    swallow.store(true, Ordering::Relaxed);
    escape_if_secure_desktop();
    assert!(swallow.load(Ordering::Relaxed), "the input desktop is ours here");
    assert!(sent(&rx).is_empty());
}

/// A report of a relative mouse that moved by `(dx, dy)`.
fn relative(dx: i32, dy: i32) -> RAWMOUSE {
    // SAFETY: RAWMOUSE is plain data for which all-zero bytes are valid.
    let mut m: RAWMOUSE = unsafe { std::mem::zeroed() };
    m.lLastX = dx;
    m.lLastY = dy;
    m
}

/// What a move of `d` pixels becomes at the logical point `at` on this PC's own monitors (unchanged at 100%).
fn logical(at: (i32, i32), (dx, dy): (i32, i32)) -> (i32, i32) {
    let (fx, fy) = screens().map.delta(at, dx, dy);
    Subpixel::default().feed(fx, fy)
}

#[test]
fn a_relative_move_is_forwarded_at_the_spot_the_cursor_is_held() {
    let (_swallow, rx) = install(true);
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().pinned = Some((40, 50)));
    mouse_report(relative(7, -3), false, Instant::now());
    let (dx, dy) = logical((40, 50), (7, -3));
    assert_eq!(sent(&rx), [Captured::Moved { dx, dy, x: 40, y: 50 }]);
    mouse_report(relative(0, 0), false, Instant::now());
    assert!(sent(&rx).is_empty(), "no movement, nothing to say");
}

#[test]
fn an_absolute_device_reports_the_change_since_its_last_position() {
    let (_swallow, rx) = install(true);
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().pinned = Some((0, 0)));
    let at = |x: i32| {
        let mut m = relative(x, 0);
        m.usFlags = MOUSE_MOVE_ABSOLUTE;
        m
    };
    mouse_report(at(0), false, Instant::now());
    mouse_report(at(65535), false, Instant::now());
    let screen = primary_screen();
    let moved = scale_abs(65535, screen.x, screen.w) - scale_abs(0, screen.x, screen.w);
    assert_eq!(
        sent(&rx),
        [Captured::Moved {
            dx: logical((0, 0), (moved, 0)).0,
            dy: 0,
            x: 0,
            y: 0
        }]
    );
}

#[test]
fn button_edges_come_from_raw_input_while_the_mouse_hook_is_away() {
    let (_swallow, rx) = install(false);
    let mut m = relative(0, 0);
    m.Anonymous.Anonymous.usButtonFlags = 0x1 | 0x2; // left down, left up
    mouse_report(m, false, Instant::now());
    let b = |pressed| Captured::Button {
        button: Button::Left,
        pressed,
    };
    assert_eq!(sent(&rx), [b(true), b(false)]);
    MOUSE_HOOK_ON.set(true);
    mouse_report(m, false, Instant::now());
    MOUSE_HOOK_ON.set(false);
    assert!(sent(&rx).is_empty(), "the hook reports them while it is installed");
}

#[test]
fn raw_buttons_mean_what_the_hook_says_on_a_left_handed_pc() {
    use super::super::inject::tests::SWAPPED;
    let (_swallow, rx) = install(false);
    let mut m = relative(0, 0);
    m.Anonymous.Anonymous.usButtonFlags = 0x1; // left down
    SWAPPED.set(true);
    mouse_report(m, false, Instant::now());
    mouse_report(m, true, Instant::now());
    SWAPPED.set(false);
    let b = |button| Captured::Button { button, pressed: true };
    assert_eq!(
        sent(&rx),
        [b(Button::Right), b(Button::Left)],
        "a mouse's is swapped, a touchpad's already was"
    );
}

#[test]
fn a_report_without_a_device_is_taken_only_from_a_touchpad() {
    let report = |kind, device: usize, extra: usize, flags| {
        // SAFETY: RAWINPUT is plain data for which all-zero bytes are valid.
        let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
        raw.header.dwType = kind;
        raw.header.hDevice = device as _;
        if kind == RIM_TYPEMOUSE {
            raw.data.mouse = relative(1, 0);
            raw.data.mouse.ulExtraInformation = extra as u32;
            raw.data.mouse.usFlags = flags;
        }
        is_physical(&raw)
    };
    assert!(report(RIM_TYPEKEYBOARD, 1, 0, 0) && report(RIM_TYPEMOUSE, 1, 0, MOUSE_MOVE_ABSOLUTE));
    assert!(!report(RIM_TYPEKEYBOARD, 0, 0, 0), "an injected key");
    assert!(!report(RIM_TYPEMOUSE, 0, INJECTED_TAG, 0), "our own");
    assert!(
        report(RIM_TYPEMOUSE, 0, 0, 0),
        "a touchpad, now that the tag is known to arrive"
    );
    assert!(!report(RIM_TYPEMOUSE, 0, 0, MOUSE_MOVE_ABSOLUTE), "an injected move");
}

#[test]
fn a_swallow_change_pins_the_cursor_and_forgets_the_last_absolute_position() {
    let (_swallow, _rx) = install(true);
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().last_abs = Some((1, 2)));
    refresh_ctx(true, true);
    let (pinned, last) = CTX.with_borrow(|c| c.as_ref().map(|c| (c.pinned, c.last_abs)).unwrap());
    assert_eq!(last, None);
    assert!(pinned.is_some());
    refresh_ctx(false, false);
    assert_eq!(CTX.with_borrow(|c| c.as_ref().unwrap().pinned), None);
}

#[test]
fn forgetting_held_keys_starts_the_escape_chord_over() {
    let (_swallow, _rx) = install(true);
    CTX.with_borrow_mut(|c| {
        let chord = &mut c.as_mut().unwrap().chord;
        for code in [0xE0, 0xE2, 0xE3] {
            chord.key(code, true);
        }
    });
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().local.swallow_until_release(Held::Key(0x29)));
    forget_held();
    assert!(
        CTX.with_borrow_mut(|c| c.as_mut().unwrap().local.deliver_locally(Held::Key(0x29), true, false)),
        "the chord's Esc was let go unseen, so the next one is ordinary"
    );
    assert!(
        !CTX.with_borrow_mut(|c| c.as_mut().unwrap().chord.key(0x29, true)),
        "Esc alone is no chord"
    );
}

#[test]
fn seeding_reads_caps_lock_from_the_system_and_leaves_the_tracker_to_the_hook() {
    let _caps = CAPS_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_swallow, _rx) = install(false);
    seed_held();
    seed_caps();
    // SAFETY: a plain query on this thread.
    let on = unsafe { GetKeyState(0x14) } & 1 != 0;
    assert_eq!(CAPS.load(Ordering::Relaxed), i8::from(on));
    CAPS.store(-1, Ordering::Relaxed);
}

#[test]
fn the_pointer_settings_read_give_a_positive_scale_and_a_missing_curve_is_none() {
    assert_eq!(thread::read_curve("OverdeskNoSuchValue"), None);
    let (dx, dy) = thread::read_ballistics().apply(100, 0, 1000.0);
    assert!(dx > 0 && dy == 0, "{dx},{dy}");
}

#[test]
fn a_wake_reaches_a_live_capture_thread_and_not_one_that_has_ended() {
    use windows_sys::Win32::UI::WindowsAndMessaging::PeekMessageW;
    let peek = || {
        // SAFETY: MSG is plain data for which all-zero bytes are valid.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: `msg` is writable; thread messages have no window.
        unsafe { PeekMessageW(&mut msg, null_mut(), WM_SWALLOW_CHANGED, WM_SWALLOW_CHANGED, PM_REMOVE) != 0 }
    };
    assert!(!peek(), "this also gives the thread its message queue");
    wake_self();
    assert!(peek());
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    let alive = Arc::new(());
    wake_while(&Arc::downgrade(&alive), me);
    assert!(peek());
    let gone = Arc::downgrade(&Arc::new(()));
    wake_while(&gone, me);
    assert!(!peek(), "its id may belong to someone else by now");
}

#[test]
fn a_curve_value_is_five_points_of_exactly_forty_bytes() {
    let mut bytes = [0u8; 40];
    for i in 0..5 {
        bytes[i * 8..i * 8 + 4].copy_from_slice(&(0x10000u32 * i as u32).to_le_bytes());
        bytes[i * 8 + 4] = 0xFF; // the high DWORD is not part of the point
    }
    assert_eq!(curve_points(&bytes), Some([0, 0x10000, 0x20000, 0x30000, 0x40000]));
    assert_eq!(curve_points(&bytes[..39]), None);
    assert_eq!(curve_points(&[]), None);
}

#[test]
fn the_pointer_model_falls_back_to_plain_scaling_and_leaves_the_dpi_to_the_monitor() {
    let plain = Ballistics::new(10, false, None);
    assert_eq!(ballistics_from(None, None, None), plain, "nothing readable");
    assert_eq!(
        ballistics_from(Some(10), Some([6, 10, 0]), None),
        plain,
        "acceleration off"
    );
    assert_eq!(ballistics_from(Some(20), None, None), Ballistics::new(20, false, None));
    let curve = Some(([0, 1, 2, 3, 4], [0, 2, 4, 6, 8]));
    assert_eq!(
        ballistics_from(Some(10), Some([6, 10, 1]), curve),
        Ballistics::new(10, true, curve)
    );
}

#[test]
fn a_hook_body_that_panics_passes_the_event_on() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_MOUSEMOVE};
    let k = KBDLLHOOKSTRUCT {
        vkCode: VK_PACKET.into(),
        scanCode: 0x41,
        flags: 0,
        time: 0,
        dwExtraInfo: 0,
    };
    let m = MSLLHOOKSTRUCT {
        pt: POINT { x: 0, y: 0 },
        mouseData: 0,
        flags: 0,
        time: 0,
        dwExtraInfo: 0,
    };
    // Holding the hook state makes the bodies' own borrow of it panic; the escape only tries it.
    let (kb, ms) = CTX.with_borrow_mut(|_| {
        // SAFETY: each `lparam` points to a live structure of the kind `HC_ACTION` promises.
        unsafe {
            (
                keyboard_hook(ACTION, WM_KEYDOWN as WPARAM, (&raw const k) as LPARAM),
                mouse_hook(ACTION, WM_MOUSEMOVE as WPARAM, (&raw const m) as LPARAM),
            )
        }
    });
    assert_eq!((kb, ms), (pass(), pass()), "on a panic the event goes to the next hook");
}

#[test]
fn an_engine_that_is_gone_turns_swallowing_off() {
    let (swallow, rx) = install(true);
    drop(rx);
    CTX.with_borrow(|c| send(c.as_ref().unwrap(), Captured::Escape));
    assert!(!swallow.load(Ordering::Relaxed), "local input comes back");
}

#[test]
fn without_a_capture_on_this_thread_raw_reports_and_resets_do_nothing() {
    let _caps = CAPS_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::thread::spawn(|| {
        let mut m = relative(3, 4);
        m.Anonymous.Anonymous.usButtonFlags = 0x1; // left down
        mouse_report(m, false, Instant::now());
        forget_held();
        seed_caps();
        assert!(CTX.with_borrow(Option::is_none), "nothing was made up");
    })
    .join()
    .unwrap();
    CAPS.store(-1, Ordering::Relaxed);
}

#[test]
fn an_absolute_report_for_the_virtual_desktop_spans_every_monitor() {
    let (_swallow, rx) = install(true);
    CTX.with_borrow_mut(|c| c.as_mut().unwrap().pinned = Some((0, 0)));
    let at = |x: i32| {
        let mut m = relative(x, 0);
        m.usFlags = MOUSE_MOVE_ABSOLUTE | MOUSE_VIRTUAL_DESKTOP;
        m
    };
    mouse_report(at(0), false, Instant::now());
    mouse_report(at(65535), false, Instant::now());
    let screen = virtual_screen();
    let moved = scale_abs(65535, screen.x, screen.w) - scale_abs(0, screen.x, screen.w);
    assert_eq!(
        sent(&rx),
        [Captured::Moved {
            dx: logical((0, 0), (moved, 0)).0,
            dy: 0,
            x: 0,
            y: 0
        }]
    );
}

#[test]
fn a_slow_move_worth_less_than_a_pixel_sends_nothing_yet() {
    let (_swallow, rx) = install(true);
    CTX.with_borrow_mut(|c| {
        let ctx = c.as_mut().unwrap();
        ctx.ballistics = Ballistics::new(1, false, None); // the slowest pointer speed
        ctx.pinned = Some((40, 50));
    });
    mouse_report(relative(1, 0), false, Instant::now());
    assert!(sent(&rx).is_empty());
}

#[test]
fn moves_the_filter_does_not_want_are_dropped_before_or_after_the_cursor_is_read() {
    use crate::input::{MoveFilter, Rect};
    let (_swallow, rx) = install(false);
    let filter = Arc::new(MoveFilter::default());
    CTX.with_borrow_mut(|c| {
        let ctx = c.as_mut().unwrap();
        ctx.tx = ctx.tx.clone().with_move_filter(filter.clone());
    });
    filter.set_idle(true);
    mouse_report(relative(5, 0), false, Instant::now());
    assert!(sent(&rx).is_empty(), "nobody listens: dropped unread");
    filter.set_idle(false);
    filter.set(Some(&[Rect {
        x: -20000,
        y: -20000,
        w: 40000,
        h: 40000,
    }]));
    mouse_report(relative(1, 0), false, Instant::now());
    assert_eq!(
        sent(&rx).len(),
        1,
        "the first mid-screen move goes through, at the real cursor"
    );
    // Too long to skip unread, yet it ends mid-screen within 125 ms of the last one.
    mouse_report(relative(30000, 0), false, Instant::now());
    assert!(sent(&rx).is_empty());
}

#[test]
fn seeding_marks_what_is_down_as_pressed_locally_so_its_release_passes_while_swallowing() {
    let (_swallow, _rx) = install(true);
    // VK_LBUTTON and VK_LCONTROL.
    seed_held_from(|vk| matches!(vk, 0x01 | 0xA2), false);
    let passes = |held| CTX.with_borrow_mut(|c| c.as_mut().unwrap().local.deliver_locally(held, false, true));
    assert!(passes(Held::Button(Button::Left)));
    assert!(passes(Held::Key(0xE0)), "left Ctrl");
    assert!(!passes(Held::Key(0x04)), "a key that was not down stays with the peer");
}
