// SPDX-License-Identifier: AGPL-3.0-only
//! The rotating id a device announces on the network instead of its permanent [`PeerId`], so a
//! host on a shared network cannot follow a laptop from place to place. Each paired device can
//! still recognise it: both sides know the other's certificate fingerprint.

use crate::pairing::{Fingerprint, peer_id};
use overdesk_proto::PeerId;
use ring::digest::{Context, SHA256};
use std::collections::{BTreeMap, BTreeSet};

/// Seconds in the UTC day the id is rotated by.
const DAY: u64 = 86_400;

/// The UTC day number now; the id changes when it does.
pub fn today() -> u32 {
    u32::try_from(now() / DAY).unwrap_or(u32::MAX)
}

/// Unix seconds now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How long until the next UTC day begins.
pub fn until_tomorrow() -> std::time::Duration {
    std::time::Duration::from_secs(DAY - now() % DAY)
}

/// The id a device with certificate fingerprint `fp` announces on UTC day `day`: stable for the
/// day, unrelated to the permanent id and to the other days' ids to anyone without `fp`.
pub fn rid(fp: &Fingerprint, day: u32) -> PeerId {
    let mut hash = Context::new(&SHA256);
    hash.update(b"overdesk-rid-v1");
    hash.update(fp);
    hash.update(&day.to_be_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&hash.finish().as_ref()[..16]);
    PeerId(id)
}

/// Maps the ids heard on the network back to the paired devices that announced them.
///
/// A device's clock may be a day off, so the ids of the day before and after count too. The map is
/// rebuilt (three hashes per pin) only when the day or the pins change, so a flood of announcements
/// costs one lookup each.
#[derive(Default)]
pub struct Rids {
    /// The day and pins the map was built for.
    built: Option<(u32, BTreeSet<Fingerprint>)>,
    /// Announced id to permanent id.
    map: BTreeMap<PeerId, PeerId>,
    /// The announced id each paired device was last heard under, so the goodbye for yesterday's id
    /// does not remove a device that has already announced today's.
    last: BTreeMap<PeerId, PeerId>,
}

impl Rids {
    /// The permanent id behind `heard`, if one of `pins` announces it on `day` (give or take one).
    fn paired(&mut self, day: u32, pins: &BTreeSet<Fingerprint>, heard: &PeerId) -> Option<PeerId> {
        if self.built.as_ref().is_none_or(|(d, p)| *d != day || p != pins) {
            self.map = pins
                .iter()
                .flat_map(|fp| (day.saturating_sub(1)..=day.saturating_add(1)).map(move |d| (rid(fp, d), peer_id(fp))))
                .collect();
            self.last.retain(|real, _| pins.iter().any(|fp| peer_id(fp) == *real));
            self.built = Some((day, pins.clone()));
        }
        self.map.get(heard).copied()
    }

    /// Whether `heard` is one of `own`'s ids, for filtering a device's own announcement out.
    pub fn is_own(&mut self, day: u32, own: &Fingerprint, heard: &PeerId) -> bool {
        self.paired(day, &BTreeSet::from([*own]), heard).is_some()
    }

    /// The id to list an announcement of `heard` under: the permanent id of the paired device that
    /// made it, or `heard` itself for a stranger that `named` itself (it has its pairing window
    /// open). `None` for a stranger without a name: it cannot be paired with, so it is not listed.
    pub fn found(&mut self, day: u32, pins: &BTreeSet<Fingerprint>, heard: PeerId, named: bool) -> Option<PeerId> {
        match self.paired(day, pins, &heard) {
            Some(real) => {
                self.last.insert(real, heard);
                Some(real)
            }
            None => named.then_some(heard),
        }
    }

    /// The id a goodbye for `heard` removes, or `None` when it is a paired device's older id.
    pub fn lost(&mut self, day: u32, pins: &BTreeSet<Fingerprint>, heard: PeerId) -> Option<PeerId> {
        match self.paired(day, pins, &heard) {
            Some(real) if self.last.get(&real).is_some_and(|now| *now != heard) => None,
            Some(real) => {
                self.last.remove(&real);
                Some(real)
            }
            None => Some(heard),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Fingerprint = [1; 32];
    const B: Fingerprint = [2; 32];

    #[test]
    fn the_id_is_stable_for_a_day_and_differs_across_days_and_devices() {
        assert_eq!(rid(&A, 5), rid(&A, 5));
        assert_ne!(rid(&A, 5), rid(&A, 6));
        assert_ne!(rid(&A, 5), rid(&B, 5));
        assert_ne!(rid(&A, 5), peer_id(&A), "never the permanent id");
    }

    #[test]
    fn a_paired_device_is_recognised_a_day_either_side() {
        let pins = BTreeSet::from([A]);
        let mut rids = Rids::default();
        for announced in [4, 5, 6] {
            assert_eq!(rids.found(5, &pins, rid(&A, announced), false), Some(peer_id(&A)));
        }
        assert_eq!(
            rids.found(5, &pins, rid(&A, 7), false),
            None,
            "two days off is a stranger"
        );
        assert_eq!(
            rids.found(6, &pins, rid(&A, 7), false),
            Some(peer_id(&A)),
            "the day moved on"
        );
        assert!(rids.is_own(5, &A, &rid(&A, 4)) && !rids.is_own(5, &A, &rid(&B, 5)));
    }

    #[test]
    fn a_stranger_is_listed_only_when_it_names_itself() {
        let (mut rids, none) = (Rids::default(), BTreeSet::new());
        let heard = rid(&B, 5);
        assert_eq!(rids.found(5, &none, heard, false), None);
        assert_eq!(rids.found(5, &none, heard, true), Some(heard));
        assert_eq!(
            rids.found(5, &BTreeSet::from([B]), heard, false),
            Some(peer_id(&B)),
            "once paired"
        );
        assert_eq!(rids.lost(5, &none, heard), Some(heard));
    }

    #[test]
    fn yesterdays_goodbye_does_not_remove_a_device_that_announced_today() {
        let pins = BTreeSet::from([A]);
        let mut rids = Rids::default();
        rids.found(5, &pins, rid(&A, 5), false);
        rids.found(6, &pins, rid(&A, 6), false);
        assert_eq!(rids.lost(6, &pins, rid(&A, 5)), None);
        assert_eq!(rids.lost(6, &pins, rid(&A, 6)), Some(peer_id(&A)));
    }
}
