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
use overdesk_net::sync::Relock;
use overdesk_net::transport::{CloseReason, Link, NetError};
use overdesk_proto::{PeerId, log};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::model::Phase;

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
        }
    }

    /// The pinned peers, re-read only when `pins.txt` changed. An unreadable file counts as no
    /// pins (nobody is trusted until it reads again) and leaves its error for
    /// [`take_warning`](Self::take_warning), once per outage.
    pub fn load(&self) -> Arc<BTreeSet<Fingerprint>> {
        self.read().0
    }

    /// [`load`](Self::load) with the pairing key of each pin, which discovery recognises peers by.
    pub fn load_keyed(&self) -> Arc<PinMap> {
        self.read().1
    }

    /// Hands the pairing keys to `announcer` now and whenever the pins are re-read, so this device
    /// announces itself to exactly the peers it is paired with. Only the first call counts.
    pub fn announce_to(&self, announcer: Pairable) {
        if self.announcer.set(announcer).is_ok() {
            self.changed();
        }
    }

    /// The cached reading, taken again if `pins.txt` changed.
    pub(super) fn read(&self) -> (Arc<BTreeSet<Fingerprint>>, Arc<PinMap>) {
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
    pub fn take_warning(&self) -> Option<String> {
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
    pub async fn pin_blocking(&self, fp: Fingerprint, key: Option<PairKey>) -> Result<(), NetError> {
        let store = self.store.clone();
        let pinned = tokio::task::spawn_blocking(move || key.map_or_else(|| store.pin(fp), |k| store.pin_keyed(fp, k)))
            .await
            .unwrap_or_else(|e| Err(NetError::Io(e.to_string())));
        self.changed();
        pinned
    }

    /// Unpins `peer`, with its key, reporting a failure to `on_error`. Returns whether the peer was
    /// pinned at all. Reads the file itself, not the cache, so a Forget never acts on a stale view.
    /// Takes the store lock, which a Keychain prompt can hold for minutes: from async code use
    /// [`unpin_blocking`](Self::unpin_blocking).
    pub fn unpin_peer(&self, peer: PeerId, on_error: impl FnOnce(String)) -> bool {
        let (found, error) = unpin_in(&self.store, peer);
        self.changed();
        if let Some(e) = error {
            on_error(e);
        }
        found
    }

    /// [`unpin_peer`](Self::unpin_peer) on a blocking thread: whether the peer was pinned, and the
    /// error text if the file could not be read or rewritten.
    pub async fn unpin_blocking(&self, peer: PeerId) -> (bool, Option<String>) {
        let store = self.store.clone();
        let done = tokio::task::spawn_blocking(move || unpin_in(&store, peer))
            .await
            .unwrap_or_else(|e| (false, Some(e.to_string())));
        self.changed();
        done
    }

    /// Makes every session with `peer` that started before now stale: it may not finish connecting
    /// with the trust it began with. Sessions with other peers are not affected. Called by every Forget.
    pub fn revoke(&self, peer: PeerId) {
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
        self.revoked
            .relock()
            .get(&peer_id(fp))
            .is_none_or(|forgotten| *forgotten <= generation)
            && self.contains(fp)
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
pub fn delay_notice(left: Duration) -> String {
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
    /// Maps an address to the source it is counted under; `None` counts each address by itself.
    key: Option<fn(std::net::IpAddr) -> std::net::IpAddr>,
}

/// Failed exchanges (see [`PairingWindow`]'s `dangling`) one source may cause before it is refused.
const FREE_DANGLES: u32 = 3;
/// How long an address stays refused after its last dangling exchange, and how long they count.
const DANGLE_MEMORY: Duration = Duration::from_secs(600);
/// How many addresses are remembered at once.
const DANGLE_MAX_IPS: usize = 64;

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
    pub fn allowed_from(&self, ip: std::net::IpAddr) -> bool {
        self.dangle_left(ip).is_none() && self.allowed()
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
    pub fn delay_left(&self, ip: std::net::IpAddr) -> Option<Duration> {
        let now = Instant::now();
        let open = self.until.relock().is_some_and(|t| now < t);
        let backoff = self.backoff.relock().left(now);
        open.then(|| backoff.max(self.dangle_left(ip))).flatten()
    }

    /// Opens the window until `until`, or closes it with `None`.
    pub fn set(&self, until: Option<Instant>) {
        // No reset of the delays: the open app re-sends this on every focus change, so strangers'
        // delays fade only by DECLINE_MEMORY or a successful pairing.
        *self.until.relock() = until;
        // Closing is the user's (or the timer's), so links let in under it are no longer welcome,
        // except while a pairing is on screen: the app closes the window then, and a link let in
        // before must still reach its turn.
        if until.is_none() && !self.busy.load(Ordering::SeqCst) {
            self.admitted.relock().clear();
        }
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

    /// Delivers the user's answer to the pairing code on screen. With `code` set, only to that
    /// code: a click on an older prompt is ignored. Whether the answer was taken.
    pub fn answer(&self, code: Option<u32>, matches: bool) -> bool {
        let mut slot = self.answer.relock();
        if code.is_none_or(|c| slot.as_ref().is_some_and(|(shown, _)| *shown == c))
            && let Some((_, tx)) = slot.take()
        {
            return tx.send(matches).is_ok();
        }
        false
    }

    /// Records how an inbound pairing from `from` ended. A success clears the backoff and that
    /// source's charges. A stranger's own doing is charged to its source (a relay could otherwise
    /// lock the user out from anywhere): a code seen and never revealed or revealed wrongly, or a
    /// hang-up while the code was on screen, at once; a stall or drop before any code was shown (it
    /// holds the one pairing slot meanwhile) from the second one within ten minutes, so a flaky
    /// network never locks a real device out. The backoff for every address counts what costs the
    /// user a prompt, however the stranger ended it: the user's own "doesn't match", a hang-up, or a
    /// link that failed after the code was `prompted`.
    pub fn record<T>(&self, from: std::net::IpAddr, result: &Result<T, SessionError>, prompted: bool) {
        let (now, from) = (Instant::now(), self.source(from));
        let (sure, maybe) = match result {
            Err(SessionError::Pairing(PairError::Dangling | PairError::BadReveal) | SessionError::PeerGone) => {
                (true, false)
            }
            Err(SessionError::TimedOut | SessionError::Net(_)) => (false, !prompted),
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
    /// The user declined or it failed: this is what to tell them.
    Failed(String),
}

/// Pairs with the device on `link` after the user confirms the code. An [`Inbound`](Direction::Inbound) stranger may
/// pair only while the window is open, and only one pairing runs at a time. `show` puts a phase on
/// screen (the code); `on_paired` runs as soon as the pairing succeeded, before it is saved (the
/// inbound window closes there, but only if this pairing used it, so the caller checks the direction).
///
/// # Errors
///
/// [`Unpaired`] when the attempt is over without a pairing.
pub async fn pair_with_user(
    link: &mut Link,
    direction: Direction,
    book: &PinBook,
    window: &PairingWindow,
    show: impl Fn(Phase),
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
    let who = link.remote_address().ip().to_string();
    // The code on the screens is never logged: it is what proves both people see the same device.
    log::info(format_args!("pairing started with {who} ({direction:?})"));
    // Whether a code reached the screen: from then on a failure costs the user a prompt, however
    // the stranger chose to end it (declining, or just dropping the link).
    let prompted = std::sync::atomic::AtomicBool::new(false);
    let confirm = async |code: u32| {
        prompted.store(true, std::sync::atomic::Ordering::Relaxed);
        let rx = window.prompt(code);
        show(Phase::Pairing {
            peer: who.clone(),
            code,
        });
        rx.await.unwrap_or(false)
    };
    let paired = pair(link, confirm).await;
    if inbound {
        window.record(link.remote_address().ip(), &paired, prompted.into_inner());
    }
    log::info(format_args!(
        "pairing {}",
        match &paired {
            Ok(_) => "succeeded".to_owned(),
            Err(SessionError::Declined | SessionError::PeerGone) => "declined".to_owned(),
            Err(e) => format!("failed: {e}"),
        }
    ));
    match paired {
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
        Err(e) => {
            log::warn(format_args!("pairing failed: {e}"));
            Err(Unpaired::Failed("Pairing failed. Try again.".into()))
        }
    }
}

/// How often a paired device announced at a new address may skip its dial backoff. Announcements
/// are unauthenticated, so without this limit anyone on the network could keep the backoff from
/// ever running by announcing the device at changing addresses.
pub const MOVE_FORGIVE_EVERY: Duration = Duration::from_secs(60);

/// Drops `id`'s dial backoff in `retry` because it was announced at a new address, at most once per
/// [`MOVE_FORGIVE_EVERY`] (tracked in `forgiven`). Returns whether the backoff was dropped.
pub fn forgive_move(
    retry: &mut BTreeMap<PeerId, Instant>,
    forgiven: &mut BTreeMap<PeerId, Instant>,
    id: PeerId,
    now: Instant,
) -> bool {
    if forgiven.get(&id).is_some_and(|t| now < *t + MOVE_FORGIVE_EVERY) {
        return false;
    }
    forgiven.insert(id, now);
    // Old entries only matter for one window; keep the map as small as the peers that moved.
    forgiven.retain(|_, t| now < *t + MOVE_FORGIVE_EVERY);
    retry.remove(&id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A host on the network.
    const LAN: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));

    #[test]
    fn backoff_grows_and_caps() {
        let secs = |n| pairing_backoff(n).as_secs();
        assert_eq!([0, 1, 2, 3, 99].map(secs), [0, 10, 30, 60, 60]);
    }

    #[test]
    fn backoff_blocks_only_until_its_deadline() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        for _ in 0..FREE_DECLINES {
            b.decline(t0);
        }
        assert!(!b.blocked(t0), "the first declines are free");
        b.decline(t0);
        assert!(b.blocked(t0 + Duration::from_secs(9)));
        assert!(!b.blocked(t0 + Duration::from_secs(10)));
        b.decline(t0);
        assert!(b.blocked(t0 + Duration::from_secs(29)));
    }

    /// A pin book on a fresh folder.
    fn book(name: &str) -> (PinBook, PathBuf) {
        let dir = std::env::temp_dir().join(format!("overdesk-trust-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).expect("store");
        (PinBook::new(dir.clone(), Arc::new(store)), dir)
    }

    /// A fingerprint whose peer id is `n` repeated.
    fn fp(n: u8) -> Fingerprint {
        [n; 32]
    }

    #[test]
    fn pins_follow_the_file_and_forget_revokes() {
        let (book, dir) = book("pins");
        assert!(book.load().is_empty());
        let before = book.generation();
        book.store.pin(fp(1)).unwrap();
        book.store.pin(fp(2)).unwrap();
        assert_eq!(*book.load(), BTreeSet::from([fp(1), fp(2)]));
        assert!(book.still_trusted(before, &fp(1)));
        assert!(!book.still_trusted(before, &fp(3)));
        let mut errors = Vec::new();
        assert!(book.unpin_peer(peer_id(&fp(1)), |e| errors.push(e)));
        assert!(!book.unpin_peer(peer_id(&fp(1)), |e| errors.push(e)), "already gone");
        assert!(errors.is_empty());
        assert_eq!(*book.load(), BTreeSet::from([fp(2)]));
        book.revoke(peer_id(&fp(1)));
        assert!(
            book.still_trusted(before, &fp(2)),
            "another peer's Forget leaves it alone"
        );
        book.revoke(peer_id(&fp(2)));
        assert!(
            !book.still_trusted(before, &fp(2)),
            "a Forget made the old session stale"
        );
        assert!(book.still_trusted(book.generation(), &fp(2)));
        let (a, b) = (book.load(), book.load());
        assert!(Arc::ptr_eq(&a, &b), "a hit hands out the cached set, not a copy");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pairing_key_follows_its_pin_and_forget_deletes_it() {
        let (book, dir) = book("keys");
        let key = PairKey::from_bytes([5; 32]);
        book.store.pin_keyed(fp(1), key).unwrap();
        book.store.pin(fp(2)).unwrap();
        assert_eq!(*book.load_keyed(), PinMap::from([(fp(1), Some(key)), (fp(2), None)]));
        assert!(book.unpin_peer(peer_id(&fp(1)), drop));
        assert_eq!(
            *book.load_keyed(),
            PinMap::from([(fp(2), None)]),
            "no key, no recognition"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_pins_are_reported_once_and_trust_nobody() {
        let (book, dir) = book("bad");
        book.store.pin(fp(1)).unwrap();
        assert!(!book.load().is_empty() && book.take_warning().is_none());
        // A file that cannot be read at all (a malformed line is only skipped, by the store).
        std::fs::remove_file(dir.join("pins.txt")).unwrap();
        std::fs::create_dir(dir.join("pins.txt")).unwrap();
        assert!(book.load().is_empty(), "nobody is trusted");
        assert!(!book.contains(&fp(1)));
        assert!(
            book.take_warning().is_some(),
            "any reader's failure is kept for whoever tells the user"
        );
        assert!(
            book.take_warning().is_none() && book.load().is_empty(),
            "once per outage"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_expected_pinned_peer_passes() {
        let pins = BTreeSet::from([fp(1)]);
        assert_eq!(check_expected(None, &fp(9), &pins), Ok(()));
        assert_eq!(check_expected(Some(peer_id(&fp(1))), &fp(1), &pins), Ok(()));
        assert_eq!(
            check_expected(Some(peer_id(&fp(2))), &fp(1), &pins),
            Err(UnexpectedPeer)
        );
        assert_eq!(
            check_expected(Some(peer_id(&fp(2))), &fp(2), &pins),
            Err(UnexpectedPeer)
        );
    }

    #[test]
    fn dangling_exchanges_are_charged_to_their_own_address() {
        let (w, other) = (PairingWindow::default(), "10.0.0.9".parse().unwrap());
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        let dangle = Err::<(), _>(SessionError::Pairing(PairError::Dangling));
        for _ in 0..FREE_DANGLES - 1 {
            w.record(LAN, &dangle, false);
        }
        assert!(w.allowed_from(LAN), "the first few are free");
        w.record(LAN, &dangle, false);
        assert!(!w.allowed_from(LAN), "then that address is refused");
        assert!(!w.admit(std::net::SocketAddr::new(LAN, 5000)));
        assert!(w.allowed_from(other) && w.allowed(), "nobody else is");
        w.dangling.relock()[0].2 = Instant::now() - DANGLE_MEMORY - Duration::from_secs(1);
        assert!(w.allowed_from(LAN), "and only for ten minutes");
    }

    #[test]
    fn an_honest_pairing_and_a_decline_never_dangle() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for _ in 0..FREE_DANGLES * 2 {
            w.record(LAN, &Ok([1; 32]), true);
            w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
            w.record(LAN, &Err::<(), _>(SessionError::TimedOut), true); // after the code: the user's prompt, not a stall
        }
        assert!(w.dangling.relock().is_empty());
    }

    #[test]
    fn a_stall_before_the_code_and_a_hang_up_after_it_are_charged_to_the_address_not_to_everyone() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        let net = || Err::<(), _>(SessionError::Net(NetError::Closed("gone".into())));
        for _ in 0..FREE_DANGLES {
            w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
        }
        assert!(w.allowed_from(LAN), "the first stall is free");
        w.record(LAN, &net(), false);
        assert!(!w.allowed_from(LAN), "holding the pairing slot for nothing is not free");
        let other: std::net::IpAddr = "10.0.0.9".parse().unwrap();
        for _ in 0..FREE_DANGLES {
            w.record(other, &Err::<(), _>(SessionError::PeerGone), true);
        }
        assert!(
            !w.allowed_from(other) && w.allowed(),
            "and the user's own backoff is untouched"
        );
        w.record("10.0.0.7".parse().unwrap(), &Err::<(), _>(SessionError::Declined), true);
        assert_eq!(
            w.backoff.relock().declined,
            FREE_DANGLES + 1,
            "a hang-up after the code costs the user a prompt, like their own 'doesn't match'"
        );
    }

    #[test]
    fn hanging_up_after_the_code_from_many_addresses_still_meets_the_global_delay() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for n in 0..=FREE_DECLINES {
            w.record(
                std::net::Ipv4Addr::from(n + 1).into(),
                &Err::<(), _>(SessionError::PeerGone),
                true,
            );
        }
        assert!(!w.allowed(), "a stranger cannot dodge the count by changing address");
    }

    #[test]
    fn one_stall_in_ten_minutes_never_locks_a_real_device_out() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        let stall = Err::<(), _>(SessionError::TimedOut);
        for _ in 0..FREE_DANGLES {
            w.record(LAN, &stall, false);
        }
        assert!(
            w.allowed_from(LAN),
            "flaky Wi-Fi: three tries and the real device still gets in"
        );
        w.record(LAN, &stall, false);
        assert!(!w.allowed_from(LAN), "but a source that keeps stalling is refused");
        w.dangling.relock()[0].2 = Instant::now() - DANGLE_MEMORY - Duration::from_secs(1);
        w.record(LAN, &stall, false);
        assert!(w.allowed_from(LAN), "ten quiet minutes make the next one free again");
    }

    #[test]
    fn a_success_clears_that_addresss_charges() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for _ in 0..FREE_DANGLES - 1 {
            w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
        }
        w.record(LAN, &Ok([1; 32]), true);
        assert!(w.dangling.relock().is_empty());
    }

    #[test]
    fn a_key_function_counts_addresses_together() {
        let w = PairingWindow::with_key(|_| LAN);
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for n in 0..=FREE_DANGLES {
            w.record(
                std::net::Ipv4Addr::from(n + 1).into(),
                &Err::<(), _>(SessionError::TimedOut),
                false,
            );
        }
        assert!(
            !w.allowed_from("10.9.9.9".parse().unwrap()),
            "one source, however many addresses"
        );
    }

    #[test]
    fn the_dangling_list_stays_small() {
        let w = PairingWindow::default();
        for n in 0..=DANGLE_MAX_IPS as u32 + 5 {
            w.record(
                std::net::Ipv4Addr::from(n).into(),
                &Err::<(), _>(SessionError::Pairing(PairError::Dangling)),
                false,
            );
        }
        assert_eq!(w.dangling.relock().len(), DANGLE_MAX_IPS);
    }

    #[test]
    fn a_refused_address_is_told_to_wait_and_the_oldest_charge_is_evicted_first() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        let dangle = Err::<(), _>(SessionError::Pairing(PairError::Dangling));
        for _ in 0..FREE_DANGLES {
            w.record(LAN, &dangle, false);
        }
        assert_eq!(w.refusal(LAN), CloseReason::PairingPaused);
        assert!(w.delay_left(LAN).is_some_and(|d| d > Duration::from_secs(590)));
        assert_eq!(w.refusal("10.0.0.9".parse().unwrap()), CloseReason::NotPaired);
        // Filling the list with fresh addresses must not push out the one charged most recently.
        for n in 1..DANGLE_MAX_IPS as u32 + 8 {
            w.record(std::net::Ipv4Addr::from(n).into(), &dangle, false);
            w.record(LAN, &dangle, false);
        }
        assert!(!w.allowed_from(LAN));
    }

    #[test]
    fn the_window_is_closed_until_opened_and_backs_off() {
        let w = PairingWindow::default();
        assert!(!w.allowed());
        let slot = w.claim().expect("free");
        assert!(w.claim().is_none(), "one pairing at a time");
        drop(slot);
        assert!(w.claim().is_some(), "free again once it ended");
        let deadline = Instant::now() + Duration::from_secs(60);
        w.set(Some(deadline));
        assert!(w.allowed() && w.closes_at(deadline));
        w.set(Some(deadline + Duration::from_secs(1)));
        assert!(!w.closes_at(deadline), "re-armed");
        for _ in 0..10 {
            w.record(LAN, &Err::<(), _>(SessionError::Pairing(PairError::BadReveal)), false);
        }
        assert!(w.allowed(), "broken exchanges that showed no code never stall it");
        w.set(None);
        assert!(!w.allowed());
    }

    #[test]
    fn two_admitted_links_both_get_through_once_and_a_stale_one_not_at_all() {
        let w = PairingWindow::default();
        let (a, b): (std::net::SocketAddr, std::net::SocketAddr) =
            ("10.0.0.2:5000".parse().unwrap(), "10.0.0.3:5001".parse().unwrap());
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(w.admit(a) && w.admit(b));
        let slot = w.claim().expect("a pairing is on screen");
        w.set(None); // the app closes the window when a code appears
        assert!(
            w.admitted(a) && w.admitted(b),
            "the second admit did not overwrite the first"
        );
        drop(slot);
        assert!(!w.admitted(a) && !w.admitted(b), "once each");
        // An admission nobody used expires, so a later redial from the same port is a stranger.
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(w.admit(a));
        w.admitted.relock()[0].1 = Instant::now() - ADMIT_TTL - Duration::from_secs(1);
        let slot = w.claim().expect("free");
        w.set(None);
        assert!(!w.admitted(a));
        drop(slot);
    }

    #[test]
    fn one_host_cannot_push_other_admitted_links_out() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        let other: std::net::SocketAddr = "10.0.0.9:7000".parse().unwrap();
        assert!(w.admit(other));
        for port in 5000..5020 {
            assert!(w.admit(std::net::SocketAddr::from(([10, 0, 0, 2], port))));
        }
        let _slot = w.claim().expect("free");
        w.set(None);
        assert!(w.admitted(other), "the other host's place survived");
        let held = (5000..5020).filter(|p| w.admitted(([10, 0, 0, 2], *p).into())).count();
        assert_eq!(held, ADMIT_PER_IP);
    }

    #[test]
    fn a_link_that_was_let_in_is_not_turned_away_when_the_window_closes_under_it() {
        let w = PairingWindow::default();
        let at: std::net::SocketAddr = "10.0.0.2:5000".parse().unwrap();
        assert!(!w.admit(at), "closed window admits nobody");
        assert!(!w.admitted(at));
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(w.admit(at));
        let slot = w.claim().expect("free");
        w.set(None);
        assert!(!w.allowed());
        assert!(!w.admitted("10.0.0.3:5000".parse().unwrap()), "only that link");
        assert!(w.admitted(at));
        assert!(!w.admitted(at), "once");
        drop(slot);
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(w.admit(at));
        w.set(None);
        assert!(
            !w.admitted(at),
            "the user closing the window with nothing on screen withdraws it"
        );
    }

    #[test]
    fn a_stranger_turned_away_by_the_delay_is_told_apart_from_a_closed_window() {
        let w = PairingWindow::default();
        assert_eq!(w.refusal(LAN), CloseReason::NotPaired, "closed");
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert_eq!(
            (w.refusal(LAN), w.delay_left(LAN)),
            (CloseReason::NotPaired, None),
            "open and free"
        );
        for _ in 0..=FREE_DECLINES {
            w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
        }
        let left = w.delay_left(LAN).expect("the sixth decline earns a delay");
        assert!(
            left > Duration::from_secs(8) && left <= Duration::from_secs(10),
            "{left:?}"
        );
        assert_eq!(w.refusal(LAN), CloseReason::PairingPaused);
        w.set(None);
        assert_eq!(w.refusal(LAN), CloseReason::NotPaired, "a closed window shows no delay");
    }

    #[test]
    fn the_delay_notice_counts_whole_seconds_in_plain_english() {
        assert_eq!(
            delay_notice(Duration::from_millis(9_100)),
            "Someone on your network keeps trying to pair with this computer. Pairing will open again in 10 seconds."
        );
        assert!(delay_notice(Duration::from_millis(300)).ends_with("in 1 second."));
    }

    #[test]
    fn only_time_clears_the_delay_not_reopening_the_window() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for _ in 0..=FREE_DECLINES {
            w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
        }
        assert!(!w.allowed());
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(
            !w.allowed(),
            "renewing a window that is still open keeps what strangers earned"
        );
        w.set(None);
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        assert!(!w.allowed(), "reopening the window never wipes what strangers earned");
        let mut b = Backoff::default();
        let t = Instant::now();
        for _ in 0..=FREE_DECLINES {
            b.decline(t);
        }
        assert!(b.blocked(t));
        b.decline(t + DECLINE_MEMORY + Duration::from_secs(1));
        assert!(
            !b.blocked(t + DECLINE_MEMORY + Duration::from_secs(1)),
            "old declines are forgotten"
        );
    }

    #[test]
    fn repeated_declines_count_against_the_next_pairing() {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        for _ in 0..10 {
            w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
            w.record(
                LAN,
                &Err::<(), _>(SessionError::Net(NetError::Closed("gone".into()))),
                false,
            );
        }
        for _ in 0..FREE_DECLINES {
            w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
        }
        assert!(
            w.allowed(),
            "timeouts, dropped links and a few declines never lock the real device out"
        );
        w.record(
            LAN,
            &Err::<(), _>(SessionError::Net(NetError::Closed("hung up after the code".into()))),
            true,
        );
        assert!(
            !w.allowed(),
            "a stranger cannot keep showing codes until one is accepted, even by hanging up"
        );
    }

    #[test]
    fn a_pin_after_an_unpin_is_seen_even_when_the_file_stamp_repeats() {
        let (book, dir) = book("stamp");
        book.store.pin(fp(1)).unwrap();
        assert_eq!(*book.load(), BTreeSet::from([fp(1)]));
        let stamp = book.cache.relock().stamp.0.unwrap();
        book.unpin_peer(peer_id(&fp(1)), drop);
        book.store.pin(fp(2)).unwrap();
        // The same modified time and length as when it was cached: a coarse clock can do this.
        std::fs::File::options()
            .write(true)
            .open(dir.join("pins.txt"))
            .unwrap()
            .set_modified(stamp.0)
            .unwrap();
        assert_eq!(*book.load(), BTreeSet::from([fp(2)]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_later_group_write_on_the_folder_is_seen_through_the_cache() {
        use std::os::unix::fs::PermissionsExt;
        let (book, dir) = book("mode");
        book.store.pin(fp(1)).unwrap();
        assert_eq!(*book.load(), BTreeSet::from([fp(1)]));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(book.load().is_empty(), "refused again, not served from the cache");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_answer_reaches_only_the_code_it_names() {
        let w = PairingWindow::default();
        let mut rx = w.prompt(7);
        assert!(!w.answer(Some(8), true));
        assert!(rx.try_recv().is_err(), "a click on another code is ignored");
        assert!(w.answer(Some(7), true));
        assert_eq!(rx.try_recv(), Ok(true));
        assert!(!w.answer(Some(7), true), "nothing is left to answer");
        let mut rx = w.prompt(7);
        assert!(w.answer(None, false));
        assert_eq!(rx.try_recv(), Ok(false), "an unnamed answer takes whatever is showing");
    }

    #[test]
    fn a_moved_device_skips_its_backoff_at_most_once_a_minute() {
        let (id, now) = (PeerId([7; 16]), Instant::now());
        let (mut retry, mut forgiven) = (BTreeMap::new(), BTreeMap::new());
        retry.insert(id, now + Duration::from_secs(60));
        assert!(forgive_move(&mut retry, &mut forgiven, id, now));
        assert!(retry.is_empty());
        // A spoofed announcement at yet another address cannot clear the next backoff early.
        retry.insert(id, now + Duration::from_secs(60));
        assert!(!forgive_move(
            &mut retry,
            &mut forgiven,
            id,
            now + Duration::from_secs(10)
        ));
        assert!(retry.contains_key(&id));
        assert!(forgive_move(&mut retry, &mut forgiven, id, now + MOVE_FORGIVE_EVERY));
        assert!(retry.is_empty());
    }
}
