// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's shared state: what every session task reads and writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use overdesk_net::discovery::{Change, Nearby};
use overdesk_net::pairing::{Fingerprint, peer_id};
use overdesk_net::session::Me;
use overdesk_net::sync::Relock;
use overdesk_net::transport::{Closer, NetError};
use overdesk_proto::log;
use overdesk_proto::{Os, PeerId};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::Side;
use super::model::{AppState, DeskPair, Phase};
use super::nearby::{apply_capped, drop_at, nearby_list, paired_list};
use super::persist::{forget_name, forget_os, forget_side, learn_name, learn_os, save_side};
use super::trust::{PairingWindow, PinBook};
use crate::Admit;

/// The longest the notice may grow by joining before a newer one replaces it.
const NOTICE_LIMIT: usize = 400;

/// Adds `text` to `slot`: after what is there unseen (a new notice must not erase one the user
/// has not read yet), unless it is already there or the slot is full. Whether `slot` changed.
fn add_notice(slot: &mut Option<String>, text: String) -> bool {
    let new = match slot.as_deref() {
        Some(old) if old.contains(&text) => return false,
        Some(old) if old.len() < NOTICE_LIMIT => format!("{old} {text}"),
        _ => text,
    };
    *slot = Some(new);
    true
}

/// Runs `learn` (which saves a file, syncing it) on a copy of `map`, so the lock that async paths
/// take is never held across the disk, then puts `id`'s entry back if `learn` changed anything.
fn learn_outside_lock<V: Clone>(
    map: &Mutex<BTreeMap<PeerId, V>>,
    id: PeerId,
    learn: impl FnOnce(&mut BTreeMap<PeerId, V>) -> Result<bool, NetError>,
) -> Result<bool, NetError> {
    let mut copy = map.relock().clone();
    let learned = learn(&mut copy);
    if !matches!(learned, Ok(false))
        && let Some(v) = copy.remove(&id)
    {
        map.relock().insert(id, v);
    }
    learned
}

/// Everything a session task needs from the controller.
pub(super) struct Shared<P> {
    /// The store folder, which also holds [`SIDES_FILE`](super::persist::SIDES_FILE).
    pub(super) dir: PathBuf,
    /// Closes the running session's connection with a deliberate "bye".
    pub(super) closer: Mutex<Option<Closer>>,
    /// Peers that disconnected on purpose; not redialed until they leave and reappear
    /// on the network, or the user connects manually.
    pub(super) left: Mutex<BTreeSet<PeerId>>,
    /// The address each paired peer's last session was dialed at: tried first, since an
    /// announcement on the network is unauthenticated and may be forged.
    pub(super) good: Mutex<BTreeMap<PeerId, std::net::SocketAddrV4>>,
    /// Earliest time an automatic dial to a peer may be retried after a failure.
    pub(super) retry_after: Mutex<BTreeMap<PeerId, Instant>>,
    /// When a peer last skipped its backoff by moving (see [`super::trust::forgive_move`]).
    pub(super) forgiven: Mutex<BTreeMap<PeerId, Instant>>,
    /// Woken when this computer's network addresses changed, to redial at once.
    pub(super) network: Notify,
    /// Publishes [`AppState`] to the UI.
    pub(super) state: watch::Sender<AppState>,
    /// The pinned peers, and the trust generation.
    pub(super) book: PinBook,
    /// The name of each paired device, kept in [`NAMES_FILE`](super::persist::NAMES_FILE) so it survives a restart. Only
    /// the name from an authenticated `Hello` is kept: a name heard on the network is never trusted.
    pub(super) names: Mutex<BTreeMap<PeerId, String>>,
    /// The OS of each paired device as it said over an authenticated `Hello`, kept in
    /// [`OSES_FILE`](super::persist::OSES_FILE), so a device that is away still has one.
    pub(super) oses: Mutex<BTreeMap<PeerId, Os>>,
    /// Held while a peer's name, OS and side are written or forgotten, so a Forget cannot slip
    /// between a learner's trust check and its writes.
    files: Mutex<()>,
    /// When unknown devices may pair, and the answer to the code on screen.
    pub(super) window: PairingWindow,
    /// Which session may write state. Bumped on Disconnect and whenever a session starts,
    /// so a task that outlives its abort cannot overwrite a newer phase.
    pub(super) generation: AtomicU64,
    /// Devices heard on the network, by id.
    pub(super) found: Mutex<BTreeMap<PeerId, Nearby>>,
    /// Who this device is, as sent to peers.
    pub(super) me: Me,
    /// The embedder's hook that vets each peer, if any.
    pub(super) admit: Option<Arc<dyn Admit>>,
    /// Whether the user was already told that a small file could not be saved.
    pub(super) save_warned: AtomicBool,
    /// Whether the user was already told about a VPN since a session last connected.
    pub(super) vpn_warned: AtomicBool,
    /// Whether a VPN is up now (a field so tests decide it).
    pub(super) vpn: fn() -> bool,
    /// The OS adapter that captures and injects input.
    pub(super) platform: P,
}

impl<P> Shared<P> {
    /// The state of a controller that has just started: nothing running, nothing heard, the
    /// pairing window closed, the VPN asked of the network.
    pub(super) fn new(
        dir: PathBuf,
        state: watch::Sender<AppState>,
        book: PinBook,
        (names, oses): (BTreeMap<PeerId, String>, BTreeMap<PeerId, Os>),
        me: Me,
        admit: Option<Arc<dyn Admit>>,
        platform: P,
    ) -> Self {
        Self {
            dir,
            closer: Mutex::default(),
            left: Mutex::default(),
            good: Mutex::default(),
            retry_after: Mutex::default(),
            forgiven: Mutex::default(),
            network: Notify::new(),
            state,
            book,
            names: Mutex::new(names),
            oses: Mutex::new(oses),
            files: Mutex::new(()),
            window: PairingWindow::default(),
            generation: AtomicU64::new(0),
            found: Mutex::default(),
            me,
            admit,
            save_warned: AtomicBool::new(false),
            vpn_warned: AtomicBool::new(false),
            vpn: overdesk_net::discovery::vpn_active,
            platform,
        }
    }

    /// Opens pairing until `until`, or closes it with `None`, and tells the UI.
    pub(super) fn set_pairing(&self, until: Option<tokio::time::Instant>) {
        self.window.set(until);
        self.state.send_if_modified(|s| {
            let changed = s.pairing_open != until.is_some();
            s.pairing_open = until.is_some();
            changed
        });
    }

    /// The pinned peers, re-read only when `pins.txt` changed. An unreadable file counts as
    /// no pins (nobody is trusted) and tells the user once, rather than failing silently.
    pub(super) fn pins(&self) -> BTreeSet<Fingerprint> {
        let (pins, unreadable) = self.book.load();
        if let Some(e) = unreadable {
            log::warn(format_args!("pinned devices unreadable: {e}"));
            self.notify("Couldn't read the list of paired computers, so none can connect.".into());
        }
        pins
    }

    /// Remembers `name` for `id` as heard from the peer itself over its authenticated link,
    /// replacing whatever was known, and keeps it across restarts.
    pub(super) fn learn_name(&self, id: PeerId, name: &str) {
        let learned = learn_outside_lock(&self.names, id, |names| learn_name(&self.dir, names, id, name));
        self.learned(learned);
    }

    /// Remembers `os` for `id` as heard from the peer itself over its authenticated link, and
    /// keeps it across restarts.
    pub(super) fn learn_os(&self, id: PeerId, os: Os) {
        let learned = learn_outside_lock(&self.oses, id, |oses| learn_os(&self.dir, oses, id, os));
        self.learned(learned);
    }

    /// Keeps what an authenticated peer said of itself (and the side its screen is on), unless it
    /// was forgotten meanwhile (its pin is gone): the check and the writes share a lock
    /// with [`forget_files`](Self::forget_files). Blocks on the files.
    pub(super) fn learn_peer(&self, fp: &Fingerprint, id: PeerId, (name, os): (&str, Os), side: Option<Side>) {
        let _files = self.files.relock();
        if !self.book.load().0.contains(fp) {
            return;
        }
        self.learn_name(id, name);
        self.learn_os(id, os);
        if let Some(side) = side {
            self.saved(save_side(&self.dir, &id, side));
        }
    }

    /// Reports the result of learning a name or OS and republishes the lists if it changed
    /// anything. A value that could not be saved is still known for this run.
    fn learned(&self, learned: Result<bool, NetError>) {
        let changed = learned.as_ref().map_or(true, |changed| *changed);
        self.saved(learned.map(drop));
        if changed {
            self.refresh_nearby();
        }
    }

    /// Folds in one change heard on the network and republishes the lists. A paired device that
    /// announces a new address loses its backoff (at most once a minute), so the new address is
    /// tried at once.
    pub(super) fn hear(&self, change: Change) {
        let (Change::Found(Nearby { id, .. }) | Change::Lost(id)) = &change else {
            return;
        };
        let id = *id;
        let pins = self.pins();
        let (moved, changed) = {
            let mut found = self.found.relock();
            let before = found.get(&id).cloned();
            let connected = match &self.state.borrow().phase {
                Phase::Connected { peer, .. } => Some(peer.id),
                _ => None,
            };
            let moved = apply_capped(&mut found, change, &pins, connected);
            (moved, found.get(&id) != before.as_ref())
        };
        // Only a paired device earns a forgiven entry; a stranger's changing address must not.
        if let Some(id) = moved.filter(|id| pins.iter().any(|fp| peer_id(fp) == *id)) {
            super::trust::forgive_move(
                &mut self.retry_after.relock(),
                &mut self.forgiven.relock(),
                id,
                Instant::now(),
            );
        }
        // A re-announcement of what is already known changes nothing, so the lists are not rebuilt.
        if changed {
            self.refresh_nearby();
        }
    }

    /// Forgets that `id` was heard at `at`, where a dial found someone else: its announcement
    /// there was forged or stale. The device's own next announcement lists it again.
    pub(super) fn drop_found(&self, id: PeerId, at: std::net::SocketAddr) {
        let dropped = drop_at(&mut self.found.relock(), id, at);
        if dropped {
            self.refresh_nearby();
        }
    }

    /// Reports a failed save of a small file (a name, a side) to the log, and to the user once per
    /// run: what is lost is only remembered across a restart.
    pub(super) fn saved(&self, result: Result<(), NetError>) {
        if let Err(e) = result {
            log::warn(format_args!("could not save a setting: {e}"));
            if !self.save_warned.swap(true, Ordering::SeqCst) {
                self.notify(
                    "Couldn't save a setting. Overdesk keeps working, but may forget it after a restart.".into(),
                );
            }
        }
    }

    /// Shows `text` to the user until dismissed.
    pub(super) fn notify(&self, text: String) {
        self.state.send_if_modified(|s| add_notice(&mut s.notice, text));
    }

    /// Recomputes the published `nearby` list from what was heard and what is pinned.
    pub(super) fn refresh_nearby(&self) {
        let pins = self.pins();
        let list = nearby_list(&self.found.relock(), &pins);
        let paired = { paired_list(&pins, &list, &self.names.relock(), &self.oses.relock()) };
        self.state.send_if_modified(|s| {
            let changed = s.nearby != list || s.paired != paired;
            (s.nearby, s.paired) = (list, paired);
            changed
        });
    }

    /// Publishes a new phase and Desk, unless `generation` is stale.
    pub(super) fn set(&self, generation: u64, phase: Phase, desk: Option<DeskPair>) {
        self.set_noticing(generation, phase, desk, None);
    }

    /// [`Shared::set`] and, in the same update, a notice (shown even if `generation` is stale, like
    /// [`Shared::notify`]), so the UI never sees the phase without its reason.
    pub(super) fn set_noticing(&self, generation: u64, phase: Phase, desk: Option<DeskPair>, notice: Option<String>) {
        self.state.send_if_modified(|s| {
            let mut changed = notice.is_some_and(|text| add_notice(&mut s.notice, text));
            // Checked under the state lock, so it is atomic with `begin`.
            if self.generation.load(Ordering::SeqCst) == generation {
                changed |= s.phase != phase || s.desk != desk;
                (s.phase, s.desk) = (phase, desk);
            }
            changed
        });
    }

    /// Invalidates every running session, publishes `phase` with no Desk, and
    /// returns the new generation for the session (if any) that follows.
    pub(super) fn begin(&self, phase: Phase) -> u64 {
        let mut generation = 0;
        self.state.send_if_modified(|s| {
            generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let changed = s.phase != phase || s.desk.is_some();
            (s.phase, s.desk) = (phase, None);
            changed
        });
        generation
    }
}

impl<P: Send + Sync + 'static> Shared<P> {
    /// Unpairs `peer`: deletes its pin, name, OS and side, and makes every session that is still setting
    /// up with it stale, so it cannot finish connecting with the old trust.
    pub(super) async fn unpair(self: &Arc<Self>, peer: PeerId) {
        self.book.revoke();
        let this = self.clone();
        // The pin file is rewritten and synced, and three more files: not on an async worker.
        if let Err(e) = tokio::task::spawn_blocking(move || this.forget_files(peer)).await {
            log::warn(format_args!("could not forget a computer: {e}"));
        }
    }

    /// The blocking half of [`unpair`](Self::unpair): the files, then the lists.
    fn forget_files(&self, peer: PeerId) {
        let _files = self.files.relock();
        self.book.unpin_peer(peer, |e| {
            log::warn(format_args!("could not forget a computer: {e}"));
            self.notify("Couldn't forget that computer. Try again.".into());
        });
        self.saved(forget_name(&self.dir, &mut self.names.relock(), peer));
        self.saved(forget_os(&self.dir, &mut self.oses.relock(), peer));
        self.saved(forget_side(&self.dir, &peer));
        self.refresh_nearby();
    }
}

#[cfg(test)]
mod tests {
    use super::{add_notice, learn_outside_lock};
    use overdesk_proto::PeerId;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[test]
    fn learning_does_not_hold_the_lock_while_saving() {
        let map = Mutex::new(BTreeMap::new());
        let id = PeerId([1; 16]);
        let learned = learn_outside_lock(&map, id, |m| {
            assert!(map.try_lock().is_ok(), "free while the file is written");
            m.insert(id, 7);
            Ok(true)
        });
        assert!(learned.unwrap());
        assert_eq!(map.lock().unwrap()[&id], 7);
        assert!(!learn_outside_lock(&map, id, |_| Ok(false)).unwrap());
    }

    #[test]
    fn a_new_notice_joins_one_not_yet_read_instead_of_replacing_it() {
        let mut slot = None;
        assert!(add_notice(&mut slot, "One.".into()));
        assert!(add_notice(&mut slot, "Two.".into()));
        assert_eq!(slot.as_deref(), Some("One. Two."));
        assert!(!add_notice(&mut slot, "Two.".into()), "already shown");
        let long = "x".repeat(super::NOTICE_LIMIT);
        slot = Some(long);
        assert!(add_notice(&mut slot, "Late.".into()));
        assert_eq!(slot.as_deref(), Some("Late."), "a full slot is replaced, not grown");
    }
}
