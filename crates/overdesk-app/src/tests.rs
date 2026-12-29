use super::*;
use overdesk_proto::Os;

/// A peer id made of one repeated byte.
fn id_of(n: u8) -> PeerId {
    PeerId([n; 16])
}

#[test]
fn a_failed_start_after_granting_permissions_asks_for_a_reopen_and_is_not_retried() {
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    app.screen = Screen::Starting;
    app.late_start = true;
    app.visible = false;
    let shown = app.apply(Message::Started(Err("denied".into())));
    assert_eq!(shown.units(), 1, "a window closed to the tray comes back");
    app.visible = true;
    assert_eq!(app.apply(Message::Started(Err("denied".into()))).units(), 0);
    assert!(matches!(
        app.screen,
        Screen::Permissions {
            input_monitoring: true,
            accessibility: true
        }
    ));
    let _ = app.poll_permissions();
    assert!(
        matches!(app.screen, Screen::Permissions { .. }),
        "the poll must not start it again"
    );
    // A failure at boot is still the plain failure screen.
    app.late_start = false;
    let _ = app.apply(Message::Started(Err("x".into())));
    assert!(matches!(app.screen, Screen::Failed(_)));
}

#[test]
fn a_start_that_worked_clears_the_late_start_mark() {
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    app.late_start = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let _ = app.apply(Message::Started(Ok((
        tx,
        watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    ))));
    let _ = app.apply(Message::Started(Err("crashed".into())));
    assert!(matches!(app.screen, Screen::Failed(_)));
}

#[test]
fn forgetting_a_paired_device_asks_first_and_can_be_cancelled() {
    let id = id_of(5);
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let state = AppState::new("Me".into(), Os::MacOs);
    app.screen = Screen::Running { commands: tx, state };
    let _ = app.apply(Message::AskForget(id));
    assert_eq!(app.forget.asking(), Some(id));
    assert_eq!(
        run(app.apply(Message::AskForget(id))).focused,
        [kit::forget_cancel_id(&id)]
    );
    assert!(rx.try_recv().is_err(), "asking forgets nothing");
    let _ = app.apply(Message::CancelForget);
    let _ = app.apply(Message::ConfirmForget);
    assert!(rx.try_recv().is_err(), "a cancelled question forgets nothing");
    let _ = app.apply(Message::AskForget(id));
    let _ = app.apply(Message::ConfirmForget);
    assert_eq!(rx.try_recv().unwrap(), Command::Forget(id));
    assert_eq!(app.forget.asking(), None);
}

#[test]
fn dismissing_a_notice_hands_the_focus_on() {
    let (mut app, mut rx) = testing::running("dismiss-focus");
    let step = app.apply(Message::Tab(false)).units();
    app.notice = Some("hi".into());
    assert_eq!(
        app.apply(Message::DismissNotice).units(),
        step,
        "Dismiss is gone: the focus moves on"
    );
    assert_eq!(
        app.apply(Message::Send(Command::DismissNotice)).units(),
        step,
        "the controller's notice too"
    );
    assert_eq!(sent(&mut rx), [Command::DismissNotice]);
}

#[test]
fn swapping_the_forget_control_hands_the_focus_on() {
    let id = id_of(5);
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    assert_eq!(
        app.apply(Message::CancelForget).units(),
        0,
        "nothing was asked: nothing to refocus"
    );
    assert_eq!(
        app.apply(Message::AskForget(id)).units(),
        2,
        "the confirm button takes the focus"
    );
    assert_eq!(
        app.apply(Message::CancelForget).units(),
        2,
        "the Forget button takes it back"
    );
    let _ = app.apply(Message::AskForget(id));
    assert_eq!(
        app.apply(Message::ConfirmForget).units(),
        2,
        "the confirm button is gone: the focus moves on"
    );
    assert_eq!(app.apply(Message::PickGesture(None)).units(), 0);
}

#[test]
fn a_pending_forget_is_dropped_when_the_device_leaves_the_paired_list() {
    let id = id_of(5);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    let mut state = AppState {
        paired: vec![overdeskd::controller::PairedDevice {
            id,
            name: "PC".into(),
            online: true,
            os: None,
        }],
        ..AppState::new("Mac".into(), Os::MacOs)
    };
    app.screen = Screen::Running {
        commands: tx,
        state: state.clone(),
    };
    let _ = app.apply(Message::AskForget(id));
    let _ = app.apply(Message::State(state.clone()));
    assert_eq!(app.forget.asking(), Some(id), "still paired: the question stays");
    state.paired.clear();
    let _ = app.apply(Message::State(state));
    assert_eq!(app.forget.asking(), None, "the other side forgot us meanwhile");
}
#[test]
fn the_app_moves_to_failed_when_the_controller_ends() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let (tx, rx) = watch::channel(AppState::new("Me".into(), Os::MacOs));
    let (mut out, mut got) = iced::futures::channel::mpsc::channel(16);
    drop(tx); // the controller ended
    rt.block_on(relay(rx, &mut out));
    assert!(matches!(got.try_recv(), Ok(Message::Started(Err(_)))));
}

#[test]
fn dropping_the_executor_does_not_wait_for_a_parked_blocking_task() {
    use iced::Executor as _;
    let ex = Executor::new().unwrap();
    let (release, parked) = std::sync::mpsc::channel::<()>();
    ex.enter(|| tokio::task::spawn_blocking(move || parked.recv()));
    let started = Instant::now();
    drop(ex);
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(release);
}

#[test]
fn dropping_the_executor_waits_for_what_a_task_does_as_it_ends() {
    /// Takes a moment to drop, as the announcement does until its goodbye is sent.
    struct Goodbye(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for Goodbye {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(100));
            let _ = self.0.take().unwrap().send(());
        }
    }
    use iced::Executor as _;
    let ex = Executor::new().unwrap();
    let (tx, sent) = std::sync::mpsc::channel();
    let goodbye = Goodbye(Some(tx));
    ex.spawn(async move {
        let _goodbye = goodbye;
        std::future::pending::<()>().await;
    });
    drop(ex);
    assert_eq!(sent.try_recv(), Ok(()));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn a_quit_by_the_system_says_every_goodbye_while_the_app_still_holds_the_controller() {
    use iced::Executor as _;
    /// Says it was dropped, a moment later, as the announcement does once its goodbye is sent.
    struct Announced(std::sync::mpsc::Sender<&'static str>);
    impl Drop for Announced {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(50));
            let _ = self.0.send("withdrawn");
        }
    }
    /// An extension with something of its own to finish.
    struct Finishes(std::sync::mpsc::Sender<&'static str>);
    impl Extension for Finishes {
        fn on_system_quit(&self) {
            let _ = self.0.send("extension");
        }
    }
    let ex = Executor::new().unwrap();
    let (commands, mut rx) = mpsc::unbounded_channel();
    let (_state, state) = watch::channel(AppState::new("Me".into(), Os::MacOs));
    let mut app = app("system-quit");
    let _ = app.apply(Message::Started(Ok((commands, state))));
    let (said, heard) = std::sync::mpsc::channel();
    let ext = Finishes(said.clone());
    ex.spawn(async move {
        let announced = Announced(said);
        while let Some(command) = rx.recv().await {
            assert_eq!(command, Command::Quit);
            tokio::time::sleep(Duration::from_millis(50)).await; // the goodbye, the release of the keys, the save
            let _ = announced.0.send("left");
        }
    });
    // A blocking task that never ends must not hold up a logout.
    let (release, parked) = std::sync::mpsc::channel::<()>();
    ex.enter(|| tokio::task::spawn_blocking(move || parked.recv()));
    let started = Instant::now();
    system_quit(Some(&ext));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(heard.try_iter().collect::<Vec<_>>(), ["left", "withdrawn", "extension"]);
    // What AppKit still tells the window after that finds a runtime that has ended, and the executor's drop nothing to do.
    ex.spawn(async {});
    assert!(matches!(app.screen, Screen::Running { .. }));
    drop((ex, release));
}

#[test]
fn the_ribbon_phase_follows_the_clock_not_the_frame_count() {
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    let t = app.epoch;
    let _ = app.apply(Message::Frame(t + Duration::from_millis(100)));
    assert!((app.phase - 0.24).abs() < 1e-3, "{}", app.phase);
    // 500 ms is 1.2 turns: the phase wraps.
    let _ = app.apply(Message::Frame(t + Duration::from_millis(500)));
    assert!((app.phase - 0.2).abs() < 1e-3, "{}", app.phase);
    // Days of uptime: 2.4 turns a second is a whole number of turns every 5 s.
    let _ = app.apply(Message::Frame(t + Duration::from_millis(1_000_000_100)));
    assert!((app.phase - 0.24).abs() < 1e-3, "{}", app.phase);
}

#[test]
fn focusing_the_window_marks_it_visible() {
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    app.visible = false;
    let _ = app.apply(Message::Focus(false));
    assert!(!app.visible);
    let _ = app.apply(Message::Focus(true));
    assert!(app.visible);
}
use super::testing::{
    FakeTray, app, edition, run, run_carried, run_in_window, run_typing, run_with, running, sent, state_of,
};
use overdesk_proto::{FEATURE_MAGIC_MOUSE, FEATURE_TRACKPAD};
use overdeskd::controller::PeerView;
use overdeskd::gestures::{GestureAction, Settings};

/// A peer that reports the pointing devices in `features`.
fn mac_peer(name: &str, features: u64) -> Phase {
    Phase::Connected {
        peer: PeerView {
            id: id_of(9),
            name: name.into(),
            os: Os::MacOs,
            features,
        },
        mode: Mode::Local,
    }
}

#[test]
fn the_open_edition_reports_itself_as_free_at_this_version() {
    assert_eq!(
        free_report(),
        EditionReport {
            pro: false,
            version: env!("CARGO_PKG_VERSION"),
            lines: vec![],
            vpn: None,
        }
    );
    let start = ActivationStart {
        url: "https://example.org/secret-path".into(),
        done: Box::pin(async { Ok(String::new()) }),
    };
    let shown = format!("{start:?}");
    assert!(!shown.contains("secret-path"), "{shown}");
}

#[test]
fn the_window_opens_at_the_designed_size_and_asks_before_it_closes() {
    let large = window_settings(2.0);
    let (size, min) = (large.size, large.min_size.unwrap());
    assert_eq!(
        (size.width, size.height, min.width, min.height),
        (640.0, 360.0, 1280.0, 480.0),
        "iced doubles the first two: no taller than normal, and wide enough for every button"
    );
    let w = window_settings(1.0);
    assert_eq!((w.size.width, w.size.height), (760.0, 720.0));
    // Windows shows it only after the screen reader's adapter is attached, which must come first.
    assert_eq!(w.visible, !cfg!(windows));
    let min = w.min_size.unwrap();
    assert_eq!((min.width, min.height), (640.0, 480.0));
    assert!(
        !w.exit_on_close_request,
        "a close request hides the window or quits, as the app decides"
    );
    assert!(!background(), "the test binary is not started with --background");
}

#[test]
fn a_panic_on_any_thread_reaches_the_previous_hook_after_the_log() {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let harness = std::panic::take_hook(); // keeps other tests' failures readable
    std::panic::set_hook(Box::new(move |info| {
        let what = info.payload().downcast_ref::<&str>().copied().unwrap_or("?");
        SEEN.lock().unwrap().push(what.to_owned());
        harness(info);
    }));
    log_panics();
    log_panics(); // once only: a second call must not stack another hook
    let _ = std::thread::spawn(|| panic!("boom-from-a-thread")).join();
    let _ = std::panic::catch_unwind(|| std::panic::panic_any(7_u8));
    let seen = SEEN.lock().unwrap().clone();
    assert_eq!(
        seen.iter().filter(|w| *w == "boom-from-a-thread").count(),
        1,
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|w| *w == "?"),
        "a payload that is no text still goes on: {seen:?}"
    );
}

#[test]
fn the_executor_runs_futures_and_blocks_on_them() {
    use iced::Executor as _;
    let ex = Executor::new().unwrap();
    assert_eq!(ex.block_on(async { 6 * 7 }), 42);
    let (tx, rx) = std::sync::mpsc::channel();
    ex.spawn(async move {
        tx.send("ran").unwrap();
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok("ran"));
    assert!(ex.enter(|| tokio::runtime::Handle::try_current().is_ok()));
}

#[test]
fn a_new_app_shows_what_it_was_given_and_waits_for_the_window_to_be_looked_at() {
    let app = app("new");
    assert!(matches!(app.screen, Screen::Starting));
    assert_eq!(app.key, ScreenKey::Starting);
    assert!(!app.focused, "pairing fails closed until the window is focused");
    assert_eq!(app.visible, !background());
    assert!(app.tray.is_none() && app.ext.is_none() && app.notice.is_none() && !app.pro);
    assert_eq!(app.theme().unwrap().palette(), style::theme(ThemeMode::Light).palette());
    assert_ne!(
        App::new(Screen::Starting, ThemeMode::Dark).theme().unwrap().palette(),
        app.theme().unwrap().palette()
    );
}

#[test]
fn each_screen_and_phase_has_its_own_key() {
    let (mut app, _rx) = running("keys");
    let phases = [
        Phase::Idle,
        Phase::Connecting {
            host: "h".into(),
            inbound: false,
        },
        Phase::Pairing {
            peer: "p".into(),
            code: 1,
        },
        mac_peer("Mac", 0),
        Phase::Lost { peer: "p".into() },
        Phase::Error("e".into()),
    ];
    let mut keys: Vec<ScreenKey> = phases
        .into_iter()
        .map(|phase| {
            app.screen = Screen::Running {
                commands: mpsc::unbounded_channel().0,
                state: AppState {
                    phase,
                    ..AppState::new("Me".into(), Os::MacOs)
                },
            };
            app.screen_key()
        })
        .collect();
    for screen in [
        Screen::Permissions {
            input_monitoring: false,
            accessibility: false,
        },
        Screen::Starting,
        Screen::Failed("x".into()),
    ] {
        app.screen = screen;
        keys.push(app.screen_key());
    }
    let distinct: std::collections::HashSet<_> = keys.iter().collect();
    assert_eq!((keys.len(), distinct.len()), (9, 9), "no two screens share a key");
}

#[test]
fn booting_starts_the_controller_only_once_both_permissions_are_granted() {
    assert!(matches!(first_screen((true, true)), Screen::Starting));
    for grant in [(false, false), (true, false), (false, true)] {
        assert!(
            matches!(first_screen(grant), Screen::Permissions { input_monitoring, accessibility } if (input_monitoring, accessibility) == grant),
            "{grant:?}"
        );
    }
    let (app, task) = App::boot(&crate::testing::launch());
    let granted = permissions() == (true, true);
    assert_eq!(matches!(app.screen, Screen::Starting), granted);
    // The window (opened, then focused), then the system theme, the tray, the reduce-motion setting and the login item; then the start.
    assert_eq!(task.units(), 2 + 4 + usize::from(granted));
    assert!(
        app.window.is_some(),
        "a start that is not --background opens the window"
    );
    assert!(!app.late_start);
}

#[test]
fn a_background_start_opens_a_window_only_to_ask_for_permissions_and_any_other_opens_exactly_one() {
    let (shown, with) = App::boot_with(false, &crate::testing::launch());
    let (hidden, without) = App::boot_with(true, &crate::testing::launch());
    let granted = permissions() == (true, true);
    // Whatever this machine has granted.
    assert!(opens_window(true, &first_screen((false, true))) && !opens_window(true, &first_screen((true, true))));
    assert!(opens_window(false, &first_screen((true, true))));
    assert!(shown.window.is_some() && shown.visible);
    assert_eq!((hidden.window.is_none(), !hidden.visible), (granted, granted));
    // The window opened, then focused.
    assert_eq!(with.units(), without.units() + if granted { 2 } else { 0 });
}

#[test]
fn pairing_opens_with_the_focus_on_an_idle_app_and_closes_with_it() {
    let (mut app, mut rx) = running("pairing");
    assert!(
        !app.pairing_wanted(),
        "an unfocused window never lets a code prompt appear"
    );
    let _ = app.update(Message::Focus(true));
    assert_eq!(sent(&mut rx), [Command::AllowPairing(true)]);
    let _ = app.update(Message::Focus(true));
    assert!(sent(&mut rx).is_empty(), "no change, nothing sent");
    let _ = app.update(Message::Focus(false));
    assert_eq!(sent(&mut rx), [Command::AllowPairing(false)]);
    // A connection in progress closes it too, and a renewal is sent only while wanted.
    let _ = app.update(Message::Focus(true));
    let _ = sent(&mut rx);
    let _ = app.update(Message::KeepPairingOpen);
    assert_eq!(sent(&mut rx), [Command::AllowPairing(true)]);
    let busy = AppState {
        phase: Phase::Connecting {
            host: "h".into(),
            inbound: false,
        },
        ..state_of(&app).clone()
    };
    let _ = app.update(Message::State(busy));
    assert_eq!(sent(&mut rx), [Command::AllowPairing(false)]);
    let _ = app.update(Message::KeepPairingOpen);
    assert!(
        sent(&mut rx).is_empty(),
        "a late tick after the window closed renews nothing"
    );
}

#[test]
fn a_screen_change_is_noticed_for_the_fade() {
    let mut app = app("fade");
    assert!(app.changed.is_none());
    let (tx, _rx) = mpsc::unbounded_channel();
    let _ = app.update(Message::Started(Ok((
        tx,
        watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    ))));
    assert_eq!(app.key, ScreenKey::Idle);
    assert!(app.changed.is_some());
    let before = app.changed;
    let _ = app.update(Message::Scrolled(40.0));
    assert_eq!((app.changed, app.scroll), (before, 40.0), "scrolling is no new screen");
}

#[test]
fn retrying_starts_again_and_quitting_leaves_the_app() {
    let mut app = app("retry");
    app.screen = Screen::Failed("x".into());
    let task = app.apply(Message::Retry);
    assert!(matches!(app.screen, Screen::Starting));
    assert_eq!(task.units(), 1, "the start is under way");
    assert!(run(app.apply(Message::Quit)).exited);
}

#[test]
fn granted_permissions_start_the_controller_once_and_a_partial_grant_only_shows_progress() {
    let mut app = app("perms");
    app.screen = Screen::Permissions {
        input_monitoring: false,
        accessibility: false,
    };
    assert_eq!(app.on_permissions((true, false)).units(), 0);
    assert!(matches!(
        app.screen,
        Screen::Permissions {
            input_monitoring: true,
            accessibility: false
        }
    ));
    assert!(!app.late_start);
    assert_eq!(app.on_permissions((true, true)).units(), 1, "both granted: start");
    assert!(matches!(app.screen, Screen::Starting) && app.late_start);
    assert_eq!(
        app.on_permissions((true, true)).units(),
        0,
        "not while it is already starting"
    );
    // Another screen has no permissions to show.
    let (mut running, _rx) = running("perms-running");
    assert_eq!(running.on_permissions((false, false)).units(), 0);
    assert!(matches!(running.screen, Screen::Running { .. }));
}

#[test]
fn small_messages_change_only_their_own_part_of_the_app() {
    let mut app = app("small");
    let _ = app.apply(Message::Theme(ThemeMode::Dark));
    assert_eq!(app.theme, ThemeMode::Dark);
    let _ = app.apply(Message::ReduceMotion(false));
    assert!(!motion::reduced());
    let _ = app.apply(Message::TogglePaired);
    assert!(app.show_paired);
    let _ = app.apply(Message::TogglePaired);
    assert!(!app.show_paired);
    let _ = app.apply(Message::ToggleAddress);
    assert!(app.form.open);
    let _ = app.apply(Message::Address("10.0.0.2".into()));
    assert_eq!(app.form.address, "10.0.0.2");
    let _ = app.apply(Message::Scrolled(12.5));
    assert_eq!(app.scroll, 12.5);
    app.notice = Some("hi".into());
    let _ = app.apply(Message::DismissNotice);
    assert!(app.notice.is_none());
    assert_eq!(
        app.apply(Message::Tab(true)).units(),
        app.apply(Message::Tab(false)).units()
    );
    assert_eq!(app.apply(Message::Sweep).units(), 0, "no devices, nothing to sweep");
}

#[test]
fn a_gesture_list_opens_closes_and_keeps_the_focus_on_its_toggle() {
    let mut app = app("pick");
    assert_eq!(app.apply(Message::PickGesture(Some(Trigger::DoubleTap))).units(), 2);
    assert_eq!(app.picking, Some(Trigger::DoubleTap));
    assert_eq!(
        app.apply(Message::PickGesture(None)).units(),
        2,
        "the toggle takes the focus back"
    );
    assert_eq!(app.picking, None);
    assert_eq!(app.apply(Message::PickGesture(None)).units(), 0, "nothing was open");
}

#[test]
fn a_window_that_loses_the_focus_asks_whether_it_was_minimised() {
    let mut app = app("focus");
    app.window = Some(iced::window::Id::unique());
    app.visible = false;
    assert_eq!(
        app.apply(Message::Focus(true)).units(),
        2 + crate::testing::THEME_READS,
        "no tray yet: probe again, and read the reduce-motion setting, never read yet"
    );
    assert!(app.focused && app.visible);
    assert_eq!(app.apply(Message::Focus(false)).units(), 1, "asks the window");
    assert!(!app.focused);
    let _ = app.apply(Message::Focus(true));
    let _ = app.apply(Message::Minimized(false));
    assert!(app.focused && app.visible);
    let _ = app.apply(Message::Minimized(true));
    assert!(
        !app.focused && !app.visible,
        "a hidden window stays hidden and unfocused"
    );
}

#[test]
fn choosing_a_gesture_applies_now_saves_to_disk_and_keeps_the_focus() {
    let mut app = app("gesture");
    app.picking = Some(Trigger::SwipeLeft);
    let ran = run(app.apply(Message::Gesture(Trigger::SwipeLeft, GestureAction::Overview)));
    assert!(
        matches!(ran.messages[..], [Message::GesturesSaved(Some(true))]),
        "{:?}",
        ran.messages
    );
    assert_eq!(app.picking, None);
    assert_eq!(app.gestures.map.0[1], GestureAction::Overview);
    assert_eq!(
        Settings::load(&app.store).unwrap(),
        app.gestures,
        "what the next start reads"
    );
}

#[test]
fn a_gesture_that_could_not_be_saved_says_so_and_keeps_applying() {
    let mut app = app("gesture-fail");
    let blocked = app.store.join("file");
    std::fs::write(&blocked, b"x").unwrap();
    app.store = blocked.join("store");
    let ran = run(app.save_gestures());
    assert!(
        matches!(ran.messages[..], [Message::GesturesSaved(Some(false))]),
        "{:?}",
        ran.messages
    );
    let _ = app.apply(Message::GesturesSaved(Some(true)));
    assert!(app.notice.is_none());
    let _ = app.apply(Message::GesturesSaved(Some(false)));
    assert_eq!(
        app.notice.as_deref(),
        Some("Couldn't save that choice. It applies until you quit.")
    );
    let _ = app.apply(Message::GesturesSaved(Some(true)));
    assert!(app.notice.is_none(), "a later save that worked clears it");
    app.notice = Some("something else".into());
    let _ = app.apply(Message::GesturesSaved(Some(true)));
    assert_eq!(app.notice.as_deref(), Some("something else"));
    app.notice = Some("Couldn't save that choice. It applies until you quit.".into());
    let _ = app.apply(Message::GesturesSaved(None));
    assert!(app.notice.is_some(), "a skipped stale save does not clear the failure");
}

#[test]
fn the_newest_gesture_save_wins_however_they_finish() {
    let dir = crate::scratch("newest");
    let last = Mutex::new(0);
    let named = |n: &str| Settings {
        seen: Some(n.into()),
        ..Settings::default()
    };
    assert!(save_newest(&last, 2, &named("two"), &dir).unwrap());
    assert!(
        !save_newest(&last, 1, &named("one"), &dir).unwrap(),
        "skipped, not reported as written"
    );
    assert_eq!(
        Settings::load(&dir).unwrap().seen.as_deref(),
        Some("two"),
        "the late older save is skipped"
    );
    assert!(save_newest(&last, 3, &named("three"), &dir).unwrap());
    assert_eq!(Settings::load(&dir).unwrap().seen.as_deref(), Some("three"));
    let blocked = dir.join("file");
    std::fs::write(&blocked, b"x").unwrap();
    assert!(save_newest(&last, 5, &named("x"), &blocked.join("s")).is_err());
}

#[test]
fn a_connected_mac_with_a_pointing_device_is_remembered_once() {
    let (mut app, _rx) = running("remember");
    let base = state_of(&app).clone();
    let with_mouse = |name| AppState {
        phase: mac_peer(name, FEATURE_MAGIC_MOUSE),
        ..base.clone()
    };
    let ran = run(app.on_state(with_mouse("Ada's Mac")));
    assert!(matches!(ran.messages[..], [Message::GesturesSaved(Some(true))]));
    assert_eq!(app.gestures.seen.as_deref(), Some("Ada's Mac"));
    assert_eq!(Settings::load(&app.store).unwrap().seen.as_deref(), Some("Ada's Mac"));
    assert_eq!(
        app.on_state(with_mouse("Ada's Mac")).units(),
        0,
        "already known: nothing to save"
    );
    let trackpad = AppState {
        phase: mac_peer("Studio", FEATURE_TRACKPAD),
        ..state_of(&app).clone()
    };
    assert_eq!(app.on_state(trackpad).units(), 1);
    assert_eq!(app.gestures.seen.as_deref(), Some("Studio"));
    // A Mac with no pointing device, or another system, is not remembered.
    let plain = AppState {
        phase: mac_peer("Mini", 0),
        ..state_of(&app).clone()
    };
    assert_eq!(app.on_state(plain).units(), 0);
    assert_eq!(app.gestures.seen.as_deref(), Some("Studio"));
}

#[test]
fn a_new_state_clears_what_it_made_stale_and_follows_the_nearby_list() {
    let (mut app, _rx) = running("state");
    let dev = |n: u8| overdeskd::controller::NearbyDevice {
        name: format!("PC {n}"),
        os: Os::Windows,
        address: "10.0.0.2:24801".parse().unwrap(),
        id: id_of(n),
        paired: false,
    };
    app.answered = Some(5);
    let state = AppState {
        nearby: vec![dev(1), dev(2)],
        ..state_of(&app).clone()
    };
    let _ = app.on_state(state.clone());
    assert_eq!(app.answered, None);
    assert_eq!(app.shown.len(), 2);
    // A device that leaves fades out and is swept once the fade is over.
    let gone = AppState {
        nearby: vec![dev(1)],
        ..state
    };
    let ran = run_with(|| app.on_state(gone));
    assert!(app.shown.iter().any(|l| l.leaving && l.dev.id == id_of(2)));
    assert!(matches!(ran.messages[..], [Message::Sweep]), "{:?}", ran.messages);
    let _ = app.apply(Message::Sweep);
    assert_eq!(app.shown.len(), 1);
    assert_eq!(app.shown[0].dev.id, id_of(1));
}

#[test]
fn answering_a_match_hands_the_focus_to_the_waiting_cancel() {
    let (mut app, _rx) = running("answer-focus");
    let yes = || Message::Send(Command::Answer { code: 7, matches: true });
    let no = Message::Send(Command::Answer {
        code: 7,
        matches: false,
    });
    app.focused = true;
    assert_eq!(app.apply(no).units(), 0, "a no leaves the page as it is");
    assert_eq!(
        run(app.apply(yes())).focused,
        [view::STATUS_ACTION],
        "Codes match is gone: Cancel takes the focus"
    );
    app.focused = false;
    assert_eq!(
        app.apply(yes()).units(),
        0,
        "the tray's answer moves no focus in an unfocused window"
    );
}

#[test]
fn ending_a_session_hands_the_focus_to_the_address_toggle() {
    let (mut app, _rx) = running("end-focus");
    let idle = state_of(&app).clone();
    let lost = AppState {
        phase: Phase::Lost { peer: "PC".into() },
        ..idle.clone()
    };
    app.focused = true;
    let _ = app.update_for(Message::State(lost.clone()), false);
    assert_eq!(
        run(app.update_for(Message::State(idle.clone()), false)).focused,
        [view::ADDRESS_TOGGLE],
        "OK is gone with the page: the address toggle takes the focus"
    );
    let pairing = AppState {
        phase: Phase::Pairing {
            peer: "10.0.0.2".into(),
            code: 7,
        },
        ..idle.clone()
    };
    let _ = app.update_for(Message::State(pairing), false);
    assert_eq!(
        run(app.update_for(Message::State(idle.clone()), false)).focused,
        [view::ADDRESS_TOGGLE],
        "so does Cancel on the code page"
    );
    app.focused = false;
    let _ = app.update_for(Message::State(lost), false);
    assert!(
        run(app.update_for(Message::State(idle), false)).focused.is_empty(),
        "an unfocused window keeps its focus where it was"
    );
}

/// An extension whose own page replaces the app's.
struct OwnPage;

impl Extension for OwnPage {
    fn ui(&self) -> Option<&dyn ProUi> {
        Some(self)
    }
}

impl ProUi for OwnPage {
    fn view<'a>(&'a self, slot: Slot, _cx: &Ctx<'a>) -> Option<iced::Element<'a, Msg>> {
        (slot == Slot::Page).then(|| iced::widget::text("ext page").into())
    }
}

#[test]
fn a_session_that_ends_under_an_extensions_page_leaves_the_focus_on_that_page() {
    let (mut app, _rx) = running("end-focus-ext");
    app.ext = Some(Arc::new(OwnPage));
    app.focused = true;
    let idle = state_of(&app).clone();
    for phase in [mac_peer("phone", 0), Phase::Lost { peer: "PC".into() }] {
        let live = AppState { phase, ..idle.clone() };
        let _ = app.update_for(Message::State(live), false);
        let ran = run(app.update_for(Message::State(idle.clone()), false));
        assert!(ran.focused.is_empty(), "{:?}", ran.focused);
    }
    // A code, connecting or error page covered it: its button is gone, and the focus must not stay on whatever took
    // that button's place. The page's first control takes it (the first one offered).
    let pairing = Phase::Pairing {
        peer: "10.0.0.2".into(),
        code: 7,
    };
    let connecting = Phase::Connecting {
        host: "10.0.0.2".into(),
        inbound: false,
    };
    for phase in [pairing.clone(), connecting, Phase::Error("x".into())] {
        let over = AppState { phase, ..idle.clone() };
        let _ = app.update_for(Message::State(over), false);
        let ran = run_carried(app.update_for(Message::State(idle.clone()), false));
        assert_eq!(ran.focused, [view::STATUS_ACTION]);
    }
    app.focused = false;
    let over = AppState {
        phase: pairing,
        ..idle.clone()
    };
    let _ = app.update_for(Message::State(over), false);
    assert!(run(app.update_for(Message::State(idle), false)).focused.is_empty());
}

#[test]
fn a_code_answered_with_a_match_waits_and_a_no_does_not() {
    let (mut app, mut rx) = running("answer");
    let _ = app.apply(Message::Send(Command::Answer {
        code: 7,
        matches: false,
    }));
    assert_eq!(app.answered, None);
    let _ = app.apply(Message::Send(Command::Answer { code: 7, matches: true }));
    assert_eq!(app.answered, Some(7));
    assert_eq!(sent(&mut rx).len(), 2, "both reach the controller");
    let pairing = AppState {
        phase: Phase::Pairing {
            peer: "p".into(),
            code: 7,
        },
        ..state_of(&app).clone()
    };
    let _ = app.apply(Message::State(pairing));
    assert_eq!(app.answered, Some(7), "still pairing: still waiting");
    let _ = app.apply(Message::State(AppState::new("Me".into(), Os::MacOs)));
    assert_eq!(app.answered, None);
}

#[test]
fn connect_sends_what_was_typed_with_the_saved_place_and_nothing_to_hold_it_to() {
    let (mut app, mut rx) = running("connect");
    app.form.address = "10.0.0.7".into();
    let _ = app.apply(Message::Connect);
    assert_eq!(
        sent(&mut rx),
        [Command::Connect {
            address: "10.0.0.7:24801".parse().unwrap(),
            side: None,
            expect: None
        }]
    );
    app.form.address = "not an address".into();
    let _ = app.apply(Message::Connect);
    app.form.address = "  ".into();
    let _ = app.apply(Message::Connect);
    assert!(
        sent(&mut rx).is_empty(),
        "no extension: text the app cannot read goes nowhere"
    );
    // A message of the extension's screens, with no extension to take it, is dropped.
    #[derive(Debug)]
    struct Ping;
    impl ExtMsg for Ping {}
    let _ = app.apply(Message::Ext(Arc::new(Ping)));
    assert!(sent(&mut rx).is_empty());
}

#[test]
fn commands_reach_the_controller_only_while_it_runs() {
    let mut app = app("send");
    app.send(Command::Disconnect); // nothing runs yet: dropped, not queued
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.screen = Screen::Running {
        commands,
        state: AppState::new("Me".into(), Os::MacOs),
    };
    assert!(sent(&mut rx).is_empty());
    let _ = app.apply(Message::Send(Command::Disconnect));
    assert_eq!(sent(&mut rx), [Command::Disconnect]);
}

#[test]
fn without_an_edition_activation_does_nothing_and_a_result_is_kept() {
    let mut app = app("licence");
    assert_eq!(app.apply(Message::Activate).units(), 0);
    let focused = |t| run(t).focused;
    assert_eq!(focused(app.apply(Message::CancelActivate)), [view::LICENCE_BUTTON]);
    let failed = app.apply(Message::Activated(Err("no licence".into())));
    assert!(
        focused(failed).is_empty(),
        "no row on screen: nothing to focus, nothing unfocused"
    );
    let (mut on_screen, _rx) = running("licence-row");
    on_screen.focused = true;
    assert_eq!(
        focused(on_screen.apply(Message::Activated(Err("no licence".into())))),
        [view::LICENCE_BUTTON],
        "the row's button is another one now"
    );
    let done = on_screen.apply(Message::Activated(Err("no licence".into())));
    assert!(
        run_typing(done).focused.is_empty(),
        "the user is typing an address: the next Space must not press the button"
    );
    on_screen.focused = false;
    assert!(
        focused(on_screen.apply(Message::Activated(Err("no licence".into())))).is_empty(),
        "an unfocused window keeps its focus where it is"
    );
    assert!(matches!(&app.licence, form::Activation::Failed(e) if e == "no licence"));
    let _ = app.apply(Message::Activated(Ok("a@b.c".into())));
    assert!(matches!(&app.licence, form::Activation::Activated));
    assert!(!app.pro, "the open edition has no Pro to switch on");
}

#[test]
fn a_relaunch_that_fails_keeps_the_app_and_brings_the_notice_forward() {
    let mut app = app("relaunch");
    app.status = Some(crate::ext::StatusLine {
        text: "Updating Overdesk 9...".into(),
        button: Some(("Updating...".into(), false)),
    });
    let task = app.relaunch_failed(&std::io::Error::other("no such program"));
    assert!(
        app.status.is_some(),
        "the line is its owner's, and may offer a staged update"
    );
    assert_eq!(
        app.notice.as_deref(),
        Some("Couldn't restart Overdesk. Quit and open it again.")
    );
    assert!(matches!(
        run(task).messages[..],
        [Message::Host(HostMsg::Tray(tray::Action::Show))]
    ));
}

#[test]
fn what_the_app_follows_depends_on_the_screen() {
    let mut app = app("subs");
    let base = app.subscription().units();
    // On Unix a ninth: the system's request to end (SIGTERM, SIGHUP).
    assert_eq!(
        base,
        8 + usize::from(cfg!(unix)),
        "close, tray, second launch, theme, Tab, zoom, focus and the screen reader"
    );
    app.screen = Screen::Permissions {
        input_monitoring: false,
        accessibility: false,
    };
    assert_eq!(app.subscription().units(), base + 1, "polls while waiting for a grant");
    app.late_start = true;
    assert_eq!(app.subscription().units(), base, "not after a failed start");
    let (mut app, _rx) = running("subs-running");
    assert_eq!(app.subscription().units(), base, "no state to follow before a start");
    app.feed = Some(Feed {
        id: 1,
        rx: watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    });
    assert_eq!(app.subscription().units(), base + 1, "the controller's state");
    app.focused = true;
    assert_eq!(
        app.subscription().units(),
        base + 2,
        "and the pairing renewal while wanted"
    );
    let away = AppState {
        phase: Phase::Connected {
            peer: PeerView {
                id: id_of(1),
                name: "PC".into(),
                os: Os::Windows,
                features: 0,
            },
            mode: Mode::Driving,
        },
        ..state_of(&app).clone()
    };
    let _ = app.apply(Message::State(away));
    app.visible = true;
    let frames = usize::from(!motion::reduced());
    assert_eq!(
        app.subscription().units(),
        base + 1 + frames,
        "the ribbon moves only while in use"
    );
    app.visible = false;
    assert_eq!(app.subscription().units(), base + 1, "not while hidden");
}

#[test]
fn tab_moves_the_focus_unless_a_field_took_the_key() {
    use iced::keyboard::{Event, Key, Modifiers, key::Named};
    let tab = |modifiers| {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(Named::Tab),
            modified_key: Key::Named(Named::Tab),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Tab),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let id = iced::window::Id::unique();
    let key = |event, status| tab_key(event, status, id);
    assert!(matches!(
        key(tab(Modifiers::empty()), iced::event::Status::Ignored),
        Some(Message::Tab(false))
    ));
    assert!(matches!(
        key(tab(Modifiers::SHIFT), iced::event::Status::Ignored),
        Some(Message::Tab(true))
    ));
    assert!(key(tab(Modifiers::empty()), iced::event::Status::Captured).is_none());
    // The page scrolls from the keyboard, unless a control (or field) took the key.
    let named = |n: Named, modifiers| {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(n),
            modified_key: Key::Named(n),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Space),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let by = |n, m, status| match key(named(n, m), status) {
        Some(Message::Page(y)) => Some(y),
        _ => None,
    };
    let free = iced::event::Status::Ignored;
    assert_eq!(by(Named::PageDown, Modifiers::empty(), free), Some(focus::STEP));
    assert_eq!(by(Named::PageUp, Modifiers::empty(), free), Some(-focus::STEP));
    assert_eq!(by(Named::Space, Modifiers::empty(), free), Some(focus::STEP));
    assert_eq!(by(Named::Space, Modifiers::SHIFT, free), Some(-focus::STEP));
    assert_eq!(by(Named::Home, Modifiers::empty(), free), Some(-focus::EDGE));
    assert_eq!(by(Named::End, Modifiers::empty(), free), Some(focus::EDGE));
    assert_eq!(
        by(Named::Space, Modifiers::empty(), iced::event::Status::Captured),
        None
    );
    assert!(key(named(Named::Escape, Modifiers::empty()), free).is_none());
    for held in [Modifiers::CTRL, Modifiers::ALT, Modifiers::LOGO] {
        assert!(key(named(Named::Space, held), free).is_none(), "{held:?} + Space");
        assert!(key(named(Named::End, held), free).is_none(), "{held:?} + End");
        assert!(key(tab(held), free).is_none(), "{held:?} + Tab");
    }
    assert_eq!(focus::page(focus::STEP).units(), 1, "a page key scrolls the page");
    assert!(
        key(
            iced::Event::Window(iced::window::Event::Opened {
                position: None,
                size: iced::Size::ZERO
            }),
            iced::event::Status::Ignored
        )
        .is_none()
    );
    assert!(matches!(
        focus_change(&iced::window::Event::Focused, false),
        Some(Message::Focus(true))
    ));
    assert!(matches!(
        focus_change(&iced::window::Event::Unfocused, false),
        Some(Message::Focus(false))
    ));
    for moved in [
        iced::window::Event::Moved(iced::Point::ORIGIN),
        iced::window::Event::Resized(iced::Size::ZERO),
    ] {
        assert!(
            matches!(focus_change(&moved, true), Some(Message::A11y(a11y::Ask::Refresh))),
            "{moved:?}: the reader is told where the window is now"
        );
        assert!(
            focus_change(&moved, false).is_none(),
            "{moved:?}: with no reader the page is not rebuilt"
        );
    }
    assert!(focus_change(&iced::window::Event::CloseRequested, true).is_none());
}

#[test]
fn the_zoom_shortcuts_are_a_browsers_on_any_layout() {
    use iced::keyboard::{Event, Key, Modifiers, key};
    let press = |key: &str, modified: &str, modifiers| {
        zoom_key(&iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Character(key.into()),
            modified_key: Key::Character(modified.into()),
            physical_key: key::Physical::Code(key::Code::Digit0),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        }))
    };
    let cmd = Modifiers::COMMAND;
    for (key, modified, want) in [
        ("=", "=", Some(Zoom::In)),
        ("=", "+", Some(Zoom::In)),
        ("+", "+", Some(Zoom::In)),
        ("-", "-", Some(Zoom::Out)),
        ("0", "0", Some(Zoom::Reset)),
        ("0", "=", Some(Zoom::Reset)),      // Shift+0 on a German keyboard
        ("\u{e0}", "0", Some(Zoom::Reset)), // Shift+à on a French one
        ("c", "c", None),
    ] {
        assert_eq!(press(key, modified, cmd), want, "{key} {modified}");
    }
    assert_eq!(press("0", "0", Modifiers::empty()), None, "typed, not a shortcut");
    assert_eq!(press("0", "0", cmd | Modifiers::ALT), None, "AltGr types a character");
}

#[test]
fn zooming_goes_up_to_twice_the_size_and_is_saved_with_the_other_choices() {
    let mut app = app("zoom");
    assert_eq!(
        app.apply(Message::Zoom(Zoom::Out)).units(),
        0,
        "never below the normal size"
    );
    let grow = |width| Message::Room { width, grow: true };
    for _ in 0..5 {
        let _ = app.apply(grow(f32::INFINITY)); // a system that does not say how wide its monitor is
    }
    assert_eq!((app.gestures.scale(), app.drawn), (2.0, 4));
    let _ = run(app.apply(Message::Zoom(Zoom::Out)));
    assert_eq!(
        overdeskd::gestures::Settings::load(&app.store).unwrap().scale(),
        1.75,
        "kept for the next start"
    );
    let _ = app.apply(Message::Zoom(Zoom::Reset));
    assert_eq!((app.gestures.scale(), app.drawn), (1.0, 0));
    app.window = Some(iced::window::Id::unique());
    (app.gestures.zoom, app.drawn) = (1, 1);
    let asked = run_in_window(app.apply(Message::Zoom(Zoom::In)), None);
    assert!(
        matches!(
            asked.messages[..],
            [Message::Room {
                width: 1250.0,
                grow: true
            }]
        ),
        "1000 of the page's points at 1.25 times the size: {:?}",
        asked.messages
    );
    assert_eq!(
        run_in_window(app.apply(grow(1250.0)), None).window,
        ["min 640x320", "resize 640x480"],
        "the window grows until every button has its room"
    );
}

#[test]
fn the_controller_state_streams_to_the_app_and_its_end_shows_the_failed_screen() {
    use iced::futures::StreamExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, rx) = watch::channel(AppState::new("Me".into(), Os::MacOs));
    let feed = Feed { id: 1, rx };
    rt.block_on(async {
        let mut stream = Box::pin(watch_state(&feed));
        let next = async {
            tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap()
        };
        tx.send_modify(|s| s.name = "Renamed".into());
        assert!(matches!(next.await, Some(Message::State(s)) if s.name == "Renamed"));
        drop(tx);
        let end = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(matches!(end, Some(Message::Started(Err(_)))));
        assert!(stream.next().await.is_none());
    });
}

#[test]
fn what_the_extension_asks_streams_to_the_app_once() {
    use iced::futures::StreamExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (host, rx) = Host::channel();
    let inbox = Inbox(Arc::new(tokio::sync::Mutex::new(rx)));
    rt.block_on(async {
        let mut stream = Box::pin(host_requests(&inbox));
        host.notice("one");
        host.show_window();
        let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(matches!(first, Some(Request::Notice(t)) if t == "one"));
        let second = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(matches!(second, Some(Request::ShowWindow)));
        drop(host);
        assert!(stream.next().await.is_none(), "the extension is gone");
        // A second subscription (the first one dropped) streams from the same receiver, and ends with it.
        drop(stream);
        assert!(Box::pin(host_requests(&inbox)).next().await.is_none());
    });
}
/// An extension that counts the states it was given.
#[derive(Default)]
struct Counting(std::sync::atomic::AtomicUsize);

impl Extension for Counting {
    fn on_state(&self, _: &AppState) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn the_extension_sees_the_first_state_and_adds_its_requests_to_what_the_app_follows() {
    let counting = Arc::new(Counting::default());
    let mut app = app("ext-state");
    app.ext = Some(counting.clone());
    let base = app.subscription().units();
    let (tx, _rx) = mpsc::unbounded_channel();
    let _ = app.apply(Message::Started(Ok((
        tx,
        watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    ))));
    assert_eq!(
        counting.0.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the state it starts with"
    );
    let _ = app.apply(Message::State(AppState::new("Me".into(), Os::MacOs)));
    assert_eq!(counting.0.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(app.subscription().units(), base + 1, "the controller's state");
    app.inbox = Some(Inbox(Arc::new(tokio::sync::Mutex::new(Host::channel().1))));
    assert_eq!(app.subscription().units(), base + 2, "and the extension's requests");
    assert_eq!(base, 8 + usize::from(cfg!(unix)));
}

#[test]
fn polling_for_permissions_leaves_other_screens_alone() {
    let mut app = app("poll");
    assert_eq!(app.apply(Message::PollPermissions).units(), 0);
    assert!(matches!(app.screen, Screen::Starting));
}

#[test]
fn the_reduce_motion_setting_is_read_off_the_ui_thread_as_the_platform_says() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    assert_eq!(rt.block_on(read_reduce_motion()), overdesk_platform::reduce_motion());
}

#[test]
fn a_controller_state_goes_nowhere_once_the_app_stopped_listening() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, rx) = watch::channel(AppState::new("Me".into(), Os::MacOs));
    let (mut out, got) = iced::futures::channel::mpsc::channel(1);
    drop(got);
    tx.send_modify(|s| s.name = "x".into());
    // The controller is still alive: only a relay that gave up waits no longer than this.
    let ended = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), relay(rx, &mut out)).await });
    assert!(ended.is_ok(), "the relay kept waiting for states nobody reads");
}

#[test]
fn the_tray_menu_follows_the_controller_and_reads_idle_before_it_runs() {
    let (mut app, _rx) = running("tray-sync");
    let (tray, calls) = FakeTray::boxed();
    app.tray = Some(tray);
    app.sync_tray();
    let _ = app.on_state(AppState::new("Mac".into(), Os::MacOs));
    app.screen = Screen::Failed("x".into());
    app.sync_tray();
    // The idle state it falls back to names no computer.
    assert_eq!(*calls.lock().unwrap(), ["sync Me", "sync Mac", "sync "]);
}

#[test]
fn a_window_that_loses_focus_says_whether_it_was_minimised_and_a_minimised_one_stays_hidden() {
    let mut app = app("minimised");
    app.window = Some(iced::window::Id::unique());
    app.visible = true;
    app.focused = true;
    for (answer, want) in [(Some(true), true), (Some(false), false), (None, false)] {
        let ran = run_in_window(app.update(Message::Focus(false)), answer);
        assert!(
            matches!(ran.messages[..], [Message::Minimized(m)] if m == want),
            "{answer:?}"
        );
    }
    let _ = app.update(Message::Minimized(true));
    assert!(!app.visible && !app.focused);
    let _ = app.update(Message::Focus(true));
    assert!(app.visible && app.focused, "a focused window is on screen");
}

#[test]
fn activating_with_an_edition_waits_for_the_licence_and_pro_follows_the_edition() {
    let mut app = app("activate");
    app.ext = Some(Arc::new(edition()));
    assert_eq!(
        app.apply(Message::Activate).units(),
        3,
        "the wait, and the focus with its reveal"
    );
    assert!(matches!(app.licence, form::Activation::Waiting { .. }));
    assert_eq!(app.apply(Message::CopyLink("1".into())).units(), 1);
    // On macOS the line waits for the write: it is not said for one that has not happened, or failed.
    #[cfg(target_os = "macos")]
    {
        assert!(matches!(app.licence, form::Activation::Waiting { copied: false, .. }));
        let _ = app.apply(Message::LinkCopied(Err("refused".into())));
        assert!(matches!(app.licence, form::Activation::Waiting { copied: false, .. }));
        assert_eq!(app.notice.as_deref(), Some("Couldn't copy the link. Try again."));
        let _ = app.apply(Message::LinkCopied(Ok(())));
    }
    assert!(matches!(app.licence, form::Activation::Waiting { copied: true, .. }));
    app.refresh_pro();
    assert!(app.pro);
}

#[test]
fn the_command_line_says_whether_to_stay_in_the_tray() {
    let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>().into_iter();
    assert!(background_in(args(&["overdesk", "--background"])));
    assert!(!background_in(args(&["--background"])), "the first item is the program");
    assert!(!background_in(args(&["overdesk", "--other"])));
}

/// An extension that reads only "tv" as an address.
struct ReadsTv;

impl Extension for ReadsTv {
    fn ui(&self) -> Option<&dyn crate::ext::ProUi> {
        Some(self)
    }
}

impl crate::ext::ProUi for ReadsTv {
    fn connect_text(&self, text: &str) -> bool {
        text == "tv"
    }
}

#[test]
fn text_the_extension_declines_is_marked_until_the_next_edit() {
    let mut app = app("ext-declines");
    app.ext = Some(Arc::new(ReadsTv));
    for (typed, declined) in [("banana", true), ("tv", false)] {
        let _ = app.apply(Message::Address(typed.into()));
        assert!(!app.form.declined, "an edit clears it");
        let _ = app.apply(Message::Connect);
        assert_eq!(app.form.declined, declined, "{typed}");
    }
}

#[test]
fn after_a_forget_the_focus_lands_on_a_control_that_is_still_there() {
    let paired = |n: u8, online| overdeskd::controller::PairedDevice {
        id: id_of(n),
        name: format!("PC{n}"),
        online,
        os: None,
    };
    let (mut app, _rx) = running("forget-focus");
    let set = |app: &mut App, devices| {
        let Screen::Running { state, .. } = &mut app.screen else {
            unreachable!()
        };
        state.paired = devices;
    };
    set(&mut app, vec![paired(1, false)]);
    assert_eq!(
        app.focus_after_forget(&id_of(1)),
        view::ADDRESS_TOGGLE,
        "the only offline one: its list disappears with it"
    );
    set(&mut app, vec![paired(1, false), paired(2, false)]);
    assert_eq!(app.focus_after_forget(&id_of(1)), view::PAIRED_TOGGLE);
    set(&mut app, vec![paired(1, true), paired(2, false)]);
    assert!(
        app.focus_after_forget(&id_of(1)) == view::ADDRESS_TOGGLE,
        "a listed device leaves the list with its row"
    );
}

#[test]
fn a_new_controller_starts_without_the_last_sessions_choices() {
    let (mut app, _rx) = running("restart-reset");
    app.forget = kit::Forget::Asking(id_of(1));
    app.answered = Some(1);
    app.picking = Some(Trigger::DoubleTap);
    app.moves.cancel();
    let (tx, _rx2) = mpsc::unbounded_channel();
    let _ = app.apply(Message::Started(Ok((
        tx,
        watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    ))));
    assert!(app.forget == kit::Forget::Idle && app.answered.is_none() && app.picking.is_none());
}

#[test]
fn the_forgot_line_is_said_only_once_the_controller_has_dropped_the_device() {
    let id = id_of(5);
    let (mut app, _rx) = running("forgot-gone");
    let device = overdeskd::controller::PairedDevice {
        id,
        name: "Old laptop".into(),
        online: false,
        os: None,
    };
    let state = |paired: Vec<_>, notice: Option<&str>| AppState {
        paired,
        notice: notice.map(Into::into),
        ..AppState::new("Me".into(), Os::MacOs)
    };
    let Screen::Running { state: shown, .. } = &mut app.screen else {
        unreachable!()
    };
    shown.paired = vec![device.clone()];
    let _ = app.apply(Message::AskForget(id));
    let _ = app.apply(Message::ConfirmForget);
    assert_eq!(app.forget.said(), None, "not yet: the controller has not answered");
    let _ = app.apply(Message::State(state(vec![device.clone()], None)));
    assert_eq!(app.forget.said(), None, "still paired, still waiting");
    let _ = app.apply(Message::State(state(vec![], None)));
    assert_eq!(app.forget.said(), Some("Old laptop"));
    let _ = app.apply(Message::AskForget(id));
    assert_eq!(app.forget.said(), None, "a new question clears the old line");
    // A refused Forget (the notice, and the device kept) is never said.
    let _ = app.apply(Message::AskForget(id));
    app.screen = Screen::Running {
        commands: mpsc::unbounded_channel().0,
        state: state(vec![device.clone()], None),
    };
    let _ = app.apply(Message::ConfirmForget);
    let _ = app.apply(Message::State(state(
        vec![device],
        Some("Couldn't forget that computer. Try again."),
    )));
    let _ = app.apply(Message::State(state(vec![], None)));
    assert_eq!(app.forget.said(), None, "the failure ended the wait");
}

#[test]
fn a_notice_already_on_screen_is_not_taken_for_a_failed_forget() {
    let id = id_of(5);
    let (mut app, _rx) = running("forgot-banner");
    let device = overdeskd::controller::PairedDevice {
        id,
        name: "Old laptop".into(),
        online: false,
        os: None,
    };
    let state = |paired: Vec<_>| AppState {
        paired,
        notice: Some("Something else".into()),
        ..AppState::new("Me".into(), Os::MacOs)
    };
    app.screen = Screen::Running {
        commands: mpsc::unbounded_channel().0,
        state: state(vec![device.clone()]),
    };
    let _ = app.apply(Message::AskForget(id));
    let _ = app.apply(Message::ConfirmForget);
    let _ = app.apply(Message::State(state(vec![device])));
    let _ = app.apply(Message::State(state(vec![])));
    assert_eq!(app.forget.said(), Some("Old laptop"), "the banner was not the Forget's");
}

#[test]
fn confirming_a_forget_leaves_the_snapshot_to_the_focus_move_it_ends_in() {
    let id = id_of(5);
    let (mut app, mut rx) = running("forgot-sequenced");
    let Screen::Running { state, .. } = &mut app.screen else {
        unreachable!()
    };
    state.paired = vec![overdeskd::controller::PairedDevice {
        id,
        name: "Old laptop".into(),
        online: false,
        os: None,
    }];
    let _ = app.update_for(Message::AskForget(id), true);
    let confirmed = app.update_for(Message::ConfirmForget, true).units();
    assert_eq!(sent(&mut rx), [Command::Forget(id)]);
    let mut other = running("forgot-sequenced-b").0;
    assert_eq!(
        other.update_for(Message::DismissNotice, true).units(),
        other.apply(Message::DismissNotice).units() + 1,
        "any other message gets the snapshot while a reader listens"
    );
    assert_eq!(confirmed, 2, "only the focus move: no snapshot beside it");
}

#[test]
fn the_forgot_line_ends_when_the_screen_changes_or_the_window_loses_focus() {
    let (mut app, _rx) = testing::running("forgot-ends");
    app.forget = kit::Forget::Said("Ada's PC".into());
    let _ = app.update(Message::DismissNotice);
    assert!(app.forget.said().is_some(), "nothing changed: still said");
    let Screen::Running { state, .. } = &mut app.screen else {
        unreachable!()
    };
    state.phase = Phase::Connecting {
        host: "h".into(),
        inbound: false,
    };
    let _ = app.update(Message::DismissNotice);
    assert_eq!(app.forget.said(), None, "the screen changed");
    app.forget = kit::Forget::Said("Ada's PC".into());
    // `apply`, not `update`: only `update` writes the process-wide focus flag other tests read.
    let _ = app.apply(Message::Focus(true));
    assert!(app.forget.said().is_some(), "gaining focus keeps it");
    let _ = app.apply(Message::Focus(false));
    assert_eq!(app.forget.said(), None, "losing focus clears it");
}

/// A desk of this computer (two monitors) and, if given, Studio's one monitor to the right of them.
pub(crate) fn desk_state(studio: Option<bool>) -> AppState {
    use overdeskd::controller::{BlockView, DeskView};
    let r = |x, y, w, h| overdesk_proto::Rect { x, y, w, h };
    let block = |n, name: &str, monitors, online| BlockView {
        id: id_of(n),
        name: name.into(),
        os: None,
        monitors,
        online,
        placement: None,
    };
    let me = block(1, "Me", vec![r(0, 0, 1600, 900), r(1600, 0, 2560, 1440)], true);
    let other = studio.map(|online| {
        let mut b = block(2, "Studio", vec![r(4160, 0, 1280, 720)], online);
        let ((m, mo), (t, to)) = (arranger::boxed(&me).unwrap(), arranger::boxed(&b).unwrap());
        b.placement = overdeskd::Placement::of(&m, &t, (to.0 - mo.0, to.1 - mo.1));
        b
    });
    AppState {
        desk: Some(DeskView { me, other }),
        ..AppState::new("Me".into(), Os::MacOs)
    }
}

#[test]
fn the_move_button_picks_a_computer_up_the_arrows_step_it_and_the_next_press_sends_where_it_is() {
    let (mut app, mut rx) = running("move-keys");
    let _ = app.on_state(desk_state(Some(true)));
    let studio = id_of(2);
    let picked = app.apply(Message::Move(studio));
    assert_eq!(app.moves.held(), Some(studio));
    assert_eq!(
        run(picked).focused,
        [view::MOVE_BUTTON],
        "a pointer pick-up leaves Enter on the button to drop it"
    );
    let _ = app.apply(Message::Nudge(Side::Below, false));
    let _ = app.apply(Message::Nudge(Side::Below, true));
    assert!(sent(&mut rx).is_empty(), "nothing leaves the app until the drop");
    assert!(
        run(app.apply(Message::Move(studio))).focused.is_empty(),
        "the drop has nothing to refocus"
    );
    let [Command::Arrange { peer, placement }] = &sent(&mut rx)[..] else {
        panic!("one Arrange")
    };
    assert_eq!(*peer, studio);
    assert_eq!((placement.side, placement.mine), (Side::Right, 1));
    assert!(
        placement.offset > 10,
        "slid down the edge by a whole step and a fine one: {placement:?}"
    );
    assert_eq!(app.moves.held(), None);
}

#[test]
fn escape_looking_away_and_tab_put_a_picked_up_computer_back_and_send_nothing() {
    let (mut app, mut rx) = running("move-cancel");
    let _ = app.on_state(desk_state(Some(true)));
    for undo in [Message::CancelMove, Message::Focus(false), Message::TabbedOut] {
        let _ = app.apply(Message::Move(id_of(2)));
        let _ = app.apply(Message::Nudge(Side::Below, false));
        let _ = app.apply(undo);
        assert_eq!(app.moves.held(), None);
        assert!(sent(&mut rx).is_empty());
    }
    let _ = app.apply(Message::Nudge(Side::Below, false));
    assert_eq!(app.moves.held(), None, "arrows pick nothing up");
}

#[test]
fn a_pointer_drop_sends_arrange_and_the_controller_is_left_to_refuse_a_computer_it_does_not_have() {
    let (mut app, mut rx) = running("move-pointer");
    let _ = app.on_state(desk_state(Some(false)));
    let p = overdeskd::Placement {
        mine: 0,
        side: Side::Above,
        theirs: 0,
        offset: 10,
    };
    let _ = app.apply(Message::Arrange(id_of(2), p));
    assert_eq!(
        sent(&mut rx),
        [Command::Arrange {
            peer: id_of(2),
            placement: p
        }]
    );
    let (mut app, mut rx) = running("move-nothing");
    let _ = app.on_state(desk_state(None));
    let _ = app.apply(Message::Move(id_of(2)));
    let _ = app.apply(Message::Arrange(id_of(2), p));
    assert!(app.moves.held().is_none());
    assert_eq!(
        sent(&mut rx).len(),
        1,
        "the drop is the controller's to refuse; only it is sent"
    );
}

#[test]
fn while_a_computer_is_held_the_arrows_and_escape_are_ours_and_modifiers_leave_them_alone() {
    use iced::keyboard::{Event, Key, Modifiers, key::Named};
    let press = |key: Named, modifiers| {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: iced::keyboard::key::Physical::Unidentified(iced::keyboard::key::NativeCode::Unidentified),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let id = iced::window::Id::unique();
    let free = iced::event::Status::Ignored;
    let key = |named, modifiers| move_key(press(named, modifiers), free, id);
    assert!(matches!(
        key(Named::ArrowLeft, Modifiers::empty()),
        Some(Message::Nudge(Side::Left, false))
    ));
    assert!(matches!(
        key(Named::ArrowRight, Modifiers::empty()),
        Some(Message::Nudge(Side::Right, false))
    ));
    assert!(matches!(
        key(Named::ArrowUp, Modifiers::empty()),
        Some(Message::Nudge(Side::Above, false))
    ));
    assert!(matches!(
        key(Named::ArrowDown, Modifiers::SHIFT),
        Some(Message::Nudge(Side::Below, true))
    ));
    assert!(matches!(
        key(Named::Escape, Modifiers::empty()),
        Some(Message::CancelMove)
    ));
    assert!(key(Named::Enter, Modifiers::empty()).is_none(), "Enter is the button's");
    for held in [Modifiers::CTRL, Modifiers::ALT, Modifiers::LOGO] {
        assert!(key(Named::ArrowLeft, held).is_none(), "{held:?}");
    }
    assert!(
        move_key(
            press(Named::ArrowLeft, Modifiers::empty()),
            iced::event::Status::Captured,
            id
        )
        .is_none()
    );
}

#[test]
fn only_a_held_computer_listens_for_arrows() {
    let (mut app, _rx) = running("move-subscription");
    let _ = app.on_state(desk_state(Some(true)));
    let idle = app.subscription().units();
    let _ = app.apply(Message::Move(id_of(2)));
    assert_eq!(app.subscription().units(), idle + 1);
    let _ = app.apply(Message::CancelMove);
    assert_eq!(app.subscription().units(), idle);
}

#[test]
fn escape_puts_the_focus_back_on_the_move_button_only_after_a_pick_up() {
    let (mut app, _rx) = running("move-escape-focus");
    let _ = app.on_state(desk_state(Some(true)));
    let _ = app.apply(Message::Move(id_of(2)));
    assert_eq!(
        run(app.apply(Message::CancelMove)).focused,
        [view::MOVE_BUTTON],
        "a focused step button goes away with the pick-up"
    );
    assert!(
        run(app.apply(Message::CancelMove)).focused.is_empty(),
        "nothing held, focus stays put"
    );
}

#[test]
fn a_step_button_hands_the_focus_back_to_the_move_button_so_enter_drops() {
    let (mut app, _rx) = running("move-step-focus");
    let _ = app.on_state(desk_state(Some(true)));
    assert!(
        run(app.apply(Message::Nudge(Side::Left, false))).focused.is_empty(),
        "nothing held"
    );
    let _ = app.apply(Message::Move(id_of(2)));
    assert_eq!(
        run(app.apply(Message::Nudge(Side::Left, false))).focused,
        [view::MOVE_BUTTON]
    );
}

#[test]
fn tab_keeps_the_pick_up_until_it_leaves_the_move_and_step_buttons() {
    let (mut app, _rx) = running("move-tab");
    let _ = app.on_state(desk_state(Some(true)));
    let _ = app.apply(Message::Move(id_of(2)));
    let _ = app.apply(Message::Tab(false));
    assert_eq!(app.moves.held(), Some(id_of(2)), "Tab onto a step button");
    let _ = app.apply(Message::TabbedOut);
    assert_eq!(app.moves.held(), None);
}

/// A control that is focused, or not.
struct Focused(bool);

impl Focusable for Focused {
    fn is_focused(&self) -> bool {
        self.0
    }
    fn focus(&mut self) {}
    fn unfocus(&mut self) {}
}

/// What [`OnPickUp`] answers for a page whose focused control has the id `focused` (none for `None`).
fn on_pick_up(focused: Option<&'static str>) -> bool {
    let mut op = OnPickUp::of(view::MOVE_BUTTON.into());
    let rect = iced::Rectangle::default();
    op.focusable(Some(&Id::new("other")), rect, &mut Focused(false));
    op.focusable(focused.map(Id::new).as_ref(), rect, &mut Focused(true));
    op.focusable(Some(&Id::new("after")), rect, &mut Focused(false));
    matches!(op.finish(), Outcome::Some(true))
}

#[test]
fn the_pick_up_survives_tab_only_on_its_move_and_step_buttons() {
    assert!(on_pick_up(Some(kit::STEPS[3])));
    assert!(on_pick_up(Some(view::MOVE_BUTTON)));
    assert!(!on_pick_up(Some("other")), "a control past the step buttons");
    assert!(!on_pick_up(None), "a control without an id, or none focused");
}

#[test]
fn the_page_is_never_enlarged_past_the_width_of_the_monitor() {
    assert_eq!(
        [600.0, 799.0, 800.0, 1093.0, 1279.0, 1280.0, f32::INFINITY].map(widest_zoom),
        [0, 0, 1, 2, 3, 4, 4]
    );
    let mut app = app("zoom-room");
    app.window = Some(iced::window::Id::unique());
    (app.gestures.zoom, app.drawn) = (2, 2);
    let narrow = |grow| Message::Room { width: 1093.0, grow };
    assert_eq!(app.apply(narrow(true)).units(), 0, "no room for a step more");
    assert_eq!(app.apply(narrow(false)).units(), 0, "the saved zoom fits");
    // Saved on a wider monitor: the window that opened too wide is brought onto this one, and the choice is kept.
    (app.gestures.zoom, app.drawn) = (4, 4);
    app.save_seq = 7;
    let ran = run_in_window(app.apply(narrow(false)), None);
    assert_eq!(ran.window.last().map(String::as_str), Some("maximize true"));
    assert_eq!(
        (app.gestures.zoom, app.drawn, app.save_seq),
        (4, 2, 7),
        "drawn smaller, not saved"
    );
    assert_eq!(
        app.apply(narrow(true)).units(),
        0,
        "no room for a step more: the choice stays"
    );
    let _ = run(app.apply(Message::Gesture(Trigger::SwipeLeft, GestureAction::Overview)));
    assert_eq!(
        Settings::load(&app.store).unwrap().zoom,
        4,
        "saving another choice keeps it too"
    );
    // A window asks as it opens, unless it opens at its normal size. It may be on the wider monitor again.
    let asks = |app: &mut App| run_in_window(app.open_window(), None).messages;
    assert!(
        matches!(
            asks(&mut app)[..],
            [Message::Room {
                width: 2000.0,
                grow: false
            }]
        ),
        "asked at the saved size, twice the normal one"
    );
    assert_eq!(app.drawn, 4);
    // From the smaller size the user's own step is the new choice.
    let _ = run_in_window(app.apply(narrow(false)), None);
    let _ = run(app.apply(Message::Zoom(Zoom::Out)));
    assert_eq!((app.gestures.zoom, app.drawn), (1, 1));
    (app.gestures.zoom, app.drawn) = (2, 0);
    let _ = run(app.apply(Message::Zoom(Zoom::Reset)));
    assert_eq!(
        Settings::load(&app.store).unwrap().zoom,
        0,
        "drawn at it already, but not saved"
    );
    app.gestures.zoom = 0;
    assert!(asks(&mut app).is_empty());
}

#[test]
fn choices_that_could_not_be_read_are_not_saved_over_until_the_user_makes_one() {
    let (mut app, _rx) = running("unread");
    app.gestures_unread = true;
    let seen = AppState {
        phase: mac_peer("Ada's Mac", FEATURE_MAGIC_MOUSE),
        ..state_of(&app).clone()
    };
    let _ = run(app.on_state(seen));
    assert_eq!(app.gestures.seen.as_deref(), Some("Ada's Mac"), "known for this run");
    assert_eq!(app.save_seq, 0, "but nothing the user did not ask for is written");
    let _ = run(app.apply(Message::Gesture(Trigger::SwipeLeft, GestureAction::Overview)));
    assert_eq!(Settings::load(&app.store).unwrap(), app.gestures, "a choice is saved");
    assert!(!app.gestures_unread);
}

#[test]
fn a_zoom_is_not_saved_over_choices_that_could_not_be_read() {
    let (mut app, _rx) = running("unread-zoom");
    app.gestures_unread = true;
    let _ = run(app.zoom_to(2));
    assert_eq!(app.gestures.zoom, 2, "it applies for this run");
    assert_eq!(app.save_seq, 0, "but the defaults are not written over the file");
    assert!(app.gestures_unread);
    assert!(app.notice.is_some(), "and the user is told why it will not last");
}

#[test]
fn the_page_that_follows_try_again_takes_the_focus_and_a_plain_start_does_not() {
    let started = || {
        let (tx, _) = mpsc::unbounded_channel();
        Message::Started(Ok((tx, watch::channel(AppState::new("Me".into(), Os::MacOs)).1)))
    };
    let failed = |app: &mut App| run(app.update_for(Message::Started(Err("x".into())), false)).focused;
    let mut app = app("retry-focus");
    app.key = app.screen_key();
    app.focused = true;
    assert!(failed(&mut app).is_empty(), "a first failure moves nothing");
    let _ = app.update_for(Message::Retry, false);
    assert_eq!(
        failed(&mut app),
        [view::RETRY_BUTTON],
        "failed again: the new Try again"
    );
    let _ = app.update_for(Message::Retry, false);
    assert_eq!(run(app.update_for(started(), false)).focused, [view::ADDRESS_TOGGLE]);
    app.screen = Screen::Starting;
    app.key = app.screen_key();
    assert!(
        run(app.update_for(started(), false)).focused.is_empty(),
        "a plain start"
    );
}

#[test]
fn the_inbox_and_the_feed_are_the_same_subscription_while_they_are_the_same_receiver() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let hash = |h: &dyn Fn(&mut DefaultHasher)| {
        let mut s = DefaultHasher::new();
        h(&mut s);
        s.finish()
    };
    let inbox = Inbox(Arc::new(tokio::sync::Mutex::new(Host::channel().1)));
    let other = Inbox(Arc::new(tokio::sync::Mutex::new(Host::channel().1)));
    assert_eq!(hash(&|s| inbox.hash(s)), hash(&|s| inbox.clone().hash(s)));
    assert_ne!(hash(&|s| inbox.hash(s)), hash(&|s| other.hash(s)));
    let feed = |id| Feed {
        id,
        rx: watch::channel(AppState::new("Me".into(), Os::MacOs)).1,
    };
    assert_eq!(hash(&|s| feed(1).hash(s)), hash(&|s| feed(1).hash(s)));
    assert_ne!(hash(&|s| feed(1).hash(s)), hash(&|s| feed(2).hash(s)));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn a_quit_by_the_system_with_no_controller_and_no_extension_just_ends() {
    system_quit(None); // nothing to say goodbye to, nobody to tell
}

#[test]
fn a_failed_start_tells_the_extension_nothing_is_running() {
    let counting = Arc::new(Counting::default());
    let mut app = app("ext-failed-start");
    app.ext = Some(counting.clone());
    let _ = app.apply(Message::Started(Err("denied".into())));
    assert_eq!(counting.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(matches!(app.screen, Screen::Failed(_)));
}

#[test]
fn a_failed_start_brings_the_window_forward_only_when_none_is_shown() {
    let mut app = app("failed-start-hidden");
    app.visible = true;
    assert_eq!(app.apply(Message::Started(Err("port taken".into()))).units(), 0);
    app.visible = false;
    assert_eq!(app.apply(Message::Started(Err("port taken".into()))).units(), 1);
}

#[test]
fn a_screen_reader_refresh_and_the_page_keys_are_handled_by_the_app() {
    let mut app = app("a11y-page");
    assert_eq!(app.apply(Message::A11y(a11y::Ask::Refresh)).units(), 0);
    assert!(app.apply(Message::Page(focus::STEP)).units() > 0, "the page scrolls");
}

#[test]
fn only_a_running_screen_has_a_desk() {
    assert!(desk_of(&Screen::Starting).is_none());
}

#[test]
fn keys_that_are_not_key_presses_never_move_a_held_computer() {
    let event = iced::Event::Window(iced::window::Event::Focused);
    assert!(move_key(event, iced::event::Status::Ignored, iced::window::Id::unique()).is_none());
}

#[test]
fn tabbing_off_every_control_puts_a_picked_up_computer_back() {
    let ran = run_typing(tabbed_out(view::MOVE_BUTTON.into()));
    assert!(matches!(ran.messages[..], [Message::TabbedOut]));
}

#[test]
fn the_reduce_motion_setting_is_read_again_only_after_the_gap() {
    let (mut app, _rx) = running("motion-gap");
    let t0 = Instant::now();
    assert_eq!(
        app.refresh_motion(t0, MOTION_READ_GAP).units(),
        1 + crate::testing::THEME_READS,
        "never read: read it"
    );
    assert_eq!(
        app.refresh_motion(t0 + MOTION_READ_GAP / 2, MOTION_READ_GAP).units(),
        0,
        "read a moment ago"
    );
    assert_eq!(
        app.refresh_motion(t0 + MOTION_READ_GAP, MOTION_READ_GAP).units(),
        1 + crate::testing::THEME_READS,
        "a full gap later"
    );
    assert_eq!(
        app.refresh_motion(t0 + MOTION_READ_GAP, Duration::ZERO).units(),
        1 + crate::testing::THEME_READS,
        "no gap: always"
    );
}

/// The taskbar button shows the app icon: the embedded PNG decodes into a window icon.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_window_carries_the_app_icon() {
    assert!(window_icon().is_some());
}

/// An edition whose licence is being saved, so it refuses a Cancel.
struct Saving;

impl crate::Extension for Saving {
    fn cancel_activation(&self) -> bool {
        false
    }
}

#[test]
fn a_cancel_the_edition_refuses_keeps_the_wait_and_says_it_is_saving() {
    let mut app = app("licence-saving");
    let _wait = app.licence.start(crate::testing::edition().activate().unwrap());
    app.ext = Some(Arc::new(Saving));
    assert_eq!(app.apply(Message::CancelActivate).units(), 0, "no focus to move");
    assert!(matches!(app.licence, form::Activation::Waiting { saving: true, .. }));
    let _ = app.apply(Message::Activated(Ok("a@b.c".into())));
    assert!(matches!(app.licence, form::Activation::Activated));
}
