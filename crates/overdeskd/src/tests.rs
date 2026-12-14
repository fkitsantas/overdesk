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

#[test]
fn a_runtime_that_cannot_be_built_fails_the_run() {
    assert_eq!(serve_on(Err(std::io::Error::other("no threads"))), ExitCode::FAILURE);
}

#[test]
fn the_hostname_command_names_this_computer_on_every_os() {
    let named = hostname().expect("every supported OS has a hostname command");
    assert!(!named.trim().is_empty(), "{named:?}");
}

/// A controller's state as the terminal report reads it, and the sender that drives it.
fn controller_state() -> (watch::Sender<AppState>, watch::Receiver<AppState>) {
    watch::channel(AppState::new("me".into(), Os::Linux))
}

/// No standard input: nobody can answer a code.
const NOBODY: Option<Lines<tokio::io::Empty>> = None;

/// Lets the report read the state just published, so the next change is not folded into it.
async fn settle() {
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn the_report_ends_quietly_once_the_controller_is_gone() {
    let (commands, _sent) = tokio::sync::mpsc::unbounded_channel();
    let (tx, rx) = controller_state();
    drop(tx);
    let args = parsed("listen").unwrap();
    assert_eq!(
        report(&args, &commands, rx, NOBODY, std::future::pending()).await,
        Ok(())
    );
}

#[tokio::test]
async fn with_nobody_to_answer_a_pairing_code_is_declined_at_once() {
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let (tx, rx) = controller_state();
    let args = parsed("listen").unwrap();
    let drive = async move {
        tx.send_modify(|s| {
            s.phase = Phase::Pairing {
                peer: "10.0.0.2".into(),
                code: 123_456,
            };
        });
        let answer = sent.recv().await;
        drop(tx);
        answer
    };
    let (ended, answer) = tokio::join!(report(&args, &commands, rx, NOBODY, std::future::pending()), drive);
    assert_eq!(ended, Ok(()));
    assert!(
        matches!(
            answer,
            Some(Command::Answer {
                code: 123_456,
                matches: false
            })
        ),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_connect_that_changes_mode_stays_connected_until_the_peer_is_lost() {
    use overdesk_core::engine::Mode;
    use overdeskd::controller::PeerView;
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let (tx, rx) = controller_state();
    let args = parsed("connect 127.0.0.1:9").unwrap();
    let connected = |mode| Phase::Connected {
        peer: PeerView {
            id: overdesk_proto::PeerId([2; 16]),
            name: "pc".into(),
            os: Os::Windows,
            features: 0,
        },
        mode,
    };
    let drive = async move {
        for phase in [connected(Mode::Local), connected(Mode::Driving)] {
            tx.send_modify(|s| s.phase = phase);
            settle().await;
        }
        tx.send_modify(|s| s.phase = Phase::Lost { peer: "pc".into() });
        settle().await;
        drop(tx);
    };
    let (ended, ()) = tokio::join!(report(&args, &commands, rx, NOBODY, std::future::pending()), drive);
    assert_eq!(ended, Ok(()), "connected, then disconnected: a clean end");
    assert!(matches!(sent.recv().await, Some(Command::Connect { .. })));
}

#[tokio::test]
async fn either_signal_stops_the_run_and_one_that_cannot_be_heard_never_does() {
    use std::future::{pending, ready};
    assert_eq!(stopped_by(ready(()), pending()).await, "Stopped.");
    assert_eq!(stopped_by(pending(), ready(())).await, "Stopped.");
    let deaf = heard(ready(Err(std::io::Error::other("no signals here"))));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), deaf).await.is_err(),
        "never fires"
    );
    heard(ready(Ok(()))).await;
}
