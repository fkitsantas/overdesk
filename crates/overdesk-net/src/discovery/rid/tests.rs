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

#[test]
fn a_heard_change_is_mapped_to_the_paired_device_or_ignored() {
    let (pins, real, mut rids) = (pins(A), peer_id(&A), Rids::default());
    let rotating = rid(&KEY, &A, today());
    // A device as a caller describes it: its id and name.
    let heard = |id: PeerId, name: &'static str| Change::Found((id, name));
    let mut said = |change| rids.recognise(&pins, change, |d: &mut (PeerId, &str)| (&mut d.0, !d.1.is_empty()));
    // A paired device is listed under its permanent id, named or not.
    for name in ["", "Desk"] {
        assert_eq!(said(heard(rotating, name)), Some(heard(real, name)));
    }
    // A stranger counts only with a name (its pairing window is open).
    let stranger = PeerId([9; 16]);
    assert_eq!(said(heard(stranger, "")), None);
    assert_eq!(said(heard(stranger, "Cafe")), Some(heard(stranger, "Cafe")));
    // Nobody announces a paired device's permanent id: it is someone posing as it.
    assert_eq!(said(heard(real, "Desk")), None);
    assert_eq!(said(Change::Lost(real)), None);
    assert_eq!(said(Change::Lost(rotating)), Some(Change::Lost(real)));
    assert_eq!(said(Change::NetworkChanged), Some(Change::NetworkChanged));
}
