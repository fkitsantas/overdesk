// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's shared state: what every session task reads and writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_core::arrange::{Block, Placement};
use overdesk_net::discovery::rid::Rids;
use overdesk_net::discovery::{Change, Nearby};
use overdesk_net::pairing::{Fingerprint, peer_id};
use overdesk_net::session::Me;
use overdesk_net::store::PinMap;
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::{Closer, NetError};
use overdesk_proto::log;
use overdesk_proto::sync::Relock;
use overdesk_proto::{Desk, Os, PeerId, Rect};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::model::{AppState, BlockView, DeskView, NearbyDevice, Phase};
use super::nearby::{apply_capped, nearby_list, paired_list};
use super::persist::{Known, write_peers};
use super::trust::{PairingWindow, PinBook};
use super::{READ_TIMEOUT, Side, blocking_within};
use crate::platform::DynPlatform;
use crate::session::Seen;
use crate::task::AbortOnDrop;
use crate::{Admit, Arrangement};

/// How long a changed placement may wait to be written, so the changes of one drag, or of a peer
/// rearranging in a loop, share one synced rewrite of the peers file.
const PLACE_WRITE_EVERY: Duration = Duration::from_secs(1);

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
    overdesk_proto::doubled(
        super::RETRY_AFTER,
        strikes.saturating_sub(1),
        super::RETRY_AFTER_UNEXPECTED,
    )
    .max(floor)
}

#[doc(hidden)] // Extension API used by Overdesk Pro.
pub use overdesk_proto::STABLE_LINK;

/// What a session with `id` that ended with `ended` after `lived` does to the peer's failures in a row
/// (`strikes`). A long one, or one the peer ended on purpose, wipes them and returns `None`; a link lost
/// sooner, or ended over the screen layout, counts as one more and returns the new count, which the caller
/// turns into a wait: a peer that sends a layout that cannot be taken up is not redialed at once, over and
/// over. Shared with the Pro controller, so both reconnect by the same rule.
#[doc(hidden)] // Extension API used by Overdesk Pro.
pub fn strike_after(
    strikes: &mut BTreeMap<PeerId, u32>,
    id: PeerId,
    ended: crate::Ended,
    lived: Duration,
) -> Option<u32> {
    if !matches!(ended, crate::Ended::Lost | crate::Ended::Display) || lived >= STABLE_LINK {
        strikes.remove(&id);
        return None;
    }
    let n = strikes.entry(id).or_insert(0);
    *n = n.saturating_add(1);
    Some(*n)
}

/// What the user is told, once, when a small file (a name, a side) cannot be saved.
#[doc(hidden)] // Extension API used by Overdesk Pro.
pub const SETTING_NOT_SAVED: &str =
    "Couldn't save a setting. Overdesk keeps working, but may forget it after a restart.";

/// Opens `window` until `until`, or closes it with `None`, and tells the UI through `state`. Shared
/// with the Pro controller, which keeps its own state around the same window.
#[doc(hidden)]
pub fn set_pairing(window: &PairingWindow, state: &watch::Sender<AppState>, until: Option<Instant>) {
    window.set(until);
    state.send_if_modified(|s| {
        let changed = s.pairing_open != until.is_some();
        s.pairing_open = until.is_some();
        changed
    });
}

/// Runs `close` at `deadline`, the end of a pairing window that [`set_pairing`] opened. `close` must
/// first check that the window is still the one that closes then (`PairingWindow::closes_at`): a
/// later one has its own timer. Dropping the returned guard cancels the timer, so keep one at a time.
#[doc(hidden)]
pub fn pairing_timer(deadline: Instant, close: impl FnOnce() + Send + 'static) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        tokio::time::sleep_until(deadline).await;
        close();
    }))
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
pub(super) struct Shared {
    /// The store folder, which also holds [`PEERS_FILE`](super::persist::PEERS_FILE).
    pub(super) dir: PathBuf,
    /// Closes the running session's connection with a deliberate "bye".
    pub(super) closer: Mutex<Option<Closer>>,
    /// Peers that disconnected on purpose; not redialed until they leave and reappear
    /// on the network, or the user connects manually.
    pub(super) left: Mutex<BTreeSet<PeerId>>,
    /// The address each paired peer's last session was dialed at: tried first, since an
    /// announcement on the network is unauthenticated and may be forged, and the only one for a peer
    /// that is not announced (a typed address on another network). Saved with the peer, and read back at
    /// start, so a restart does not leave only the announced ones to try. A peer that left or was
    /// disconnected has none, so it is not redialed until a restart reads its saved one back.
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
    /// Peers whose goodbye was heard, and ignored, during their own session, with no announcement since.
    /// Discovery says it once, so it is kept until [`drop_gone`](Self::drop_gone) acts on it.
    gone: Mutex<BTreeSet<PeerId>>,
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
    pub(super) platform: DynPlatform,
    /// Held while a platform reading (display, device name) runs on the blocking pool, so a reading that
    /// hangs is never joined by another: see [`blocking_within`](super::blocking_within).
    pub(super) reading: Arc<tokio::sync::Mutex<()>>,
    /// This device's id.
    id: PeerId,
    /// This device's monitors, box-relative, as last read; empty until read (then the whole screen).
    mine: Mutex<Vec<Rect>>,
    /// The newest placement decided for each peer, by a session or by the user. It may not be on
    /// disk yet: a write takes the value from here when it runs, so saves that finish out of order
    /// cannot bring an older one back.
    placed: Mutex<BTreeMap<PeerId, Placement>>,
    /// Whether a timer is waiting to write `placed` (see [`Shared::place`]).
    flush_armed: AtomicBool,
    /// Peers moved while offline whose place no session has agreed yet: offered as an edit once the
    /// next session starts, so the dialer's first Desk cannot undo it. Not kept across a restart.
    pub(super) moved: Mutex<BTreeMap<PeerId, Placement>>,
    /// The computer the idle desk shows, if the user picked one.
    shown: Mutex<Option<PeerId>>,
    /// Where the running session takes the user's arrangements, and with whom it is.
    pub(super) edits: Mutex<Option<(PeerId, UnboundedSender<Placement>)>>,
}

impl Shared {
    /// The state of a controller that has just started: nothing running, nothing heard, the
    /// pairing window closed, the VPN asked of the network.
    pub(super) fn new(
        dir: PathBuf,
        state: watch::Sender<AppState>,
        book: PinBook,
        peers: Result<BTreeMap<PeerId, Known>, NetError>,
        (me, id): (Me, PeerId),
        admit: Option<Arc<dyn Admit>>,
        platform: DynPlatform,
    ) -> Self {
        if let Err(e) = &peers {
            log::warn(format_args!("could not read the saved computers: {e}"));
        }
        let peers_unreadable = peers.is_err();
        let good = peers
            .iter()
            .flatten()
            .filter_map(|(id, k)| Some((*id, k.address?)))
            .collect();
        let this = Self {
            dir,
            closer: Mutex::default(),
            left: Mutex::default(),
            good: Mutex::new(good),
            retry_after: Mutex::default(),
            strikes: Mutex::default(),
            backoff_set: Notify::new(),
            forgiven: Mutex::default(),
            network: Notify::new(),
            state,
            book,
            peers: Mutex::new(peers.unwrap_or_default()),
            peers_unreadable,
            files: Mutex::new(()),
            window: PairingWindow::default(),
            generation: AtomicU64::new(0),
            rids: Mutex::default(),
            found: Mutex::default(),
            gone: Mutex::default(),
            me,
            admit,
            save_warned: AtomicBool::new(false),
            vpn_warned: AtomicBool::new(false),
            vpn: overdesk_net::discovery::vpn_active,
            platform,
            reading: Arc::default(),
            id,
            mine: Mutex::default(),
            placed: Mutex::default(),
            flush_armed: AtomicBool::new(false),
            moved: Mutex::default(),
            shown: Mutex::default(),
            edits: Mutex::default(),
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
    pub(super) fn set_pairing(&self, until: Option<Instant>) {
        set_pairing(&self.window, &self.state, until);
    }

    /// The pinned peers (see [`pins_or_warn`]), except those being forgotten, whose pin may still be
    /// on its way out of the file.
    pub(super) fn pins(&self) -> Arc<BTreeSet<Fingerprint>> {
        self.pins_and_keys().0
    }

    /// [`pins`](Self::pins) and the same pins with their pairing keys, from one read of the file.
    pub(super) fn pins_and_keys(&self) -> (Arc<BTreeSet<Fingerprint>>, Arc<PinMap>) {
        let read = self.book.read();
        warn_if_unreadable(&self.book, |text| self.notify(text));
        read
    }

    /// The pinned peer with permanent id `id` and its pairing key (none for a pin from before keys).
    pub(super) fn pin_of(&self, id: PeerId) -> Option<(Fingerprint, Option<overdesk_net::pairing::PairKey>)> {
        overdesk_net::pairing::pin_of(&self.pins_and_keys().1, id)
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

    /// A session with `id` has ended with `ended` after `lived`. A long one, or one the peer ended on purpose,
    /// wipes the peer's failures; a link lost sooner, or ended over the screen layout, counts as a failed dial and
    /// the automatic one waits.
    pub(super) fn session_ended(&self, id: PeerId, ended: crate::Ended, lived: Duration) {
        let Some(strikes) = strike_after(&mut self.strikes.relock(), id, ended, lived) else {
            return;
        };
        let until = Instant::now() + backoff(strikes, super::RETRY_AFTER);
        self.retry_after.relock().insert(id, until);
        self.backoff_set.notify_one();
    }

    /// Leaves `id` alone from now on: it is not redialed, announced or not.
    pub(super) fn leave(&self, id: PeerId) {
        self.left.relock().insert(id);
        self.good.relock().remove(&id);
    }

    /// The paired devices that have an address that worked (see `good`), as [`pick`](super::pick) takes
    /// them: only the id and the address are real. The caller drops the ones it already sees nearby. The
    /// pins file is read here, so call it while holding no lock and no state borrow.
    pub(super) fn unannounced(&self) -> Vec<NearbyDevice> {
        if self.good.relock().is_empty() {
            return Vec::new(); // the common case reads no pins
        }
        // The pins say who is paired, at once after a Forget. Not `pins()`, which may publish a notice.
        let pins = self.book.read().0;
        let good = self.good.relock();
        pins.iter()
            .map(peer_id)
            .filter_map(|id| {
                Some(NearbyDevice {
                    name: String::new(),
                    os: self.me.os,
                    address: *good.get(&id)?,
                    id,
                    paired: true,
                })
            })
            .collect()
    }

    /// [`learn_peer`](Self::learn_peer) for the session `generation`, unless that session is over by the time
    /// this runs (the blocking pool may get to it late): a stale session writes nothing back.
    pub(super) fn learn_peer_of(
        &self,
        generation: u64,
        fp: &Fingerprint,
        id: PeerId,
        peer: (&str, Os),
        monitors: Vec<Rect>,
    ) {
        if self.generation.load(Ordering::SeqCst) == generation {
            self.learn_peer(fp, id, peer, monitors);
        }
    }

    /// [`learn_peer_of`](Self::learn_peer_of) whatever the session: keeps what an authenticated peer said of
    /// itself, its monitors, where it sits (the newest in
    /// `placed`) and the address it was reached at (in `good`), and ranks it the most recent, unless
    /// it was forgotten meanwhile (its pin is gone): the check and the write share a lock with [`forget_files`](Self::forget_files). Blocks on the file.
    pub(super) fn learn_peer(&self, fp: &Fingerprint, id: PeerId, (name, os): (&str, Os), monitors: Vec<Rect>) {
        let _files = self.files.relock();
        if !self.book.contains(fp) {
            return;
        }
        // The lock is only held to copy and to swap, never across the disk.
        let mut peers = self.peers.relock().clone();
        let old = peers.entry(id).or_default().clone();
        let name = sanitize_name(name);
        let top = peers.values().map(|k| k.last).max().unwrap_or(0);
        let mut known = old.clone();
        if !name.is_empty() {
            known.name = name;
        }
        known.os = Some(os);
        known.placement = self.placed.relock().get(&id).copied().or(old.placement);
        if !monitors.is_empty() {
            known.monitors = monitors;
        }
        // Set before the session was served, when our own dial started it.
        known.address = self.good.relock().get(&id).copied().or(old.address);
        known.last = if old.last == top && top > 0 {
            top
        } else {
            top.saturating_add(1)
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

    /// Decides that `peer` sits at `placement`, in memory at once; [`flush_placements`](Self::flush_placements) writes it.
    pub(super) fn want(&self, peer: PeerId, placement: Placement) {
        self.placed.relock().insert(peer, placement);
    }

    /// Writes every placement that is not in the file yet, to the lines that exist (a computer that
    /// was forgotten has none, and is not brought back), in one write. Blocks on the file.
    pub(super) fn flush_placements(&self) {
        let _files = self.files.relock();
        let mut peers = self.peers.relock().clone();
        let mut dirty = false;
        for (id, placed) in self.placed.relock().iter() {
            if let Some(known) = peers.get_mut(id).filter(|k| k.placement != Some(*placed)) {
                known.placement = Some(*placed);
                dirty = true;
            }
        }
        if !dirty {
            return;
        }
        let saved = self.save_peers(&peers);
        *self.peers.relock() = peers;
        self.saved(saved);
        self.refresh_nearby();
    }

    /// [`want`](Self::want), and the write follows within [`PLACE_WRITE_EVERY`]: the first change arms
    /// one timer and the rest join its write, so a peer that rearranges ten times a second costs one
    /// synced rewrite of the file a second, not ten.
    pub(super) fn place(self: &Arc<Self>, peer: PeerId, placement: Placement) {
        self.want(peer, placement);
        if !self.flush_armed.swap(true, Ordering::SeqCst) {
            let this = self.clone();
            drop(tokio::spawn(async move {
                tokio::time::sleep(PLACE_WRITE_EVERY).await;
                this.flush_armed.store(false, Ordering::SeqCst);
                this.flush_now().await;
            }));
        }
    }

    /// [`flush_placements`](Self::flush_placements) on the blocking pool, and says if that panicked
    /// (a placement would then stay unsaved without a word).
    pub(super) async fn flush_now(self: Arc<Self>) {
        self.flush_with(Self::flush_placements).await;
    }

    /// [`flush_now`](Self::flush_now) with the write passed in, so a test can make it panic.
    async fn flush_with(self: Arc<Self>, flush: fn(&Self)) {
        if let Err(e) = tokio::task::spawn_blocking(move || flush(&self)).await {
            log::warn(format_args!("could not save where computers sit: {e}"));
        }
    }

    /// The user's arrangement of `peer`: sent to the running session with it, else (the computer is
    /// not connected) saved and shown, and offered when it next connects.
    pub(super) fn arrange(self: &Arc<Self>, peer: PeerId, placement: Placement) {
        if let Some((with, edits)) = &*self.edits.relock()
            && *with == peer
            && edits.send(placement).is_ok()
        {
            return;
        }
        let Some(mine) = self.my_block() else { return };
        // The pins say who is paired: a saved line can outlive its pin.
        let paired = self.book.read().0.iter().any(|fp| peer_id(fp) == peer);
        let theirs = self
            .peers
            .relock()
            .get(&peer)
            .filter(|_| paired)
            .and_then(|k| Block::new(k.monitors.clone()).ok());
        // The canonical form, as a session would keep it.
        let canonical = theirs.and_then(|t| {
            let at = placement.origin(&mine, &t).ok()?;
            Placement::of(&mine, &t, at)
        });
        let Some(canonical) = canonical else {
            log::info(format_args!("ignored an arrangement of {}", log::short_id(&peer)));
            return;
        };
        self.moved.relock().insert(peer, canonical);
        self.place(peer, canonical);
        self.refresh_nearby();
    }

    /// Picks the computer the idle desk shows (`None`: the most recent).
    pub(super) fn show(&self, peer: Option<PeerId>) {
        *self.shown.relock() = peer;
        self.refresh_nearby();
    }

    /// Records this computer's monitors as read now, for the desk drawn while idle. A reading with none (a display
    /// server that did not answer) keeps the last.
    pub(super) fn set_mine(&self, monitors: Vec<Rect>) {
        if !monitors.is_empty() && std::mem::replace(&mut *self.mine.relock(), monitors.clone()) != monitors {
            self.refresh_nearby();
        }
    }

    /// Reads this computer's monitors for the idle desk, in the background.
    pub(super) fn read_mine(self: &Arc<Self>) {
        let this = self.clone();
        drop(tokio::spawn(async move {
            let platform = this.platform.clone();
            let read = move || crate::Layout::read_now(&*platform);
            // Under the reading guard: this is asked again and again, and a hung display server must not
            // take one more thread each time.
            let layout = blocking_within(&this.reading, READ_TIMEOUT, read, crate::Layout::default()).await;
            this.set_mine(layout.monitors);
        }));
    }

    /// This computer's monitors as a block: as read, else its whole screen.
    fn my_block(&self) -> Option<Block> {
        let list = self.mine.relock().clone();
        let list = if list.is_empty() {
            vec![Rect::whole(self.me.width, self.me.height)]
        } else {
            list
        };
        Block::new(list).ok()
    }

    /// What the dialer authors the Desk from for `peer`: the newest placement decided, else what is saved.
    pub(super) fn arrangement(&self, peer: PeerId) -> Arrangement {
        if let Some(p) = self.placed.relock().get(&peer) {
            return Arrangement::Saved(*p);
        }
        self.peers
            .relock()
            .get(&peer)
            .map_or(Arrangement::Side(Side::Right), Known::arrangement)
    }

    /// The desk drawn while no session runs: this computer and the one that [`DeskView::other`] says,
    /// at its saved place read against the monitors as they are now. `peers` is the locked peers map and
    /// `paired` who is pinned, read before locking it (reading the pins may touch the disk).
    fn idle_desk(&self, peers: &BTreeMap<PeerId, Known>, paired: &BTreeSet<PeerId>) -> Option<DeskView> {
        let mine = self.my_block()?;
        let me = BlockView::new(
            (self.id, self.me.name.clone(), Some(self.me.os)),
            &mine,
            (0, 0),
            true,
            None,
        );
        let usable = |id: &PeerId| paired.contains(id) && peers.get(id).is_some_and(|k| !k.monitors.is_empty());
        let shown = (*self.shown.relock()).filter(usable);
        let id = shown.or_else(|| {
            peers
                .iter()
                .filter(|(id, _)| usable(id))
                .max_by_key(|(_, k)| k.last)
                .map(|(id, _)| *id)
        });
        let other = id.and_then(|id| {
            let known = peers.get(&id)?;
            let theirs = Block::new(known.monitors.clone()).ok()?;
            let arrangement = match self.placed.relock().get(&id) {
                Some(p) => Arrangement::Saved(*p),
                None => known.arrangement(),
            };
            let placement = arrangement.resolve(&mine, &theirs);
            let at = placement.origin(&mine, &theirs).ok()?;
            let name = if known.name.is_empty() {
                "A paired computer".to_owned()
            } else {
                known.name.clone()
            };
            Some(BlockView::new(
                (id, name, known.os),
                &theirs,
                at,
                false,
                Some(placement),
            ))
        });
        Some(DeskView { me, other })
    }

    /// The desk of a running session with `peer`, which is `desk` read from this computer's side.
    pub(super) fn live_desk(&self, desk: &Desk, me: (PeerId, &str), peer: (PeerId, &str, Os)) -> Option<DeskView> {
        let seen = Seen::of(desk, me.0, peer.0)?;
        let me = BlockView::new(
            (me.0, me.1.to_owned(), Some(self.me.os)),
            &seen.mine,
            (0, 0),
            true,
            None,
        );
        let other = BlockView::new(
            (peer.0, peer.1.to_owned(), Some(peer.2)),
            &seen.theirs,
            seen.at,
            true,
            seen.placement(),
        );
        Some(DeskView { me, other: Some(other) })
    }

    /// A Desk of the running session `generation` with `peer` took the place of the one in force
    /// (the user's arrangement or the peer's): shows it, and saves where the peer now sits.
    pub(super) fn desk_changed(
        self: &Arc<Self>,
        generation: u64,
        desk: &Desk,
        me: (PeerId, &str),
        peer: (PeerId, &str, Os),
    ) {
        let Some(view) = self.live_desk(desk, me, peer) else {
            return;
        };
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(p) = view.other.as_ref().and_then(|o| o.placement) {
            self.moved.relock().remove(&peer.0);
            self.place(peer.0, p);
        }
        self.state.send_if_modified(|s| {
            let live = matches!(&s.phase, Phase::Connected { peer: p, .. } if p.id == peer.0);
            let changed =
                live && self.generation.load(Ordering::SeqCst) == generation && s.desk.as_ref() != Some(&view);
            if changed {
                s.desk = Some(view);
            }
            changed
        });
    }

    /// Reacts to one change heard on the network, reading the pins once: a change of this
    /// computer's own addresses wakes the redial, anything else is mapped to the real device behind it
    /// (see [`Rids::recognise`]) and folded in by [`hear_with`](Self::hear_with), unless it is to be ignored.
    pub(super) fn on_change(&self, change: Change) {
        let (pins, keyed) = self.pins_and_keys();
        let Some(change) = self
            .rids
            .relock()
            .recognise(&keyed, change, |n| (&mut n.id, !n.name.is_empty()))
        else {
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
            if matches!(change, Change::Lost(_)) && connected == Some(id) {
                self.gone.relock().insert(id);
            } else {
                self.gone.relock().remove(&id);
            }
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

    /// Takes `id` off the list if its goodbye was ignored during its session. For when the peer turned out to
    /// be gone (it left, or a dial could not reach it), not when the session ends: where only the announcements
    /// are lost, the list is what a dropped link is redialed from. Returns whether that goodbye was heard.
    pub(super) fn drop_gone(&self, id: PeerId) -> bool {
        let gone = self.gone.relock().remove(&id);
        if gone && self.found.relock().remove(&id).is_some() {
            self.refresh_nearby();
        }
        gone
    }

    /// Reports a failed save of a small file (a name, a side) to the log, and to the user once per
    /// run: what is lost is only remembered across a restart.
    pub(super) fn saved(&self, result: Result<(), NetError>) {
        if let Err(e) = result {
            log::warn(format_args!("could not save a setting: {e}"));
            if !self.save_warned.swap(true, Ordering::SeqCst) {
                self.notify(SETTING_NOT_SAVED.into());
            }
        }
    }

    /// Shows `text` to the user until dismissed.
    pub(super) fn notify(&self, text: String) {
        self.state.send_if_modified(|s| add_notice(&mut s.notice, text));
    }

    /// Who is paired, as peer ids: a saved line can outlive its pin. Not `pins()`, which may publish a notice.
    fn paired_ids(&self) -> BTreeSet<PeerId> {
        self.book.read().0.iter().map(peer_id).collect()
    }

    /// Recomputes the published `nearby` list from what was heard and what is pinned.
    pub(super) fn refresh_nearby(&self) {
        self.refresh_with(&self.pins());
    }

    /// [`refresh_nearby`](Self::refresh_nearby) for `pins` already read.
    fn refresh_with(&self, pins: &BTreeSet<Fingerprint>) {
        let paired_ids: BTreeSet<PeerId> = pins.iter().map(peer_id).collect();
        let peers = self.peers.relock();
        let name = |id: &PeerId| peers.get(id).map(|k| k.name.as_str()).filter(|n| !n.is_empty());
        let list = nearby_list(self.found.relock().values(), pins, name);
        let paired = paired_list(pins, &list, name, |id| peers.get(id).and_then(|k| k.os));
        let idle = self.idle_desk(&peers, &paired_ids);
        self.state.send_if_modified(|s| {
            let mut changed = s.nearby != list || s.paired != paired;
            (s.nearby, s.paired) = (list, paired);
            // A running session's desk is the session's own.
            if !matches!(s.phase, Phase::Connected { .. }) && s.desk != idle {
                s.desk = idle;
                changed = true;
            }
            changed
        });
    }

    /// Publishes a new phase and Desk (the idle desk if none is given), unless `generation` is stale.
    pub(super) fn set(&self, generation: u64, phase: Phase, desk: Option<DeskView>) {
        self.set_noticing(generation, phase, desk, None);
    }

    /// [`Shared::set`] and, in the same update, a notice (shown even if `generation` is stale, like
    /// [`Shared::notify`]), so the UI never sees the phase without its reason.
    pub(super) fn set_noticing(&self, generation: u64, phase: Phase, desk: Option<DeskView>, notice: Option<String>) {
        let paired = self.paired_ids();
        // Held across the publish, as in `refresh_with`, so an older idle desk never overwrites a newer one.
        let peers = self.peers.relock();
        let desk = desk.or_else(|| self.idle_desk(&peers, &paired));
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

    /// Invalidates every running session, publishes `phase` with the idle desk, and
    /// returns the new generation for the session (if any) that follows.
    pub(super) fn begin(&self, phase: Phase) -> u64 {
        let mut generation = 0;
        let paired = self.paired_ids();
        let peers = self.peers.relock(); // held across the publish, as in `set_noticing`
        let idle = self.idle_desk(&peers, &paired);
        self.state.send_if_modified(|s| {
            generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let changed = s.phase != phase || s.desk != idle;
            (s.phase, s.desk) = (phase, idle);
            changed
        });
        generation
    }
}

impl Shared {
    /// Unpairs `peer`: deletes its pin, name, OS and side, and makes every session that is still setting
    /// up with it stale, so it cannot finish connecting with the old trust.
    pub(super) async fn unpair(self: &Arc<Self>, peer: PeerId) {
        self.unpair_with(peer, Self::forget_files).await;
    }

    /// [`unpair`](Self::unpair) with the blocking half passed in, so a test can make it panic.
    async fn unpair_with(self: &Arc<Self>, peer: PeerId, forget: fn(&Self, PeerId)) {
        self.book.revoke(peer);
        let this = self.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || forget(&this, peer)).await {
            log::warn(format_args!("could not forget a computer: {e}"));
        }
    }

    /// Unpairs `peer` for the user without making the caller wait: it is untrusted at once (in
    /// memory), and its pin and saved details follow on the blocking pool. The caller revokes first.
    pub(super) fn unpair_later(self: &Arc<Self>, peer: PeerId) {
        drop(self.forget_blocking(peer));
    }

    /// Runs [`forget_files`](Self::forget_files) on the blocking pool: the pin file and the peers
    /// file are rewritten and synced, which must not stall an async worker.
    fn forget_blocking(self: &Arc<Self>, peer: PeerId) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.forget_files(peer))
    }

    /// The blocking half of [`unpair`](Self::unpair): the pin, the peers file, then the lists. A pin
    /// that could not be removed keeps the peer paired, so its name, placement and monitors stay too.
    fn forget_files(&self, peer: PeerId) {
        let _files = self.files.relock();
        let mut failed = false;
        self.book.unpin_peer(peer, |e| {
            failed = true;
            log::warn(format_args!("could not forget a computer: {e}"));
            self.notify("Couldn't forget that computer. Try again.".into());
        });
        if failed {
            return self.refresh_nearby();
        }
        let mut peers = self.peers.relock().clone();
        if peers.remove(&peer).is_some() {
            // Forgotten in memory even if the file could not be written.
            let saved = self.save_peers(&peers);
            *self.peers.relock() = peers;
            self.saved(saved);
        }
        self.placed.relock().remove(&peer);
        self.moved.relock().remove(&peer);
        self.good.relock().remove(&peer);
        let mut shown = self.shown.relock();
        if *shown == Some(peer) {
            *shown = None;
        }
        drop(shown);
        // Heard under an id only its pairing key explains: its goodbye can no longer be matched to this entry.
        self.found.relock().remove(&peer);
        self.gone.relock().remove(&peer);
        self.refresh_nearby();
    }
}

#[cfg(test)]
mod tests;
