use super::*;
use crate::ext::{Extension, Opaque, StatusLine};
use crate::testing::{FakeTray, run_in_window};
use overdeskd::controller::AppState;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// An extension that records what the app tells it.
#[derive(Default)]
struct Fake(Mutex<Vec<String>>);

impl Extension for Fake {
    fn on_menu(&self, id: &str) {
        self.0.lock().unwrap().push(format!("menu:{id}"));
    }
    fn on_button(&self) {
        self.0.lock().unwrap().push("button".into());
    }
    fn on_state(&self, _: &AppState) {
        self.0.lock().unwrap().push("state".into());
    }
}

/// An app wired to a fake extension.
fn app() -> (App, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let mut app = crate::App::new(crate::Screen::Starting, crate::ThemeMode::Light);
    app.ext = Some(fake.clone());
    (app, fake)
}

#[test]
fn a_menu_click_reaches_the_extension() {
    let (mut app, fake) = app();
    let _ = app.apply(Message::Host(HostMsg::Tray(tray::Action::Menu("x".into()))));
    assert_eq!(*fake.0.lock().unwrap(), ["menu:x"]);
}

#[test]
fn the_status_line_follows_the_extension_and_its_button_reaches_it() {
    let (mut app, fake) = app();
    let line = StatusLine {
        text: "Ready".into(),
        button: Some(("Go".into(), true)),
    };
    let _ = app.apply(Message::Host(HostMsg::Request(Request::Status(Some(line.clone())))));
    assert_eq!(app.status, Some(line));
    let _ = app.apply(Message::Host(HostMsg::ExtensionButton));
    assert_eq!(*fake.0.lock().unwrap(), ["button"]);
    let _ = app.apply(Message::Host(HostMsg::Request(Request::Status(None))));
    assert_eq!(app.status, None);
}

#[test]
fn a_notice_from_the_extension_is_shown() {
    let (mut app, _) = app();
    let _ = app.apply(Message::Host(HostMsg::Request(Request::Notice("Hello".into()))));
    assert_eq!(app.notice.as_deref(), Some("Hello"));
}

#[test]
fn a_saved_file_is_announced_and_a_failure_hides_the_raw_error() {
    let (mut app, _) = app();
    let saved = diag::Saved {
        name: "d.txt".into(),
        path: "/Users/x/Downloads/d.txt".into(),
        in_downloads: true,
        opened: true,
        url: None,
    };
    let _ = app.apply(Message::Host(HostMsg::Diagnosed(Ok(saved))));
    assert_eq!(app.notice.as_deref(), Some("Saved d.txt to Downloads."));
    let _ = app.apply(Message::Host(HostMsg::Diagnosed(Err(
        "os error 13 at /secret/path".into()
    ))));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|n| n.contains("Couldn't save") && !n.contains("secret"))
    );
}

#[test]
fn the_window_comes_forward_for_a_diagnostics_result_only_when_it_is_needed() {
    let saved = |opened| diag::Saved {
        name: "d.txt".into(),
        path: "/Users/x/Downloads/d.txt".into(),
        in_downloads: true,
        opened,
        url: None,
    };
    let (mut app, _) = app();
    let units = |app: &mut App, r| app.apply(Message::Host(HostMsg::Diagnosed(r))).units();
    assert_eq!(
        units(&mut app, Ok(saved(true))),
        0,
        "the browser already has the user's eyes"
    );
    assert_eq!(units(&mut app, Ok(saved(false))), 1);
    assert_eq!(units(&mut app, Err("x".into())), 1);
}

#[test]
fn the_extension_sees_every_state() {
    let (mut app, fake) = app();
    let state = AppState::new("Me".into(), overdesk_proto::Os::MacOs);
    let _ = app.apply(Message::State(state));
    assert_eq!(*fake.0.lock().unwrap(), ["state"]);
}

/// Screens that record what the app asks of them.
#[derive(Default)]
struct Screens {
    /// What reached them, in order.
    seen: Mutex<Vec<String>>,
    /// Whether they read typed text.
    reads: bool,
}

/// A message of the screens' own.
#[derive(Debug)]
struct Ping(u8);
impl crate::ExtMsg for Ping {}

impl crate::ProUi for Screens {
    fn update(&self, msg: &dyn std::any::Any, _host: &crate::Host) {
        if let Some(Ping(n)) = msg.downcast_ref() {
            self.seen.lock().unwrap().push(format!("ping:{n}"));
        }
    }
    fn connect_text(&self, text: &str) -> bool {
        self.seen.lock().unwrap().push(format!("text:{text}"));
        self.reads
    }
}

/// An extension that has `Screens`.
struct WithScreens(Arc<Screens>);
impl Extension for WithScreens {
    fn ui(&self) -> Option<&dyn crate::ProUi> {
        Some(&*self.0)
    }
}

/// An app, running with a command channel, whose extension has `screens`.
fn app_with(screens: &Arc<Screens>) -> (App, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = crate::App::new(crate::Screen::Starting, crate::ThemeMode::Light);
    app.ext = Some(Arc::new(WithScreens(screens.clone())));
    app.host = Some(crate::Host::channel().0);
    app.screen = Screen::Running {
        commands: tx,
        state: AppState::new("Me".into(), overdesk_proto::Os::MacOs),
    };
    (app, rx)
}

#[test]
fn a_message_of_the_screens_comes_back_to_them() {
    let screens = Arc::new(Screens::default());
    let (mut app, _rx) = app_with(&screens);
    let _ = app.apply(Message::Ext(Arc::new(Ping(7))));
    assert_eq!(*screens.seen.lock().unwrap(), ["ping:7"]);
}

#[test]
fn typed_text_the_app_cannot_read_goes_to_the_screens_only() {
    let screens = Arc::new(Screens::default());
    let (mut app, mut rx) = app_with(&screens);
    app.form.address = " [fe80::1] ".into();
    let _ = app.apply(Message::Connect);
    assert_eq!(*screens.seen.lock().unwrap(), ["text:[fe80::1]"]);
    assert!(rx.try_recv().is_err(), "the controller is never asked to read it");
    // An address the app reads is never offered to them.
    let screens = Arc::new(Screens::default());
    let (mut app, mut rx) = app_with(&screens);
    app.form.address = "192.168.1.5".into();
    let _ = app.apply(Message::Connect);
    assert!(screens.seen.lock().unwrap().is_empty());
    assert!(matches!(rx.try_recv(), Ok(Command::Connect { .. })));
}

#[test]
fn the_extension_state_is_kept_for_its_views() {
    let (mut app, _) = app();
    assert!(app.ext_state.is_none());
    let _ = app.apply(Message::Host(HostMsg::Request(Request::State(Opaque(Arc::new(5_u8))))));
    let kept = app.ext_state.as_deref().and_then(|s| s.downcast_ref::<u8>());
    assert_eq!(kept, Some(&5));
}
use crate::testing::{run, run_with, running, sent};
use overdeskd::controller::NearbyDevice;

/// A paired or unpaired device nearby, named for its id byte.
fn near(n: u8, paired: bool) -> NearbyDevice {
    NearbyDevice {
        name: format!("PC {n}"),
        os: overdesk_proto::Os::Windows,
        address: format!("10.0.0.{n}:24801").parse().unwrap(),
        id: overdesk_proto::PeerId([n; 16]),
        paired,
    }
}

/// Applies a host message.
fn host(app: &mut App, m: HostMsg) -> Task<Message> {
    app.apply(Message::Host(m))
}

#[test]
fn the_login_item_is_read_at_start_off_the_ui_thread() {
    let ran = run(login_at_start());
    assert!(
        matches!(ran.messages[..], [Message::Host(HostMsg::LoginKnown(_))]),
        "{:?}",
        ran.messages
    );
}

#[test]
fn menu_and_button_clicks_with_no_extension_are_ignored() {
    let (mut app, _rx) = running("host-no-ext");
    assert_eq!(host(&mut app, HostMsg::Tray(tray::Action::Menu("x".into()))).units(), 0);
    assert_eq!(host(&mut app, HostMsg::ExtensionButton).units(), 0);
}

#[test]
fn open_at_login_known_at_start_is_shown() {
    let (mut app, _rx) = running("host-login-known");
    let _ = host(&mut app, HostMsg::LoginKnown(true));
    assert!(app.login);
    let _ = host(&mut app, HostMsg::LoginKnown(false));
    assert!(!app.login);
}

/// What ends every session before the process ends or is replaced.
const GOODBYE: [Command; 1] = [Command::Quit];

#[test]
fn without_a_tray_closing_the_window_quits_and_with_one_it_only_hides() {
    let (mut app, mut rx) = running("host-close");
    let id = iced::window::Id::unique();
    app.visible = true;
    app.focused = true;
    let started = std::time::Instant::now();
    let ran = run_with(|| host(&mut app, HostMsg::CloseRequested(id)));
    assert!(ran.exited, "no way back: quit");
    assert_eq!(sent(&mut rx), GOODBYE, "the session ends first, as from the tray");
    assert!(
        started.elapsed() >= crate::SHUTDOWN_GRACE,
        "and gets its moment to release input"
    );
    assert!(app.visible && app.focused);
    let hide = app.hide(id);
    assert_eq!(hide.units(), 2, "the reader lets go, then the window closes");
    assert!(!app.visible && !app.focused, "pairing closes with the window");
}

#[test]
fn showing_the_window_marks_it_visible_and_asks_the_window_to_come_forward() {
    let (mut app, _rx) = running("host-show");
    app.visible = false;
    assert_eq!(
        host(&mut app, HostMsg::Tray(tray::Action::Show)).units(),
        2,
        "opened, then focused"
    );
    assert!(app.visible && app.window.is_some());
    assert_eq!(
        host(&mut app, HostMsg::Tray(tray::Action::Show)).units(),
        2,
        "forward: not minimised, focused"
    );
    assert_eq!(
        bring_forward(iced::window::Id::unique()).units(),
        2,
        "not minimised, focused"
    );
    assert!(matches!(show(), Message::Host(HostMsg::Tray(tray::Action::Show))));
}

#[test]
fn connect_from_the_tray_dials_the_address_announced_now_and_holds_it_to_the_paired_identity() {
    let (mut app, mut rx) = running("host-connect");
    let nearby = AppState {
        nearby: vec![near(1, false), near(2, true)],
        ..AppState::new("Me".into(), overdesk_proto::Os::MacOs)
    };
    let _ = app.apply(Message::State(nearby));
    let key = |n: u8| overdesk_proto::PeerId([n; 16]).to_hex();
    let _ = host(&mut app, HostMsg::Tray(tray::Action::Connect(key(2))));
    assert_eq!(
        sent(&mut rx),
        [Command::Connect {
            address: "10.0.0.2:24801".parse().unwrap(),
            side: None,
            expect: Some(overdesk_proto::PeerId([2; 16]))
        }],
        "the saved place is kept"
    );
    // An unpaired device, or one that has left, is never dialled from the menu.
    let _ = host(&mut app, HostMsg::Tray(tray::Action::Connect(key(1))));
    let _ = host(&mut app, HostMsg::Tray(tray::Action::Connect(key(9))));
    assert!(sent(&mut rx).is_empty());
}

#[test]
fn disconnect_from_the_tray_ends_the_session_and_quit_ends_it_before_leaving() {
    let (mut app, mut rx) = running("host-quit");
    let _ = host(&mut app, HostMsg::Tray(tray::Action::Disconnect));
    assert_eq!(sent(&mut rx), [Command::Disconnect]);
    let started = std::time::Instant::now();
    let ran = run_with(|| host(&mut app, HostMsg::Tray(tray::Action::Quit)));
    assert_eq!(sent(&mut rx), GOODBYE);
    assert!(ran.exited);
    assert!(
        started.elapsed() >= crate::SHUTDOWN_GRACE,
        "the controller gets its moment first"
    );
}

#[test]
fn an_extension_asking_for_a_redraw_is_handled_and_starts_nothing() {
    let (mut app, _rx) = running("host-refresh");
    assert_eq!(host(&mut app, HostMsg::Request(Request::Refresh)).units(), 0);
}

#[test]
fn an_extension_focus_this_page_cannot_take_lands_on_the_pages_main_action() {
    use crate::{testing::run_typing, view};
    let (mut app, _rx) = running("host-focus-fallback");
    let mut ask = |id: &str| host(&mut app, HostMsg::Request(Request::Focus(id.into())));
    // The test page has none of the named controls, as a status page under a closing strip lacks the way to the phones.
    assert_eq!(run(ask("open-phones")).focused, [view::STATUS_ACTION]);
    // A control that holds the focus after the request keeps it.
    assert_eq!(run_typing(ask(view::ADDRESS_TOGGLE)).focused, [view::ADDRESS_TOGGLE]);
}

#[test]
fn an_extension_focus_on_the_failed_page_lands_on_try_again() {
    use crate::view;
    let (mut app, _rx) = running("host-focus-failed");
    app.screen = Screen::Failed("Port in use".into());
    let asked = host(&mut app, HostMsg::Request(Request::Focus("open-phones".into())));
    assert_eq!(run(asked).focused, [view::RETRY_BUTTON]);
}

#[test]
fn a_focus_asked_with_no_window_lands_in_the_window_that_opens_next() {
    use crate::view;
    let (mut app, _rx) = running("host-focus-hidden");
    let show = || HostMsg::Tray(tray::Action::Show);
    assert!(run_in_window(host(&mut app, show()), None).focused.is_empty());
    app.window = None; // closed to the tray
    let _ = host(&mut app, HostMsg::Request(Request::Focus(view::MOVE_BUTTON.into())));
    let ran = run_in_window(host(&mut app, show()), None);
    assert_eq!(ran.window[0], "open");
    assert!(
        ran.focused.iter().any(|id| id == view::MOVE_BUTTON),
        "{:?}",
        ran.focused
    );
    // Asked for once: the window after that one starts fresh.
    app.window = None;
    assert!(run_in_window(host(&mut app, show()), None).focused.is_empty());
}

#[test]
fn the_extension_can_bring_the_window_move_the_focus_and_restart_the_app() {
    let (mut app, mut rx) = running("host-requests");
    let ran = run(host(&mut app, HostMsg::Request(Request::ShowWindow)));
    assert!(matches!(
        ran.messages[..],
        [Message::Host(HostMsg::Tray(tray::Action::Show))]
    ));
    assert_eq!(host(&mut app, HostMsg::Request(Request::Focus("go".into()))).units(), 3);
    let ran = run_with(|| host(&mut app, HostMsg::Request(Request::Restart)));
    assert_eq!(
        sent(&mut rx),
        GOODBYE,
        "the session ends before the process is replaced"
    );
    assert!(matches!(ran.messages[..], [Message::Relaunch]));
    assert_eq!(host(&mut app, HostMsg::Request(Request::Disconnect)).units(), 0);
    assert_eq!(sent(&mut rx), GOODBYE, "the goodbye alone, and the app stays");
}

/// The saver the diagnostics task is given in place of the real one: it reports what it was asked.
fn fake_save(facts: diag::Facts, store: &std::path::Path, report: bool) -> Result<diag::Saved, String> {
    Err(format!("{report}|{}|{}", store.display(), facts.lines.join(";")))
}

#[test]
fn a_bug_report_is_saved_off_the_ui_thread_with_the_apps_own_facts() {
    let (mut app, _rx) = running("host-diag");
    app.login = true;
    let ran = run(app.diagnose(true, fake_save));
    let [Message::Host(HostMsg::Diagnosed(Err(text)))] = &ran.messages[..] else {
        unreachable!("{:?}", ran.messages)
    };
    let (flag, rest) = text.split_once('|').unwrap();
    let (store, lines) = rest.split_once('|').unwrap();
    assert_eq!(flag, "true");
    assert_eq!(std::path::Path::new(store), app.store);
    assert!(lines.contains("connection: idle"), "{lines}");
    assert!(lines.ends_with(&app.app_lines().join(";")), "{lines}");
    let ran = run(app.diagnose(false, fake_save));
    assert!(matches!(&ran.messages[..], [Message::Host(HostMsg::Diagnosed(Err(t)))] if t.starts_with("false|")));
}

#[test]
fn the_diagnostics_header_says_which_screen_the_app_is_on_and_what_it_has() {
    let (mut app, _rx) = running("host-lines");
    app.login = true;
    let lines = app.app_lines();
    assert_eq!(lines[0], "app screen: running");
    assert_eq!(lines[1], "tray: no, open at login: yes");
    assert_eq!(
        lines.len(),
        if cfg!(target_os = "macos") { 3 } else { 2 },
        "the permissions are a Mac's"
    );
    #[cfg(target_os = "macos")]
    assert!(lines[2].starts_with("permissions: input monitoring "));
    for (screen, text) in [
        (Screen::Starting, "app screen: starting"),
        (Screen::Failed("no port".into()), "app screen: failed: no port"),
        (
            Screen::Permissions {
                input_monitoring: false,
                accessibility: false,
            },
            "app screen: permissions",
        ),
    ] {
        app.screen = screen;
        assert_eq!(app.app_lines()[0], text);
    }
    assert_eq!(app.edition_report(2).version, env!("CARGO_PKG_VERSION"));
    assert!(!app.edition_report(2).pro);
}

#[test]
fn open_at_login_flips_on_the_blocking_pool_and_reports_what_really_happened() {
    let (mut app, _rx) = running("host-toggle");
    let ran = run(app.toggle_login(true, Ok));
    assert!(matches!(
        ran.messages[..],
        [Message::Host(HostMsg::LoginDone {
            from_tray: true,
            result: Ok(true)
        })]
    ));
    app.login = true;
    let ran = run(app.toggle_login(false, |on| if on { Ok(true) } else { Err("denied".into()) }));
    assert!(
        matches!(&ran.messages[..], [Message::Host(HostMsg::LoginDone { from_tray: false, result: Err(e) })] if e == "denied")
    );
    // Both the window's switch and the tray's item start it.
    assert_eq!(host(&mut app, HostMsg::ToggleLogin).units(), 1);
    assert_eq!(host(&mut app, HostMsg::Tray(tray::Action::ToggleLogin)).units(), 1);
}

#[test]
fn a_login_change_that_failed_shows_a_sentence_and_the_tray_brings_the_window_for_it() {
    let (mut app, _rx) = running("host-done");
    let done = |from_tray, result| HostMsg::LoginDone { from_tray, result };
    app.visible = true;
    assert_eq!(host(&mut app, done(true, Ok(true))).units(), 0);
    assert!(app.login && app.login_error.is_none());
    let err = || Err("raw detail".to_owned());
    assert_eq!(
        host(&mut app, done(true, err())).units(),
        0,
        "the window is already open"
    );
    assert_eq!(
        app.login_error.as_deref(),
        Some("Couldn't change Open at login. Try again, or change it in your system settings.")
    );
    assert!(app.login, "a failure leaves the setting as it was");
    app.visible = false;
    assert_eq!(
        host(&mut app, done(false, err())).units(),
        0,
        "from the window: they are looking at it"
    );
    assert_eq!(
        host(&mut app, done(true, err())).units(),
        1,
        "from the tray, hidden: bring it forward"
    );
    let _ = host(&mut app, done(true, Ok(false)));
    assert!(!app.login && app.login_error.is_none(), "a success clears the error");
}

#[test]
fn a_failed_tray_leaves_the_window_working() {
    let (mut app, _rx) = running("host-notray");
    assert_eq!(host(&mut app, HostMsg::CreateTray(false)).units(), 1, "the timed retry");
    assert!(app.tray.is_none());
    let mut app = crate::testing::app("host-notray-start");
    assert_eq!(
        host(&mut app, HostMsg::CreateTray(false)).units(),
        1,
        "before the controller runs too"
    );
    assert!(app.tray.is_none());
}

#[test]
fn the_tray_items_for_a_report_and_for_saving_start_a_save_each() {
    let (mut app, _rx) = running("host-tray-diag");
    assert_eq!(host(&mut app, HostMsg::Tray(tray::Action::Report)).units(), 1);
    assert_eq!(host(&mut app, HostMsg::Tray(tray::Action::SaveDiagnostics)).units(), 1);
}

#[test]
fn a_report_before_the_controller_runs_says_so() {
    let mut app = crate::testing::app("host-diag-early");
    let ran = run(app.diagnose(false, fake_save));
    assert!(matches!(
        &ran.messages[..],
        [Message::Host(HostMsg::Diagnosed(Err(t)))] if t.contains("connection: controller not running")
    ));
}

#[test]
fn the_status_line_can_be_cleared_by_the_extension() {
    let (mut app, _rx) = running("host-misc");
    app.status = Some(StatusLine {
        text: "x".into(),
        button: None,
    });
    let _ = host(&mut app, HostMsg::Request(Request::Status(None)));
    assert!(app.status.is_none());
}

#[test]
fn a_tray_answers_the_code_that_was_picked_and_not_one_that_came_since() {
    let (mut app, _rx) = running("host-answer");
    if let Screen::Running { state, .. } = &mut app.screen {
        state.phase = Phase::Pairing {
            peer: "p".into(),
            code: 654_321,
        };
    }
    let ran = run(host(
        &mut app,
        HostMsg::Tray(tray::Action::Answer {
            code: 123_456,
            matches: true,
        }),
    ));
    assert!(matches!(
        ran.messages[..],
        [Message::Send(Command::Answer {
            code: 123_456,
            matches: true
        })]
    ));
}

#[test]
fn the_login_setting_reaches_the_tray_when_it_is_read_and_again_when_it_changes() {
    let (mut app, _rx) = running("host-tray-login");
    let (tray, calls) = FakeTray::boxed();
    app.tray = Some(tray);
    let _ = host(&mut app, HostMsg::LoginKnown(true));
    assert!(app.login);
    let _ = host(
        &mut app,
        HostMsg::LoginDone {
            from_tray: true,
            result: Err("denied".into()),
        },
    );
    let _ = host(
        &mut app,
        HostMsg::LoginDone {
            from_tray: true,
            result: Ok(false),
        },
    );
    assert_eq!(*calls.lock().unwrap(), ["login true", "login true", "login false"]);
}

/// What the window was asked, running `message` in a window that answers.
fn windowed(app: &mut App, message: HostMsg) -> Vec<String> {
    run_in_window(host(app, message), None).window
}

#[test]
fn showing_opens_one_window_and_a_second_show_focuses_it_instead() {
    let (mut app, _rx) = running("host-forward");
    app.visible = false;
    let show = || HostMsg::Tray(tray::Action::Show);
    let opened = windowed(&mut app, show());
    let id = app.window.expect("open");
    // The reader attaches (a `run` on the window), on every OS.
    assert_eq!(opened, ["open", "run", "focus"]);
    assert!(app.visible);
    assert_eq!(
        windowed(&mut app, show()),
        ["minimize false", "focus"],
        "no second window"
    );
    assert_eq!(app.window, Some(id));
}

#[test]
fn hiding_closes_the_window_and_the_next_show_opens_a_new_one_with_the_state_kept() {
    let (mut app, _rx) = running("host-hide");
    let (tray, _) = FakeTray::boxed();
    app.tray = Some(tray);
    app.form.address = "10.0.0.7".into();
    let shown = |app: &mut App| windowed(app, HostMsg::Tray(tray::Action::Show));
    let _ = shown(&mut app);
    let first = app.window.expect("open");
    let ran = run_in_window(host(&mut app, HostMsg::CloseRequested(first)), None);
    assert_eq!(
        ran.window,
        ["run", "close"],
        "the reader lets go, then the window closes"
    );
    assert!(!ran.exited && !app.visible && app.window.is_none());
    assert!(shown(&mut app).contains(&"open".to_owned()));
    assert_ne!(app.window, Some(first), "a new window, not the closed one");
    assert_eq!(app.form.address, "10.0.0.7", "what was typed stays");
    assert!(matches!(app.screen, Screen::Running { .. }));
}

#[test]
fn closing_to_the_tray_puts_a_held_computer_back_and_ends_the_said_line_as_looking_away_does() {
    let (mut app, mut rx) = running("host-hide-held");
    app.tray = Some(FakeTray::boxed().0);
    let _ = app.on_state(crate::tests::desk_state(Some(true)));
    let _ = app.apply(Message::Move(overdesk_proto::PeerId([2; 16])));
    assert!(app.moves.held().is_some());
    app.forget = crate::kit::Forget::Said("PC".into());
    let _ = host(&mut app, HostMsg::CloseRequested(iced::window::Id::unique()));
    assert_eq!(app.moves.held(), None);
    assert!(app.forget.said().is_none());
    assert!(sent(&mut rx).is_empty(), "put back, not dropped where it was");
}

/// Opens a tray that records its calls, or fails as a desktop without a tray does.
fn open_fake(
    host: bool,
    _: Option<&AppState>,
    _: bool,
    _: &[crate::ext::MenuItemSpec],
) -> Result<Box<dyn tray::TrayMenu>, String> {
    if host {
        Ok(FakeTray::boxed().0)
    } else {
        Err("no host".into())
    }
}

#[test]
fn a_tray_that_opens_is_kept_and_one_that_cannot_shows_a_hidden_window() {
    let (mut app, _rx) = running("host-open");
    assert_eq!(app.create_tray(true, open_fake).units(), 0);
    assert!(app.tray.is_some());
    // Started at login, hidden, with no tray to bring it back: the window is shown.
    let (mut app, _rx) = running("host-open-fail");
    app.visible = false;
    app.tray_refused = true; // not the first refusal: no timed retry to wait out here
    let ran = run(app.create_tray(false, open_fake));
    assert!(app.tray.is_none());
    assert!(matches!(
        ran.messages[..],
        [Message::Host(HostMsg::Tray(tray::Action::Show))]
    ));
}

#[test]
fn a_missing_tray_is_asked_for_again_one_probe_at_a_time_and_a_refusal_is_remembered() {
    let (mut app, _rx) = running("host-retry");
    let t0 = Instant::now();
    assert_eq!(app.retry_tray(t0).units(), 1, "no tray yet: probe again");
    assert_eq!(
        app.retry_tray(t0 + TRAY_RETRY_GAP * 2).units(),
        0,
        "a probe is already running"
    );
    app.visible = true;
    let _ = app.create_tray(false, open_fake);
    assert!(app.tray_refused && !app.probing);
    let _ = app.create_tray(false, open_fake);
    assert!(app.tray.is_none() && app.tray_refused);
    let _ = app.create_tray(true, open_fake);
    assert_eq!(
        app.retry_tray(t0 + TRAY_RETRY_GAP * 4).units(),
        0,
        "a tray is there: nothing to ask"
    );
}

#[test]
fn the_first_refused_tray_schedules_one_timed_retry_and_the_start_up_probe_blocks_an_early_focus() {
    let (mut app, _rx) = running("host-late");
    app.visible = true;
    app.probing = true;
    assert_eq!(app.create_tray(false, open_fake).units(), 1, "the timer");
    assert_eq!(
        app.create_tray(false, open_fake).units(),
        0,
        "only the first refusal sets it"
    );
    // The timer says TrayRetry, and that message runs the retry (a probe, since none is out and no tray is up).
    let fired = crate::testing::run_with(|| tray_timer(Duration::ZERO)).messages;
    assert!(
        matches!(fired[..], [Message::Host(HostMsg::TrayRetry)]),
        "the timer says TrayRetry"
    );
    app.probing = false;
    assert_eq!(
        app.apply(Message::Host(HostMsg::TrayRetry)).units(),
        1,
        "TrayRetry reaches retry_tray"
    );
    app.probing = false;
    // The gap after the probe, as `retry_tray` measures it.
    let t0 = Instant::now();
    assert_eq!(app.retry_tray(t0).units(), 0, "within the gap of the retry just made");
    assert_eq!(app.retry_tray(t0 + TRAY_RETRY_GAP).units(), 1);
    let _ = app.create_tray(true, open_fake);
    assert_eq!(app.retry_tray(t0 + TRAY_RETRY_GAP * 3).units(), 0, "a tray is there");
    // `begin` stamps the start-up probe, so a focus within the gap after it asks nothing.
    let (mut app, _) = App::begin(Screen::Failed("x".into()), &crate::testing::launch());
    app.probing = false;
    assert_eq!(
        app.retry_tray(Instant::now()).units(),
        0,
        "too soon after the start-up probe"
    );
    assert_eq!(app.retry_tray(Instant::now() + TRAY_RETRY_GAP).units(), 1);
}

#[test]
fn a_second_answer_does_not_build_a_second_tray() {
    let (mut app, _rx) = running("host-two");
    let _ = app.create_tray(true, open_fake);
    let (first, calls) = FakeTray::boxed();
    app.tray = Some(first);
    let opened = |_: bool,
                  _: Option<&AppState>,
                  _: bool,
                  _: &[crate::ext::MenuItemSpec]|
     -> Result<Box<dyn tray::TrayMenu>, String> { panic!("opened a second tray") };
    let _ = app.create_tray(true, opened);
    app.tray.as_ref().unwrap().set_login(true);
    assert_eq!(*calls.lock().unwrap(), ["login true"], "the first tray stays");
}

#[test]
fn quick_focus_gains_cannot_use_up_the_tray_retries_before_a_late_panel_exists() {
    let (mut app, _rx) = running("host-cap");
    app.visible = true;
    let t0 = Instant::now();
    let ask = |app: &mut App, secs: u64| {
        let n = app.retry_tray(t0 + Duration::from_secs(secs)).units();
        let _ = app.create_tray(false, open_fake);
        n
    };
    assert_eq!(ask(&mut app, 0), 1, "the first probe");
    assert_eq!(
        ask(&mut app, 1) + ask(&mut app, 5) + ask(&mut app, 29),
        0,
        "too soon after it"
    );
    assert_eq!(ask(&mut app, 30), 1, "a gap later the panel may be there");
    assert_eq!(ask(&mut app, 60), 1, "and the retries never run out");
}

/// A focus gain asks for a tray again on every system and reads the reduce-motion setting, on Linux/BSD at most
/// once a gap.
#[test]
fn a_focus_gain_asks_for_a_tray_again() {
    let (mut app, _rx) = running("host-focus");
    app.visible = true;
    assert_eq!(app.apply(Message::Focus(true)).units(), 2 + crate::testing::THEME_READS);
    assert!(app.probing, "a probe starts on every system");
    let _ = app.apply(Message::Focus(false));
    let again = app.apply(Message::Focus(true)).units();
    assert_eq!(again, usize::from(cfg!(not(free_unix))), "one probe at a time");
}

#[test]
fn a_save_or_a_login_change_that_panics_is_reported_as_a_failure() {
    let (mut app, _rx) = running("host-panic");
    let ran = run(app.diagnose(false, |_, _, _| panic!("disk gone")));
    assert!(matches!(&ran.messages[..], [Message::Host(HostMsg::Diagnosed(Err(e)))] if e.contains("panic")));
    let ran = run(app.toggle_login(false, |_| panic!("registry gone")));
    assert!(matches!(
        &ran.messages[..],
        [Message::Host(HostMsg::LoginDone { result: Err(e), .. })] if e.contains("panic")
    ));
}

#[test]
fn a_new_attempt_clears_the_last_ones_error_so_the_same_failure_is_said_again() {
    let (mut app, _rx) = running("host-again");
    let failed = HostMsg::LoginDone {
        from_tray: false,
        result: Err("x".into()),
    };
    let _ = host(&mut app, failed);
    assert!(app.login_error.is_some());
    let _ = app.toggle_login(false, Ok);
    assert_eq!(app.login_error, None);
    let _ = host(&mut app, HostMsg::Diagnosed(Err("x".into())));
    assert!(app.notice.is_some());
    let _ = app.diagnose(false, fake_save);
    assert_eq!(app.notice, None);
}

#[test]
fn a_disconnect_from_the_extension_with_nothing_running_says_nothing() {
    let (mut app, _) = app();
    assert_eq!(host(&mut app, HostMsg::Request(Request::Disconnect)).units(), 0);
}

#[test]
fn the_permissions_line_says_each_one_by_name() {
    assert_eq!(
        permissions_line((true, false)),
        "permissions: input monitoring yes, accessibility no"
    );
}
