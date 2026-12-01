// SPDX-License-Identifier: AGPL-3.0-only
//! The devices heard on the network: folding discovery changes in, listing nearby and paired
//! devices, and picking which one to dial.

use std::collections::{BTreeMap, BTreeSet};

use overdesk_net::discovery::rid::{Rids, today};
use overdesk_net::discovery::{Change, Nearby};
use overdesk_net::pairing::{Fingerprint, peer_id};
use overdesk_net::store::PinMap;
use overdesk_proto::log::{self, short_id};
use overdesk_proto::{Os, PeerId};
use tokio::time::Instant;

use super::model::{NearbyDevice, PairedDevice};

/// How many devices that are not paired are remembered from the network at once.
const MAX_UNPAIRED_NEARBY: usize = 64;

/// Picks the paired nearby computer to dial automatically: only those with a greater id
/// than `me` (the lower id dials, so two devices never dial each other at once), not
/// in `left` and not backing off. The lowest id wins, so the choice is deterministic.
pub fn auto_target(
    me: PeerId,
    nearby: &[NearbyDevice],
    retry_after: &BTreeMap<PeerId, Instant>,
    left: &BTreeSet<PeerId>,
    now: Instant,
) -> Option<NearbyDevice> {
    pick(me, nearby, retry_after, left, now, false)
}

/// [`auto_target`], and with `either` also the devices with a lower id: where inbound traffic
/// to the lower one is blocked, the higher one is the only side that can reconnect.
pub fn pick(
    me: PeerId,
    nearby: &[NearbyDevice],
    retry_after: &BTreeMap<PeerId, Instant>,
    left: &BTreeSet<PeerId>,
    now: Instant,
    either: bool,
) -> Option<NearbyDevice> {
    nearby
        .iter()
        .filter(|d| d.paired && (either || d.id > me) && d.id != me && !left.contains(&d.id))
        .filter(|d| retry_after.get(&d.id).is_none_or(|t| now >= *t))
        .min_by_key(|d| d.id)
        .cloned()
}

/// Turns what was heard into a change about a real device: an announcement of a paired device is
/// listed under its permanent id (its announced id rotates daily), one from a stranger under the
/// id it announced, and only if it carries a name, which it does only while its pairing window is
/// open. `None` for a stranger without a name, and for the goodbye of a paired device's older id.
pub(super) fn recognise(rids: &mut Rids, pins: &PinMap, change: Change) -> Option<Change> {
    let day = today();
    match change {
        Change::Found(n) => {
            let id = rids.found(day, pins, n.id, !n.name.is_empty())?;
            Some(Change::Found(Nearby { id, ..n }))
        }
        Change::Lost(id) => rids.lost(day, pins, id).map(Change::Lost),
        Change::NetworkChanged => Some(change),
    }
}

/// Folds one network change into the devices heard so far: a device is kept by id, so
/// re-announcing replaces it, and `Lost` removes it. The address is only a hint, since
/// anyone can announce any id; it is verified against the pin when connecting.
///
/// Returns the device that was known at another address and has just announced a new one: a
/// failed dial to the old address says nothing about the new, so the caller drops its backoff.
pub fn apply(found: &mut BTreeMap<PeerId, Nearby>, change: Change) -> Option<PeerId> {
    match change {
        Change::Found(n) => {
            // A re-announcement of the same device at the same place is not news.
            let (id, address) = (n.id, n.address);
            if found.get(&id).is_none_or(|old| old.address != address) {
                // Anyone can announce a random id: rate-limited, like the other lines a stranger can cause.
                super::log_sparse(|| format!("nearby found: {} {} at {}", short_id(&id), n.os.id(), address));
            }
            let old = found.insert(id, n);
            old.is_some_and(|old| old.address != address).then_some(id)
        }
        Change::Lost(id) => {
            if found.remove(&id).is_some() {
                log::info(format_args!("nearby lost: {}", short_id(&id)));
            }
            None
        }
        // Not about a device; the controller reacts to it by redialing.
        Change::NetworkChanged => None,
    }
}

/// Drops `id` from `found` if it is listed at `at`, the address a dial just found someone else
/// at (a forged or stale announcement). Returns whether it was dropped. Another address the
/// device announces since is left alone.
pub(super) fn drop_at(found: &mut BTreeMap<PeerId, Nearby>, id: PeerId, at: std::net::SocketAddr) -> bool {
    found
        .get(&id)
        .is_some_and(|n| std::net::SocketAddr::V4(n.address) == at)
        && found.remove(&id).is_some()
}

/// Like [`apply`], but a device that is not paired displaces the oldest unpaired one (first heard) once
/// [`MAX_UNPAIRED_NEARBY`] are remembered, so announcements from a hostile network cannot grow
/// the list without bound and a new real device is never ignored. Paired devices are always kept,
/// and a `Lost` for the `connected` peer is ignored: it is plainly there, and a forged goodbye
/// must not hide it. Returns what [`apply`] does.
pub(super) fn apply_capped(
    found: &mut BTreeMap<PeerId, Nearby>,
    mut change: Change,
    pins: &BTreeSet<Fingerprint>,
    connected: Option<PeerId>,
) -> Option<PeerId> {
    if matches!(&change, Change::Lost(id) if Some(*id) == connected) {
        return None;
    }
    // First-heard order: a new device is stamped after all known ones, a re-announcement keeps its place.
    if let Change::Found(n) = &mut change {
        n.seen = found
            .get(&n.id)
            .map_or_else(|| found.values().map(|o| o.seen + 1).max().unwrap_or(0), |old| old.seen);
    }
    if let Change::Found(n) = &change {
        let paired: BTreeSet<PeerId> = pins.iter().map(peer_id).collect();
        // One device, one entry: a paired device that is also pairable announces twice, from one
        // address, and the pairing instance is the lesser. Whichever is heard second decides.
        if paired.contains(&n.id) {
            found.retain(|id, o| paired.contains(id) || o.address != n.address);
        } else if found.values().any(|o| paired.contains(&o.id) && o.address == n.address) {
            return None;
        }
        let unpaired = found.keys().filter(|id| !paired.contains(id)).count();
        if !found.contains_key(&n.id)
            && unpaired >= MAX_UNPAIRED_NEARBY
            && !paired.contains(&n.id)
            && let Some(evict) = found
                .values()
                .filter(|o| !paired.contains(&o.id))
                .min_by_key(|o| o.seen)
                .map(|o| o.id)
        {
            found.remove(&evict);
        }
    }
    apply(found, change)
}

/// The list the UI shows: sorted by name, each device marked paired when a pinned
/// fingerprint starts with its id (a [`PeerId`] is a fingerprint's first 16 bytes). A device is
/// called `saved` if it has a saved name, else what it announced, else by its kind.
pub fn nearby_list<'a>(
    found: &BTreeMap<PeerId, Nearby>,
    pins: &BTreeSet<Fingerprint>,
    saved: impl Fn(&PeerId) -> Option<&'a str>,
) -> Vec<NearbyDevice> {
    let paired: BTreeSet<PeerId> = pins.iter().map(peer_id).collect();
    let mut list: Vec<_> = found
        .values()
        .map(|n| NearbyDevice {
            // What a paired device told us over the authenticated link beats what it announced.
            name: saved(&n.id).map(str::to_owned).unwrap_or_else(|| {
                if n.name.is_empty() {
                    kind_name(Some(n.os))
                } else {
                    n.name.clone()
                }
            }),
            os: n.os,
            address: n.address,
            id: n.id,
            paired: paired.contains(&n.id),
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

/// The paired computers, sorted by name: each is named by `name`, else "A paired computer"
/// (with its OS when known, so two of them can be told apart), is online when `nearby` lists it, and has
/// the OS `os` knows (learned from its authenticated `Hello`), else the one it announced.
pub fn paired_list<'a>(
    pins: &BTreeSet<Fingerprint>,
    nearby: &[NearbyDevice],
    name: impl Fn(&PeerId) -> Option<&'a str>,
    os: impl Fn(&PeerId) -> Option<Os>,
) -> Vec<PairedDevice> {
    let ids: BTreeSet<PeerId> = pins.iter().map(peer_id).collect();
    let mut list: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let os = os(&id).or_else(|| nearby.iter().find(|d| d.id == id).map(|d| d.os));
            let name = name(&id).map_or_else(|| kind_name(os), str::to_owned);
            PairedDevice {
                id,
                name,
                online: nearby.iter().any(|d| d.id == id),
                os,
            }
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    list
}

/// What to call a paired computer nothing is known of but its kind.
pub fn kind_name(os: Option<Os>) -> String {
    os.map_or_else(
        || "A paired computer".to_owned(),
        |os| format!("A paired {}", os_label(os)),
    )
}

/// How a person says `os` in a sentence.
const fn os_label(os: Os) -> &'static str {
    match os {
        Os::MacOs => "Mac",
        Os::Windows => "Windows computer",
        Os::Linux => "Linux computer",
        Os::Android => "Android device",
    }
}

#[cfg(test)]
mod tests {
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
        let t = auto_target(PeerId([3; 16]), &nearby, &none, &left, now);
        assert_eq!(t.map(|d| d.id), Some(PeerId([7; 16])));
        // The higher side never dials.
        assert!(auto_target(PeerId([9; 16]), &nearby, &none, &left, now).is_none());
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
        let t = auto_target(me, &nearby, &retry, &BTreeSet::new(), now);
        assert_eq!(t.map(|d| d.id), Some(PeerId([9; 16])));
        // Once the backoff has passed it is eligible again.
        let t = auto_target(me, &nearby, &retry, &BTreeSet::new(), now + Duration::from_secs(5));
        assert_eq!(t.map(|d| d.id), Some(PeerId([7; 16])));
        let left = BTreeSet::from([PeerId([7; 16]), PeerId([9; 16])]);
        assert!(auto_target(me, &nearby, &BTreeMap::new(), &left, now).is_none());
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
        assert!(
            matches!(recognise(&mut rids, &pins, heard(stranger, "Cafe")), Some(Change::Found(n)) if n.id == stranger)
        );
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
}
