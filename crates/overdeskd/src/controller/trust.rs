// SPDX-License-Identifier: AGPL-3.0-only
//! Who this device trusts: the pinned peers ([`PinBook`]), when and how often strangers may pair
//! ([`PairingWindow`]), the check that a dial reached the peer it aimed at ([`check_expected`]) and
//! the pairing prompt itself ([`pair_with_user`]). Shared by the open controller and the Pro one, so
//! the two cannot drift on what makes a peer trusted.
//!
//! Locks here survive a panic elsewhere: the guarded data is plain bookkeeping that is valid after
//! any single update, so a poisoned lock is no reason to take the controller down.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use overdesk_net::discovery::Pairable;
use overdesk_net::pairing::{Fingerprint, PairError, PairKey, peer_id};
use overdesk_net::session::{Paired, SessionError, pair};
use overdesk_net::store::{PinMap, Store};
use overdesk_net::transport::{CloseReason, Link, NetError};
use overdesk_proto::sync::Relock;
use overdesk_proto::{PeerId, log};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::dial::dial_failed;
use super::model::Phase;
use super::sparse_due;

/// Declined pairing codes allowed before each further one delays the next pairing.
const FREE_DECLINES: u32 = 5;

/// How long a decline counts against later pairings; a quiet spell wipes the slate.
const DECLINE_MEMORY: Duration = Duration::from_secs(600);

/// How long inbound pairing is refused after `over` declines past [`FREE_DECLINES`]:
/// 10 s, then 30 s, then a 60 s cap.
fn pairing_backoff(over: u32) -> Duration {
    Duration::from_secs(match over {
        0 => 0,
        1 => 10,
        2 => 30,
        _ => 60,
    })
}

/// Prompts declined (or abandoned) and the time before which no inbound pairing is accepted.
/// Global on purpose: an attacker can change address. A broken exchange that never showed a code
/// is not counted here: it costs the user nothing, and any LAN host could use it to lock them out.
#[derive(Default)]
pub(super) struct Backoff {
    /// Prompts declined since the last successful pairing: past [`FREE_DECLINES`] each delays the
    /// next pairing, so a stranger cannot keep putting codes in front of the user until one is accepted.
    declined: u32,
    /// Inbound pairing is refused until then.
    until: Option<Instant>,
    /// When the last decline was counted; declines older than [`DECLINE_MEMORY`] are forgotten.
    last: Option<Instant>,
}

impl Backoff {
    /// Whether inbound pairing is refused at `now`.
    pub(super) fn blocked(&self, now: Instant) -> bool {
        self.until.is_some_and(|t| now < t)
    }

    /// How long inbound pairing stays refused from `now`, if it is.
    fn left(&self, now: Instant) -> Option<Duration> {
        self.until
            .and_then(|t| t.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    /// Counts a declined prompt and starts the delay it has earned.
    pub(super) fn decline(&mut self, now: Instant) {
        if self.last.is_some_and(|t| now.duration_since(t) > DECLINE_MEMORY) {
            self.declined = 0;
        }
        self.last = Some(now);
        self.declined = self.declined.saturating_add(1);
        let over = self.declined.saturating_sub(FREE_DECLINES);
        self.until = Some(now + pairing_backoff(over));
    }
}

/// What [`PinBook::stamp`] sees of `pins.txt`: modified time, length, mode and owner.
type FileStamp = (SystemTime, u64, u32, u32);

/// The pinned fingerprints read from `pins.txt`, valid while the stamp is unchanged.
#[derive(Default)]
struct PinCache {
    /// The file's stamp (`None` when it did not exist) and the folder's mode and owner, when read.
    stamp: (Option<FileStamp>, u32, u32),
    /// Whether `pins` holds a real reading.
    valid: bool,
    /// The fingerprints read; handed out as a pointer, so a hit costs no copy.
    pins: Arc<BTreeSet<Fingerprint>>,
    /// The same pins with their pairing keys.
    keyed: Arc<PinMap>,
}

/// The pinned peers of one store folder: a cached view of `pins.txt`, pinning and unpinning, and
/// the trust generation that makes a session started before its peer's Forget stale.
pub struct PinBook {
    /// The store folder, where `pins.txt` lives.
    dir: PathBuf,
    /// This device's identity and pinned peers, shared with whoever else reads the same store.
    store: Arc<Store>,
    /// The pins as last read, with the stamp of the file they came from.
    cache: Mutex<PinCache>,
    /// Whether the file is known to be unreadable, so that is reported once per outage.
    failed: AtomicBool,
    /// What to tell the user about an unreadable file, until [`take_warning`](Self::take_warning)
    /// hands it over: any reader may find the file unreadable, but only one tells the user.
    warning: Mutex<Option<String>>,
    /// Told the pairing keys whenever the pins are re-read, once [`announce_to`](Self::announce_to) is called.
    announcer: OnceLock<Pairable>,
    /// Bumped by every [`revoke`](Self::revoke).
    trust: AtomicU64,
    /// Each forgotten peer and the generation its Forget made.
    revoked: Mutex<BTreeMap<PeerId, u64>>,
    /// Peers whose Forget is still on its way to the file: [`revoke`](Self::revoke) adds them and
    /// the unpin removes them. Every reading leaves them out, since their pin may not be gone yet.
    forgetting: Mutex<BTreeSet<PeerId>>,
}

/// Lets a peer back into the readings of its [`PinBook`] when dropped, so a panic or a dropped
/// future in the unpin cannot hide a peer until the next start.
struct Unhide<'a>(&'a PinBook, PeerId);

impl Drop for Unhide<'_> {
    fn drop(&mut self) {
        self.0.forgetting.relock().remove(&self.1);
    }
}

impl PinBook {
    /// The pins of `store`, whose folder is `dir`.
    pub fn new(dir: PathBuf, store: Arc<Store>) -> Self {
        Self {
            dir,
            store,
            cache: Mutex::default(),
            failed: AtomicBool::new(false),
            warning: Mutex::default(),
            announcer: OnceLock::new(),
            trust: AtomicU64::new(0),
            revoked: Mutex::default(),
            forgetting: Mutex::default(),
        }
    }

    /// The pinned peers, re-read only when `pins.txt` changed. An unreadable file counts as no
    /// pins (nobody is trusted until it reads again) and leaves its error for
    /// `take_warning`, once per outage.
    pub fn load(&self) -> Arc<BTreeSet<Fingerprint>> {
        self.read().0
    }

    /// [`load`](Self::load) with the pairing key of each pin, which discovery recognises peers by.
    pub fn load_keyed(&self) -> Arc<PinMap> {
        self.read().1
    }

    /// Hands the pairing keys to `announcer` now and whenever the pins are re-read, so this device
    /// announces itself to exactly the peers it is paired with. Only the first call counts.
    pub(super) fn announce_to(&self, announcer: Pairable) {
        // A later call is refused, and the re-read below is then a harmless no-op.
        let _ = self.announcer.set(announcer);
        self.changed();
    }

    /// The pins and their keys, without the peers being forgotten (see [`revoke`](Self::revoke)):
    /// a Forget cuts trust the moment it is made, not when the file has been rewritten. Both
    /// controllers read through here, so both have it.
    pub(super) fn read(&self) -> (Arc<BTreeSet<Fingerprint>>, Arc<PinMap>) {
        let (pins, keyed) = self.cached();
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

    /// The cached reading, taken again if `pins.txt` changed.
    fn cached(&self) -> (Arc<BTreeSet<Fingerprint>>, Arc<PinMap>) {
        let stamp = self.stamp();
        let mut cache = self.cache.relock();
        if cache.valid && cache.stamp == stamp {
            return (cache.pins.clone(), cache.keyed.clone());
        }
        match self.store.pin_map() {
            Ok(map) => {
                let (pins, keyed) = (Arc::new(map.keys().copied().collect::<BTreeSet<_>>()), Arc::new(map));
                if let Some(announcer) = self.announcer.get() {
                    announcer.keys(keyed.values().flatten().copied());
                }
                *cache = PinCache {
                    stamp,
                    valid: true,
                    pins: pins.clone(),
                    keyed: keyed.clone(),
                };
                self.failed.store(false, Ordering::SeqCst);
                (pins, keyed)
            }
            Err(e) => {
                cache.valid = false;
                if !self.failed.swap(true, Ordering::SeqCst) {
                    *self.warning.relock() = Some(e.to_string());
                }
                (Arc::default(), Arc::default())
            }
        }
    }

    /// The pins were rewritten: the stamp can repeat after an unpin and a pin in one clock tick, so
    /// the cache is never trusted for them, and what is announced follows at once.
    fn changed(&self) {
        self.cache.relock().valid = false;
        self.read();
    }

    /// Whether `fp` is pinned (see [`load`](Self::load)).
    pub fn contains(&self, fp: &Fingerprint) -> bool {
        self.load().contains(fp)
    }

    /// The error text of an unreadable `pins.txt`, if the user has not been given it yet.
    pub(super) fn take_warning(&self) -> Option<String> {
        self.warning.relock().take()
    }

    /// What the cache is valid for: `pins.txt`'s time, length, mode and owner, and the folder's mode
    /// and owner, since a later group-write or a change of owner makes the store refuse its pins.
    fn stamp(&self) -> (Option<FileStamp>, u32, u32) {
        #[cfg(unix)]
        fn who(m: &std::fs::Metadata) -> (u32, u32) {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            (m.permissions().mode(), m.uid())
        }
        #[cfg(not(unix))]
        fn who(_: &std::fs::Metadata) -> (u32, u32) {
            (0, 0)
        }
        let file = std::fs::metadata(self.dir.join("pins.txt"))
            .and_then(|m| {
                let (mode, uid) = who(&m);
                Ok((m.modified()?, m.len(), mode, uid))
            })
            .ok();
        let (mode, uid) = std::fs::metadata(&self.dir).map_or((0, 0), |m| who(&m));
        (file, mode, uid)
    }

    /// Pins `fp` on a blocking thread, since it rewrites the file and syncs it, with the `key` its
    /// pairing produced (`None` leaves a pin discovery does not recognise).
    ///
    /// # Errors
    ///
    /// [`NetError`] if the pins cannot be read or saved, or the blocking thread failed.
    pub(super) async fn pin_blocking(&self, fp: Fingerprint, key: Option<PairKey>) -> Result<(), NetError> {
        self.pin_with(fp, key, |store, fp, key| {
            key.map_or_else(|| store.pin(fp), |k| store.pin_keyed(fp, k))
        })
        .await
    }

    /// [`pin_blocking`](Self::pin_blocking) with the pin itself passed in, so a test can make it panic.
    async fn pin_with(
        &self,
        fp: Fingerprint,
        key: Option<PairKey>,
        pin: fn(&Store, Fingerprint, Option<PairKey>) -> Result<(), NetError>,
    ) -> Result<(), NetError> {
        let store = self.store.clone();
        let pinned = tokio::task::spawn_blocking(move || pin(&store, fp, key))
            .await
            .unwrap_or_else(|e| Err(NetError::Io(e.to_string())));
        self.changed();
        pinned
    }

    /// Unpins `peer`, with its key, reporting a failure to `on_error`. Returns whether the peer was
    /// pinned at all. Reads the file itself, not the cache, so a Forget never acts on a stale view.
    /// Takes the store lock, which a Keychain prompt can hold for minutes: from async code use
    /// [`unpin_blocking`](Self::unpin_blocking).
    pub(super) fn unpin_peer(&self, peer: PeerId, on_error: impl FnOnce(String)) -> bool {
        let _unhide = Unhide(self, peer);
        let (found, error) = unpin_in(&self.store, peer);
        self.changed();
        if let Some(e) = error {
            on_error(e);
        }
        found
    }

    /// `unpin_peer` on a blocking thread: whether the peer was pinned, and the
    /// error text if the file could not be read or rewritten.
    pub async fn unpin_blocking(&self, peer: PeerId) -> (bool, Option<String>) {
        self.unpin_with(peer, unpin_in).await
    }

    /// [`unpin_blocking`](Self::unpin_blocking) with the unpin itself passed in, so a test can make it panic.
    async fn unpin_with(
        &self,
        peer: PeerId,
        unpin: fn(&Store, PeerId) -> (bool, Option<String>),
    ) -> (bool, Option<String>) {
        let _unhide = Unhide(self, peer);
        let store = self.store.clone();
        let done = tokio::task::spawn_blocking(move || unpin(&store, peer))
            .await
            .unwrap_or_else(|e| (false, Some(e.to_string())));
        self.changed();
        done
    }

    /// Makes every session with `peer` that started before now stale: it may not finish connecting
    /// with the trust it began with, and hides the peer from every reading until its unpin ends
    /// (so one that starts later cannot connect either). Sessions with other peers are not
    /// affected. Called by every Forget, which then unpins.
    pub fn revoke(&self, peer: PeerId) {
        self.forgetting.relock().insert(peer);
        let generation = self.trust.fetch_add(1, Ordering::SeqCst) + 1;
        self.revoked.relock().insert(peer, generation);
    }

    /// The trust generation to remember when a session starts, for [`still_trusted`](Self::still_trusted).
    pub fn generation(&self) -> u64 {
        self.trust.load(Ordering::SeqCst)
    }

    /// Whether a session that began at `generation` may still connect to the peer `fp`: that peer
    /// was not forgotten since, and `fp` is still pinned.
    pub fn still_trusted(&self, generation: u64, fp: &Fingerprint) -> bool {
        self.not_revoked(generation, fp) && self.contains(fp)
    }

    /// The memory-only half of [`still_trusted`](Self::still_trusted): no file is touched, so it may run under a
    /// lock. A caller that read [`contains`](Self::contains) first stays safe, as a Forget revokes before it unpins.
    pub fn not_revoked(&self, generation: u64, fp: &Fingerprint) -> bool {
        self.revoked
            .relock()
            .get(&peer_id(fp))
            .is_none_or(|forgotten| *forgotten <= generation)
    }
}

/// Unpins `peer` from `store`, which reads, removes and writes under its own lock: whether it was
/// pinned, and the error text if that failed.
fn unpin_in(store: &Store, peer: PeerId) -> (bool, Option<String>) {
    match store.unpin(peer) {
        Ok(found) => (found, None),
        Err(e) => (false, Some(e.to_string())),
    }
}

/// A dial aimed at one device reached another, or one that is not paired. Its text is the
/// sentence for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnexpectedPeer;

impl std::fmt::Display for UnexpectedPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("That isn't the computer you paired with. If it was reset, forget it here and pair again.")
    }
}

/// Checks that a dial with `expect` set reached a pinned peer with that id. The caller closes the
/// link and never offers to pair, since someone else answered at the announced address.
///
/// # Errors
///
/// [`UnexpectedPeer`] if `peer` is not `expect` or is not in `pins`.
pub fn check_expected(
    expect: Option<PeerId>,
    peer: &Fingerprint,
    pins: &BTreeSet<Fingerprint>,
) -> Result<(), UnexpectedPeer> {
    match expect {
        Some(id) if peer_id(peer) != id || !pins.contains(peer) => Err(UnexpectedPeer),
        _ => Ok(()),
    }
}

/// What the window tells the user when a stranger is turned away because declined codes delay pairing.
fn delay_notice(left: Duration) -> String {
    let n = left.as_secs_f64().ceil() as u64;
    let unit = if n == 1 { "second" } else { "seconds" };
    format!("Someone on your network keeps trying to pair with this computer. Pairing will open again in {n} {unit}.")
}

/// Where the user's answer to the pairing code on screen goes.
type Answer = (u32, oneshot::Sender<bool>);

/// When strangers may pair: the window the user opens, the backoff after failed attempts, the one
/// pairing at a time (one code on screen) and the answer slot of that code's prompt.
#[derive(Default)]
pub struct PairingWindow {
    /// Until when unknown devices dialing in may pair. Closed by default.
    until: Mutex<Option<Instant>>,
    /// Failed inbound pairings, which stall further ones. Survives the window closing.
    backoff: Mutex<Backoff>,
    /// Whether a pairing is in progress.
    busy: AtomicBool,
    /// The current pairing code and where the user's answer to it goes.
    answer: Mutex<Option<Answer>>,
    /// Inbound links let in by [`PairingWindow::admit`], not yet [`PairingWindow::admitted`] and
    /// younger than [`ADMIT_TTL`]; at most [`ADMIT_MAX`].
    admitted: Mutex<Vec<(std::net::SocketAddr, Instant)>>,
    /// Per source (see `key`): exchanges that never got the user a usable code (stalled or dropped
    /// before the code, saw it and never revealed, or hung up while it was shown; the first stall or
    /// drop is free), and when the last one ended. At most [`DANGLE_MAX_IPS`] sources; the one charged longest ago goes first.
    dangling: Mutex<Vec<(std::net::IpAddr, u32, Instant)>>,
    /// Inbound exchanges from all sources together that failed without costing the user a prompt (or in
    /// a way only a probe does), and when the last one did: `dangling` forgets a source once
    /// [`DANGLE_MAX_IPS`] others came after it. From [`PROBE_BUDGET`] on, inbound pairings start late.
    probes: Mutex<Option<(u32, Instant)>>,
    /// Maps an address to the source it is counted under; `None` counts each address by itself.
    key: Option<fn(std::net::IpAddr) -> std::net::IpAddr>,
    /// Set when the user answered "no" to a code, so the pairing that ends because of it is
    /// [`Unpaired::Cancelled`], not a failure to show.
    declined: AtomicBool,
    /// When the user was last told that pairing is delayed.
    noticed: Mutex<Option<Instant>>,
}

/// Failed exchanges (see [`PairingWindow`]'s `dangling`) one source may cause before it is refused.
const FREE_DANGLES: u32 = 3;
/// How long an address stays refused after its last dangling exchange, and how long they count.
const DANGLE_MEMORY: Duration = Duration::from_secs(600);
/// How many addresses are remembered at once.
const DANGLE_MAX_IPS: usize = 64;
/// Probes (see [`PairingWindow`]'s `probes`) from all sources together before pairing slows down.
const PROBE_BUDGET: u32 = 10;
/// How late an inbound pairing then starts, holding the one slot: it limits how fast codes can be
/// tried, locks nobody out and fits inside the dialer's 5 s limit for the exchange.
const PROBE_DELAY: Duration = Duration::from_secs(2);

/// How long a link let in stays recognised.
const ADMIT_TTL: Duration = Duration::from_secs(10);
/// How many of those one address may hold.
const ADMIT_PER_IP: usize = 2;
/// How many links let in are remembered at once; the oldest goes first.
const ADMIT_MAX: usize = 8;

/// The one pairing in progress; dropping it, however the pairing ends (an abort included), lets the next start.
pub struct PairingSlot<'a>(&'a AtomicBool);

impl Drop for PairingSlot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl PairingWindow {
    /// A window that counts failed exchanges per `key(address)` instead of per address, for an
    /// embedder whose sources span many addresses.
    pub fn with_key(key: fn(std::net::IpAddr) -> std::net::IpAddr) -> Self {
        Self {
            key: Some(key),
            ..Self::default()
        }
    }

    /// The source `ip` is counted under.
    fn source(&self, ip: std::net::IpAddr) -> std::net::IpAddr {
        self.key.map_or(ip, |key| key(ip))
    }

    /// [`PairingWindow::allowed`], and if so remembers the link from `at`, so the check made again
    /// once the attempt is on screen (which makes the app close the window) does not turn away a
    /// link that already passed it. See [`PairingWindow::admitted`].
    pub fn admit(&self, at: std::net::SocketAddr) -> bool {
        let ok = self.allowed_from(at.ip());
        if ok {
            let now = Instant::now();
            let mut set = self.admitted.relock();
            set.retain(|(a, t)| *a != at && now.duration_since(*t) < ADMIT_TTL);
            // One host may hold only a few places, or it could push every other one out.
            if set.iter().filter(|(a, _)| a.ip() == at.ip()).count() >= ADMIT_PER_IP
                && let Some(i) = set.iter().position(|(a, _)| a.ip() == at.ip())
            {
                set.remove(i);
            }
            if set.len() >= ADMIT_MAX {
                set.remove(0);
            }
            set.push((at, now));
        }
        ok
    }

    /// Whether the link from `at` passed [`PairingWindow::admit`]; true once per admission.
    pub fn admitted(&self, at: std::net::SocketAddr) -> bool {
        let now = Instant::now();
        let mut set = self.admitted.relock();
        set.retain(|(_, t)| now.duration_since(*t) < ADMIT_TTL);
        let before = set.len();
        set.retain(|(a, _)| *a != at);
        set.len() < before
    }

    /// [`PairingWindow::allowed`], and the address `ip` has not used up its dangling exchanges.
    fn allowed_from(&self, ip: std::net::IpAddr) -> bool {
        self.dangle_left(ip).is_none() && self.allowed()
    }

    /// How late the next inbound pairing starts, if probes from all sources have used up
    /// [`PROBE_BUDGET`].
    fn probe_delay(&self) -> Option<Duration> {
        let now = Instant::now();
        self.probes
            .relock()
            .filter(|&(n, t)| n >= PROBE_BUDGET && now.duration_since(t) < DANGLE_MEMORY)
            .map(|_| PROBE_DELAY)
    }

    /// How long `ip` stays refused for its failed exchanges, if it is.
    fn dangle_left(&self, ip: std::net::IpAddr) -> Option<Duration> {
        let (now, ip) = (Instant::now(), self.source(ip));
        let seen = self.dangling.relock();
        let (_, _, t) = seen.iter().find(|(a, n, _)| *a == ip && *n >= FREE_DANGLES)?;
        DANGLE_MEMORY
            .checked_sub(now.duration_since(*t))
            .filter(|d| !d.is_zero())
    }

    /// Whether an unknown device dialing in may start pairing right now.
    pub fn allowed(&self) -> bool {
        let now = Instant::now();
        let open = self.until.relock().is_some_and(|t| now < t);
        open && !self.backoff.relock().blocked(now)
    }

    /// Why a stranger at `ip` is turned away now: [`CloseReason::PairingPaused`] when the window is
    /// open but declined codes, or that address's own abandoned exchanges, have earned a delay, else
    /// [`CloseReason::NotPaired`].
    pub fn refusal(&self, ip: std::net::IpAddr) -> CloseReason {
        self.delay_left(ip)
            .map_or(CloseReason::NotPaired, |_| CloseReason::PairingPaused)
    }

    /// How long until pairing opens again for `ip`, while the window is open but delayed by declined
    /// codes or by that address's abandoned exchanges.
    fn delay_left(&self, ip: std::net::IpAddr) -> Option<Duration> {
        let now = Instant::now();
        let open = self.until.relock().is_some_and(|t| now < t);
        let backoff = self.backoff.relock().left(now);
        open.then(|| backoff.max(self.dangle_left(ip))).flatten()
    }

    /// Opens the window until `until`, or closes it with `None`.
    pub fn set(&self, until: Option<Instant>) {
        // No reset of the delays: the open app re-sends this on every focus change, so strangers'
        // delays fade only by DECLINE_MEMORY or a successful pairing.
        // Admissions stay: the app closes the window as soon as a link is let in, perhaps before
        // that link reaches its turn, and they are one-shot and gone after ADMIT_TTL anyway.
        *self.until.relock() = until;
    }

    /// Whether the window is still the one that closes at `deadline`, that is, nobody re-armed
    /// or closed it since.
    pub fn closes_at(&self, deadline: Instant) -> bool {
        *self.until.relock() == Some(deadline)
    }

    /// Claims the one pairing at a time, or `None` if another is in progress.
    pub fn claim(&self) -> Option<PairingSlot<'_>> {
        (!self.busy.swap(true, Ordering::SeqCst)).then_some(PairingSlot(&self.busy))
    }

    /// Shows `code` to be answered: the receiver yields the user's answer (`matches`).
    pub fn prompt(&self, code: u32) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        *self.answer.relock() = Some((code, tx));
        rx
    }

    /// Delivers the user's answer to the pairing code on screen, only if it is `code`: a click on an
    /// older prompt is ignored. Whether the answer was taken. A "no" is noted under the slot lock as it
    /// is taken, before it is sent, as the pairing reads it the moment it hears it, and dropped again if
    /// nobody received it. Only the answer that is taken notes anything, so a second click on the same
    /// code leaves the first "no" alone.
    pub fn answer_by_user(&self, code: u32, matches: bool) -> bool {
        let mut slot = self.answer.relock();
        let Some((_, tx)) = slot.take_if(|(shown, _)| *shown == code) else {
            return false;
        };
        if !matches {
            self.declined.store(true, Ordering::SeqCst);
        }
        let sent = tx.send(matches).is_ok();
        if !matches && !sent {
            self.declined.store(false, Ordering::SeqCst);
        }
        sent
    }

    /// Who may come in: a pinned peer, or a stranger while pairing is open for its address, gets its `link` back.
    /// Anyone else is turned away, and the error is what [`PairingWindow::turn_away`] has to tell the user. A
    /// pinned peer is not admitted, so it uses up no admission.
    pub(super) fn admit_or_turn_away(&self, link: Link, pinned: bool) -> Result<Link, Option<String>> {
        let at = link.remote_address();
        if pinned || self.admit(at) {
            return Ok(link);
        }
        // Deny by default: no prompt, no state change, nothing to probe.
        super::log_sparse(|| format!("refused {}: not paired, pairing closed", at.ip().to_canonical()));
        Err(self.turn_away(&link))
    }

    /// Closes `link` from a stranger that may not pair. While the window is open but delayed it also
    /// returns what to tell the user, at most every `SPARSE` (any host can cause it).
    pub fn turn_away(&self, link: &Link) -> Option<String> {
        let ip = link.remote_address().ip();
        let notice = self
            .delay_left(ip)
            .filter(|_| sparse_due(&mut self.noticed.relock(), Instant::now()))
            .map(delay_notice);
        link.close(self.refusal(ip));
        notice
    }

    /// Records how an inbound pairing from `from` ended. A success clears the backoff, the probe
    /// count and that source's charges. A stranger's own doing is charged to its source (a relay could otherwise
    /// lock the user out from anywhere): a code seen and then not revealed, revealed wrongly or
    /// answered out of order, or a deliberate hang-up with no verdict while the code was on screen,
    /// at once; a stall or drop before any code was shown (it holds the one pairing slot
    /// meanwhile), and a decline, a hang-up after its verdict, its own time limit or a link lost
    /// without a word while the code was on screen (the stranger chooses how it ends, so it must
    /// not buy endless prompts), from the second one within ten minutes with no success between.
    /// So one flaky drop or honest "no" costs nothing, and `FREE_DANGLES` more of them within ten
    /// minutes refuse the source as that many sure ones do. The backoff for every address counts what costs the
    /// user a prompt, however the stranger ended it: the user's own "doesn't match", a hang-up, or a
    /// link that failed after the code was `prompted`. Every sure failure, and every doubtful one before a
    /// code was `prompted`, also counts towards `PROBE_BUDGET`, whatever its source, until none has
    /// come for `DANGLE_MEMORY`.
    pub fn record<T>(&self, from: std::net::IpAddr, result: &Result<T, SessionError>, prompted: bool) {
        let (now, from) = (Instant::now(), self.source(from));
        let (sure, maybe) = match result {
            Err(SessionError::Pairing(PairError::Dangling | PairError::BadReveal) | SessionError::PeerGone) => {
                (true, false)
            }
            Err(SessionError::TimedOut) => (false, !prompted),
            // The stranger picks how it hangs up, so a decline or a wordless drop while the code is
            // on screen is doubtful: free once, charged when it repeats without a success between.
            Err(SessionError::Net(_)) => (false, true),
            Err(SessionError::Declined) => (false, prompted),
            _ => (false, false),
        };
        let mut seen = self.dangling.relock();
        seen.retain(|(a, _, t)| now.duration_since(*t) < DANGLE_MEMORY && !(result.is_ok() && *a == from));
        if sure || maybe {
            if let Some(e) = seen.iter_mut().find(|e| e.0 == from) {
                (e.1, e.2) = (e.1.saturating_add(1), now);
            } else {
                if seen.len() >= DANGLE_MAX_IPS
                    && let Some(i) = (0..seen.len()).min_by_key(|&i| seen[i].2)
                {
                    seen.swap_remove(i); // charged longest ago
                }
                // The first doubtful failure only starts the window.
                seen.push((from, u32::from(sure), now));
            }
        }
        drop(seen);
        let mut probes = self.probes.relock();
        if result.is_ok() {
            *probes = None;
        } else if sure || (maybe && !prompted) {
            // `!prompted` too: a probe that has read the code may hang up as a refusal, which is not `sure`.
            let n = probes
                .filter(|&(_, t)| now.duration_since(t) < DANGLE_MEMORY)
                .map_or(0, |(n, _)| n);
            *probes = Some((n.saturating_add(1), now));
        }
        drop(probes);
        let mut b = self.backoff.relock();
        match result {
            Ok(_) => *b = Backoff::default(),
            Err(_) if prompted => b.decline(now),
            Err(_) => {}
        }
    }

    /// Forgets the prompt in progress, if any (its dial was aborted).
    pub fn drop_prompt(&self) {
        *self.answer.relock() = None;
    }
}

/// Which side opened the connection a pairing runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// This device dialed the other.
    Outbound,
    /// The other device dialed this one.
    Inbound,
}

/// Why [`pair_with_user`] did not pair.
#[derive(Debug, PartialEq, Eq)]
pub enum Unpaired {
    /// Turned away without a prompt: pairing was closed, or another pairing is in progress.
    /// Nothing for a stranger to probe, and nothing to tell the user.
    Refused,
    /// The user said "no" here: back to idle, nothing went wrong.
    Cancelled,
    /// It failed, or the other side declined: this is what to tell the user.
    Failed(String),
}

/// Counts a shown code as declined when its pairing is dropped before it ends (Disconnect aborts the task), so
/// that way out earns the same backoff as "No".
struct Abandoned<'a> {
    /// Whose backoff a dropped pairing counts towards.
    window: &'a PairingWindow,
    /// Whether a code reached the screen.
    prompted: &'a std::sync::atomic::AtomicBool,
    /// An inbound pairing that has not ended yet.
    armed: bool,
}

impl Drop for Abandoned<'_> {
    fn drop(&mut self) {
        if self.armed && self.prompted.load(std::sync::atomic::Ordering::Relaxed) {
            self.window.backoff.relock().decline(Instant::now());
        }
    }
}

/// What follows the advice for a computer that turned this one away, when this one has pairings.
const CHECK_DATE: &str = " If the two computers are already paired, check that the date is right on both.";

/// Pairs with the device on `link` after the user confirms the code. An [`Inbound`](Direction::Inbound) stranger may
/// pair only while the window is open, and only one pairing runs at a time. `show` puts a phase on
/// screen (the code) and says whether it got there; `on_paired` runs as soon as the pairing succeeded, before it is saved (the
/// inbound window closes there, but only if this pairing used it, so the caller checks the direction).
/// After many probes (see [`PairingWindow::record`]) an inbound exchange starts `PROBE_DELAY` late.
///
/// # Errors
///
/// [`Unpaired`] when the attempt is over without a pairing.
pub async fn pair_with_user(
    link: &mut Link,
    direction: Direction,
    book: &PinBook,
    window: &PairingWindow,
    show: impl Fn(Phase) -> bool,
    on_paired: impl FnOnce(),
) -> Result<(), Unpaired> {
    let inbound = direction == Direction::Inbound;
    if inbound && !window.admitted(link.remote_address()) && !window.allowed_from(link.remote_address().ip()) {
        // Deny by default: no prompt, nothing for a stranger to probe.
        link.close(window.refusal(link.remote_address().ip()));
        return Err(Unpaired::Refused);
    }
    let Some(_slot) = window.claim() else {
        link.close(CloseReason::Busy);
        return Err(Unpaired::Refused);
    };
    // After the claim: a refused second pairing must not clear the "No" of the one holding the slot.
    window.declined.store(false, Ordering::SeqCst);
    let who = link.remote_address().ip().to_string();
    // The code on the screens is never logged: it is what proves both people see the same device.
    log::info(format_args!("pairing started with {who} ({direction:?})"));
    // Whether a code reached the screen: from then on a failure costs the user a prompt, however
    // the stranger chose to end it (declining, or just dropping the link).
    let prompted = std::sync::atomic::AtomicBool::new(false);
    let mut abandoned = Abandoned {
        window,
        prompted: &prompted,
        armed: inbound,
    };
    let confirm = async |code: u32| {
        // Ready before the code is on screen, so an answer as fast as the user can click is taken.
        let rx = window.prompt(code);
        // The user has moved on (their own dial or a Cancel): nobody can answer, so the peer hears "no" at once,
        // and a code the user never saw costs no backoff.
        if !show(Phase::Pairing {
            peer: who.clone(),
            code,
        }) {
            window.drop_prompt();
            return false;
        }
        prompted.store(true, std::sync::atomic::Ordering::Relaxed);
        rx.await.unwrap_or(false)
    };
    if inbound && let Some(delay) = window.probe_delay() {
        tokio::time::sleep(delay).await;
    }
    let paired = pair(link, confirm).await;
    abandoned.armed = false; // ended: `record` books it
    if inbound {
        let prompted = prompted.load(std::sync::atomic::Ordering::Relaxed);
        window.record(link.remote_address().ip(), &paired, prompted);
    }
    log::info(format_args!(
        "pairing {}",
        match &paired {
            Ok(_) => "succeeded".to_owned(),
            Err(SessionError::Declined | SessionError::PeerGone) => "declined".to_owned(),
            Err(e) => format!("failed: {e}"),
        }
    ));
    let ended = match paired {
        Ok(Paired { fingerprint: fp, key }) => {
            on_paired();
            book.pin_blocking(fp, Some(key)).await.map_err(|e| {
                log::warn(format_args!("could not save the pairing: {e}"));
                Unpaired::Failed("Couldn't save the pairing. Try again.".into())
            })
        }
        Err(SessionError::Declined | SessionError::PeerGone) => {
            Err(Unpaired::Failed("Pairing was cancelled on one of the devices.".into()))
        }
        // Turned away before any code: the sentence says what to do about it.
        Err(SessionError::Net(
            e @ NetError::Refused(reason @ (CloseReason::NotPaired | CloseReason::Busy | CloseReason::PairingPaused)),
        )) if !inbound => {
            let mut said = dial_failed(&e);
            // A paired computer whose date is wrong does not know this one and answers as a new one would.
            if reason == CloseReason::NotPaired && book.read().1.values().any(Option::is_some) {
                said.push_str(CHECK_DATE);
            }
            Err(Unpaired::Failed(said))
        }
        Err(e) => {
            log::warn(format_args!("pairing failed: {e}"));
            Err(Unpaired::Failed("Pairing failed. Try again.".into()))
        }
    };
    ended.map_err(|e| match e {
        Unpaired::Failed(_) if window.declined.swap(false, Ordering::SeqCst) => Unpaired::Cancelled,
        e => e,
    })
}

/// How often a paired device announced at a new address may skip its dial backoff. Announcements
/// are unauthenticated, so without this limit anyone on the network could keep the backoff from
/// ever running by announcing the device at changing addresses.
const MOVE_FORGIVE_EVERY: Duration = Duration::from_secs(60);

/// Drops `id`'s dial backoff in `retry` because it was announced at a new address, at most once per
/// `MOVE_FORGIVE_EVERY` (tracked in `forgiven`). With no backoff to drop, none of that allowance is used, so a first
/// sighting does not hold back a later move. Returns whether the backoff was dropped.
pub fn forgive_move(
    retry: &mut BTreeMap<PeerId, Instant>,
    forgiven: &mut BTreeMap<PeerId, Instant>,
    id: PeerId,
    now: Instant,
) -> bool {
    if forgiven.get(&id).is_some_and(|t| now < *t + MOVE_FORGIVE_EVERY) {
        return false;
    }
    if retry.remove(&id).is_none() {
        return false;
    }
    forgiven.insert(id, now);
    // Old entries only matter for one window; keep the map as small as the peers that moved.
    forgiven.retain(|_, t| now < *t + MOVE_FORGIVE_EVERY);
    true
}

#[cfg(test)]
mod tests;
