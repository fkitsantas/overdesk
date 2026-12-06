use super::*;

#[test]
fn only_a_live_attempt_counts_as_leaving() {
    let host = "10.0.0.1".to_owned();
    assert!(ends_attempt(&Phase::Connecting { host, inbound: false }));
    assert!(ends_attempt(&Phase::Pairing {
        peer: "x".into(),
        code: 1
    }));
    assert!(ends_attempt(&Phase::Connected {
        peer: PeerView {
            id: PeerId([0; 16]),
            name: String::new(),
            os: Os::Linux,
            features: 0,
        },
        mode: Mode::Local
    }));
    // Dismissing a finished attempt must not switch off auto-reconnect.
    assert!(!ends_attempt(&Phase::Idle));
    assert!(!ends_attempt(&Phase::Lost { peer: "x".into() }));
    assert!(!ends_attempt(&Phase::Error("x".into())));
}
