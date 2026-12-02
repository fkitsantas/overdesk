// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's shared state: what every session task reads and writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_net::discovery::rid::Rids;
use overdesk_net::discovery::{Change, Nearby};
use overdesk_net::pairing::{Fingerprint, peer_id};
use overdesk_net::session::Me;
use overdesk_net::store::PinMap;
use overdesk_net::sync::Relock;
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::{Closer, NetError};
use overdesk_proto::log;
use overdesk_proto::{Os, PeerId};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::Side;
use super::model::{AppState, DeskPair, Phase};
use super::nearby::{apply_capped, drop_at, nearby_list, paired_list, recognise};
use super::persist::{Known, write_peers};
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

/// The wait after the `strikes`-th failed automatic dial in a row to one peer: 5, 10, 20, 40, then
/// 60 s, and never less than `floor`.
pub(super) fn backoff(strikes: u32, floor: Duration) -> Duration {
    (super::RETRY_AFTER * 2u32.saturating_pow(strikes.saturating_sub(1)))
        .min(super::RETRY_AFTER_UNEXPECTED)
        .max(floor)
}

/// The pinned peers of `book`, re-read only when `pins.txt` changed. An unreadable file counts as
/// no pins (nobody is trusted) and `tell` is handed what to tell the user, once, rather than failing silently.
#[doc(hidden)]
pub fn pins_or_warn(book: &PinBook, tell: impl FnOnce(String)) -> Arc<BTreeSet<Fingerprint>> {
    let pins = book.load();
    warn_if_unreadable(book, tell);
    pins
}

/// Hands `tell` what to tell the user when `book` found `pins.txt` unreadable, once.
fn warn_if_unreadable(book: &PinBook, tell: impl FnOnce(String)) {
    if let Some(e) = book.take_warning() {
        log::warn(format_args!("pinned devices unreadable: {e}"));
        tell("Couldn't read the list of paired computers, so none can connect.".into());
    }
}

/// Everything a session task needs from the controller.
pub(super) struct Shared<P> {
    /// The store folder, which also holds [`PEERS_FILE`](super::persist::PEERS_FILE).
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
    /// How many automatic dials to a peer failed in a row, which sets how long [`backoff`] waits.
    pub(super) strikes: Mutex<BTreeMap<PeerId, u32>>,
    /// Woken when a backoff was set without the phase changing, so the loop sleeps until it ends.
    pub(super) backoff_set: Notify,
    /// When a peer last skipped its backoff by moving (see [`super::trust::forgive_move`]).
    pub(super) forgiven: Mutex<BTreeMap<PeerId, Instant>>,
    /// Woken when this computer's network addresses changed, to redial at once.
    pub(super) network: Notify,
    /// Publishes [`AppState`] to the UI.
    pub(super) state: watch::Sender<AppState>,
    /// The pinned peers, and the trust generation.
    pub(super) book: PinBook,
    /// What is known of each paired device, kept in [`PEERS_FILE`](super::persist::PEERS_FILE) so it
    /// survives a restart. Only a name and OS from an authenticated `Hello` are kept: what is heard on
    /// the network is never trusted.
    pub(super) peers: Mutex<BTreeMap<PeerId, Known>>,
    /// Whether the peers file existed but could not be read at start: it is then never written, so
    /// what is in it is not replaced by what this run learned.
    peers_unreadable: bool,
    /// Peers whose Forget is still writing files: untrusted from the moment the command is read.
    forgetting: Mutex<BTreeSet<PeerId>>,
    /// Held while the peers file is written, so a Forget cannot slip between a learner's trust
    /// check and its write. The only writers of `peers`.
    files: Mutex<()>,
    /// When unknown devices may pair, and the answer to the code on screen.
    pub(super) window: PairingWindow,
    /// Which session may write state. Bumped on Disconnect and whenever a session starts,
    /// so a task that outlives its abort cannot overwrite a newer phase.
    pub(super) generation: AtomicU64,
    /// Maps the rotating ids heard on the network to the paired devices behind them.
    rids: Mutex<Rids>,
    /// Devices heard on the network, by id.
    pub(super) found: Mutex<BTreeMap<PeerId, Nearby>>,
    /// Who this device is, as sent to peers.
    pub(super) me: Me,
    /// The embedder's hook that vets each peer, if any.
    pub(super) admit: Option<Arc<dyn Admit>>,
    /// Set when the user answered "no" to a pairing code, so the pairing that ends because of it
    /// returns to idle instead of showing an error for something the user chose.
    pub(super) declined_here: AtomicBool,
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
        peers: Result<BTreeMap<PeerId, Known>, NetError>,
        me: Me,
        admit: Option<Arc<dyn Admit>>,
        platform: P,
    ) -> Self {
        if let Err(e) = &peers {
            log::warn(format_args!("could not read the saved computers: {e}"));
        }
        let peers_unreadable = peers.is_err();
        let this = Self {
            dir,
            closer: Mutex::default(),
            left: Mutex::default(),
            good: Mutex::default(),
            retry_after: Mutex::default(),
            strikes: Mutex::default(),
            backoff_set: Notify::new(),
            forgiven: Mutex::default(),
            network: Notify::new(),
            state,
            book,
            peers: Mutex::new(peers.unwrap_or_default()),
            peers_unreadable,
            forgetting: Mutex::default(),
            files: Mutex::new(()),
            window: PairingWindow::default(),
            generation: AtomicU64::new(0),
            rids: Mutex::default(),
            found: Mutex::default(),
            me,
            admit,
            declined_here: AtomicBool::new(false),
            save_warned: AtomicBool::new(false),
            vpn_warned: AtomicBool::new(false),
            vpn: overdesk_net::discovery::vpn_active,
            platform,
        };
        if peers_unreadable {
            this.notify(
                "Couldn't read the saved names of your paired computers, so changes to them won't be saved until Overdesk restarts."
                    .into(),
            );
        }
        this
    }

    /// Saves `peers`, unless the file could not be read at start (see `peers_unreadable`).
    fn save_peers(&self, peers: &BTreeMap<PeerId, Known>) -> Result<(), NetError> {
        if self.peers_unreadable {
            return Ok(());
        }
        write_peers(&self.dir, peers)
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

    /// The pinned peers (see [`pins_or_warn`]), except those being forgotten, whose pin may still be
    /// on its way out of the file.
    pub(super) fn pins(&self) -> Arc<BTreeSet<Fingerprint>> {
        self.pins_and_keys().0
    }

    /// [`pins`](Self::pins) and the same pins with their pairing keys, from one read of the file.
    pub(super) fn pins_and_keys(&self) -> (Arc<BTreeSet<Fingerprint>>, Arc<PinMap>) {
        let (pins, keyed) = self.book.read();
        warn_if_unreadable(&self.book, |text| self.notify(text));
        let forgetting = self.forgetting.relock();
        if forgetting.is_empty() {
            return (pins, keyed);
        }
        let keyed: PinMap = keyed
            .iter()
            .filter(|(fp, _)| !forgetting.contains(&peer_id(fp)))
            .map(|(fp, key)| (*fp, *key))
            .collect();
        (Arc::new(keyed.keys().copied().collect()), Arc::new(keyed))
    }

    /// The pinned peer with permanent id `id` and its pairing key (none for a pin from before keys).
    pub(super) fn pin_of(&self, id: PeerId) -> Option<(Fingerprint, Option<overdesk_net::pairing::PairKey>)> {
        let (_, keyed) = self.pins_and_keys();
        keyed
            .iter()
            .find(|(fp, _)| peer_id(fp) == id)
            .map(|(fp, key)| (*fp, *key))
    }

    /// Drops the dial backoff of `id`, or of every peer with `None`: what failed before says
    /// nothing about now.
    pub(super) fn reset_backoff(&self, id: Option<PeerId>) {
        let (mut retry, mut strikes) = (self.retry_after.relock(), self.strikes.relock());
        match id {
            Some(id) => {
                retry.remove(&id);
                strikes.remove(&id);
            }
            None => {
                retry.clear();
                strikes.clear();
            }
        }
    }

    /// Keeps what an authenticated peer said of itself (and the side its screen is on), unless it
    /// was forgotten meanwhile (its pin is gone): the check and the write share a lock
    /// with [`forget_files`](Self::forget_files). Blocks on the file.
    pub(super) fn learn_peer(&self, fp: &Fingerprint, id: PeerId, (name, os): (&str, Os), side: Option<Side>) {
        let _files = self.files.relock();
        if !self.book.contains(fp) {
            return;
        }
        // The lock is only held to copy and to swap, never across the disk.
        let mut peers = self.peers.relock().clone();
        let old = peers.entry(id).or_default().clone();
        let name = sanitize_name(name);
        let known = Known {
            name: if name.is_empty() { old.name.clone() } else { name },
            os: Some(os),
            side: side.or(old.side),
        };
        if known == old {
            return;
        }
        peers.insert(id, known);
        // A value that could not be saved is still known for this run.
        let saved = self.save_peers(&peers);
        *self.peers.relock() = peers;
        self.saved(saved);
        self.refresh_nearby();
    }

    /// Reacts to one change heard on the network, reading the pins once: a change of this
    /// computer's own addresses wakes the redial, anything else is mapped to the real device behind it
    /// (see [`recognise`]) and folded in by [`hear_with`](Self::hear_with), unless it is to be ignored.
    pub(super) fn on_change(&self, change: Change) {
        let (pins, keyed) = self.pins_and_keys();
        let Some(change) = recognise(&mut self.rids.relock(), &keyed, change) else {
            return;
        };
        if change == Change::NetworkChanged {
            log::info(format_args!("network changed; VPN active: {}", (self.vpn)()));
            self.network.notify_one();
            return;
        }
        if let Change::Lost(id) = &change {
            // Gone from the network: a later reappearance is a fresh start. Anyone on the LAN
            // can forge the goodbye, which at worst reconnects a paired device that left.
            self.left.relock().remove(id);
        }
        self.hear_with(&pins, change);
    }

    /// [`hear_with`](Self::hear_with) for the pins as they are now, for tests that feed it a device directly.
    #[cfg(test)]
    pub(super) fn hear(&self, change: Change) {
        self.hear_with(&self.pins(), change);
    }

    /// Folds in one change heard on the network and republishes the lists. A paired device that
    /// announces a new address loses its backoff (at most once a minute), so the new address is
    /// tried at once.
    fn hear_with(&self, pins: &BTreeSet<Fingerprint>, change: Change) {
        let (Change::Found(Nearby { id, .. }) | Change::Lost(id)) = &change else {
            return;
        };
        let id = *id;
        let (moved, changed) = {
            let mut found = self.found.relock();
            let before = found.get(&id).cloned();
            let connected = match &self.state.borrow().phase {
                Phase::Connected { peer, .. } => Some(peer.id),
                _ => None,
            };
            // Back after being gone (or never seen) counts as a move: whatever failed before is old news.
            let back = before.is_none() && matches!(change, Change::Found(_));
            let moved = apply_capped(&mut found, change, pins, connected);
            (moved.or(back.then_some(id)), found.get(&id) != before.as_ref())
        };
        // Only a paired device earns a forgiven entry; a stranger's changing address must not.
        if let Some(id) = moved.filter(|id| pins.iter().any(|fp| peer_id(fp) == *id))
            && super::trust::forgive_move(
                &mut self.retry_after.relock(),
                &mut self.forgiven.relock(),
                id,
                Instant::now(),
            )
        {
            self.strikes.relock().remove(&id);
        }
        // A re-announcement of what is already known changes nothing, so the lists are not rebuilt.
        if changed {
            self.refresh_with(pins);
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
        self.refresh_with(&self.pins());
    }

    /// [`refresh_nearby`](Self::refresh_nearby) for `pins` already read.
    fn refresh_with(&self, pins: &BTreeSet<Fingerprint>) {
        let peers = self.peers.relock();
        let name = |id: &PeerId| peers.get(id).map(|k| k.name.as_str()).filter(|n| !n.is_empty());
        let list = nearby_list(&self.found.relock(), pins, name);
        let paired = paired_list(pins, &list, name, |id| peers.get(id).and_then(|k| k.os));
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
        self.book.revoke(peer);
        if let Err(e) = self.forget_blocking(peer).await {
            log::warn(format_args!("could not forget a computer: {e}"));
        }
    }

    /// Unpairs `peer` for the user without making the caller wait: it is untrusted at once (in
    /// memory), and its pin and saved details follow on the blocking pool. The caller revokes first.
    pub(super) fn unpair_later(self: &Arc<Self>, peer: PeerId) {
        self.forgetting.relock().insert(peer);
        drop(self.forget_blocking(peer));
    }

    /// Runs [`forget_files`](Self::forget_files) on the blocking pool: the pin file and the peers
    /// file are rewritten and synced, which must not stall an async worker.
    fn forget_blocking(self: &Arc<Self>, peer: PeerId) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.forget_files(peer))
    }

    /// The blocking half of [`unpair`](Self::unpair): the pin, the peers file, then the lists.
    fn forget_files(&self, peer: PeerId) {
        let _files = self.files.relock();
        self.book.unpin_peer(peer, |e| {
            log::warn(format_args!("could not forget a computer: {e}"));
            self.notify("Couldn't forget that computer. Try again.".into());
        });
        let mut peers = self.peers.relock().clone();
        if peers.remove(&peer).is_some() {
            // Forgotten in memory even if the file could not be written.
            let saved = self.save_peers(&peers);
            *self.peers.relock() = peers;
            self.saved(saved);
        }
        self.forgetting.relock().remove(&peer);
        self.refresh_nearby();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_peers_file_is_not_written_over_and_the_user_is_told_once() {
        let dir = std::env::temp_dir().join(format!("overdesk-shared-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(overdesk_net::store::Store::open(&dir).unwrap());
        let (fp, id) = ([4u8; 32], PeerId([4; 16]));
        store.pin(fp).unwrap();
        let junk = vec![b'x'; 70 * 1024]; // over the cap: unreadable, though it is there
        std::fs::write(dir.join(super::super::persist::PEERS_FILE), &junk).unwrap();
        let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
        let me = Me {
            name: "me".into(),
            os: Os::Linux,
            width: 1,
            height: 1,
            features: 0,
        };
        let loaded = super::super::persist::load_peers(&dir);
        let shared = Shared::new(
            dir.clone(),
            state,
            PinBook::new(dir.clone(), store),
            loaded,
            me,
            None,
            (),
        );
        assert!(
            rx.borrow()
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Couldn't read the saved names"))
        );
        shared.learn_peer(&fp, id, ("Desk", Os::Linux), None);
        assert_eq!(shared.peers.relock()[&id].name, "Desk", "still known for this run");
        assert_eq!(
            std::fs::read(dir.join(super::super::persist::PEERS_FILE)).unwrap(),
            junk,
            "but the file was left as it was"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failing_peer_is_left_alone_longer_each_time_up_to_a_minute() {
        let secs = |n, floor| backoff(n, Duration::from_secs(floor)).as_secs();
        assert_eq!([1, 2, 3, 4, 5, 6, 99].map(|n| secs(n, 0)), [5, 10, 20, 40, 60, 60, 60]);
        assert_eq!(secs(1, 60), 60, "a wrong device is left alone for a minute at once");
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
