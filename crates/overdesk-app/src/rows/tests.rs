use super::*;
use overdesk_proto::{Os, PeerId};

/// A device named `n`.
fn dev(n: u8) -> NearbyDevice {
    NearbyDevice {
        id: PeerId([n; 16]),
        name: format!("PC {n}"),
        os: Os::Windows,
        address: "192.168.1.2:24801".parse().unwrap(),
        paired: false,
    }
}

#[test]
fn a_new_device_fades_in_and_a_gone_one_stays_fading_in_place() {
    let t0 = Instant::now();
    let mut shown = Vec::new();
    assert!(!reconcile(&mut shown, &[dev(1), dev(2)], t0, false));
    assert!(
        shown.iter().all(|l| !motion::busy(false, l.since, t0)),
        "the first list is not animated"
    );
    let t1 = t0 + Duration::from_secs(5);
    assert!(!reconcile(&mut shown, &[dev(1), dev(2), dev(3)], t1, true));
    assert!(motion::busy(false, shown[2].since, t1) && !motion::busy(false, shown[0].since, t1));
    let t2 = t1 + Duration::from_secs(5);
    assert!(reconcile(&mut shown, &[dev(1), dev(3)], t2, true), "someone is leaving");
    assert_eq!(
        shown.iter().map(|l| l.leaving).collect::<Vec<_>>(),
        [false, true, false]
    );
    let t3 = t2 + STAY;
    reconcile(&mut shown, &[dev(1), dev(3)], t3, true);
    assert_eq!(shown.len(), 2, "gone once it has faded");
}

#[test]
fn an_unchanged_list_is_left_alone() {
    let t0 = Instant::now();
    let mut shown = Vec::new();
    reconcile(&mut shown, &[dev(1)], t0, false);
    let since = shown[0].since;
    reconcile(&mut shown, &[dev(1)], t0 + Duration::from_secs(1), true);
    assert_eq!(shown[0].since, since);
}

#[test]
fn a_device_already_fading_out_keeps_its_clock_and_one_that_returns_fades_in_again() {
    let t0 = Instant::now() + Duration::from_secs(10);
    let mut shown = Vec::new();
    reconcile(&mut shown, &[dev(1), dev(2)], t0, false);
    let t1 = t0 + Duration::from_secs(5);
    reconcile(&mut shown, &[dev(1)], t1, true);
    let t2 = t1 + Duration::from_millis(10);
    assert!(reconcile(&mut shown, &[dev(1), dev(3)], t2, true), "still leaving");
    let gone = shown.iter().find(|l| l.dev == dev(2)).expect("still on the list");
    assert!(
        gone.leaving && gone.since == t1,
        "its fade is not restarted by another change"
    );
    assert!(
        !reconcile(&mut shown, &[dev(1), dev(2), dev(3)], t2, true),
        "nobody is leaving now"
    );
    let back = shown.iter().find(|l| l.dev == dev(2)).unwrap();
    assert!(!back.leaving && back.since == t2, "back, and fading in from now");
}
