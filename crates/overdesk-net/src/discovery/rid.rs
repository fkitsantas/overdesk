// SPDX-License-Identifier: AGPL-3.0-only
//! The rotating id a device announces on the network instead of its permanent [`PeerId`], so a
//! host on a shared network cannot follow a laptop from place to place. The id is keyed with the
//! secret the two devices of a pair derived when they paired (see [`PairKey`]), which nobody who
//! merely connected to either of them (and so holds their certificates) can compute.

use crate::pairing::{Fingerprint, PairKey, peer_id};
use crate::store::PinMap;
use overdesk_proto::PeerId;
use ring::digest::{Context, SHA256};
use std::collections::{BTreeMap, BTreeSet};

/// Seconds in the UTC day the id is rotated by.
const DAY: u64 = 86_400;

/// The UTC day number now; the id changes when it does.
pub fn today() -> u32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    u32::try_from(now / DAY).unwrap_or(u32::MAX)
}

/// The id the device with certificate fingerprint `announcer` announces to the peer it shares `key`
/// with on UTC day `day`: stable for the day, and unrelated to the permanent id, to the other days'
/// ids and to its ids for other peers to anyone without `key`. The announcer is part of it so the two
/// devices of a pair announce different ids.
pub fn rid(key: &PairKey, announcer: &Fingerprint, day: u32) -> PeerId {
    let mut hash = Context::new(&SHA256);
    hash.update(b"overdesk-rid-v2");
    hash.update(key.as_bytes());
    hash.update(announcer);
    hash.update(&day.to_be_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&hash.finish().as_ref()[..16]);
    PeerId(id)
}

/// Maps the ids heard on the network back to the paired devices that announced them.
///
/// A device's clock may be a day off, so the ids of the day before and after count too. The map is
/// rebuilt (three hashes per key) only when the day or the pins change, so a flood of announcements
/// costs one lookup each.
#[derive(Default)]
pub struct Rids {
    /// The day and pins the map was built for.
    built: Option<(u32, PinMap)>,
    /// Announced id to permanent id.
    map: BTreeMap<PeerId, PeerId>,
    /// The permanent id of every pinned peer, keyed or not: no legitimate sender announces one.
    permanent: BTreeSet<PeerId>,
    /// The announced id each paired device was last heard under, so the goodbye for yesterday's id
    /// does not remove a device that has already announced today's.
    last: BTreeMap<PeerId, PeerId>,
}

impl Rids {
    /// The permanent id behind `heard`, if one of `pins` announces it on `day` (give or take one).
    fn paired(&mut self, day: u32, pins: &PinMap, heard: &PeerId) -> Option<PeerId> {
        if self.built.as_ref().is_none_or(|(d, p)| *d != day || p != pins) {
            self.map = pins
                .iter()
                .filter_map(|(fp, key)| Some((fp, (*key)?)))
                .flat_map(|(fp, key)| {
                    (day.saturating_sub(1)..=day.saturating_add(1)).map(move |d| (rid(&key, fp, d), peer_id(fp)))
                })
                .collect();
            self.permanent = pins.keys().map(peer_id).collect();
            self.last.retain(|real, _| self.permanent.contains(real));
            self.built = Some((day, pins.clone()));
        }
        self.map.get(heard).copied()
    }

    /// The id to list an announcement of `heard` under: the permanent id of the paired device that
    /// made it, or `heard` itself for a stranger that `named` itself (it has its pairing window
    /// open). `None` for a stranger without a name: it cannot be paired with, so it is not listed.
    /// Also `None` for an announcement under a pinned peer's permanent id: nobody announces that
    /// legitimately, so it is someone posing as the peer.
    pub fn found(&mut self, day: u32, pins: &PinMap, heard: PeerId, named: bool) -> Option<PeerId> {
        match self.paired(day, pins, &heard) {
            Some(real) => {
                self.last.insert(real, heard);
                Some(real)
            }
            None => (named && !self.permanent.contains(&heard)).then_some(heard),
        }
    }

    /// The id a goodbye for `heard` removes, or `None` when it is a paired device's older id or a
    /// pinned peer's permanent id (a forged goodbye).
    pub fn lost(&mut self, day: u32, pins: &PinMap, heard: PeerId) -> Option<PeerId> {
        match self.paired(day, pins, &heard) {
            Some(real) if self.last.get(&real).is_some_and(|now| *now != heard) => None,
            Some(real) => {
                self.last.remove(&real);
                Some(real)
            }
            None => (!self.permanent.contains(&heard)).then_some(heard),
        }
    }
}

#[cfg(test)]
mod tests {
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
}
