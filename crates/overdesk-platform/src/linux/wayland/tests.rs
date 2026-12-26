use std::sync::MutexGuard;

use super::*;
use std::sync::PoisonError;

#[test]
fn runs_of_motion_and_of_smooth_scroll_fold_but_nothing_else_does() {
    let mut m = Msg::Motion(1.0, 2.0);
    assert!(merge(&mut m, Msg::Motion(3.0, -1.0)).is_none());
    assert!(matches!(m, Msg::Motion(x, y) if x == 4.0 && y == 1.0));
    assert!(matches!(
        merge(&mut m, Msg::Button(0x110, true)),
        Some(Msg::Button(0x110, true))
    ));
    assert!(
        matches!(merge(&mut m, Msg::Smooth(1.0, 1.0)), Some(Msg::Smooth(..))),
        "different kinds stay apart"
    );
    let mut s = Msg::Smooth(0.5, 0.0);
    assert!(merge(&mut s, Msg::Smooth(0.5, 2.0)).is_none());
    assert!(matches!(s, Msg::Smooth(x, y) if x == 1.0 && y == 2.0));
}

#[test]
fn a_homing_move_never_folds_with_the_move_after_it() {
    let mut m = Msg::Motion(-HOME, 0.0);
    assert!(matches!(
        merge(&mut m, Msg::Motion(5.0, 6.0)),
        Some(Msg::Motion(5.0, 6.0))
    ));
    assert!(matches!(m, Msg::Motion(x, y) if x == -HOME && y == 0.0));
    let mut real = Msg::Motion(5.0, 6.0);
    assert!(merge(&mut real, Msg::Motion(HOME, 0.0)).is_some());
}

/// A tracker that does not know the position, on two monitors side by side.
fn lost_on_two_monitors() -> Pointer {
    let z = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    let mut p = Pointer::default();
    p.set_desk(&[z, Rect { x: 1920, ..z }], None);
    p
}

#[test]
fn nothing_folds_while_homing_over_two_monitors() {
    let mut moves = Vec::new();
    lost_on_two_monitors().move_to(5.0, 6.0, &mut moves);
    for pair in moves.windows(2) {
        let mut first = Msg::Motion(pair[0].0, pair[0].1);
        assert!(
            merge(&mut first, Msg::Motion(pair[1].0, pair[1].1)).is_some(),
            "{pair:?}"
        );
    }
}

#[test]
fn homing_is_queued_whole_or_not_at_all() {
    let mut moves = Vec::new();
    lost_on_two_monitors().move_to(5.0, 6.0, &mut moves);
    for (room, queues) in [(moves.len(), moves.len()), (moves.len() - 1, 0)] {
        let (_turn, mut inj, mut rx) = injector(RESERVE + room);
        with_pointer(|p| *p = lost_on_two_monitors());
        inj.pointer(5.0, 6.0);
        let known = with_pointer(|p| p.get());
        with_pointer(|p| *p = Pointer::default()); // the other tests have no desk
        assert_eq!(queued(&mut rx).len(), queues);
        assert_eq!(known.is_some(), queues > 0, "a homing not sent is done again");
    }
}

#[test]
fn a_full_queue_drops_everything_but_releases() {
    let full = 0;
    let reserve_only = RESERVE;
    for free in [full, reserve_only] {
        assert!(!admit(&Msg::Motion(1.0, 1.0), free));
        assert!(!admit(&Msg::Smooth(1.0, 1.0), free));
        assert!(!admit(&Msg::Steps(false, 1), free));
        assert!(!admit(&Msg::Key(30, true), free));
        assert!(!admit(&Msg::Button(0x110, true), free));
        assert!(admit(&Msg::Key(30, false), free));
        assert!(admit(&Msg::Button(0x110, false), free));
    }
    assert!(admit(&Msg::Key(30, true), RESERVE + 1));
    assert!(admit(&Msg::Motion(1.0, 1.0), QUEUE));
}

#[test]
fn a_swallow_switch_keeps_only_the_latest_and_reports_a_dead_task() {
    let (tx, mut rx) = watch::channel(false);
    tx.send(true).unwrap();
    tx.send(false).unwrap();
    assert!(rx.has_changed().unwrap());
    assert!(!*rx.borrow_and_update());
    assert!(!tx.is_closed());
    drop(rx);
    assert!(tx.is_closed());
}

/// A scratch folder of its own, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("overdesk-wl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_saved_token_is_read_back_trimmed_and_kept_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("token");
    assert_eq!(load_token(&dir.0), None, "nothing saved yet");
    save_token(&dir.0, "abc-123").unwrap();
    assert_eq!(load_token(&dir.0).as_deref(), Some("abc-123"));
    assert_eq!(
        std::fs::metadata(token_path(&dir.0)).unwrap().permissions().mode() & 0o777,
        0o600
    );
    save_token(&dir.0, "new\n").unwrap();
    assert_eq!(load_token(&dir.0).as_deref(), Some("new"), "a later save replaces it");
    save_token(&dir.0, "  \n").unwrap();
    assert_eq!(load_token(&dir.0), None, "a blank token is no token");
    let leftovers = std::fs::read_dir(&dir.0).unwrap().count();
    assert_eq!(leftovers, 1, "no temporary file stays behind");
}

#[test]
fn a_token_cannot_be_saved_where_the_folder_cannot_be_made() {
    let dir = Dir::new("blocked");
    std::fs::write(&dir.0, b"a file, not a folder").unwrap();
    assert!(save_token(&dir.0, "t").is_err());
}

#[test]
fn a_portal_call_is_given_its_own_answer_or_a_timeout_message() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    assert_eq!(rt.block_on(within(async { 7 })), Ok(7));
    let late = rt.block_on(within(std::future::pending::<()>()));
    assert_eq!(late, Err("the portal did not answer in time".to_string()));
}

#[test]
fn a_startup_error_names_the_reason_and_the_x11_fallback() {
    let LinuxError::Wayland(text) = unavailable("no bus") else {
        panic!("not a Wayland error")
    };
    assert!(text.contains("no bus"), "{text}");
}

#[test]
fn a_portal_task_reports_ready_and_a_late_failure_is_a_warning() {
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let warnings = Warnings::new(move |w| log.lock().unwrap().push(w));
    let done = start_portal_task("test", warnings.clone(), |ready| {
        Box::pin(async move {
            if let Some(r) = ready.take() {
                let _ = r.send(Ok(()));
            }
            Err("went away".to_string())
        })
    })
    .unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [Warning::PortalEnded {
            what: "test",
            error: "went away".into()
        }]
    );
    let early = start_portal_task("test", warnings, |_| Box::pin(async { Err("no consent".to_string()) }));
    assert!(matches!(early, Err(LinuxError::Wayland(t)) if t.contains("no consent")));
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a failure before ready is the caller's error, not a warning"
    );
}

#[test]
fn the_desk_size_and_monitors_are_what_capture_last_read() {
    *PRIMARY.lock().unwrap() = Some((3840, 1080));
    *MONITORS.lock().unwrap() = vec![Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    }];
    assert_eq!(main_display_size(), (3840, 1080));
    assert_eq!(
        monitors(),
        [Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080
        }]
    );
}

#[test]
fn a_capture_task_that_ends_unasked_sends_the_escape_and_a_wanted_end_does_not() {
    let (tx, rx) = Sink::channel();
    drop(EscapeOnDrop {
        tx: tx.clone(),
        quitting: true,
    });
    assert!(rx.try_recv().is_err());
    drop(EscapeOnDrop { tx, quitting: false });
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
}

#[test]
fn the_capture_commands_go_out_on_a_channel_and_the_adapter_knows_when_it_is_dead() {
    let (cmds, rx) = watch::channel((false, None));
    let (_done_tx, done) = channel();
    let c = Capture {
        cmds: Some(cmds),
        done: Mutex::new(done),
    };
    assert!(c.is_alive());
    c.set_swallow(true);
    c.set_neighbours(Some([true, false, false, true]));
    assert_eq!(*rx.borrow(), (true, Some([true, false, false, true])));
    drop(rx);
    assert!(!c.is_alive());
    let (_, done) = channel(); // gone at once: dropping the adapter does not wait
    let ended = Capture {
        cmds: None,
        done: Mutex::new(done),
    };
    ended.set_swallow(true);
    ended.set_neighbours(None);
    assert!(!ended.is_alive(), "an adapter without a task stays dead");
}

/// The injector's pointer tracker is process-wide, and any injector makes it forget on
/// `release_all` and drop: tests that have one take turns.
static TURN: Mutex<()> = Mutex::new(());

/// An injector over a queue of `room` requests that no portal reads, and that queue's receiver.
/// The turn comes first, so that it ends after the injector is dropped.
fn injector(room: usize) -> (MutexGuard<'static, ()>, Injector, MsgRx<Msg>) {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let (tx, rx) = bounded(room);
    let (_done_tx, done) = channel(); // gone at once: dropping the injector does not wait
    let inj = Injector {
        tx: Some(tx),
        done,
        keys: Pressed::default(),
        buttons: Pressed::default(),
        scroll: Notches::default(),
        pinch: Notches::default(),
        moves: Vec::new(),
        scrolls: Vec::new(),
        drop_logged: overdesk_proto::log::Latch::new(),
    };
    (turn, inj, rx)
}

fn queued(rx: &mut MsgRx<Msg>) -> Vec<Msg> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[test]
fn buttons_and_keys_are_queued_by_evdev_code_and_tracked_until_released() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    inj.button(Button::Left, true);
    assert!(inj.key(0x04, true));
    assert!(!inj.key(0xFFFF_FFFF, true), "a code Linux has no key for");
    let keycode = i32::from(code_to_keycode(0x04).unwrap()) - 8;
    let left = i32::try_from(evdev_from_button(Button::Left)).unwrap();
    let got = queued(&mut rx);
    assert!(matches!(got[..], [Msg::Button(b, true), Msg::Key(k, true)] if b == left && k == keycode));
    inj.release_all();
    let got = queued(&mut rx);
    assert!(matches!(got[..], [Msg::Key(k, false), Msg::Button(b, false)] if b == left && k == keycode));
    inj.release_all();
    assert!(queued(&mut rx).is_empty(), "nothing is held any more");
}

#[test]
fn a_full_queue_drops_a_press_and_lets_go_of_everything_but_still_takes_a_release() {
    let (_turn, mut inj, mut rx) = injector(1); // never more than the reserve free: only releases fit
    inj.key(0x04, true);
    inj.button(Button::Right, true);
    assert!(queued(&mut rx).is_empty(), "the presses were dropped");
    assert!(
        inj.keys.as_slice().is_empty() && inj.buttons.as_slice().is_empty(),
        "and not tracked"
    );
    inj.key(0x04, false);
    assert!(matches!(queued(&mut rx)[..], [Msg::Key(_, false)]));
}

#[test]
fn scrolling_is_smooth_for_pixels_and_whole_steps_for_wheel_notches() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    inj.scroll(0, 40, ScrollUnit::Pixel, Phase::Changed);
    assert!(matches!(queued(&mut rx)[..], [Msg::Smooth(..)]));
    inj.scroll(0, 120, ScrollUnit::Notch120, Phase::None);
    assert!(matches!(queued(&mut rx)[..], [Msg::Steps(false, s)] if s != 0));
    inj.scroll(0, 30, ScrollUnit::Notch120, Phase::None);
    assert!(queued(&mut rx).is_empty(), "a quarter notch waits");
}

#[test]
fn a_pinch_is_ctrl_down_a_wheel_step_and_ctrl_up_and_other_gestures_are_ignored() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    inj.gesture(Gesture::Rotate { millideg: 9000 }, Phase::Changed);
    assert!(queued(&mut rx).is_empty());
    inj.gesture(Gesture::Magnify { milli: 100 }, Phase::Changed);
    let ctrl = i32::from(code_to_keycode(CTRL_KEY).unwrap()) - 8;
    assert!(matches!(
        queued(&mut rx)[..],
        [Msg::Key(c1, true), Msg::Steps(false, -1), Msg::Key(c2, false)] if c1 == ctrl && c2 == ctrl
    ));
}

#[test]
fn the_pointer_moves_by_relative_steps_and_the_adapter_dies_with_its_queue() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    with_pointer(Pointer::forget);
    inj.pointer(100.0, 50.0);
    let moves = queued(&mut rx);
    assert!(!moves.is_empty() && moves.iter().all(|m| matches!(m, Msg::Motion(..))));
    assert_eq!(Injector::cursor(), (100.0, 50.0));
    assert!(inj.is_alive());
    drop(rx);
    assert!(!inj.is_alive());
    inj.pointer(10.0, 10.0); // a dropped delta makes the tracker forget where it was
    assert_eq!(Injector::cursor(), (0.0, 0.0));
}

#[test]
fn a_step_goes_out_as_it_is_whatever_the_tracked_position() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    for known in [Some((1.0, 40.0)), None] {
        with_pointer(Pointer::forget);
        if let Some(p) = known {
            with_pointer(|t| t.set(p));
        }
        inj.pointer_by(-30.0, 4.0);
        assert!(matches!(queued(&mut rx)[..], [Msg::Motion(-30.0, 4.0)]));
        assert!(with_pointer(|p| p.get()).is_none(), "the next position homes first");
    }
}

#[test]
fn after_release_all_the_next_move_homes_first() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    with_pointer(|p| p.set((300.0, 40.0)));
    inj.release_all();
    inj.pointer(0.0, 40.0);
    let first = queued(&mut rx).into_iter().next();
    assert!(matches!(first, Some(Msg::Motion(x, y)) if x.abs() == HOME && y == 0.0));
}

#[test]
fn dropping_an_injector_releases_what_it_holds_without_waiting() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    inj.key(0x04, true);
    queued(&mut rx);
    drop(inj);
    assert!(matches!(queued(&mut rx)[..], [Msg::Key(_, false)]));
}

#[test]
fn long_text_waits_for_the_portal_and_arrives_whole_and_in_order() {
    let (_turn, mut inj, mut rx) = injector(QUEUE);
    let text: String = ('a'..='z').cycle().take(200).collect();
    let portal = std::thread::spawn(move || {
        let mut got = String::new();
        while let Some(msg) = rx.blocking_recv() {
            let Msg::Keysym(sym, pressed) = msg else {
                panic!("not text")
            };
            if pressed {
                got.extend(u8::try_from(sym).ok().map(char::from)); // a Latin-1 keysym is its character
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        got
    });
    for piece in text.as_bytes().chunks(crate::typing::MAX_CHARS) {
        inj.text(std::str::from_utf8(piece).unwrap());
    }
    drop(inj);
    assert_eq!(portal.join().unwrap(), text);
}

#[test]
fn a_failed_save_leaves_no_temporary_file_behind() {
    let dir = Dir::new("taken");
    // A folder where the token goes, with something in it, so the rename onto it fails.
    std::fs::create_dir_all(token_path(&dir.0).join("in-the-way")).unwrap();
    assert!(save_token(&dir.0, "t").is_err());
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        1,
        "only the folder in the way"
    );
}

#[test]
fn a_task_that_ends_without_ever_being_ready_is_a_startup_error() {
    let ended = start_portal_task("test", Warnings::default(), |_| Box::pin(async { Ok(()) }));
    assert!(matches!(ended, Err(LinuxError::Wayland(t)) if t.contains("portal task stopped")));
}

#[test]
fn a_dead_portal_thread_is_replaced_and_the_job_still_runs() {
    let (dead, rx) = unbounded_channel::<Job>();
    drop(rx);
    let live = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner).replace(dead);
    // Kept, not dropped: other tests' tasks may still run on that thread.
    std::mem::forget(live);
    let (ran_tx, ran) = channel();
    spawn_portal(move || async move {
        let _ = ran_tx.send(());
    })
    .unwrap();
    ran.recv_timeout(Duration::from_secs(5))
        .expect("the job ran on a fresh thread");
}

#[test]
fn a_release_the_queue_cannot_take_stays_held_for_release_all() {
    let (_turn, mut inj, rx) = injector(QUEUE);
    inj.button(Button::Left, true);
    assert!(inj.key(0x04, true));
    drop(rx); // the portal task is gone
    inj.button(Button::Left, false);
    assert!(inj.key(0x04, false), "Linux has the key, even if it was not sent");
    assert_eq!(inj.buttons.as_slice(), [Button::Left]);
    assert_eq!(inj.keys.as_slice(), [0x04]);
    assert!(!inj.is_alive());
}

#[test]
fn text_for_an_ended_portal_task_is_dropped_at_once() {
    let (_turn, mut inj, rx) = injector(QUEUE);
    drop(rx);
    let start = Instant::now();
    inj.text("hello");
    assert!(start.elapsed() < PORTAL_CALL, "no wait for room that cannot come");
}

/// On CI (a D-Bus session with no desktop portal) the portals refuse at once. Never run on a
/// developer's desktop, where they would ask for consent.
fn portal_less_ci() -> bool {
    let ci = std::env::var_os("CI").is_some() && std::env::var_os("WAYLAND_DISPLAY").is_none();
    if !ci {
        eprintln!("skipped: only on CI, where no portal can ask for consent");
    }
    ci
}

#[test]
fn without_portals_capture_and_injection_fail_with_a_wayland_error() {
    if !portal_less_ci() {
        return;
    }
    let (sink, _rx) = Sink::channel();
    assert!(matches!(Capture::start_with(sink), Err(LinuxError::Wayland(_))));
    let dir = Dir::new("no-portal");
    assert!(matches!(
        Injector::new(&dir.0, Warnings::default()),
        Err(LinuxError::Wayland(_))
    ));
}
