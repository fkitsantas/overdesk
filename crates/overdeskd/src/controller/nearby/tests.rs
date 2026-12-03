use super::*;
use overdesk_net::pairing::PairKey;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

/// A device seen on the network, with a one-byte id and an address derived from it.
fn seen(n: u8, name: &str) -> Nearby {
    Nearby {
        id: PeerId([n; 16]),
        name: name.into(),
        os: Os::Windows,
        address: SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, n), 24801),
        seen: 0,
    }
}

/// A nearby device with a one-byte id.
fn dev(n: u8, paired: bool) -> NearbyDevice {
    NearbyDevice {
        name: format!("D{n}"),
        os: Os::Windows,
        address: SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, n), 24801),
        id: PeerId([n; 16]),
        paired,
    }
}

#[test]
fn the_oldest_unpaired_device_makes_room_not_the_lowest_id() {
    let mut found = BTreeMap::new();
    let id = |n: u8| PeerId([n; 16]);
    let first = 150u8;
    for n in 0..(MAX_UNPAIRED_NEARBY as u8 + 1) {
        apply_capped(&mut found, Change::Found(seen(first - n, "x")), &BTreeSet::new(), None);
    }
    assert!(!found.contains_key(&id(first)), "the first heard is gone");
    assert!(
        found.contains_key(&id(first - MAX_UNPAIRED_NEARBY as u8)),
        "the newest, lowest id, stays"
    );
    assert_eq!(found.len(), MAX_UNPAIRED_NEARBY);
}

#[test]
fn unpaired_devices_are_capped_but_paired_ones_always_fit() {
    let mut found = BTreeMap::new();
    let mut fp = [0u8; 32];
    fp[..16].fill(200);
    let pins = BTreeSet::from([fp]);
    let id = |n: u8| PeerId([n; 16]);
    for n in 0..(MAX_UNPAIRED_NEARBY as u8 + 10) {
        apply_capped(&mut found, Change::Found(seen(n, "x")), &pins, None);
    }
    assert_eq!(found.len(), MAX_UNPAIRED_NEARBY);
    assert!(
        found.contains_key(&id(MAX_UNPAIRED_NEARBY as u8 + 9)),
        "the newest is listed, not ignored"
    );
    assert!(!found.contains_key(&id(0)), "an older one made room");
    apply_capped(&mut found, Change::Found(seen(200, "mine")), &pins, None);
    assert!(found.contains_key(&id(200)), "a paired device is kept");
    // Re-announcing one already known is not a new entry.
    apply_capped(&mut found, Change::Found(seen(70, "renamed")), &pins, None);
    assert_eq!(found[&id(70)].name, "renamed");
    apply_capped(&mut found, Change::Lost(id(70)), &pins, Some(id(71)));
    assert!(!found.contains_key(&id(70)));
    apply_capped(&mut found, Change::Lost(id(71)), &pins, Some(id(71)));
    assert!(
        found.contains_key(&id(71)),
        "a goodbye for the connected peer is ignored"
    );
}

#[test]
fn a_wrong_answer_drops_only_the_address_it_came_from() {
    let mut found = BTreeMap::new();
    found.insert(PeerId([3; 16]), seen(3, "x"));
    let real = std::net::SocketAddr::from(seen(3, "x").address);
    let other = std::net::SocketAddr::from(seen(4, "x").address);
    assert!(
        !drop_at(&mut found, PeerId([3; 16]), other),
        "a different address stays"
    );
    assert!(drop_at(&mut found, PeerId([3; 16]), real));
    assert!(found.is_empty());
}

#[test]
fn only_the_lower_id_dials_a_paired_device() {
    let (none, left, now) = (BTreeMap::new(), BTreeSet::new(), Instant::now());
    let nearby = [dev(1, true), dev(5, false), dev(7, true), dev(9, true)];
    // Lowest greater paired id; the unpaired 5 and the lower 1 are skipped.
    let t = pick(PeerId([3; 16]), &nearby, &none, &left, now, false);
    assert_eq!(t.map(|d| d.id), Some(PeerId([7; 16])));
    // The higher side never dials.
    assert!(pick(PeerId([9; 16]), &nearby, &none, &left, now, false).is_none());
    // Unless it has been without a session for a while: then the lowest paired one, either side.
    let t = pick(PeerId([9; 16]), &nearby, &none, &left, now, true);
    assert_eq!(t.map(|d| d.id), Some(PeerId([1; 16])));
}

#[test]
fn backoff_and_left_peers_are_skipped() {
    let now = Instant::now();
    let nearby = [dev(7, true), dev(9, true)];
    let me = PeerId([3; 16]);
    let retry = BTreeMap::from([(PeerId([7; 16]), now + Duration::from_secs(5))]);
    let t = pick(me, &nearby, &retry, &BTreeSet::new(), now, false);
    assert_eq!(t.map(|d| d.id), Some(PeerId([9; 16])));
    // Once the backoff has passed it is eligible again.
    let t = pick(
        me,
        &nearby,
        &retry,
        &BTreeSet::new(),
        now + Duration::from_secs(5),
        false,
    );
    assert_eq!(t.map(|d| d.id), Some(PeerId([7; 16])));
    let left = BTreeSet::from([PeerId([7; 16]), PeerId([9; 16])]);
    assert!(pick(me, &nearby, &BTreeMap::new(), &left, now, false).is_none());
}

#[test]
fn list_is_sorted_by_name_and_deduplicated_by_id() {
    let mut found = BTreeMap::new();
    for n in [seen(1, "Zed"), seen(2, "Alpha"), seen(1, "Zed renamed")] {
        apply(&mut found, Change::Found(n));
    }
    let names: Vec<_> = nearby_list(&found, &BTreeSet::new(), |_| None)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, ["Alpha", "Zed renamed"]);
}

#[test]
fn a_new_address_for_a_known_device_is_reported_and_nothing_else_is() {
    let mut found = BTreeMap::new();
    let id = PeerId([1; 16]);
    assert_eq!(apply(&mut found, Change::Found(seen(1, "A"))), None, "first sighting");
    assert_eq!(apply(&mut found, Change::Found(seen(1, "A"))), None, "same address");
    let mut moved = seen(1, "A");
    moved.address = SocketAddrV4::new(Ipv4Addr::new(10, 0, 1, 1), 24801);
    assert_eq!(apply(&mut found, Change::Found(moved)), Some(id));
    assert_eq!(apply(&mut found, Change::Lost(id)), None);
    assert_eq!(apply(&mut found, Change::NetworkChanged), None);
}

#[test]
fn a_paired_device_has_the_saved_os_while_away_and_the_saved_one_wins_when_near() {
    let mut fp = [0u8; 32];
    fp[..16].fill(1);
    let pins = BTreeSet::from([fp]);
    let id = PeerId([1; 16]);
    let (no_name, linux, no_os) = (|_: &PeerId| None, |_: &PeerId| Some(Os::Linux), |_: &PeerId| None);
    let away = paired_list(&pins, &[], no_name, linux);
    assert_eq!((away[0].online, away[0].os), (false, Some(Os::Linux)));
    assert_eq!(
        away[0].name, "A paired Linux computer",
        "unnamed until heard, but not a hex string"
    );
    let near = [dev(1, true)]; // announces Windows
    assert_eq!(paired_list(&pins, &near, no_name, linux)[0].os, Some(Os::Linux));
    assert_eq!(paired_list(&pins, &near, no_name, no_os)[0].os, Some(Os::Windows));
    let unknown = paired_list(&pins, &[], no_name, no_os);
    let named = paired_list(&pins, &[], |_| Some("Desk"), no_os);
    assert_eq!(named[0].name, "Desk");
    assert_eq!((unknown[0].os, unknown[0].name.as_str()), (None, "A paired computer"));
    assert_eq!(away[0].id, id);
}

#[test]
fn a_paired_device_that_announced_no_name_is_listed_by_its_saved_name_or_kind() {
    let mut found = BTreeMap::new();
    apply(&mut found, Change::Found(seen(1, "")));
    let list = nearby_list(&found, &BTreeSet::new(), |_| Some("Desk"));
    assert_eq!(list[0].name, "Desk");
    assert_eq!(
        nearby_list(&found, &BTreeSet::new(), |_| None)[0].name,
        "A paired Windows computer"
    );
}

#[test]
fn a_heard_announcement_is_mapped_to_the_paired_device_or_ignored() {
    let (fp, key, mut rids) = ([7u8; 32], PairKey::from_bytes([3; 32]), Rids::default());
    let pins = PinMap::from([(fp, Some(key))]);
    let real = peer_id(&fp);
    let heard = |id: PeerId, name: &str| Change::Found(Nearby { id, ..seen(1, name) });
    let rotating = overdesk_net::discovery::rid::rid(&key, &fp, today());
    // A paired device is listed under its permanent id, named or not.
    for name in ["", "Desk"] {
        let Some(Change::Found(n)) = recognise(&mut rids, &pins, heard(rotating, name)) else {
            panic!("kept")
        };
        assert_eq!((n.id, n.name.as_str()), (real, name));
    }
    // A stranger counts only with a name (its pairing window is open).
    let stranger = PeerId([9; 16]);
    assert_eq!(recognise(&mut rids, &pins, heard(stranger, "")), None);
    assert!(matches!(recognise(&mut rids, &pins, heard(stranger, "Cafe")), Some(Change::Found(n)) if n.id == stranger));
    // Nobody announces a paired device's permanent id: it is someone posing as it.
    assert_eq!(recognise(&mut rids, &pins, heard(real, "Desk")), None);
    assert_eq!(recognise(&mut rids, &pins, Change::Lost(real)), None);
    assert_eq!(
        recognise(&mut rids, &pins, Change::Lost(rotating)),
        Some(Change::Lost(real))
    );
    assert_eq!(
        recognise(&mut rids, &pins, Change::NetworkChanged),
        Some(Change::NetworkChanged)
    );
}

#[test]
fn a_paired_device_is_listed_once_and_by_the_name_it_proved() {
    let mut fp = [0u8; 32];
    fp[..16].fill(1);
    let pins = BTreeSet::from([fp]);
    let (mut found, paired_id) = (BTreeMap::new(), PeerId([1; 16]));
    // Heard pairable first, as a stranger, from the address it will announce as paired.
    let mut pairing = seen(5, "Desk");
    pairing.address = seen(1, "").address;
    apply_capped(&mut found, Change::Found(pairing.clone()), &pins, None);
    assert_eq!(found.len(), 1);
    apply_capped(&mut found, Change::Found(seen(1, "Evil")), &pins, None);
    assert_eq!(
        found.keys().copied().collect::<Vec<_>>(),
        [paired_id],
        "the pairing entry is gone"
    );
    // Its pairing instance announced again while the window is still open: not a second entry.
    assert_eq!(apply_capped(&mut found, Change::Found(pairing), &pins, None), None);
    assert_eq!(found.len(), 1);
    // Another stranger elsewhere is untouched, and the saved name beats the announced one.
    apply_capped(&mut found, Change::Found(seen(6, "Cafe")), &pins, None);
    assert_eq!(found.len(), 2);
    let list = nearby_list(&found, &pins, |id| (*id == paired_id).then_some("Studio Mac"));
    let names: Vec<_> = list.iter().map(|d| (d.name.as_str(), d.paired)).collect();
    assert_eq!(names, [("Cafe", false), ("Studio Mac", true)]);
}

#[test]
fn lost_removes_the_entry() {
    let mut found = BTreeMap::new();
    apply(&mut found, Change::Found(seen(1, "A")));
    apply(&mut found, Change::Lost(PeerId([1; 16])));
    apply(&mut found, Change::Lost(PeerId([9; 16])));
    assert!(nearby_list(&found, &BTreeSet::new(), |_| None).is_empty());
}

#[test]
fn paired_means_a_pin_starts_with_the_peer_id() {
    let mut found = BTreeMap::new();
    apply(&mut found, Change::Found(seen(1, "Known")));
    apply(&mut found, Change::Found(seen(2, "Stranger")));
    let mut fp = [0u8; 32];
    fp[..16].fill(1);
    fp[16..].fill(0xff); // the rest of the fingerprint must not matter
    let list = nearby_list(&found, &BTreeSet::from([fp]), |_| None);
    assert_eq!(
        list.iter().map(|d| (d.name.as_str(), d.paired)).collect::<Vec<_>>(),
        [("Known", true), ("Stranger", false)]
    );
    assert_eq!(list[0].address, SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 24801));
}
