use super::*;
use crate::ext::{Extension, ProUi, StatusLine};
use crate::kit::forget_prompt;
use crate::testing::Edition;
use iced_test::simulator;
use overdesk_proto::PeerId as Id;
use overdeskd::controller::{NearbyDevice, PairedDevice, PeerView};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[test]
fn the_address_to_type_uses_the_lan_ip_when_listening_everywhere() {
    let lan = Some("192.168.1.5".parse().unwrap());
    let any = Some(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 24801));
    assert_eq!(
        address_line(any, lan).as_deref(),
        Some("This computer: 192.168.1.5:24801")
    );
    assert_eq!(address_line(any, None), None, "no network, nothing to show");
    let bound = Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 7));
    assert_eq!(address_line(bound, lan).as_deref(), Some("This computer: 10.0.0.2:7"));
    assert_eq!(address_line(None, lan), None);
}

#[test]
fn forgetting_asks_by_name() {
    assert_eq!(forget_prompt("MacBook"), "Forget MacBook? You'll need to pair again.");
}

fn id_of(n: u8) -> Id {
    Id([n; 16])
}

fn device(name: &str, os: Os, n: u8, paired: bool) -> NearbyDevice {
    NearbyDevice {
        name: name.into(),
        os,
        address: SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, n), 24801),
        id: id_of(n),
        paired,
    }
}

/// An app on the running screen in `phase`, with the gesture choices at their defaults.
fn running(phase: Phase, edit: impl FnOnce(&mut AppState)) -> App {
    let mut state = AppState::new("Studio".into(), Os::MacOs);
    state.phase = phase;
    edit(&mut state);
    let screen = Screen::Running {
        commands: mpsc::unbounded_channel().0,
        state,
    };
    let mut app = App::new(screen, ThemeMode::Light);
    app.gestures = overdeskd::gestures::Settings::default();
    app.pro = false;
    app.settled()
}

fn idle(edit: impl FnOnce(&mut AppState)) -> App {
    running(Phase::Idle, edit)
}

/// The window's whole page, tall enough that nothing scrolls out of reach.
fn page(app: &App) -> iced_test::Simulator<'_, Message> {
    iced_test::Simulator::with_size(iced::Settings::default(), iced::Size::new(900.0, 3000.0), app.view())
}

fn has(ui: &mut iced_test::Simulator<'_, Message>, text: &str) -> bool {
    ui.find(text).is_ok()
}

/// What pressing `label` sends, in order.
fn press(el: Element<'_, Message>, label: &str) -> Vec<Message> {
    let mut ui = simulator(el);
    ui.click(label).unwrap_or_else(|_| panic!("{label:?} is on screen"));
    ui.into_messages().collect()
}

#[rustfmt::skip]
fn sent_command(messages: &[Message]) -> &Command {
    let [Message::Send(c)] = messages else { panic!("expected one command, got {messages:?}") };
    c
}

#[test]
fn the_window_greets_a_starting_app_with_the_logo_and_no_pro_badge() {
    let app = App::new(Screen::Starting, ThemeMode::Light);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Starting…"));
    assert!(!has(&mut ui, "PRO"));
}

#[test]
fn a_pro_window_in_the_dark_says_pro_beside_the_logo() {
    let mut app = App::new(Screen::Starting, ThemeMode::Dark);
    app.pro = true;
    app.changed = Some(crate::Instant::now());
    assert!(has(&mut page(&app), "PRO"));
}

#[test]
fn the_failed_screen_offers_try_again_quit_and_the_help_buttons() {
    let app = App::new(Screen::Failed("Port in use".into()), ThemeMode::Light);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Something went wrong") && has(&mut ui, "Port in use"));
    assert!(has(&mut ui, "Report a bug…") && has(&mut ui, "Save diagnostics file"));
    ui.click("Try again").unwrap();
    ui.click("Quit").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(matches!(sent.as_slice(), [Message::Retry, Message::Quit]));
}

#[test]
fn a_failed_start_still_offers_the_extensions_status_line_and_its_button() {
    let mut app = App::new(Screen::Failed("Port in use".into()), ThemeMode::Light);
    app.status = Some(StatusLine {
        text: "An update is ready.".into(),
        button: Some(("Restart".into(), true)),
    });
    let mut ui = page(&app);
    assert!(has(&mut ui, "An update is ready."));
    ui.click("Restart").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(matches!(sent.as_slice(), [Message::Host(HostMsg::ExtensionButton)]));
}

#[test]
fn a_start_stopped_at_the_permissions_screen_can_still_install_an_update() {
    /// Counts the states the extension hears.
    #[derive(Default)]
    struct Heard(std::sync::atomic::AtomicUsize);
    impl crate::Extension for Heard {
        fn on_state(&self, state: &AppState) {
            assert!(matches!(state.phase, Phase::Idle));
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let heard = Arc::new(Heard::default());
    let states = || heard.0.load(std::sync::atomic::Ordering::SeqCst);
    let launch = crate::Launch {
        spawn: Arc::new(|_, _| Box::pin(std::future::pending())),
        ext: Some(heard.clone()),
        host: None,
        inbox: None,
    };
    let screen = Screen::Permissions {
        input_monitoring: false,
        accessibility: false,
    };
    let (mut app, _) = App::begin(screen, &launch);
    assert_eq!(states(), 1, "at boot");
    app.status = Some(StatusLine {
        text: "An update is ready.".into(),
        button: Some(("Restart".into(), true)),
    });
    let mut ui = page(&app);
    assert!(has(&mut ui, "Overdesk needs two permissions") && has(&mut ui, "An update is ready."));
    ui.click("Restart").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(matches!(sent.as_slice(), [Message::Host(HostMsg::ExtensionButton)]));
    app.late_start = true;
    let _ = app.apply(Message::Started(Err("denied".into())));
    assert_eq!(states(), 2, "after a start that failed on the way from this screen");
}

#[test]
fn the_permissions_screen_asks_only_for_what_is_missing() {
    let mut ui = simulator(permissions_view(true, false, false));
    assert!(has(&mut ui, "Granted"));
    assert!(has(
        &mut ui,
        "Overdesk starts by itself once both are granted. If it doesn't, reopen it."
    ));
    ui.click("Open Settings").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(matches!(
        sent.as_slice(),
        [Message::OpenSettings(Permission::Accessibility)]
    ));
    let sent = press(permissions_view(false, true, false), "Open Settings");
    assert!(matches!(
        sent.as_slice(),
        [Message::OpenSettings(Permission::InputMonitoring)]
    ));
    let mut late = simulator(permissions_view(true, true, true));
    assert!(has(&mut late, "Reopen Overdesk to finish."));
    late.click("Reopen Overdesk").unwrap();
    assert!(matches!(
        late.into_messages().collect::<Vec<_>>().as_slice(),
        [Message::Relaunch]
    ));
}

#[test]
fn the_permissions_screen_is_the_window_page_until_both_are_granted() {
    let app = App::new(
        Screen::Permissions {
            input_monitoring: false,
            accessibility: false,
        },
        ThemeMode::Light,
    );
    assert!(has(&mut page(&app), "Overdesk needs two permissions"));
}

#[test]
fn the_idle_page_says_where_the_other_computer_is_and_whether_pairing_is_open() {
    let mut app = idle(|_| {});
    let mut ui = page(&app);
    assert!(has(&mut ui, "Pair a device"));
    assert!(has(&mut ui, "Share Studio's keyboard and mouse with another computer."));
    assert!(
        has(&mut ui, "Your desk"),
        "the desk takes the place the side buttons had"
    );
    assert!(
        !has(&mut ui, "Where is the other computer's screen, next to Studio's?")
            && !has(&mut ui, "On the left")
            && !has(&mut ui, "On the right")
            && !has(&mut ui, "Above"),
        "there are no side buttons"
    );
    assert!(
        !has(&mut ui, "Ready to pair"),
        "pairing is closed until the window is focused"
    );
    assert!(has(&mut ui, "Looking for computers on your network…"));
    assert!(has(&mut ui, "Open at login: Off"));
    drop(ui);
    app = idle(|s| s.pairing_open = true);
    app.login = true;
    let mut ui = page(&app);
    assert!(has(&mut ui, "Ready to pair"));
    assert!(has(&mut ui, "Open at login: On"));
}

#[test]
fn the_login_and_help_buttons_send_what_they_say() {
    let app = idle(|_| {});
    let sent = press(app.view(), "Open at login: Off");
    assert!(matches!(sent.as_slice(), [Message::Host(HostMsg::ToggleLogin)]));
    let sent = press(app.view(), "Save diagnostics file");
    assert!(matches!(
        sent.as_slice(),
        [Message::Host(HostMsg::Tray(crate::tray::Action::SaveDiagnostics))]
    ));
}

#[test]
fn a_login_error_is_shown_beside_the_settings() {
    let mut app = idle(|_| {});
    app.login_error = Some("Couldn't change the login item".into());
    assert!(has(&mut page(&app), "Couldn't change the login item"));
}

#[test]
fn the_extension_status_line_has_a_button_only_when_it_can_be_pressed() {
    let mut app = idle(|_| {});
    app.status = Some(StatusLine {
        text: "Linked to 2 computers".into(),
        button: Some(("Manage".into(), true)),
    });
    let mut ui = page(&app);
    assert!(has(&mut ui, "Linked to 2 computers"));
    ui.click("Manage").unwrap();
    assert!(matches!(
        ui.into_messages().collect::<Vec<_>>().as_slice(),
        [Message::Host(HostMsg::ExtensionButton)]
    ));
    app.status = Some(StatusLine {
        text: "Busy".into(),
        button: Some(("Manage".into(), false)),
    });
    assert!(
        press(app.view(), "Manage").is_empty(),
        "a disabled button sends nothing"
    );
    app.status = Some(StatusLine {
        text: "Just text".into(),
        button: None,
    });
    let mut ui = page(&app);
    assert!(has(&mut ui, "Just text") && !has(&mut ui, "Manage"));
    // A change of the line ("Updating…" after Restart) is said, as its button may just have gone dead.
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    let items = crate::a11y::tests::walked(&mut rig, None);
    assert!(items.iter().any(|i| i.label == "Just text" && i.live));
}

#[test]
fn an_unpaired_nearby_device_is_paired_and_placed_later() {
    let ada = device("Ada's PC", Os::Windows, 5, false);
    let app = idle(|s| s.nearby = vec![ada.clone()]);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Ada's PC") && has(&mut ui, "Windows") && has(&mut ui, "W"));
    assert!(!has(&mut ui, "Paired") && !has(&mut ui, "Forget"));
    assert!(!has(&mut ui, "Looking for computers on your network…"));
    let sent = press(app.view(), "Pair");
    assert!(matches!(
        sent_command(&sent),
        Command::Connect { address, side: None, expect: None } if *address == ada.address
    ));
}

#[test]
fn a_paired_nearby_device_connects_pinned_to_its_id_and_keeps_its_saved_place() {
    let mac = device("Kitchen Mac", Os::MacOs, 6, true);
    let app = idle(|s| s.nearby = vec![mac.clone()]);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Paired") && has(&mut ui, "macOS") && has(&mut ui, "M"));
    let sent = press(app.view(), "Connect");
    assert!(matches!(
        sent_command(&sent),
        Command::Connect { side: None, expect: Some(id), .. } if *id == mac.id
    ));
}

#[test]
fn a_linux_device_shows_the_first_letter_of_its_name() {
    let app = idle(|s| s.nearby = vec![device("zeta", Os::Linux, 7, false)]);
    assert!(has(&mut page(&app), "Z"));
}

#[test]
fn a_device_that_left_is_still_listed_but_offers_nothing_to_press() {
    let mut app = idle(|s| s.nearby = vec![device("Ada's PC", Os::Windows, 5, true)]);
    app.shown[0].leaving = true;
    let mut ui = page(&app);
    assert!(has(&mut ui, "Ada's PC"));
    assert!(press(app.view(), "Connect").is_empty());
    assert!(!has(&mut ui, "Forget"));
}

#[test]
fn a_paired_device_that_left_adds_no_second_node_beside_its_line_in_the_paired_list() {
    let mac = PairedDevice {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Some(Os::Windows),
        online: false,
    };
    let mut app = idle(|s| {
        s.nearby = vec![device("Ada's PC", Os::Windows, 5, true)];
        s.paired = vec![mac];
    });
    app.shown[0].leaving = true;
    app.show_paired = true;
    let items = crate::a11y::reading(app.view(), iced::Size::new(900.0, 3000.0));
    let tree = crate::a11y::tree(&items, 1.0);
    let mut seen = std::collections::HashSet::new();
    // The screen reader adapter ends the process on a repeated node.
    assert!(tree.nodes.iter().all(|(id, _)| seen.insert(*id)));
    let shows = items.iter().filter(|i| i.label == "Show on desk, Ada's PC");
    assert_eq!(shows.count(), 1, "the paired list's, and only that one");
}

#[test]
fn forgetting_a_nearby_device_asks_first_and_the_question_offers_only_its_answers() {
    let mut app = idle(|s| s.nearby = vec![device("Kitchen Mac", Os::MacOs, 6, true)]);
    let sent = press(app.view(), "Forget");
    assert!(matches!(sent.as_slice(), [Message::AskForget(id)] if *id == id_of(6)));
    app.forget = crate::kit::Forget::Asking(id_of(6));
    let mut ui = page(&app);
    assert!(has(&mut ui, "Forget Kitchen Mac? You'll need to pair again."));
    assert!(
        !has(&mut ui, "Connect"),
        "the row offers only the answer to the question"
    );
    assert!(matches!(
        press(app.view(), "Forget").as_slice(),
        [Message::ConfirmForget]
    ));
    assert!(matches!(
        press(app.view(), "Cancel").as_slice(),
        [Message::CancelForget]
    ));
}

#[test]
fn paired_devices_that_are_away_are_collapsed_until_asked_for() {
    let away = PairedDevice {
        id: id_of(9),
        name: "Old laptop".into(),
        online: false,
        os: Some(Os::Linux),
    };
    let unknown = PairedDevice {
        id: id_of(10),
        name: "Mystery".into(),
        online: false,
        os: None,
    };
    let here = PairedDevice {
        id: id_of(11),
        name: "Online one".into(),
        online: true,
        os: None,
    };
    let mut app = idle(|s| s.paired = vec![away, unknown, here]);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Show paired devices (2)"));
    assert!(!has(&mut ui, "Old laptop"));
    assert!(matches!(
        press(app.view(), "Show paired devices (2)").as_slice(),
        [Message::TogglePaired]
    ));
    drop(ui);
    app.show_paired = true;
    let mut ui = page(&app);
    assert!(has(&mut ui, "Hide paired devices (2)"));
    assert!(has(&mut ui, "Old laptop") && has(&mut ui, "Mystery") && has(&mut ui, "Linux"));
    assert!(!has(&mut ui, "Online one"), "a device that is nearby is listed there");
    drop(ui);
    app.forget = crate::kit::Forget::Asking(id_of(9));
    assert!(has(&mut page(&app), "Forget Old laptop? You'll need to pair again."));
    assert!(matches!(
        press(app.view(), "Forget").as_slice(),
        [Message::ConfirmForget]
    ));
}

#[test]
fn a_connected_device_is_not_listed_among_the_paired_ones_away() {
    let peer = PeerView {
        id: id_of(9),
        name: "Old laptop".into(),
        os: Os::Linux,
        features: 0,
    };
    let away = PairedDevice {
        id: id_of(9),
        name: "Old laptop".into(),
        online: false,
        os: Some(Os::Linux),
    };
    let app = running(
        Phase::Connected {
            peer,
            mode: Mode::Local,
        },
        |s| s.paired = vec![away],
    );
    assert!(!has(&mut page(&app), "Show paired devices (1)"));
    let idle_app = idle(|_| {});
    assert!(!has(&mut page(&idle_app), "Show paired devices (0)"));
}

#[test]
fn the_address_fallback_is_collapsed_until_opened() {
    let app = idle(|_| {});
    let mut ui = page(&app);
    assert!(has(&mut ui, "Enter an address instead"));
    assert!(!has(&mut ui, "Address of the other computer"));
    assert!(matches!(
        press(app.view(), "Enter an address instead").as_slice(),
        [Message::ToggleAddress]
    ));
}

#[test]
fn the_open_fallback_shows_this_computers_address_and_connects_only_to_a_real_one() {
    let mut app = idle(|s| s.address = Some(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 24801)));
    app.form.open = true;
    app.form.lan_ip = Some(Ipv4Addr::new(192, 168, 1, 77));
    let mut ui = page(&app);
    assert!(has(&mut ui, "Hide address") && has(&mut ui, "Address of the other computer"));
    assert!(has(&mut ui, "This computer: 192.168.1.77:24801"));
    assert!(
        !has(&mut ui, "Type an IPv4 address like 192.168.1.50"),
        "nothing typed, nothing to correct"
    );
    assert!(press(app.view(), "Connect").is_empty(), "no address, no connect");

    drop(ui);
    app.form.address = "banana".into();
    let mut ui = page(&app);
    assert!(has(&mut ui, "banana"), "the field shows what was typed");
    assert!(has(&mut ui, "Type an IPv4 address like 192.168.1.50"));
    assert!(press(app.view(), "Connect").is_empty());

    drop(ui);
    app.form.address = "192.168.1.50".into();
    let mut ui = page(&app);
    assert!(!has(&mut ui, "Type an IPv4 address like 192.168.1.50"));
    ui.click("Connect").unwrap();
    assert!(matches!(
        ui.into_messages().collect::<Vec<_>>().as_slice(),
        [Message::Connect]
    ));
    assert!(matches!(
        press(app.view(), "Hide address").as_slice(),
        [Message::ToggleAddress]
    ));
}

#[test]
fn pairing_shows_the_code_and_the_buttons_answer_it() {
    let phase = Phase::Pairing {
        peer: "192.168.1.9".into(),
        code: 123_456,
    };
    let mut app = running(phase, |_| {});
    let mut ui = page(&app);
    assert!(has(&mut ui, "Check the code") && has(&mut ui, "123 456"));
    assert!(has(
        &mut ui,
        "Make sure the other computer (192.168.1.9) shows the same code before you continue."
    ));
    let sent = press(app.view(), "Codes match");
    assert!(matches!(
        sent_command(&sent),
        Command::Answer {
            code: 123_456,
            matches: true
        }
    ));
    let sent = press(app.view(), "Cancel");
    assert!(matches!(
        sent_command(&sent),
        Command::Answer {
            code: 123_456,
            matches: false
        }
    ));
    drop(ui);
    app.answered = Some(123_456);
    let mut ui = page(&app);
    assert!(has(&mut ui, "Waiting for the other computer (192.168.1.9) to confirm…"));
    assert!(!has(&mut ui, "Codes match"), "answered once");
    let sent = press(app.view(), "Cancel");
    assert!(matches!(sent_command(&sent), Command::Disconnect));
}

#[test]
fn connecting_shows_the_address_only() {
    let app = running(
        Phase::Connecting {
            host: "192.168.1.5".into(),
            inbound: false,
        },
        |_| {},
    );
    let mut ui = page(&app);
    assert!(has(&mut ui, "Connecting to the other computer (192.168.1.5)…"));
    assert!(has(&mut ui, "Waiting for the other computer to answer."));
    assert!(matches!(
        sent_command(&press(app.view(), "Cancel")),
        Command::Disconnect
    ));
    let known = running(
        Phase::Connecting {
            host: "192.168.1.5".into(),
            inbound: false,
        },
        |s| s.nearby = vec![device("Ada's PC", Os::Windows, 5, true)],
    );
    // A stranger can announce a paired device's id with its own address, so the name is not borrowed.
    let mut ui = page(&known);
    assert!(has(&mut ui, "Connecting to the other computer (192.168.1.5)…"));
    assert!(!has(&mut ui, "Connecting to Ada's PC…"));
}

#[test]
fn an_inbound_link_never_borrows_a_nearby_name() {
    // A stranger can announce a paired device's id from its own address before it dials in.
    let inbound = running(
        Phase::Connecting {
            host: "192.168.1.5".into(),
            inbound: true,
        },
        |s| s.nearby = vec![device("Ada's PC", Os::Windows, 5, true)],
    );
    let mut ui = page(&inbound);
    assert!(has(&mut ui, "Connecting to the other computer (192.168.1.5)…"));
    assert!(!has(&mut ui, "Connecting to Ada's PC…"));
}

#[test]
fn a_lost_connection_says_input_is_back_and_done_ends_it() {
    let app = running(
        Phase::Lost {
            peer: "Ada's PC".into(),
        },
        |_| {},
    );
    let mut ui = page(&app);
    assert!(has(&mut ui, "Lost connection to Ada's PC"));
    assert!(has(
        &mut ui,
        "Your keyboard and mouse are back on Studio. Overdesk will keep trying."
    ));
    assert!(matches!(sent_command(&press(app.view(), "Done")), Command::Disconnect));
}

#[test]
fn an_error_is_told_in_words_and_ok_goes_back() {
    let app = running(Phase::Error("The other computer said no.".into()), |_| {});
    let mut ui = page(&app);
    assert!(has(&mut ui, "That didn't work") && has(&mut ui, "The other computer said no."));
    let sent = press(app.view(), "OK");
    assert!(matches!(sent.as_slice(), [Message::Send(Command::Disconnect)]));
}

#[test]
fn the_connected_page_names_the_peer_where_the_cursor_is_and_how_to_disconnect() {
    let peer = PeerView {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Os::Windows,
        features: 0,
    };
    for (mode, status) in [
        (Mode::Local, "Cursor is on Studio"),
        (Mode::Driving, "Cursor is on Ada's PC"),
        (Mode::Driven, "Ada's PC is using Studio"),
    ] {
        let app = running(
            Phase::Connected {
                peer: peer.clone(),
                mode,
            },
            |_| {},
        );
        let mut ui = page(&app);
        assert!(has(&mut ui, status), "{status}");
        assert!(has(&mut ui, "Windows, connected") && has(&mut ui, "Ada's PC"));
        assert!(!has(&mut ui, "Gestures from Ada's PC"), "only a Mac's gestures");
    }
    let app = running(
        Phase::Connected {
            peer,
            mode: Mode::Local,
        },
        |_| {},
    );
    assert!(matches!(
        sent_command(&press(app.view(), "Disconnect")),
        Command::Disconnect
    ));
}

#[test]
fn the_gesture_choices_belong_to_a_mac_with_pointing_devices_on_a_desktop_that_has_a_picker() {
    let mac = PeerView {
        id: id_of(5),
        name: "Studio Mac".into(),
        os: Os::MacOs,
        features: overdesk_proto::FEATURE_TRACKPAD,
    };
    let plain = PeerView {
        features: 0,
        ..mac.clone()
    };
    let mut app = idle(|_| {});
    assert_eq!(app.gestures_mac(Some(&mac)).is_some(), gestures::has_picker());
    assert_eq!(
        app.gestures_mac(Some(&plain)),
        None,
        "no pointing device to report gestures"
    );
    assert_eq!(app.gestures_mac(None), None, "nobody seen yet");
    app.gestures.seen = Some("Old Mac".into());
    assert_eq!(app.gestures_mac(None).is_some(), gestures::has_picker());
    assert_eq!(app.gestures_mac(Some(&plain)).is_some(), gestures::has_picker());
}

#[test]
fn free_only_says_gestures_need_pro_and_the_section_is_empty_without_a_mac() {
    let app = idle(|_| {});
    let mut free = simulator(app.gestures_section(Some("Studio Mac")));
    assert!(has(&mut free, "Gestures from Studio Mac") && has(&mut free, "Gestures need Overdesk Pro."));
    let mut none = simulator(app.gestures_section(None));
    assert!(!has(&mut none, "Gestures need Overdesk Pro."));
}

#[test]
fn the_gesture_choices_are_under_a_heading_of_their_own() {
    let app = idle(|_| {});
    let items = crate::a11y::reading(app.gestures_section(Some("Studio Mac")), iced::Size::new(600.0, 400.0));
    let heads: Vec<_> = items
        .iter()
        .filter(|i| i.kind == crate::a11y::Kind::Heading)
        .map(|i| (i.label.as_str(), i.level))
        .collect();
    assert_eq!(heads, [("Gestures from Studio Mac", 2)], "and not the mark's macOS");
}

#[test]
fn a_computer_that_appears_nearby_is_said_in_a_live_line() {
    let said = |app: &App| {
        crate::a11y::reading(app.view(), iced::Size::new(900.0, 3000.0))
            .into_iter()
            .filter(|i| i.live && i.label.contains("found"))
            .map(|i| i.label)
            .collect::<Vec<_>>()
    };
    assert!(said(&idle(|_| {})).is_empty());
    let mut app = idle(|s| s.nearby = vec![device("PC", Os::Windows, 1, false)]);
    assert_eq!(said(&app), ["1 device found"]);
    let two = AppState {
        nearby: vec![device("PC", Os::Windows, 1, false), device("Box", Os::Linux, 2, true)],
        ..AppState::new("Studio".into(), Os::MacOs)
    };
    let _ = app.on_state(two);
    assert_eq!(said(&app), ["2 devices found"]);
    app.shown[0].leaving = true;
    assert_eq!(said(&app), ["1 device found"], "one fading out has gone");
}

#[test]
fn pro_lists_each_gesture_and_opening_one_lists_its_choices_with_the_current_one_ticked() {
    let mut app = idle(|_| {});
    app.pro = true;
    let desktop = gestures::desktop();
    let first = Trigger::ALL[0];
    let mut ui = simulator(app.gestures_section(Some("Studio Mac")));
    assert!(has(&mut ui, "Press a choice to change it."));
    for t in Trigger::ALL {
        assert!(has(&mut ui, t.label()), "{}", t.label());
    }
    let current = app.gestures.map.get(first, desktop).label(desktop).to_owned();
    assert!(has(&mut ui, &current));
    let sent = press(app.gestures_section(Some("Studio Mac")), &current);
    assert!(matches!(sent.as_slice(), [Message::PickGesture(Some(t))] if *t == first));

    drop(ui);
    app.picking = Some(first);
    let mut open = simulator(app.gestures_section(Some("Studio Mac")));
    assert!(
        has(&mut open, &format!("\u{2713} {current}")),
        "the current choice carries a tick"
    );
    let sent = press(app.gestures_section(Some("Studio Mac")), &format!("\u{2713} {current}"));
    assert!(matches!(sent.as_slice(), [Message::Gesture(t, _)] if *t == first));
}

#[test]
fn the_notice_of_the_controller_and_of_the_app_each_have_a_dismiss() {
    let mut app = idle(|s| s.notice = Some("Saved your settings".into()));
    app.notice = Some("Couldn't save the log".into());
    let mut ui = page(&app);
    assert!(has(&mut ui, "Saved your settings") && has(&mut ui, "Couldn't save the log"));
    ui.click("Dismiss").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(
        matches!(sent.as_slice(), [Message::DismissNotice]),
        "the app's own notice is on top"
    );
    app.notice = None;
    let sent = press(app.view(), "Dismiss");
    assert!(matches!(sent_command(&sent), Command::DismissNotice));
}

fn edition(licensed_to: Option<&str>) -> Edition {
    // A licence that is not running (removed, or its lease not started): the case with "Activate again".
    Edition {
        licensed_to: licensed_to.map(str::to_owned),
        pro: false,
    }
}

#[test]
fn with_pro_on_the_licence_row_only_says_it_is_active() {
    let app = idle(|_| {});
    let on = Edition {
        licensed_to: Some("k@example.org".into()),
        pro: true,
    };
    let mut ui = simulator(app.licence_view(&on));
    assert!(has(&mut ui, "Overdesk Pro is active") && !has(&mut ui, "k@example.org"));
    assert!(!has(&mut ui, "Activate again") && !has(&mut ui, "Activate Pro"));
    let button = Some(iced::advanced::widget::Id::new(LICENCE_BUTTON));
    assert!(!crate::motion::tests::focus_ids(app.licence_view(&on)).contains(&button));
}

#[test]
fn the_licence_row_offers_activation_and_then_the_wait_and_the_restart() {
    let mut app = idle(|_| {});
    let free = edition(None);
    let mut ui = simulator(app.licence_view(&free));
    assert!(has(&mut ui, "Sign in with the email you bought Pro with"));
    assert!(matches!(
        press(app.licence_view(&free), "Activate Pro").as_slice(),
        [Message::Activate]
    ));

    let licensed = edition(Some("k@example.org"));
    assert!(has(
        &mut simulator(app.licence_view(&licensed)),
        "Overdesk Pro isn't active on this computer"
    ));
    assert!(matches!(
        press(app.licence_view(&licensed), "Activate again").as_slice(),
        [Message::Activate]
    ));

    drop(ui);
    let _ = app.licence.start(free.activate().unwrap());
    let mut waiting = simulator(app.licence_view(&free));
    assert!(has(
        &mut waiting,
        "Finish in your browser: sign in and approve this computer."
    ));
    assert!(has(
        &mut waiting,
        "If the browser did not open, open http://activate.invalid/x to activate."
    ));
    assert!(matches!(
        press(app.licence_view(&free), "Copy link").as_slice(),
        [Message::CopyLink(u)] if u == "http://activate.invalid/x"
    ));
    assert!(matches!(
        press(app.licence_view(&free), "Cancel").as_slice(),
        [Message::CancelActivate]
    ));

    // A refused Cancel: the row says the licence is being saved, and Cancel is there but off.
    drop(waiting);
    app.licence.saving();
    let mut saving = simulator(app.licence_view(&free));
    assert!(has(
        &mut saving,
        "Saving your licence. This can no longer be cancelled."
    ));
    assert!(has(&mut saving, "Cancel") && !has(&mut saving, "Copy link"));
    assert!(press(app.licence_view(&free), "Cancel").is_empty());
    let said = crate::a11y::reading(app.licence_view(&free), iced::Size::new(600.0, 400.0));
    assert!(
        said.iter()
            .any(|i| i.kind == crate::a11y::Kind::Button && i.label == "Cancel" && !i.enabled),
        "Cancel is still announced, as off"
    );

    drop(saving);
    app.licence.finish(Err("No licence for that email".into()));
    let mut failed = simulator(app.licence_view(&free));
    assert!(has(&mut failed, "No licence for that email") && has(&mut failed, "Activate Pro"));

    drop(failed);
    app.licence.finish(Ok("k@example.org".into()));
    assert!(has(
        &mut simulator(app.licence_view(&free)),
        "Overdesk Pro is activated"
    ));
    assert!(matches!(
        press(app.licence_view(&free), "Restart to finish").as_slice(),
        [Message::Host(HostMsg::Request(Request::Restart))]
    ));
}

#[test]
fn a_long_name_takes_nothing_from_the_buttons_beside_it() {
    use crate::a11y::{Item, Kind};
    // In both lists, at the narrowest the window gets: what each named button and text measures.
    let laid = |name: &str| {
        let mut app = idle(|s| {
            s.nearby = vec![device(name, Os::Windows, 1, true)];
            s.paired = vec![PairedDevice {
                id: id_of(2),
                name: name.into(),
                os: Some(Os::Windows),
                online: false,
            }];
        });
        app.show_paired = true;
        crate::a11y::reading(app.view(), iced::Size::new(crate::MIN.width, 3000.0))
    };
    let of = |items: &[Item], name: &str| -> Vec<_> {
        let ours = items
            .iter()
            .filter(|i| i.kind == Kind::Button && i.label.ends_with(&format!(" {name}")));
        ours.map(|i| i.bounds).collect()
    };
    let short = of(&laid("PC"), "PC");
    assert_eq!(
        short.len(),
        5,
        "Forget, Show on desk and Connect nearby; Show on desk and Forget below"
    );
    for name in ["Christopher's MacBook Pro in the study upstairs", &"W".repeat(64)] {
        let items = laid(name);
        let buttons = of(&items, name);
        let widths = |all: &[iced::Rectangle]| all.iter().map(|b| b.width).collect::<Vec<_>>();
        assert_eq!(widths(&buttons), widths(&short), "{name}");
        let lines: Vec<_> = items.iter().filter(|i| i.label == name).map(|i| i.bounds).collect();
        assert_eq!(lines.len(), 2, "once in each list");
        for (line, first) in lines.iter().zip([buttons[0], buttons[3]]) {
            assert!(
                line.width > 100.0 && line.x + line.width <= first.x,
                "{name}: {line:?} {first:?}"
            );
            assert!(line.height > 30.0, "{name} wraps, also when it is one word: {line:?}");
        }
        // The system's name is still there to read, with room.
        let os = items.iter().filter(|i| i.label.starts_with("Windows"));
        assert!(
            os.clone().count() >= 2 && os.clone().all(|i| i.bounds.width > 40.0),
            "{name}"
        );
    }
}

/// The laid-out width of the button `label` on `page`, at the narrowest the window gets.
fn button_width<'a>(page: impl Into<Element<'a, Message>>, label: &str) -> f32 {
    let items = crate::a11y::reading(page, iced::Size::new(crate::MIN.width, 3000.0));
    let found = items
        .iter()
        .find(|i| i.kind == crate::a11y::Kind::Button && i.label == label);
    found.expect(label).bounds.width
}

#[test]
fn a_long_line_takes_nothing_from_the_one_button_beside_it() {
    // The two lines of the Mac's permissions screen: the first is as wide as the page alone.
    let reopen = |late_start| {
        let screen = Screen::Permissions {
            input_monitoring: false,
            accessibility: false,
        };
        let mut app = App::new(screen, ThemeMode::Light);
        app.late_start = late_start;
        button_width(app.settled().view(), "Reopen Overdesk")
    };
    assert!(reopen(true) > 100.0);
    assert_eq!(reopen(false), reopen(true));

    // The link to open by hand, whose key is one word of 64 letters and more.
    let copy = |url: String| {
        let mut app = idle(|_| {});
        app.licence = Activation::Waiting {
            link: url,
            copied: false,
            saving: false,
            _wait: iced::Task::<Message>::none().abortable().1.abort_on_drop(),
        };
        app.ext = Some(Arc::new(edition(None)));
        button_width(app.view(), "Copy link")
    };
    let short = copy("https://x.org".into());
    assert!(short > 50.0);
    assert_eq!(
        copy(format!("https://overdesk.org/activate?h={}&o=linux", "d4".repeat(32))),
        short
    );

    // The licence row's buttons.
    let row = |licence: Activation, licensed_to: Option<&str>, label: &str| {
        let mut app = idle(|_| {});
        app.licence = licence;
        app.ext = Some(Arc::new(edition(licensed_to)));
        button_width(app.view(), label)
    };
    assert!(row(Activation::Idle, Some("k@x.org"), "Activate again") > 100.0);
    assert!(row(Activation::Activated, None, "Restart to finish") > 100.0);
    let waiting = Activation::Waiting {
        link: String::new(),
        copied: false,
        saving: false,
        _wait: iced::Task::<Message>::none().abortable().1.abort_on_drop(),
    };
    assert!(row(waiting, None, "Cancel") > 50.0);

    // The connected computer's name.
    let leave = |name: &str| {
        let peer = PeerView {
            id: id_of(2),
            name: name.into(),
            os: Os::Windows,
            features: 0,
        };
        let mode = Mode::Local;
        button_width(running(Phase::Connected { peer, mode }, |_| {}).view(), "Disconnect")
    };
    let short = leave("PC");
    assert!(short > 100.0);
    for name in [
        "Christopher's MacBook Pro in the study upstairs on the left",
        &"W".repeat(64),
    ] {
        assert_eq!(leave(name), short, "{name}");
    }
}

/// An extension that puts a word in every slot.
struct Words;

impl Extension for Words {
    fn ui(&self) -> Option<&dyn ProUi> {
        Some(self)
    }
    fn licensing(&self) -> bool {
        true
    }
}

impl ProUi for Words {
    fn view<'a>(&'a self, slot: crate::ext::Slot, _cx: &crate::ext::Ctx<'a>) -> Option<Element<'a, crate::ext::Msg>> {
        use crate::ext::Slot;
        let word = match slot {
            Slot::Page => return None,
            Slot::Banner => "ext banner",
            Slot::Nearby => "ext nearby",
            Slot::Settings => "ext settings",
            Slot::Phones => "ext phones",
            Slot::Desk => "ext desk",
        };
        Some(text(word).into())
    }
}

/// An extension that replaces the whole page.
struct Whole;

impl Extension for Whole {
    fn ui(&self) -> Option<&dyn ProUi> {
        Some(self)
    }
}

impl ProUi for Whole {
    fn view<'a>(&'a self, slot: crate::ext::Slot, _cx: &crate::ext::Ctx<'a>) -> Option<Element<'a, crate::ext::Msg>> {
        (slot == crate::ext::Slot::Page).then(|| text("ext page").into())
    }
}

#[test]
fn an_extension_adds_to_the_slots_of_the_idle_page_and_its_nearby_row_keeps_the_waiting_text() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Words));
    app.form.open = true;
    let mut ui = page(&app);
    for word in ["ext banner", "ext nearby", "ext phones", "ext settings", "ext desk"] {
        assert!(has(&mut ui, word), "{word}");
    }
    assert!(has(&mut ui, "Looking for computers on your network…"));
    drop(ui);
    let mut app = idle(|s| s.nearby = vec![device("PC", Os::Windows, 1, false)]);
    app.ext = Some(Arc::new(Words));
    let mut ui = page(&app);
    assert!(has(&mut ui, "ext nearby") && !has(&mut ui, "Looking for computers on your network…"));
}

#[test]
fn the_phones_and_the_licence_row_come_after_the_pairing_parts_and_before_the_settings() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Words));
    app.form.open = true;
    let items = crate::a11y::reading(app.view(), iced::Size::new(900.0, 2000.0));
    let at = |label: &str| {
        items
            .iter()
            .position(|i| i.label == label)
            .unwrap_or_else(|| panic!("{label}: {items:?}"))
    };
    let order = [
        at("ext nearby"),
        at("Address of the other computer"),
        at("ext phones"),
        at("Activate Pro"),
        at("Open at login: Off"),
        at("ext settings"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
}

/// An extension with a button among the nearby devices.
struct Row;

impl Extension for Row {
    fn ui(&self) -> Option<&dyn ProUi> {
        Some(self)
    }
}

impl ProUi for Row {
    fn view<'a>(&'a self, slot: crate::ext::Slot, _cx: &crate::ext::Ctx<'a>) -> Option<Element<'a, crate::ext::Msg>> {
        (slot == Slot::Nearby).then(|| {
            button(text("Open"))
                .id("ext:open")
                .on_press(Command::Disconnect.into())
                .into()
        })
    }
}

#[test]
fn the_focus_stays_on_the_extensions_row_when_the_first_computer_is_found_or_the_last_leaves() {
    let page = |nearby: Vec<NearbyDevice>| {
        let mut app = idle(|s| s.nearby = nearby);
        app.ext = Some(Arc::new(Row));
        app
    };
    let (none, one) = (page(vec![]), page(vec![device("PC", Os::Windows, 1, false)]));
    for (before, after) in [(&none, &one), (&one, &none)] {
        assert_eq!(focus_kept(before, after, "ext:open".into()), ["Open"]);
    }
}

/// An extension with its own desk, which keeps what the app tells it of the keyboard.
#[derive(Default)]
struct Held(Mutex<Vec<String>>);

impl Extension for Held {
    fn ui(&self) -> Option<&dyn ProUi> {
        Some(self)
    }
}

/// The id [`Held`] gives its Move button: one the test runner offers to a focus task.
fn held_move() -> String {
    crate::kit::forget_cancel_id(&Id([9; 16]))
}

impl ProUi for Held {
    fn holding(&self) -> Option<String> {
        Some(held_move())
    }
    fn nudge(&self, side: overdeskd::Side, fine: bool) {
        self.0.lock().unwrap().push(format!("{} {fine}", side.as_str()));
    }
    fn cancel_move(&self) {
        self.0.lock().unwrap().push("cancel".into());
    }
}

#[test]
fn an_extension_that_holds_a_computer_gets_the_arrows_and_every_way_of_putting_it_back() {
    let held = Arc::new(Held::default());
    let mut app = idle(|_| {});
    app.ext = Some(held.clone());
    let _ = app.apply(Message::Nudge(overdeskd::Side::Left, true));
    let _ = app.apply(Message::CancelMove);
    let _ = app.apply(Message::Tab(false)); // onto a step button, perhaps: only TabbedOut puts it back
    let _ = app.apply(Message::TabbedOut);
    let _ = app.apply(Message::Focus(false));
    assert_eq!(*held.0.lock().unwrap(), ["left true", "cancel", "cancel", "cancel"]);
}

#[test]
fn a_step_or_escape_puts_the_focus_back_on_the_extensions_own_move_button() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Held::default()));
    let step = crate::testing::run(app.apply(Message::Nudge(overdeskd::Side::Left, false)));
    assert_eq!(step.focused, [held_move()], "Enter after a step button drops");
    assert_eq!(
        crate::testing::run(app.apply(Message::CancelMove)).focused,
        [held_move()]
    );
}

#[test]
fn the_arrow_keys_are_listened_to_only_while_the_extension_holds_a_computer() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Words));
    let base = app.subscription().units();
    app.ext = Some(Arc::new(Held::default()));
    assert_eq!(app.subscription().units(), base + 1);
}

#[test]
fn an_extension_page_replaces_the_apps_own() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Whole));
    let mut ui = page(&app);
    assert!(has(&mut ui, "ext page"));
    assert!(!has(&mut ui, "Pair a device"));
}

#[test]
fn a_pairing_code_has_two_groups_of_three() {
    assert_eq!(code_text(123_456), "123 456");
    assert_eq!(code_text(42), "000 042");
}

#[test]
fn keyboard_focus_ids_are_unique_per_device_and_per_gesture() {
    use crate::kit::forget_id;
    assert_ne!(forget_id(&id_of(1)), forget_id(&id_of(2)));
    assert!(forget_id(&id_of(1)).starts_with("forget:"));
    let ids: std::collections::HashSet<_> = Trigger::ALL.into_iter().map(gesture_id).collect();
    assert_eq!(ids.len(), Trigger::ALL.len());
}

#[test]
fn the_light_and_dark_lockups_have_their_own_sizes() {
    assert_eq!(lockup(ThemeMode::Light).1, (430, 58));
    assert_eq!(lockup(ThemeMode::Dark).1, (424, 60));
}

/// Draws `app` in both themes: the colours that text styles compute from the theme are only read while
/// drawing, and the two pictures must differ (a page that ignored the theme would draw the same twice).
fn draws_in_both_themes(app: &App) {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let snap = |mode| page(app).snapshot(&style::theme(mode)).unwrap();
    // The first comparison saves the picture's hash and the second checks against it.
    assert!(snap(iced::theme::Mode::Light).matches_hash(dir.join("page")).unwrap());
    let same = snap(iced::theme::Mode::Dark).matches_hash(dir.join("page")).unwrap();
    assert!(!same, "light and dark drew the same picture");
}

#[test]
fn the_pages_with_themed_text_draw_in_light_and_dark() {
    let mut idle_app = idle(|s| {
        s.pairing_open = true;
        s.nearby = vec![device("Kitchen Mac", Os::MacOs, 6, true)];
    });
    idle_app.pro = true;
    draws_in_both_themes(&idle_app);
    let peer = PeerView {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Os::Windows,
        features: 0,
    };
    draws_in_both_themes(&running(
        Phase::Connected {
            peer,
            mode: Mode::Driving,
        },
        |_| {},
    ));
    let perms = App::new(
        Screen::Permissions {
            input_monitoring: true,
            accessibility: false,
        },
        ThemeMode::Dark,
    );
    draws_in_both_themes(&perms);
}

#[test]
fn scrolling_the_page_reports_how_far() {
    let app = idle(|_| {});
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), iced::Size::new(900.0, 240.0), app.view());
    ui.point_at(iced::Point::new(450.0, 150.0));
    let _ = ui.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: iced::mouse::ScrollDelta::Pixels { x: 0.0, y: -80.0 },
    })]);
    // The bar reports the new offset when the window next redraws.
    let _ = ui.simulate([iced::Event::Window(iced::window::Event::RedrawRequested(
        crate::Instant::now(),
    ))]);
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(
        matches!(sent.as_slice(), [Message::Scrolled(y), ..] if *y > 0.0),
        "{sent:?}"
    );
}

#[test]
fn a_screen_reader_reads_the_idle_page_and_can_press_its_buttons() {
    use crate::a11y::{Kind, tests::walked};
    let ada = device("Ada's PC", Os::Windows, 5, false);
    let bo = device("Bo's Mac", Os::MacOs, 6, true);
    let app = idle(|s| s.nearby = vec![ada, bo]);
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    let items = walked(&mut rig, None);
    let said = |kind, label: &str| items.iter().find(|i| i.kind == kind && i.label == label);
    assert!(said(Kind::Heading, "Pair a device").is_some(), "the title is a heading");
    for text in ["Ada's PC", "Windows", "Bo's Mac", "macOS", "Paired"] {
        assert_eq!(
            items.iter().filter(|i| i.label == text && i.kind == Kind::Text).count(),
            1,
            "{text:?} is read once"
        );
    }
    assert!(
        said(Kind::Text, "W").is_none() && said(Kind::Text, "M").is_none(),
        "the glyph letters are decoration"
    );
    for button in [
        "Pair, Ada's PC",
        "Connect, Bo's Mac",
        "Forget Bo's Mac",
        "Enter an address instead",
        "Open at login: Off",
        "Report a bug…",
        "Save diagnostics file",
    ] {
        assert!(
            said(Kind::Button, button).is_some_and(|b| b.enabled),
            "{button:?} is a button"
        );
    }
    assert!(
        said(Kind::Heading, "Your desk").is_some(),
        "the desk is a heading to jump to"
    );
    assert!(
        said(Kind::Heading, "Nearby devices").is_some_and(|h| h.level == 2),
        "the list with Pair and Connect is a section to jump to"
    );
    assert!(said(Kind::Button, "On the left").is_none(), "there are no side buttons");
}

#[test]
fn the_outcome_of_connect_is_a_status_line_a_reader_says() {
    use crate::a11y::tests::walked;
    let peer = PeerView {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Os::Windows,
        features: 0,
    };
    let mut pairing = running(
        Phase::Pairing {
            peer: "192.168.1.9".into(),
            code: 123_456,
        },
        |_| {},
    );
    pairing.answered = Some(123_456);
    let pages = [
        (
            running(
                Phase::Connecting {
                    host: "192.168.1.9".into(),
                    inbound: false,
                },
                |_| {},
            ),
            vec!["Waiting for the other computer to answer."],
        ),
        (
            running(
                Phase::Lost {
                    peer: "Ada's PC".into(),
                },
                |_| {},
            ),
            vec!["Lost connection to Ada's PC"],
        ),
        (
            running(Phase::Error("The other computer said no.".into()), |_| {}),
            vec!["That didn't work", "The other computer said no."],
        ),
        (
            running(
                Phase::Connected {
                    peer,
                    mode: Mode::Driving,
                },
                |_| {},
            ),
            vec!["Cursor is on Ada's PC"],
        ),
        (
            pairing,
            vec!["Waiting for the other computer (192.168.1.9) to confirm…"],
        ),
    ];
    for (app, lines) in pages {
        let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
        let items = walked(&mut rig, None);
        for line in lines {
            assert!(
                items.iter().any(|i| i.live && i.label == line),
                "{line:?} is said when it appears: {items:?}"
            );
        }
    }
}

#[test]
fn a_code_to_check_and_a_failure_are_said_and_the_code_is_read_digit_by_digit() {
    use crate::a11y::{Kind, tests::walked};
    let read = |app: &App| {
        walked(
            &mut crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0)),
            None,
        )
    };
    let pairing = running(
        Phase::Pairing {
            peer: "192.168.1.9".into(),
            code: 12_345,
        },
        |_| {},
    );
    let items = read(&pairing);
    let said = |kind, label: &str| items.iter().any(|i| i.kind == kind && i.label == label);
    assert!(
        said(Kind::Heading, "Check the code"),
        "a title stays a heading: {items:?}"
    );
    assert!(
        items.iter().any(|i| i.live && i.label == "Check the code"),
        "and is said: {items:?}"
    );
    assert!(
        said(Kind::Status, "0 1 2, 3 4 5"),
        "digits, leading zero kept: {items:?}"
    );
    assert!(
        items.iter().all(|i| i.label != "012 345"),
        "the number is not read: {items:?}"
    );
    let failed = App::new(Screen::Failed("Port in use".into()), ThemeMode::Light);
    let items = read(&failed);
    for (kind, line) in [(Kind::Heading, "Something went wrong"), (Kind::Status, "Port in use")] {
        assert!(
            items.iter().any(|i| i.kind == kind && i.live && i.label == line),
            "{line:?}: {items:?}"
        );
    }
}

#[test]
fn the_connected_dot_is_not_read_and_the_two_settings_buttons_are_told_apart() {
    use crate::a11y::{Kind, tests::walked};
    let peer = PeerView {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Os::Windows,
        features: 0,
    };
    let app = running(
        Phase::Connected {
            peer,
            mode: Mode::Local,
        },
        |_| {},
    );
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    assert!(walked(&mut rig, None).iter().all(|i| i.label != "●"));
    let app = App::new(
        Screen::Permissions {
            input_monitoring: false,
            accessibility: false,
        },
        ThemeMode::Light,
    );
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    let items = walked(&mut rig, None);
    let buttons: Vec<_> = items
        .iter()
        .filter(|i| i.kind == Kind::Button && i.label.starts_with("Open Settings"))
        .map(|i| i.label.as_str())
        .collect();
    assert_eq!(buttons.len(), 2, "{items:?}");
    assert_ne!(buttons[0], buttons[1], "each says which permission it opens");
}

#[test]
fn with_an_extension_any_typed_text_can_be_connected_and_the_ipv4_hint_waits_for_a_refusal() {
    let mut app = idle(|_| {});
    app.ext = Some(Arc::new(Words));
    app.form.open = true;
    app.form.address = "fe80::1".into();
    let mut ui = page(&app);
    assert!(
        !has(&mut ui, "Type an IPv4 address like 192.168.1.50"),
        "the extension may read it"
    );
    ui.click("Connect").unwrap();
    assert!(matches!(
        ui.into_messages().collect::<Vec<_>>().as_slice(),
        [Message::Connect]
    ));

    app.form.declined = true;
    assert!(
        has(&mut page(&app), "Type an IPv4 address like 192.168.1.50"),
        "it did not"
    );
}

#[test]
fn the_address_button_carries_the_id_a_lost_focus_falls_back_to() {
    let app = idle(|_| {});
    let id = Some(iced::advanced::widget::Id::new(ADDRESS_TOGGLE));
    assert!(crate::motion::tests::focus_ids(app.view()).contains(&id));
}

#[test]
fn each_status_page_gives_its_main_action_the_id_a_lost_focus_falls_back_to() {
    let pairing = || Phase::Pairing {
        peer: "192.168.1.9".into(),
        code: 7,
    };
    let mut answered = running(pairing(), |_| {});
    answered.answered = Some(7);
    let pages = [
        running(
            Phase::Connecting {
                host: "192.168.1.5".into(),
                inbound: false,
            },
            |_| {},
        ),
        running(pairing(), |_| {}),
        answered,
        running(
            Phase::Lost {
                peer: "Ada's PC".into(),
            },
            |_| {},
        ),
        running(Phase::Error("x".into()), |_| {}),
    ];
    let id = Some(iced::advanced::widget::Id::new(STATUS_ACTION));
    for (n, app) in pages.iter().enumerate() {
        let ids = crate::motion::tests::focus_ids(app.view());
        assert_eq!(ids.iter().filter(|i| **i == id).count(), 1, "page {n}");
    }
}

#[test]
fn accessible_names_contain_the_visible_text_and_a_forget_is_said() {
    use crate::a11y::{Kind, tests::walked};
    let away = PairedDevice {
        id: id_of(9),
        name: "Old laptop".into(),
        online: false,
        os: Some(Os::Linux),
    };
    let mut app = idle(|s| s.paired = vec![away]);
    app.form.open = true;
    app.forget = crate::kit::Forget::Asking(id_of(9));
    app.show_paired = true;
    let items = {
        let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
        walked(&mut rig, None)
    };
    let said = |kind, label: &str| items.iter().any(|i| i.kind == kind && i.label == label);
    assert!(said(Kind::Button, "Hide address"), "the toggle is named as it reads");
    assert!(said(Kind::Button, "Hide paired devices (1)"));
    assert!(
        said(Kind::Button, "Cancel, keep Old laptop"),
        "Cancel carries the question's subject"
    );
    // A question and a said forget never show together: the line is its own state.
    app.forget = crate::kit::Forget::Said("Ada's PC".into());
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    let items = walked(&mut rig, None);
    assert!(
        items
            .iter()
            .any(|i| i.kind == Kind::Status && i.label == "Forgot Ada's PC"),
        "a forget is said politely"
    );
}

#[test]
fn every_page_has_one_heading_for_a_reader_to_find() {
    use crate::a11y::{Kind, tests::walked};
    let peer = PeerView {
        id: id_of(5),
        name: "Ada's PC".into(),
        os: Os::Windows,
        features: 0,
    };
    let pages = [
        (App::new(Screen::Starting, ThemeMode::Light), "Starting…"),
        (
            running(
                Phase::Connected {
                    peer,
                    mode: Mode::Driving,
                },
                |_| {},
            ),
            "Cursor is on Ada's PC",
        ),
        (
            running(Phase::Lost { peer: "x".into() }, |_| {}),
            "Lost connection to x",
        ),
        (running(Phase::Error("no".into()), |_| {}), "That didn't work"),
        (
            running(
                Phase::Connecting {
                    host: "h".into(),
                    inbound: false,
                },
                |_| {},
            ),
            "Connecting to the other computer (h)…",
        ),
    ];
    for (app, line) in pages {
        let items = walked(
            &mut crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0)),
            None,
        );
        let headings: Vec<_> = items.iter().filter(|i| i.kind == Kind::Heading).collect();
        assert!(
            matches!(headings[..], [h] if h.label == line),
            "{line:?} is the one heading: {items:?}"
        );
    }
}

#[test]
fn the_licence_row_keeps_one_focus_id_in_every_state_and_copies_the_code() {
    use crate::motion::tests::focus_ids;
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    let edition = crate::testing::edition();
    let id = Some(iced::advanced::widget::Id::new(LICENCE_BUTTON));
    let seen = |app: &App| {
        focus_ids(app.licence_view(&edition))
            .into_iter()
            .filter(|i| *i == id)
            .count()
    };
    assert_eq!(seen(&app), 1, "idle");
    let licensed = Edition {
        licensed_to: Some("a@b.c".into()),
        pro: false,
    };
    assert_eq!(
        focus_ids(app.licence_view(&licensed))
            .iter()
            .filter(|i| **i == id)
            .count(),
        1,
        "licensed"
    );
    app.ext = Some(Arc::new(edition.clone()));
    let _ = app.apply(Message::Activate);
    assert_eq!(seen(&app), 1, "waiting");
    {
        let mut rig = crate::motion::tests::Rig::new(app.licence_view(&edition), iced::Size::new(900.0, 400.0));
        let items = crate::a11y::tests::walked(&mut rig, None);
        assert!(
            items
                .iter()
                .any(|i| i.label.starts_with("Finish in your browser") && i.live)
        );
        let mut ui = simulator(app.licence_view(&edition));
        assert!(ui.find("Copy code").is_err(), "no code to copy");
        ui.click("Copy link").expect("the link can be copied");
        assert!(matches!(ui.into_messages().next(), Some(Message::CopyLink(c)) if c == "http://activate.invalid/x"));
    }
    app.licence = crate::form::Activation::Failed("no".into());
    assert_eq!(seen(&app), 1, "failed");
    app.licence = crate::form::Activation::Activated;
    assert_eq!(seen(&app), 1, "activated");
}

#[test]
fn the_wait_and_a_copy_are_said_in_live_lines() {
    let mut app = idle(|_| {});
    let free = edition(None);
    let _ = app.licence.start(free.activate().unwrap());
    let walk = |app: &App| {
        let mut rig = crate::motion::tests::Rig::new(app.licence_view(&free), iced::Size::new(900.0, 400.0));
        crate::a11y::tests::walked(&mut rig, None)
    };
    let before = walk(&app);
    assert!(!before.iter().any(|i| i.label.contains("copied")));
    assert!(
        before
            .iter()
            .any(|i| i.live && i.label == "Finish in your browser: sign in and approve this computer."),
        "{before:?}"
    );
    app.licence.copied();
    assert!(walk(&app).iter().any(|i| i.live && i.label == "Link copied"));
}

#[test]
fn the_permissions_state_and_the_reopen_line_are_live() {
    for reopen in [false, true] {
        let mut rig =
            crate::motion::tests::Rig::new(permissions_view(true, false, reopen), iced::Size::new(900.0, 600.0));
        let items = crate::a11y::tests::walked(&mut rig, None);
        let live = |label: &str| items.iter().any(|i| i.live && i.label.starts_with(label));
        assert!(
            items.iter().any(|i| i.live && i.label == "Granted, Input Monitoring")
                && items.iter().all(|i| i.label != "Granted")
                && live(if reopen {
                    "Reopen Overdesk to finish"
                } else {
                    "Overdesk starts"
                })
        );
    }
}

/// An app idle with the desk of `desk_state` in tests.rs: Studio on the right of this computer's two monitors.
fn with_studio(studio: Option<bool>) -> App {
    let state = crate::tests::desk_state(studio);
    idle(|s| s.desk = state.desk)
}

fn reading_of(app: &App) -> Vec<crate::a11y::Item> {
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    crate::a11y::tests::walked(&mut rig, None)
}

#[test]
fn with_no_computer_to_show_the_desk_says_a_paired_one_appears_there() {
    let app = idle(|_| {});
    let mut ui = page(&app);
    assert!(has(&mut ui, "Your desk") && has(&mut ui, "A paired computer appears here. Drag it to where it sits."));
    let alone = with_studio(None);
    let mut ui = page(&alone);
    assert!(has(
        &mut ui,
        "A paired computer appears here. Drag it to where it sits."
    ));
    assert!(!has(&mut ui, "Move Studio"), "nothing to move");
    let items = reading_of(&alone);
    assert!(
        items.iter().any(|i| i.kind == crate::a11y::Kind::Text
            && i.label == "Desk. Your monitors: 1 is 1600 by 900 pixels, 2 is 2560 by 1440 pixels."),
        "{:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );
}

#[test]
fn a_reader_hears_the_desk_the_move_button_by_where_the_computer_sits_and_a_live_line() {
    use crate::a11y::{Kind, State};
    let app = with_studio(Some(true));
    let items = reading_of(&app);
    let find = |kind, label: &str| items.iter().find(|i| i.kind == kind && i.label == label);
    assert!(find(Kind::Heading, "Your desk").is_some());
    assert!(
        find(
            Kind::Text,
            "Desk. Your monitors: 1 is 1600 by 900 pixels, 2 is 2560 by 1440 pixels. Studio, right of your monitor 2."
        )
        .is_some(),
        "the map in words"
    );
    let button = find(Kind::Button, "Move Studio, right of your monitor 2").expect("the Move button");
    assert!(button.enabled);
    assert_eq!(button.selected, Some(State::On(false)));
    assert!(
        items
            .iter()
            .any(|i| i.live && i.label == "Studio, right of your monitor 2"),
        "the line that says where it sits is a live one"
    );
}

#[test]
fn the_move_button_is_visible_text_and_its_name_starts_with_it() {
    let app = with_studio(Some(true));
    let mut ui = page(&app);
    assert!(has(&mut ui, "Move Studio"));
    let name = reading_of(&app)
        .into_iter()
        .find(|i| i.label.starts_with("Move "))
        .unwrap()
        .label;
    assert!(
        name.starts_with("Move Studio"),
        "voice control says what it sees: {name}"
    );
    let offline = with_studio(Some(false));
    let name = reading_of(&offline)
        .into_iter()
        .find(|i| i.label.starts_with("Move "))
        .unwrap()
        .label;
    assert_eq!(name, "Move Studio, offline, right of your monitor 2");
}

#[test]
fn pressing_move_sends_the_move_message_and_a_held_computer_reads_as_on_with_its_steps_said() {
    use crate::a11y::{Kind, State};
    let app = with_studio(Some(true));
    let sent = press(app.view(), "Move Studio");
    assert!(
        sent.is_empty(),
        "hidden until Tab reaches it: a click passes through ({sent:?})"
    );
    assert!(
        reading_of(&app).iter().any(|i| i.label.starts_with("Move Studio")),
        "a screen reader still finds it"
    );
    let mut app = app;
    let _ = app.apply(Message::Move(Id([2; 16])));
    let sent = press(app.view(), "✓ Move Studio");
    assert!(
        matches!(sent.as_slice(), [Message::Move(id)] if *id == Id([2; 16])),
        "picked up, it shows and a click drops it"
    );
    let items = reading_of(&app);
    let held = items
        .iter()
        .find(|i| i.kind == Kind::Button && i.label.starts_with("Move Studio"))
        .unwrap();
    assert_eq!(held.selected, Some(State::On(true)));
    assert!(
        items
            .iter()
            .any(|i| i.live && i.label == "Studio picked up. Arrow keys move it, Enter drops it, Escape cancels."),
        "{:?}",
        items.iter().filter(|i| i.live).map(|i| &i.label).collect::<Vec<_>>()
    );
    assert!(
        has(&mut page(&app), "✓ Move Studio"),
        "ticked as well, so colour is not the only cue"
    );
    let _ = app.apply(Message::Nudge(overdeskd::Side::Below, false));
    let line = reading_of(&app)
        .into_iter()
        .find(|i| i.live && i.label.starts_with("Studio, right of your monitor 2, "))
        .map(|i| i.label);
    assert!(line.is_some_and(|l| l.ends_with("pixels down")));
    let _ = app.apply(Message::CancelMove);
    assert!(reading_of(&app).iter().any(|i| i.live && i.label == "Move cancelled."));
}

#[test]
fn a_held_computer_has_four_named_step_buttons_that_nudge_it_and_none_show_otherwise() {
    use crate::a11y::Kind;
    use overdeskd::Side;
    let steps = |app: &App| -> Vec<String> {
        reading_of(app)
            .into_iter()
            .filter(|i| i.kind == Kind::Button && i.label.starts_with("Move Studio "))
            .map(|i| i.label)
            .collect()
    };
    let mut app = with_studio(Some(true));
    assert!(steps(&app).is_empty(), "nothing to step until it is picked up");
    let _ = app.apply(Message::Move(Id([2; 16])));
    assert_eq!(
        steps(&app),
        [
            "Move Studio left",
            "Move Studio up",
            "Move Studio down",
            "Move Studio right"
        ]
    );
    for (label, side) in [
        ("Left", Side::Left),
        ("Up", Side::Above),
        ("Down", Side::Below),
        ("Right", Side::Right),
    ] {
        let sent = press(app.view(), label);
        assert!(
            matches!(sent.as_slice(), [Message::Nudge(s, false)] if *s == side),
            "{label}: {sent:?}"
        );
    }
}

#[test]
fn the_move_button_is_reachable_by_tab_and_keeps_one_id_whether_or_not_it_is_held() {
    use crate::motion::tests::focus_ids;
    let mut app = with_studio(Some(true));
    let ids = focus_ids(app.view());
    let id = Some(iced::advanced::widget::Id::new(MOVE_BUTTON));
    assert_eq!(ids.iter().filter(|i| **i == id).count(), 1, "{ids:?}");
    let _ = app.apply(Message::Move(Id([2; 16])));
    // The four step buttons come right after Move, so nothing before them moves in the Tab order.
    let mut held = ids.clone();
    held.splice(
        1..1,
        crate::kit::STEPS.map(|s| Some(iced::advanced::widget::Id::new(s))),
    );
    assert_eq!(focus_ids(app.view()), held, "picking it up keeps the focus where it is");
    // Tab from the top reaches it: a Move button is among the controls the walk visits.
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    let mut reached = None;
    for _ in 0..8 {
        rig.run(iced::advanced::widget::operation::focusable::focus_next());
        reached = crate::a11y::tests::walked(&mut rig, None)
            .into_iter()
            .find(|i| i.focused)
            .map(|i| i.label);
        if reached.as_deref().is_some_and(|l| l.starts_with("Move Studio")) {
            break;
        }
    }
    assert!(reached.is_some_and(|l| l.starts_with("Move Studio")));
}

#[test]
fn a_paired_computer_has_a_show_on_desk_button_ticked_when_it_is_the_one_shown() {
    use crate::a11y::{Kind, State};
    let shown = device("Studio", Os::MacOs, 2, true);
    let other = device("Kitchen Mac", Os::MacOs, 3, true);
    let desk = crate::tests::desk_state(Some(true)).desk;
    let app = idle(|s| {
        s.desk = desk;
        s.nearby = vec![shown.clone(), other.clone()];
    });
    let mut ui = page(&app);
    assert!(has(&mut ui, "✓ On the desk") && has(&mut ui, "Show on desk"));
    // The page, not a default-sized window: the import row under the desk pushes this button below the fold.
    ui.click("Show on desk").unwrap();
    let sent: Vec<_> = ui.into_messages().collect();
    assert!(matches!(sent_command(&sent), Command::ShowDesk(Some(id)) if *id == other.id));
    let items = reading_of(&app);
    let state = |name: &str| {
        items
            .iter()
            .find(|i| i.kind == Kind::Button && i.label == name)
            .unwrap()
            .selected
    };
    assert_eq!(state("On the desk, Studio"), Some(State::Chosen(true)));
    assert_eq!(state("Show on desk, Kitchen Mac"), Some(State::Chosen(false)));
}

#[test]
fn the_login_switch_and_a_show_on_desk_button_stay_the_same_control_when_they_are_pressed() {
    use crate::a11y::tests::id_of;
    let studio = device("Studio", Os::MacOs, 2, true);
    let app = |on: bool| {
        let mut app = idle(|s| {
            s.nearby = vec![studio.clone()];
            s.desk = crate::tests::desk_state(Some(true)).desk.filter(|_| on);
        });
        app.login = on;
        app
    };
    let (off, on) = (reading_of(&app(false)), reading_of(&app(true)));
    assert_eq!(id_of(&off, "Open at login: Off"), id_of(&on, "Open at login: On"));
    assert_eq!(id_of(&off, "Show on desk, Studio"), id_of(&on, "On the desk, Studio"));
}

#[test]
fn a_paired_computer_that_is_away_can_be_shown_on_the_desk_too() {
    let away = overdeskd::controller::PairedDevice {
        id: Id([4; 16]),
        name: "Attic PC".into(),
        online: false,
        os: Some(Os::Windows),
    };
    let mut app = idle(|s| s.paired = vec![away]);
    app.show_paired = true;
    let sent = press(app.view(), "Show on desk");
    assert!(matches!(sent_command(&sent), Command::ShowDesk(Some(id)) if *id == Id([4; 16])));
}

#[test]
fn the_connected_page_draws_the_same_desk_with_the_same_move_button() {
    let mac = PeerView {
        id: Id([2; 16]),
        name: "Studio".into(),
        os: Os::MacOs,
        features: 0,
    };
    let desk = crate::tests::desk_state(Some(true)).desk;
    let app = running(
        Phase::Connected {
            peer: mac,
            mode: Mode::Local,
        },
        |s| s.desk = desk,
    );
    let mut ui = page(&app);
    assert!(
        has(&mut ui, "Move Studio"),
        "the arrangement can be changed while connected, from the keyboard too"
    );
    assert!(
        reading_of(&app)
            .iter()
            .any(|i| i.live && i.label == "Studio, right of your monitor 2")
    );
}

#[test]
fn tab_walks_from_the_held_move_button_through_its_four_step_buttons_and_out() {
    use iced::advanced::widget::operation::{self, focusable};
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut app = with_studio(Some(true));
    let _ = app.apply(Message::Move(Id([2; 16])));
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 3000.0));
    // What `tabbed_out` asks once Tab has moved the focus: is it still on the pick-up?
    let on_pick_up = |rig: &mut crate::motion::tests::Rig<'_, Message>| {
        let on = Arc::new(AtomicBool::new(false));
        let seen = on.clone();
        rig.run(operation::map(crate::OnPickUp::of(MOVE_BUTTON.into()), move |o| {
            seen.store(o, Ordering::Relaxed);
        }));
        on.load(Ordering::Relaxed)
    };
    rig.run(focusable::focus(MOVE_BUTTON.into()));
    for step in crate::kit::STEPS {
        rig.run(focusable::focus_next());
        assert!(on_pick_up(&mut rig), "Tab onto {step} keeps it held");
    }
    rig.run(focusable::focus_next());
    assert!(!on_pick_up(&mut rig), "Tab past Right puts it back");
    rig.run(focusable::focus(MOVE_BUTTON.into()));
    rig.run(focusable::focus_previous());
    assert!(!on_pick_up(&mut rig), "Shift+Tab before Move puts it back");
}

#[test]
fn the_focus_stays_with_its_computer_when_one_above_it_leaves_the_paired_list() {
    let away = |n: u8, online| PairedDevice {
        id: id_of(n),
        name: format!("PC{n}"),
        online,
        os: None,
    };
    let page = |first_online| {
        let mut app = idle(|s| s.paired = vec![away(1, first_online), away(2, false), away(3, false)]);
        app.show_paired = true;
        app
    };
    let forget = crate::kit::forget_id(&id_of(2));
    assert_eq!(focus_kept(&page(false), &page(true), forget.into()), ["Forget PC2"]);
}

/// What has the keyboard focus once the page shows `after`, when the control `id` had it on `before`.
fn focus_kept(before: &App, after: &App, id: iced::widget::Id) -> Vec<String> {
    let size = iced::Size::new(900.0, 3000.0);
    let mut rig = crate::motion::tests::Rig::new(before.view(), size);
    rig.run(iced::advanced::widget::operation::focusable::focus(id));
    rig.el = after.view();
    rig.tree.diff(&rig.el);
    rig.node = rig.el.as_widget_mut().layout(
        &mut rig.tree,
        &rig.r,
        &iced::advanced::layout::Limits::new(iced::Size::ZERO, size),
    );
    crate::a11y::tests::walked(&mut rig, None)
        .into_iter()
        .filter(|i| i.focused)
        .map(|i| i.label)
        .collect()
}

#[test]
fn starting_is_said_by_a_screen_reader() {
    let app = App::new(Screen::Starting, crate::ThemeMode::Light);
    let mut rig = crate::motion::tests::Rig::new(app.view(), iced::Size::new(900.0, 900.0));
    let items = crate::a11y::tests::walked(&mut rig, None);
    assert!(items.iter().any(|i| i.label == "Starting…" && i.live), "{items:?}");
}

#[test]
fn the_desk_map_marks_the_other_computer_only_while_it_drives() {
    let state = crate::tests::desk_state(Some(true));
    let app = App::new(Screen::Starting, ThemeMode::Light);
    for mode in [Mode::Driving, Mode::Local] {
        let mut ui = simulator(app.desk_view(&state, mode, 200, false));
        let line = app.moves.line(state.desk.as_ref().unwrap());
        assert!(has(&mut ui, &line), "{mode:?} shows where it sits: {line}");
    }
}
