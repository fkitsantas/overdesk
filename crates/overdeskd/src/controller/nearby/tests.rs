use super::*;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

/// A device seen on the network, with a one-byte id and an address derived from it.
fn seen(n: u8, name: &str) -> Nearby {
    Nearby {
        id: PeerId([n; 16]),
        name: name.into(),
        os: Os::Windows,
        address: SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, n), 24801),
        addresses: Vec::new(),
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

/// An announcement from `ip` under the id made of `n`.
fn announced(n: u16, ip: Ipv4Addr) -> Nearby {
    let mut id = [0xEE; 16];
    id[..2].copy_from_slice(&n.to_be_bytes());
    let mut forged = seen(0, "forged");
    (forged.id, forged.address) = (PeerId(id), SocketAddrV4::new(ip, 1000 + n));
    forged
}

/// In how many of 200 trials `real` is still listed after `before` forged announcements, its own and then `after`
/// more, each from the address `ip` gives it; the list never passes the cap.
fn survivals(before: u16, after: u16, ip: impl Fn(u16) -> Ipv4Addr) -> usize {
    let real = seen(1, "real");
    (0..200)
        .filter(|_| {
            let mut found = BTreeMap::new();
            let mut hear = |n| {
                apply_capped(&mut found, Change::Found(n), &BTreeSet::new(), None);
                assert!(found.len() <= MAX_UNPAIRED_NEARBY);
            };
            (0..before).for_each(|n| hear(announced(n, ip(n))));
            hear(real.clone());
            (before..before + after).for_each(|n| hear(announced(n, ip(n))));
            found.contains_key(&real.id)
        })
        .count()
}

#[test]
fn no_order_of_a_flood_surely_pushes_a_device_out() {
    let cap = MAX_UNPAIRED_NEARBY as u16;
    let [a, b] = [0, 1].map(|net| move |n: u16| Ipv4Addr::new(10, net + 1, 0, n as u8));
    let victims = |_| *seen(1, "real").address.ip();
    // Each later announcement takes one of the 64 at random: eight leave it listed about 88 times in 100. It is
    // surely listed right after its own announcement, and a flood that goes on long enough may still push it out.
    for (case, kept) in [
        (
            "a flood, then the device, then more, each from its own address",
            survivals(cap + 16, 8, a),
        ),
        (
            "the device first, then a flood of addresses of their own",
            survivals(0, cap + 8, b),
        ),
        ("ids forged with the device's address", survivals(0, cap + 8, victims)),
        ("the same before and after it", survivals(cap + 16, 8, victims)),
    ] {
        assert!((100..200).contains(&kept), "{case}: listed in {kept} of 200");
    }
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
    apply_capped(&mut found, Change::Found(seen(200, "mine")), &pins, None);
    assert!(found.contains_key(&id(200)), "a paired device is kept");
    // Re-announcing one already known is not a new entry. Which were pushed out is chance: take two still listed.
    let [a, b] = [0, 1].map(|i| found.keys().filter(|k| **k != id(200)).nth(i).unwrap().0[0]);
    apply_capped(&mut found, Change::Found(seen(a, "renamed")), &pins, None);
    assert_eq!(found[&id(a)].name, "renamed");
    apply_capped(&mut found, Change::Lost(id(a)), &pins, Some(id(b)));
    assert!(!found.contains_key(&id(a)));
    apply_capped(&mut found, Change::Lost(id(b)), &pins, Some(id(b)));
    assert!(
        found.contains_key(&id(b)),
        "a goodbye for the connected peer is ignored"
    );
}

#[test]
fn one_address_announcing_many_ids_pushes_out_only_its_own() {
    let mut found = BTreeMap::new();
    let real = [1u8, 2, 3];
    for n in real {
        apply_capped(&mut found, Change::Found(seen(n, "real")), &BTreeSet::new(), None);
    }
    // Many more than the cap, so a rule that could take any device would surely have taken one of these.
    for n in 0..1000 {
        let forged = announced(n, Ipv4Addr::new(10, 0, 9, 9));
        apply_capped(&mut found, Change::Found(forged), &BTreeSet::new(), None);
    }
    assert_eq!(found.len(), MAX_UNPAIRED_NEARBY);
    for n in real {
        assert!(found.contains_key(&PeerId([n; 16])), "real device {n} stays listed");
    }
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
    let names: Vec<_> = nearby_list(found.values(), &BTreeSet::new(), |_| None)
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
    let list = nearby_list(found.values(), &BTreeSet::new(), |_| Some("Desk"));
    assert_eq!(list[0].name, "Desk");
    assert_eq!(
        nearby_list(found.values(), &BTreeSet::new(), |_| None)[0].name,
        "A paired Windows computer"
    );
}

#[test]
fn every_kind_of_device_is_named_as_a_person_would_say_it() {
    let named = [Os::MacOs, Os::Windows, Os::Linux, Os::Android].map(|os| kind_name(Some(os)));
    assert_eq!(
        named,
        [
            "A paired Mac",
            "A paired Windows computer",
            "A paired Linux computer",
            "A paired Android device"
        ]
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
    let list = nearby_list(found.values(), &pins, |id| (*id == paired_id).then_some("Studio Mac"));
    let names: Vec<_> = list.iter().map(|d| (d.name.as_str(), d.paired)).collect();
    assert_eq!(names, [("Cafe", false), ("Studio Mac", true)]);
}

#[test]
fn lost_removes_the_entry() {
    let mut found = BTreeMap::new();
    apply(&mut found, Change::Found(seen(1, "A")));
    apply(&mut found, Change::Lost(PeerId([1; 16])));
    apply(&mut found, Change::Lost(PeerId([9; 16])));
    assert!(nearby_list(found.values(), &BTreeSet::new(), |_| None).is_empty());
}

#[test]
fn paired_means_a_pin_starts_with_the_peer_id() {
    let mut found = BTreeMap::new();
    apply(&mut found, Change::Found(seen(1, "Known")));
    apply(&mut found, Change::Found(seen(2, "Stranger")));
    let mut fp = [0u8; 32];
    fp[..16].fill(1);
    fp[16..].fill(0xff); // the rest of the fingerprint must not matter
    let list = nearby_list(found.values(), &BTreeSet::from([fp]), |_| None);
    assert_eq!(
        list.iter().map(|d| (d.name.as_str(), d.paired)).collect::<Vec<_>>(),
        [("Known", true), ("Stranger", false)]
    );
    assert_eq!(list[0].address, SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 24801));
}
