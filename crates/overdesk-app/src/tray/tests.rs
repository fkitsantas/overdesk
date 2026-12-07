use super::*;
use overdesk_proto::PeerId;

fn state(phase: Phase) -> AppState {
    AppState {
        phase,
        ..AppState::new("Mac".into(), overdesk_proto::Os::MacOs)
    }
}

#[test]
fn the_status_line_tells_each_phase_apart() {
    let text = |p| status_text(&state(p));
    assert_eq!(text(Phase::Idle), "Not connected");
    assert_eq!(text(Phase::Error("x".into())), "Couldn't connect: x");
    assert_eq!(text(Phase::Error(String::new())), "Couldn't connect");
    let long = text(Phase::Error("e".repeat(500)));
    assert_eq!(
        long.chars().count(),
        "Couldn't connect: ".len() + ERROR_MAX + 1,
        "kept short"
    );
    assert_eq!(
        text(Phase::Connecting {
            host: "10.0.0.1".into(),
            inbound: false,
        }),
        "Connecting…"
    );
    assert_eq!(
        text(Phase::Pairing {
            peer: "p".into(),
            code: 123_456
        }),
        "Pairing, code 123 456"
    );
    assert_eq!(text(Phase::Lost { peer: "PC".into() }), "Lost connection to PC");
    let peer = |mode| Phase::Connected {
        peer: overdeskd::controller::PeerView {
            id: overdesk_proto::PeerId([1; 16]),
            name: "PC".into(),
            os: overdesk_proto::Os::Windows,
            features: 0,
        },
        mode,
    };
    assert_eq!(text(peer(Mode::Driving)), "Connected to PC, cursor on PC");
    assert!(text(peer(Mode::Local)).starts_with("Connected to PC, cursor on "));
    assert_eq!(text(peer(Mode::Driven)), "PC is using Mac");
}

/// A nearby device of one repeated id byte.
fn near(n: u8, paired: bool) -> overdeskd::controller::NearbyDevice {
    overdeskd::controller::NearbyDevice {
        name: format!("PC {n}"),
        os: overdesk_proto::Os::Windows,
        address: std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(10, 0, 0, n), 24801),
        id: PeerId([n; 16]),
        paired,
    }
}

#[test]
fn the_menu_offers_connect_for_each_paired_device_heard_while_idle() {
    let idle = AppState {
        nearby: vec![near(1, true), near(2, false), near(3, true)],
        ..state(Phase::Idle)
    };
    let (text, busy, pairing, devices) = shown_of(&idle);
    assert_eq!((text.as_str(), busy, pairing), ("Not connected", false, None));
    assert_eq!(
        devices,
        [
            ("01".repeat(16), "Connect to PC 1".to_owned()),
            ("03".repeat(16), "Connect to PC 3".to_owned())
        ],
        "an unpaired device is offered in the window only"
    );
}

#[test]
fn a_live_attempt_offers_disconnect_and_hides_connect_and_a_pairing_code_waits_for_an_answer() {
    let nearby = vec![near(1, true)];
    let connecting = AppState {
        nearby: nearby.clone(),
        ..state(Phase::Connecting {
            host: "h".into(),
            inbound: false,
        })
    };
    let shown = shown_of(&connecting);
    assert_eq!((shown.1, shown.2, shown.3.len()), (true, None, 0));
    let pairing = AppState {
        nearby,
        ..state(Phase::Pairing {
            peer: "p".into(),
            code: 42,
        })
    };
    let shown = shown_of(&pairing);
    assert_eq!(
        (shown.0.as_str(), shown.1, shown.2),
        ("Pairing, code 000 042", true, Some(42))
    );
    let lost = shown_of(&state(Phase::Lost { peer: "PC".into() }));
    assert_eq!((lost.1, lost.2), (false, None), "nothing live to end");
}

#[test]
fn the_menu_lists_at_most_eight_connects() {
    let many = AppState {
        nearby: (1..=12).map(|n| near(n, true)).collect(),
        ..state(Phase::Idle)
    };
    let devices = shown_of(&many).3;
    assert_eq!(devices.len(), CONNECT_MAX);
    assert_eq!(devices[7].1, "Connect to PC 8", "the first eight, in order");
}

#[test]
fn each_menu_item_asks_for_its_own_action() {
    assert_eq!(action_for(SHOW), Action::Show);
    assert_eq!(action_for(PAIR), Action::Show, "Pair a device opens the window too");
    assert_eq!(action_for(DISCONNECT), Action::Disconnect);
    let answer = |code, matches| Action::Answer { code, matches };
    assert_eq!(action_for(&format!("{CODES_MATCH}123456")), answer(123_456, true));
    assert_eq!(action_for(&format!("{CODES_CANCEL}42")), answer(42, false));
    assert!(
        !matches!(action_for(CODES_MATCH), Action::Answer { .. }),
        "no code, no answer"
    );
    assert_eq!(action_for(REPORT), Action::Report);
    assert_eq!(action_for(DIAGNOSTICS), Action::SaveDiagnostics);
    assert_eq!(action_for(LOGIN), Action::ToggleLogin);
    assert_eq!(action_for(QUIT), Action::Quit);
    let key = PeerId([7; 16]).to_hex();
    assert_eq!(action_for(&format!("{CONNECT}{key}")), Action::Connect(key));
}

#[test]
fn an_extension_item_keeps_its_own_id_and_can_never_pass_for_a_built_in() {
    assert_eq!(action_for("ext:go"), Action::Menu("go".into()));
    assert_eq!(
        action_for("ext:quit"),
        Action::Menu("quit".into()),
        "its id, not the Quit item"
    );
    assert_eq!(action_for("other"), Action::Menu("other".into()));
}

#[test]
fn the_embedded_icon_decodes_and_a_broken_one_is_an_error() {
    assert!(decode(ICON).is_ok());
    assert!(decode(b"not a png").is_err());
    assert!(decode(&ICON[..ICON.len() / 2]).is_err(), "cut short");
}

#[test]
fn without_a_tray_host_there_is_no_icon_and_nothing_is_touched() {
    let e = open(false, None, false, &[]).err();
    assert_eq!(e.as_deref(), Some("no StatusNotifier host on the session bus"));
}
