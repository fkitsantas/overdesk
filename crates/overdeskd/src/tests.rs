use super::*;

fn parsed(line: &str) -> Result<Args, String> {
    parse(line.split_whitespace().map(String::from), "host".into())
}

#[test]
fn listen_binds_the_default_port_or_the_given_address() {
    let a = parsed("listen").unwrap();
    assert_eq!(a.listen, Some(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT)));
    assert_eq!(
        (a.connect, a.pair, a.headless, a.side, a.name.as_str()),
        (None, false, false, None, "host")
    );
    let a = parsed("listen 127.0.0.1:9000 --pair --headless").unwrap();
    assert_eq!(a.listen, Some("127.0.0.1:9000".parse().unwrap()));
    assert!(a.pair && a.headless);
}

#[test]
fn connect_takes_an_address_and_the_options() {
    let a = parsed("connect 10.0.0.2:24801 --left --name desk --exit-after 7").unwrap();
    assert_eq!(a.connect, Some("10.0.0.2:24801".parse().unwrap()));
    assert_eq!(
        (a.listen, a.side, a.name.as_str(), a.exit_after),
        (None, Some(Side::Left), "desk", Some(7))
    );
    let side = |flag: &str| parsed(&format!("connect 10.0.0.2:24801 {flag}")).unwrap().side;
    assert_eq!(side(""), None, "the place saved for that computer stays");
    assert_eq!(
        ["--right", "--above", "--below"].map(side),
        [Side::Right, Side::Above, Side::Below].map(Some)
    );
}

#[test]
fn bad_command_lines_say_what_is_wrong() {
    assert!(parsed("").unwrap_err().starts_with("usage: overdeskd"));
    assert!(parsed("bogus").unwrap_err().starts_with("usage: overdeskd"));
    assert_eq!(parsed("connect").unwrap_err(), "missing address");
    assert!(parsed("connect nonsense").unwrap_err().contains("invalid"));
    assert_eq!(parsed("listen --name").unwrap_err(), "--name needs a value");
    assert_eq!(parsed("listen --exit-after").unwrap_err(), "--exit-after needs seconds");
    assert!(
        parsed("listen --exit-after soon")
            .unwrap_err()
            .starts_with("--exit-after soon: ")
    );
    assert!(parsed("listen nope").unwrap_err().starts_with("nope: "));
    assert_eq!(parsed("connect 1.2.3.4:5 extra").unwrap_err(), "unknown argument extra");
}

#[test]
fn the_connected_line_is_said_once_per_connection() {
    use overdesk_core::engine::Mode;
    use overdeskd::controller::PeerView;
    let connected = Phase::Connected {
        peer: PeerView {
            id: overdesk_proto::PeerId([2; 16]),
            name: "desk".into(),
            os: Os::Linux,
            features: 0,
        },
        mode: Mode::Local,
    };
    let line = connected_line(&Phase::Idle, "desk").expect("said on connecting");
    assert!(line.starts_with("Connected to desk. Escape hatch: "), "{line}");
    assert!(
        connected_line(&connected, "desk").is_none(),
        "a mode change is not a new connection"
    );
}

#[test]
fn the_name_comes_from_hostname_then_computername_then_the_command_then_overdesk() {
    let env = |pairs: &'static [(&str, &str)]| {
        move |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| (*v).to_owned())
    };
    let cmd = || Some(" cmd-host\n".to_owned());
    let both = env(&[("HOSTNAME", " a \n"), ("COMPUTERNAME", "b")]);
    assert_eq!(pick_name(both, cmd), "a");
    assert_eq!(pick_name(env(&[("COMPUTERNAME", "b")]), cmd), "b");
    // A blank value is skipped, not taken.
    assert_eq!(
        pick_name(env(&[("HOSTNAME", "  "), ("COMPUTERNAME", "")]), cmd),
        "cmd-host"
    );
    assert_eq!(pick_name(env(&[]), || Some("\n".into())), "overdesk");
    assert_eq!(pick_name(env(&[]), || None), "overdesk");
}
