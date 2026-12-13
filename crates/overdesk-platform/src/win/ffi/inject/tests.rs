use std::cell::{Cell, RefCell};

use super::*;
use crate::win::keymap::scan_to_code;

thread_local! {
    /// The records [`send_inputs`] kept on this test's thread, one entry per call.
    static SENT: RefCell<Vec<Vec<INPUT>>> = const { RefCell::new(Vec::new()) };
    /// Whether the next calls are refused, as Windows does for an elevated window.
    static BLOCKED: Cell<bool> = const { Cell::new(false) };
    /// Whether this test's PC has the right button as the primary one.
    pub(in crate::win::ffi) static SWAPPED: Cell<bool> = const { Cell::new(false) };
}

/// The setting [`SWAPPED`] stands for, whatever the machine that runs the tests is set to.
pub(in crate::win::ffi) fn buttons_swapped() -> bool {
    SWAPPED.get()
}

/// What `SendInput` would be given: remembers the records and says how many were injected.
pub(super) fn keep(inputs: &[INPUT]) -> u32 {
    if BLOCKED.get() {
        return 0;
    }
    SENT.with(|s| s.borrow_mut().push(inputs.to_vec()));
    inputs.len() as u32
}

/// The calls made since the last time, oldest first.
fn calls() -> Vec<Vec<INPUT>> {
    SENT.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

fn mouse(i: &INPUT) -> MOUSEINPUT {
    assert_eq!(i.r#type, INPUT_MOUSE);
    // SAFETY: the type says the mouse arm is the one set.
    unsafe { i.Anonymous.mi }
}

fn keyboard(i: &INPUT) -> KEYBDINPUT {
    assert_eq!(i.r#type, INPUT_KEYBOARD);
    // SAFETY: the type says the keyboard arm is the one set.
    unsafe { i.Anonymous.ki }
}

/// The one record of the one call made.
fn only() -> INPUT {
    let mut all = calls();
    assert_eq!((all.len(), all[0].len()), (1, 1));
    all.remove(0).remove(0)
}

#[test]
fn a_mouse_record_is_tagged_and_carries_its_fields() {
    let m = mouse(&mouse_input(-5, 7, 120, MOUSEEVENTF_WHEEL));
    assert_eq!((m.dx, m.dy, m.mouseData, m.dwFlags), (-5, 7, 120, MOUSEEVENTF_WHEEL));
    assert_eq!(m.dwExtraInfo, INJECTED_TAG);
}

#[test]
fn a_key_goes_in_by_scan_code_with_the_extended_prefix_as_a_flag() {
    let a = keyboard(&key_input(0x04, true).unwrap());
    assert_eq!((a.wVk, a.wScan, a.dwFlags), (0, 0x1E, KEYEVENTF_SCANCODE));
    assert_eq!(a.dwExtraInfo, INJECTED_TAG);
    let up = keyboard(&key_input(0x52, false).unwrap()); // Up arrow: extended
    assert_eq!(up.dwFlags, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
    assert_eq!(scan_to_code(0xE000 | up.wScan), Some(0x52));
    assert!(key_input(0xFFFF_FFFF, true).is_none(), "a code Windows has no key for");
}

#[test]
fn num_lock_and_pause_go_in_by_virtual_key() {
    let num = keyboard(&key_input(0x53, true).unwrap());
    assert_eq!((num.wVk, num.dwFlags), (VK_NUMLOCK, KEYEVENTF_EXTENDEDKEY));
    let pause = keyboard(&key_input(0x48, false).unwrap());
    assert_eq!((pause.wVk, pause.dwFlags), (VK_PAUSE, KEYEVENTF_KEYUP));
    assert_eq!((num.wScan, pause.wScan), (0x45, 0x45));
}

#[test]
fn pause_with_either_ctrl_held_is_a_whole_break_and_nothing_stays_down() {
    for ctrl in [0xE0, 0xE4] {
        let mut inj = Injector::new().unwrap();
        inj.key(ctrl, true);
        calls();
        assert!(inj.key(0x48, true));
        let brk: Vec<_> = calls()
            .concat()
            .iter()
            .map(keyboard)
            .map(|k| (k.wVk, k.wScan, k.dwFlags))
            .collect();
        let down = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY;
        assert_eq!(brk, [(0, 0x46, down), (0, 0x46, down | KEYEVENTF_KEYUP)]);
        inj.key(ctrl, false);
        assert!(inj.keys.snapshot().is_empty());
        calls();
        inj.key(0x48, true);
        assert_eq!(keyboard(&only()).wVk, VK_PAUSE, "plain again without Ctrl");
    }
}

#[test]
fn a_scroll_is_a_vertical_then_a_horizontal_wheel_record_and_only_the_used_ones() {
    let (both, n) = wheel_inputs(240, -120, ScrollUnit::Notch120);
    let (v, h) = (mouse(&both[0]), mouse(&both[1]));
    assert_eq!(n, 2);
    assert_eq!((v.dwFlags, v.mouseData as i32), (MOUSEEVENTF_WHEEL, -120));
    assert_eq!((h.dwFlags, h.mouseData as i32), (MOUSEEVENTF_HWHEEL, 240));
    let (_, n) = wheel_inputs(0, 0, ScrollUnit::Notch120);
    assert_eq!(n, 0);
    let (one, n) = wheel_inputs(0, 5, ScrollUnit::Pixel);
    assert_eq!(n, 1);
    assert_eq!(mouse(&one[0]).dwFlags, MOUSEEVENTF_WHEEL);
}

#[test]
fn moves_and_steps_are_posted_absolute_across_the_virtual_screen_and_remembered_as_our_own_warp() {
    let mut inj = Injector::new().unwrap();
    // Not the origin: the hook tests use that point, and the last warp is process-wide.
    inj.pointer(100.0, 100.0);
    let m = mouse(&only());
    assert_eq!(
        m.dwFlags,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
    );
    assert_eq!(
        LAST_WARP.load(Ordering::Relaxed),
        (u64::from(m.dx as u16) << 16) | u64::from(m.dy as u16)
    );
    // A step is a position too, counted from the last move. In this test, as the last warp is process-wide.
    let later = Instant::now() + std::time::Duration::from_secs(60); // a slow test machine is no pause
    inj.moved = Some(((100, 100), later));
    inj.pointer_by(3.0, -4.0);
    let stepped = mouse(&only());
    assert_eq!(inj.moved.unwrap().0, (103, 96));
    inj.pointer(103.0, 96.0);
    let moved = mouse(&only());
    assert_eq!((stepped.dx, stepped.dy), (moved.dx, moved.dy));
    assert_eq!(stepped.dwFlags, moved.dwFlags);
    // A refused move never happened: the next step asks the system where the cursor is.
    BLOCKED.set(true);
    inj.pointer(5.0, 5.0);
    BLOCKED.set(false);
    assert!(inj.moved.is_none());
}

#[test]
fn every_button_has_its_own_down_and_up_flags() {
    let mut inj = Injector::new().unwrap();
    let cases = [
        (Button::Left, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        (Button::Back, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
        (Button::Forward, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
    ];
    for (button, down, up, data) in cases {
        inj.button(button, true);
        let m = mouse(&only());
        assert_eq!((m.dwFlags, m.mouseData), (down, data), "{button:?} down");
        inj.button(button, false);
        let m = mouse(&only());
        assert_eq!((m.dwFlags, m.mouseData), (up, data), "{button:?} up");
    }
}

#[test]
fn a_left_handed_pc_gets_the_other_button_and_the_meant_one_stays_tracked() {
    SWAPPED.set(true);
    let mut inj = Injector::new().unwrap();
    inj.button(Button::Left, true);
    assert_eq!(mouse(&only()).dwFlags, MOUSEEVENTF_RIGHTDOWN);
    assert!(inj.buttons.contains(&Button::Left));
    inj.release_all();
    assert_eq!(mouse(&only()).dwFlags, MOUSEEVENTF_RIGHTUP);
    SWAPPED.set(false);
}

#[test]
fn a_blocked_release_stays_held_and_release_all_retries_it() {
    let mut inj = Injector::new().unwrap();
    inj.button(Button::Left, true);
    inj.key(0x04, true);
    calls();
    BLOCKED.set(true);
    inj.button(Button::Left, false);
    inj.key(0x04, false);
    assert!(
        inj.buttons.contains(&Button::Left) && inj.keys.contains(&0x04),
        "still tracked as held"
    );
    BLOCKED.set(false);
    inj.release_all();
    let flat: Vec<_> = calls().into_iter().flatten().collect();
    assert_eq!(flat.len(), 2);
    assert!(!inj.buttons.contains(&Button::Left) && !inj.keys.contains(&0x04));
}

#[test]
fn a_key_with_no_windows_scan_code_is_refused_and_not_sent() {
    let mut inj = Injector::new().unwrap();
    assert!(!inj.key(0xFFFF_FFFF, true));
    assert!(calls().is_empty());
    assert!(inj.key(0x04, true));
    assert_eq!(keyboard(&only()).wScan, 0x1E);
}

#[test]
fn a_scroll_is_capped_and_sent_in_one_call() {
    let mut inj = Injector::new().unwrap();
    inj.scroll(0, i32::MAX, ScrollUnit::Notch120, Phase::None);
    let all = calls();
    assert_eq!(all.len(), 1);
    assert_eq!(mouse(&all[0][0]).mouseData as i32, 7680, "64 notches at most");
    inj.scroll(0, 0, ScrollUnit::Pixel, Phase::None);
    assert!(calls().is_empty(), "nothing to scroll sends nothing");
}

#[test]
fn a_pinch_is_ctrl_wheel_ctrl_in_one_call_and_waits_for_a_whole_notch() {
    let mut inj = Injector::new().unwrap();
    inj.gesture(Gesture::Magnify { milli: 50 }, Phase::Changed);
    assert!(calls().is_empty(), "half a notch is not due yet");
    inj.gesture(Gesture::Magnify { milli: 50 }, Phase::Changed);
    let all = calls();
    assert_eq!(all.len(), 1);
    let call = &all[0];
    assert_eq!(call.len(), 3);
    assert_eq!(keyboard(&call[0]).dwFlags & KEYEVENTF_KEYUP, 0);
    assert_eq!(mouse(&call[1]).mouseData as i32, 120);
    assert_eq!(keyboard(&call[2]).dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
    inj.gesture(Gesture::Rotate { millideg: 9000 }, Phase::Changed);
    assert!(calls().is_empty(), "rotate has no Windows equivalent");
}

#[test]
fn a_pinch_while_the_remote_user_holds_ctrl_does_not_touch_ctrl() {
    let mut inj = Injector::new().unwrap();
    inj.key(CTRL_KEY, true);
    calls();
    inj.gesture(Gesture::Magnify { milli: 100 }, Phase::Changed);
    let all = calls();
    assert_eq!((all.len(), all[0].len()), (1, 1));
    assert_eq!(mouse(&all[0][0]).dwFlags, MOUSEEVENTF_WHEEL);
}

#[test]
fn a_blocked_pinch_keeps_ctrl_tracked_so_it_is_released() {
    let mut inj = Injector::new().unwrap();
    BLOCKED.set(true);
    inj.gesture(Gesture::Magnify { milli: 100 }, Phase::Changed);
    BLOCKED.set(false);
    assert!(inj.keys.contains(&CTRL_KEY));
    inj.release_all();
    assert_eq!(keyboard(&only()).dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
}

#[test]
fn the_cursor_is_read_inside_the_logical_desktop_box() {
    let (w, h) = crate::win::ffi::main_display_size();
    let (x, y) = Injector::cursor();
    assert!(
        (0.0..=f64::from(w)).contains(&x) && (0.0..=f64::from(h)).contains(&y),
        "{x},{y}"
    );
}

#[test]
fn text_is_typed_as_unicode_presses_and_releases_in_one_call() {
    let mut inj = Injector::new().unwrap();
    inj.text("a😀");
    let all = calls();
    assert_eq!(all.len(), 1, "one call keeps the text together");
    let got: Vec<_> = all[0]
        .iter()
        .map(|i| {
            let k = keyboard(i);
            assert_eq!((k.wVk, k.dwExtraInfo), (0, INJECTED_TAG));
            (k.wScan, k.dwFlags)
        })
        .collect();
    let (down, up) = (KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    assert_eq!(
        got,
        [
            (0x61, down),
            (0x61, up),
            (0xD83D, down),
            (0xD83D, up),
            (0xDE00, down),
            (0xDE00, up)
        ],
        "a surrogate pair is two units"
    );
    inj.text("");
    assert!(calls().is_empty(), "nothing to type sends nothing");
}
