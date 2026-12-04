use super::*;

#[test]
fn a_side_round_trips_through_its_word() {
    for side in [Side::Left, Side::Right, Side::Above, Side::Below] {
        assert_eq!(side.as_str().parse(), Ok(side));
    }
    assert_eq!("up".parse::<Side>(), Err(UnknownSide));
}

#[test]
fn the_side_between_two_screens_is_read_across_the_axis_they_differ_on() {
    assert_eq!(Side::between((0, 0), (1440, 0)), Side::Right);
    assert_eq!(Side::between((0, 0), (-1920, 0)), Side::Left);
    assert_eq!(Side::between((0, 0), (0, -1080)), Side::Above);
    assert_eq!(Side::between((0, 0), (0, 900)), Side::Below);
}

#[test]
fn only_a_live_attempt_counts_as_leaving() {
    let host = "10.0.0.1".to_owned();
    assert!(ends_attempt(&Phase::Connecting { host }));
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
