use super::*;

const A: Fingerprint = [1; 32];
const B: Fingerprint = [2; 32];
const KEY: PairKey = PairKey::from_bytes([9; 32]);

fn pins(fp: Fingerprint) -> PinMap {
    PinMap::from([(fp, Some(KEY))])
}

#[test]
fn the_id_is_stable_for_a_day_and_differs_across_days_keys_and_announcers() {
    assert_eq!(rid(&KEY, &A, 5), rid(&KEY, &A, 5));
    assert_ne!(rid(&KEY, &A, 5), rid(&KEY, &A, 6));
    assert_ne!(rid(&KEY, &A, 5), rid(&KEY, &B, 5), "the two sides of a pair differ");
    assert_ne!(
        rid(&KEY, &A, 5),
        rid(&PairKey::from_bytes([8; 32]), &A, 5),
        "another pairing"
    );
    assert_ne!(rid(&KEY, &A, 5), peer_id(&A), "never the permanent id");
}

#[test]
fn a_paired_device_is_recognised_a_day_either_side() {
    let pins = pins(A);
    let mut rids = Rids::default();
    for announced in [4, 5, 6] {
        assert_eq!(rids.found(5, &pins, rid(&KEY, &A, announced), false), Some(peer_id(&A)));
    }
    assert_eq!(
        rids.found(5, &pins, rid(&KEY, &A, 7), false),
        None,
        "two days off is a stranger"
    );
    assert_eq!(
        rids.found(6, &pins, rid(&KEY, &A, 7), false),
        Some(peer_id(&A)),
        "the day moved on"
    );
}

#[test]
fn someone_who_only_has_the_certificates_is_not_recognised() {
    let mut rids = Rids::default();
    // Every id an outsider could compute from the fingerprint, today or any day, is a stranger's.
    for guess in [
        PairKey::from_bytes(A),
        PairKey::from_bytes([0; 32]),
        PairKey::from_bytes(B),
    ] {
        for day in 4..=6 {
            assert_eq!(rids.found(5, &pins(A), rid(&guess, &A, day), false), None);
        }
    }
    assert_eq!(
        rids.found(5, &PinMap::from([(A, None)]), rid(&KEY, &A, 5), false),
        None,
        "a pin without a key"
    );
}

#[test]
fn forgetting_a_peer_ends_recognition() {
    let mut rids = Rids::default();
    let heard = rid(&KEY, &A, 5);
    assert_eq!(rids.found(5, &pins(A), heard, false), Some(peer_id(&A)));
    assert_eq!(rids.found(5, &PinMap::new(), heard, false), None);
    assert_eq!(
        rids.lost(5, &PinMap::new(), heard),
        Some(heard),
        "now just a stranger's goodbye"
    );
}

#[test]
fn a_stranger_is_listed_only_when_it_names_itself() {
    let (mut rids, none) = (Rids::default(), PinMap::new());
    let heard = PeerId([7; 16]);
    assert_eq!(rids.found(5, &none, heard, false), None);
    assert_eq!(rids.found(5, &none, heard, true), Some(heard));
    assert_eq!(rids.lost(5, &none, heard), Some(heard));
}

#[test]
fn nobody_may_announce_a_paired_devices_permanent_id() {
    let mut rids = Rids::default();
    let real = peer_id(&A);
    for pins in [pins(A), PinMap::from([(A, None)])] {
        assert_eq!(rids.found(5, &pins, real, true), None, "not listed, named or not");
        assert_eq!(rids.lost(5, &pins, real), None, "and its goodbye is no goodbye");
    }
    assert_eq!(
        rids.found(5, &PinMap::new(), real, true),
        Some(real),
        "once nobody is paired"
    );
}

#[test]
fn yesterdays_goodbye_does_not_remove_a_device_that_announced_today() {
    let pins = pins(A);
    let mut rids = Rids::default();
    rids.found(5, &pins, rid(&KEY, &A, 5), false);
    rids.found(6, &pins, rid(&KEY, &A, 6), false);
    assert_eq!(rids.lost(6, &pins, rid(&KEY, &A, 5)), None);
    assert_eq!(rids.lost(6, &pins, rid(&KEY, &A, 6)), Some(peer_id(&A)));
}

/// The id is announced to devices of other versions, so its bytes are fixed.
#[test]
fn the_id_is_pinned() {
    assert_eq!(rid(&KEY, &A, 5).to_hex(), "05e1b53a54ac427f36b3595df37a9450");
}
