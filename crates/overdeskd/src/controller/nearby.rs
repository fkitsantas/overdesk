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
mod tests;
