// SPDX-License-Identifier: AGPL-3.0-only
//! What the app runs: one long-lived task that listens, dials, pairs and runs sessions.
//! The UI sends [`Command`]s and renders the [`AppState`] it publishes; nothing else.

mod dial;
mod model;
mod nearby;
pub mod persist;
mod shared;
pub mod trust;

use std::net::SocketAddrV4;
use std::panic::Location;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_net::discovery::rid::today;
use overdesk_net::discovery::{Advertiser, Browser, Mdns};
use overdesk_net::pairing::{Fingerprint, PairKey, peer_id, pin_of};
use overdesk_net::store::{PinMap, Store};
use overdesk_net::transport::{CloseReason, Link, MAX_HANDSHAKES_PER_IP, NetError, Node, knows_v4};
use overdesk_proto::PeerId;
use overdesk_proto::log;
use overdesk_proto::sync::Relock;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::platform::DynPlatform;
use crate::task::AbortOnDrop;
use crate::{Arrangement, Platform};
use dial::{Auto, Dial};
use persist::load_peers;
use shared::Shared;
pub use shared::{SETTING_NOT_SAVED, pairing_timer, pins_or_warn, set_pairing, strike_after};
use trust::{Direction, PinBook};

#[doc(hidden)]
pub use dial::with_size;
pub use dial::{
    READ_TIMEOUT, RETRY_AFTER, RETRY_AFTER_UNEXPECTED, VPN_HINT, blocking_within, daemon_error_text, dial_failed,
    session_me, setup_text,
};
pub use model::{
    AppState, BlockView, Command, Config, DeskView, NearbyDevice, PAIRING_WINDOW, PairedDevice, PeerView, Phase, Side,
    StartError, UnknownSide, ends_attempt,
};
pub use nearby::{nearby_list, paired_list, pick, victim};

/// How long without a session before the higher id dials too, for the case where the lower one
/// cannot be reached from outside (a firewall that drops inbound UDP) and never gets through.
/// The Pro links start from it too.
pub const HIGHER_DIALS_AFTER: Duration = Duration::from_secs(30);

/// How long an automatic dial that has started holds off another to the same peer, until it fails
/// (which sets the real backoff) or the session starts (which clears it).
const DIAL_HOLD: Duration = Duration::from_secs(15);

/// How many inbound links that passed setup may wait for the controller to claim them.
const CLAIMS_QUEUED: usize = 8;

/// Starts the controller. Returns its command sender and live state.
pub async fn spawn(
    config: Config,
    platform: impl Platform,
) -> Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), StartError> {
    spawn_dyn(config, Arc::new(platform)).await
}

/// [`spawn`] on the one platform type the controller holds, so it is compiled once.
async fn spawn_dyn(
    config: Config,
    platform: DynPlatform,
) -> Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), StartError> {
    // The identity may sit in the OS keychain, which can block: keep it off the async threads.
    let dir = config.store_dir.clone();
    let (store, identity, peers) = tokio::task::spawn_blocking(move || {
        let store = Store::open(&dir).map_err(|e| StartError::Store(e.to_string()))?;
        let identity = crate::load_identity(&store).map_err(|e| StartError::Store(e.to_string()))?;
        Ok::<_, StartError>((store, identity, load_peers(&dir)))
    })
    .await
    .map_err(|e| StartError::Store(e.to_string()))??;
    let node = Node::bind(&identity, config.listen).map_err(|e| StartError::Bind(e.to_string()))?;
    log::info(format_args!(
        "controller listening on {}; discovery {}",
        node.local_addr().map_or_else(|e| e.to_string(), |a| a.to_string()),
        if config.discovery { "on" } else { "off" }
    ));
    let (state, state_rx) = watch::channel(AppState {
        address: node.local_addr().ok(),
        ..AppState::new(config.me.name.clone(), config.me.os)
    });
    let shared = Arc::new(Shared::new(
        config.store_dir.clone(),
        state,
        PinBook::new(config.store_dir.clone(), Arc::new(store)),
        peers,
        (config.me, peer_id(&identity.fingerprint())),
        config.admit,
        platform,
    ));
    // Off the startup path: a slow display server must not hold it up.
    shared.read_mine();
    // The real certificate goes to a paired device that proves its key and to anyone while pairing is
    // open; every other dialer gets a throwaway one, so the permanent id stays hidden.
    {
        let (shared, local) = (shared.clone(), identity.fingerprint());
        node.set_gate(move |name, to| {
            shared.window.allowed() || knows_v4(today(), &local, to, &shared.pins_and_keys().1, name)
        });
    }
    // Devices paired in an earlier run are listed before anything is heard.
    shared.refresh_nearby();
    // A device that cannot use mDNS (no interface) has no nearby list; it is told so.
    let started = config
        .discovery
        .then(|| -> Result<_, Box<dyn std::error::Error + Send + Sync>> {
            let port = node.local_addr()?.port();
            let fp = identity.fingerprint();
            // The pairing listing and the window header keep the name from start-up; only sessions
            // re-read it, so a rename shows there after a restart.
            let mdns = Mdns::start()?;
            let advertiser = Advertiser::start(&mdns, &fp, &shared.me.name, shared.me.os, port);
            let (browser, changes) = Browser::start(&mdns)?;
            announce_while_pairing(&advertiser, &shared.book, shared.state.subscribe());
            let shared = shared.clone();
            // Ends when the browser drops with the controller and closes the channel.
            std::thread::Builder::new()
                .name("overdesk-discovery".into())
                .spawn(move || {
                    while let Ok(change) = changes.recv() {
                        shared.on_change(change);
                    }
                })?;
            Ok((advertiser, browser))
        });
    let discovery = match started {
        Some(Ok(d)) => {
            log::info(format_args!("discovery started; VPN active: {}", (shared.vpn)()));
            Some(d)
        }
        Some(Err(e)) => {
            log::warn(format_args!("discovery unavailable: {e}"));
            shared.notify("Couldn't look for other computers on your network. You can still type an address.".into());
            None
        }
        None => None,
    };
    let (commands, rx) = mpsc::unbounded_channel();
    let weak = Arc::downgrade(&shared);
    // Owned by the control task: it ends with the controller instead of waiting for the next notice.
    let notices = AbortOnDrop(tokio::spawn(forward_notices(move |text| {
        weak.upgrade().map(|shared| shared.notify(text.into())).is_some()
    })));
    tokio::spawn(async move {
        let _notices = notices;
        let my_id = peer_id(&identity.fingerprint());
        supervise_control(shared.clone(), control(Arc::new(node), shared, rx, my_id)).await;
        drop(discovery); // announced and browsing for exactly as long as the controller runs
    });
    Ok((commands, state_rx))
}

/// Runs the controller's loop `control` until it ends, supervised like a session: a panic in it shows an
/// error instead of a window that never answers. Then saves a change still waiting for its timer.
async fn supervise_control(last: Arc<Shared>, control: impl Future<Output = ()> + Send + 'static) {
    let on_panic = last.clone();
    let _ = supervise(control, move || {
        on_panic.begin(Phase::Error(
            "Something went wrong inside Overdesk. Please restart it.".into(),
        ));
    })
    .await;
    last.flush_now().await;
}

/// Hands each platform notice (see `native::notices`) to `deliver` until it answers false, which it does
/// once the controller is gone.
/// A build with no native platform (Android TV) has no notices.
#[doc(hidden)]
pub async fn forward_notices(mut deliver: impl FnMut(&'static str) -> bool) {
    #[cfg(any(target_os = "macos", windows, free_unix))]
    {
        let mut notices = crate::native::notices();
        while notices.changed().await.is_ok() {
            let text = *notices.borrow_and_update();
            if text.is_some_and(|text| !deliver(text)) {
                return;
            }
        }
    }
    #[cfg(not(any(target_os = "macos", windows, free_unix)))]
    let _ = &mut deliver;
}

/// Announces this device's name to the paired devices only while pairing is open: `open` is the
/// controller's state, and the watching task ends when that state is dropped.
pub fn announce_while_pairing(advertiser: &Advertiser, book: &PinBook, open: watch::Receiver<AppState>) {
    let pairable = advertiser.pairable();
    book.announce_to(pairable.clone());
    tokio::spawn(follow_pairing(open, move |now| pairable.set(now)));
}

/// Tells `set` whether pairing is open each time that changes in `open`, until its sender is gone.
async fn follow_pairing(mut open: watch::Receiver<AppState>, mut set: impl FnMut(bool)) {
    let mut was = false;
    while open.changed().await.is_ok() {
        let now = open.borrow_and_update().pairing_open;
        if std::mem::replace(&mut was, now) != now {
            set(now);
        }
    }
}

/// The controller's main loop state: at most one session task runs at a time.
struct Supervisor {
    /// The listening socket and dialer.
    node: Arc<Node>,
    /// State shared with the session tasks.
    shared: Arc<Shared>,
    /// The running attempt or session (one at a time); a finished handle counts as idle (it ended on its own).
    active: Option<AbortOnDrop>,
    /// Set by a local Disconnect; a manual Connect or any session lifts it.
    suppressed: bool,
    /// The peer the running attempt is aimed at; `None` when unknown (an inbound claim, a first pairing).
    aimed: Option<PeerId>,
    /// Whether the running attempt is an inbound one from a device that is not paired; the user's
    /// own Connect is never one.
    stranger: bool,
    /// Closes the pairing window when it runs out; replaced by each [`Command::AllowPairing`].
    pairing_timer: Option<AbortOnDrop>,
    /// Since when no session has been up; `None` while connected.
    down_since: Option<Instant>,
}

impl Supervisor {
    /// Whether an attempt or session is running.
    fn busy(&self) -> bool {
        self.active.as_ref().is_some_and(|h| !h.0.is_finished())
    }

    /// Whether the running task may be displaced by the user's Connect or an inbound link: an
    /// unpaired device's attempt (still connecting or pairing), so a stranger stalling at the code
    /// does not keep the one supervisor slot, or an automatic dial, which is invisible (the phase
    /// stays Idle, Lost or Error) and only this one can run then.
    fn displaceable(&self) -> bool {
        self.auto_dialing()
            || self.busy()
                && matches!(
                    self.shared.state.borrow().phase,
                    Phase::Connecting { .. } | Phase::Pairing { .. }
                )
                && self.stranger
    }

    /// Whether an automatic dial runs: it is invisible (the phase stays Idle, Lost or Error), and only it can be busy then.
    fn auto_dialing(&self) -> bool {
        self.busy() && !ends_attempt(&self.shared.state.borrow().phase)
    }

    /// Ends a running automatic dial before something replaces it. Aborted, it never reaches its own
    /// end, which lifts or resets its hold; so its peer is redialed at once instead of waiting it out.
    /// Call it before the phase changes, which would hide the dial.
    fn end_auto_dial(&mut self) {
        if let Some(peer) = self.auto_dialing().then_some(self.aimed).flatten() {
            drop(self.active.take());
            self.shared.retry_after.relock().remove(&peer);
        }
    }

    /// Dials the paired device that should be reconnected to, if any. Does nothing while a
    /// session runs or pairing or connecting is under way, or after the user disconnected; it also dials from Idle, Lost and Error.
    /// `now` is the caller's, which sets its timer by the same reading.
    fn auto_dial(&mut self, my_id: PeerId, now: Instant) {
        // Reads the pins file, so it runs before the state is borrowed or any lock is taken.
        let mut unannounced = self.shared.unannounced();
        let picked = {
            let state = self.shared.state.borrow();
            unannounced.retain(|u| state.nearby.iter().all(|d| d.id != u.id));
            // An error screen waits for the user, but the computers already paired keep reconnecting behind it.
            if self.suppressed || ends_attempt(&state.phase) {
                return;
            }
            let (retry, left) = (self.shared.retry_after.relock(), self.shared.left.relock());
            let either = self.down_since.is_some_and(|t| now >= t + HIGHER_DIALS_AFTER);
            pick(my_id, &state.nearby, &retry, &left, now, either)
                // One reached by a typed address is dialed whatever its id: only this side knows an address.
                .or_else(|| pick(my_id, &unannounced, &retry, &left, now, true))
                .map(|t| (t, state.phase.clone()))
        };
        if let Some((t, restore)) = picked {
            // Another computer's automatic dial is under way: let it finish instead of aborting it.
            if self.auto_dialing() && self.aimed.is_some_and(|a| a != t.id) {
                return;
            }
            self.shared.retry_after.relock().insert(t.id, now + DIAL_HOLD);
            // The address that worked last, and the announced one after each time it failed.
            let strikes = self.shared.strikes.relock().get(&t.id).copied().unwrap_or(0);
            let good = self.shared.good.relock().get(&t.id).copied();
            // Anyone on the network can add an address to an announcement: with none known to work,
            // each failure moves on to the next one announced.
            let announced = self
                .shared
                .found
                .relock()
                .get(&t.id)
                .map(|n| n.addresses.clone())
                .unwrap_or_default();
            let (addresses, cycling) = auto_addresses(strikes, good, &announced, t.address);
            let address = addresses[0];
            self.aimed = Some(t.id);
            self.stranger = false;
            let auto = Auto {
                peer: t.id,
                restore,
                stale: address != t.address && !announced.contains(&address),
                // The address that worked is tried between announced batches, so its failure never
                // waits while one follows, even when it is announced too.
                cycling,
            };
            self.active = Some(AbortOnDrop(dial(
                &self.node,
                &self.shared,
                addresses,
                None, // read from the store inside the dial, off the controller loop
                Some(t.id),
                Some(auto),
            )));
        }
    }

    /// This computer's addresses changed: old failures say nothing about the new network, so
    /// forget the backoff and look for a device to dial now. A live session is left alone
    /// (`auto_dial` does nothing while connected or busy).
    fn network_changed(&mut self, my_id: PeerId) {
        self.shared.reset_backoff(None);
        self.auto_dial(my_id, Instant::now());
    }

    /// Carries out one UI command.
    fn command(&mut self, cmd: Command) {
        let shared = &self.shared;
        match cmd {
            Command::Arrange { peer, placement } => shared.arrange(peer, placement),
            Command::ShowDesk(peer) => shared.show(peer),
            Command::Connect { address, side, expect } if !self.busy() || self.displaceable() => {
                self.end_auto_dial();
                let shared = &self.shared;
                self.suppressed = false;
                shared.left.relock().clear();
                shared.reset_backoff(expect);
                self.aimed = expect;
                self.stranger = false;
                let addresses = match expect {
                    Some(id) => {
                        let good = shared.good.relock().get(&id).copied();
                        let found = shared.found.relock();
                        let announced = found.get(&id).map(|n| &n.addresses[..]).unwrap_or_default();
                        manual_addresses(good, Some(address), announced)
                    }
                    None => vec![address],
                };
                self.active = Some(AbortOnDrop(dial(&self.node, shared, addresses, side, expect, None)));
            }
            // Already in a session: the UI only offers Connect when idle, and
            // replacing a live session's screen with an error would hide it.
            Command::Connect { .. } => {}
            Command::Answer { code, matches } => {
                // Only the code the user saw: a click on an old prompt is ignored.
                shared.window.answer_by_user(code, matches);
            }
            Command::AllowPairing(open) => {
                // The window is in front and nothing is connected: the desk it shows follows a monitor plugged in or out.
                if open {
                    shared.read_mine();
                }
                let until = open.then(|| tokio::time::Instant::now() + PAIRING_WINDOW);
                shared.set_pairing(until);
                // One timer at a time: a new one replaces (and aborts) the last.
                self.pairing_timer = until.map(|deadline| {
                    let shared = shared.clone();
                    pairing_timer(deadline, move || {
                        if shared.window.closes_at(deadline) {
                            shared.set_pairing(None);
                        }
                    })
                });
            }
            Command::DismissNotice => {
                shared.state.send_if_modified(|s| s.notice.take().is_some());
            }
            Command::Disconnect | Command::Quit => {
                log::info("disconnect requested by the user");
                let was = self.suppressed;
                let pairing = match shared.state.borrow().phase {
                    Phase::Pairing { .. } => true,
                    // A stranger whose code is not shown yet, or the user's own dial to no paired computer in particular.
                    Phase::Connecting { inbound, .. } => self.stranger || (!inbound && self.aimed.is_none()),
                    _ => false,
                };
                // Ends a running automatic dial before the phase change hides it, so it is redialed at
                // once; closing a Lost or Error screen does not stop reconnecting.
                self.end_auto_dial();
                let shared = &self.shared;
                disconnect(shared, &mut self.active, &mut self.suppressed, Farewell::Leave);
                // After `Quit` the process ends before a placement's timer runs out.
                drop(tokio::spawn(shared.clone().flush_now()));
                // Cancelling a pairing is not "leave me alone" for the computers already paired.
                if pairing {
                    self.suppressed = was;
                } else if self.suppressed {
                    // After the session's end, so it cannot add its own again. A later session lifts `suppressed`,
                    // and must not bring back a computer that is not even announced.
                    shared.good.relock().clear();
                }
                // No automatic dial may start under the goodbye. A process that survives its `Quit` (a failed
                // restart) reconnects only after a manual Connect or an inbound session.
                if matches!(cmd, Command::Quit) {
                    self.suppressed = true;
                }
            }
            Command::Forget(peer) => {
                log::info(format_args!("forgetting {}", log::short_id(&peer)));
                let ends = forgetting_ends(&shared.state.borrow().phase, self.busy(), self.aimed, peer);
                // First, so every session that has not published yet is stale, even one mid-handshake.
                shared.book.revoke(peer);
                // Untrusted from here on, in memory; the files follow without holding this loop.
                shared.unpair_later(peer);
                if ends {
                    // Forgetting is not "leave me alone": the other paired computers keep reconnecting.
                    let was = self.suppressed;
                    disconnect(shared, &mut self.active, &mut self.suppressed, Farewell::Forget);
                    self.suppressed = was;
                }
            }
        }
    }

    /// Takes an inbound link that passed setup: starts its session, or turns it away if busy.
    fn claim(&mut self, link: Link, my_id: PeerId) {
        let peer = peer_id(&link.peer_fingerprint());
        // Both dialed at once: the lower id gives up its own attempt for the higher one's, so one
        // session results instead of two refusals.
        let pinned = self.shared.pins().contains(&link.peer_fingerprint());
        // An automatic dial shows no phase until it has connected, hence Idle, Lost and Error count too.
        let crossed = my_id < peer
            && self.aimed == Some(peer)
            && !matches!(
                self.shared.state.borrow().phase,
                Phase::Connected { .. } | Phase::Pairing { .. }
            )
            && pinned;
        // A pinned peer redialing while still shown as connected lost its old link without a close.
        let redial =
            matches!(&self.shared.state.borrow().phase, Phase::Connected { peer: p, .. } if p.id == peer) && pinned;
        // An automatic dial yields to anyone, a stranger's attempt only to a paired peer. Not when this
        // dial is aimed at the very peer: the lower id gives way (`crossed`), the higher keeps its own.
        let yields = (self.auto_dialing() || pinned && self.displaceable()) && self.aimed != Some(peer);
        if self.busy() && !crossed && !redial && !yields {
            link.close(CloseReason::Busy);
            return;
        }
        self.end_auto_dial();
        // Show the attempt right away, so a stalled inbound setup is not invisible.
        self.aimed = None;
        self.stranger = !pinned;
        log::info(format_args!("incoming connection from {}", link.remote_address().ip()));
        let generation = self.shared.begin(Phase::Connecting {
            host: link.remote_address().ip().to_string(),
            inbound: true,
        });
        let (task_shared, trust) = (self.shared.clone(), self.shared.book.generation());
        // The listener's side is decided by the dialer's Desk.
        self.active = Some(AbortOnDrop(spawn_session(&self.shared, generation, async move {
            Dial::new(task_shared, generation, trust, None)
                .run(Ok(link), Side::Right, Direction::Inbound, None)
                .await;
        })));
    }
}

/// The controller's main loop: handles UI commands and incoming connections, and runs
/// at most one session task at a time.
async fn control(node: Arc<Node>, shared: Arc<Shared>, mut commands: mpsc::UnboundedReceiver<Command>, my_id: PeerId) {
    let mut ctl = Supervisor {
        node,
        shared,
        active: None,
        suppressed: false,
        aimed: None,
        stranger: false,
        pairing_timer: None,
        down_since: None,
    };
    // Inbound links that passed setup and the pin or pairing-window check, awaiting a claim. Bounded:
    // a stranger flooding the port must not queue links without limit.
    let (claims_tx, mut claims) = mpsc::channel::<Link>(CLAIMS_QUEUED);
    // Nothing polls: the loop looks for a device to redial each time it wakes (a state change, which
    // covers every announcement and command; the end of a session's task; a network change) and
    // sleeps until the next backoff ends. With nobody paired in view, and nobody whose address worked
    // before, it does not wake at all.
    let mut phase = ctl.shared.state.subscribe();
    loop {
        let connected = matches!(phase.borrow_and_update().phase, Phase::Connected { .. });
        ctl.down_since = if connected {
            None
        } else {
            Some(ctl.down_since.unwrap_or_else(Instant::now))
        };
        // One reading for the dial and for the timers below: a backoff that ended between two would get neither.
        let now = Instant::now();
        if connected {
            // As `auto_dial` used to find out at a tick: the user wants these two together.
            ctl.suppressed = false;
        } else {
            ctl.auto_dial(my_id, now);
        }
        let retry_at = (!connected)
            .then(|| {
                ctl.shared
                    .retry_after
                    .relock()
                    .values()
                    .filter(|t| **t > now)
                    .min()
                    .copied()
            })
            .flatten();
        // The moment the higher id may dial too, if a paired device with a lower id is in view.
        let retry_at = retry_at
            .into_iter()
            .chain(ctl.down_since.map(|t| t + HIGHER_DIALS_AFTER).filter(|t| {
                *t > now
                    && ctl
                        .shared
                        .state
                        .borrow()
                        .nearby
                        .iter()
                        .any(|d| d.paired && d.id < my_id)
            }))
            .min();
        tokio::select! {
            () = tokio::time::sleep_until(retry_at.unwrap_or_else(Instant::now)), if retry_at.is_some() => {}
            Ok(()) = phase.changed() => {}
            () = ctl.shared.network.notified() => ctl.network_changed(my_id),
            () = ctl.shared.backoff_set.notified() => {}
            // A session publishes its end before its task is over, so the wake above can still find it busy and
            // pass over another computer: look again once the task is gone. Cleared, as a handle is read once.
            () = async {
                if let Some(task) = &mut ctl.active {
                    let _ = (&mut task.0).await;
                }
            }, if ctl.active.is_some() => ctl.active = None,
            cmd = commands.recv() => match cmd {
                None => break,
                Some(cmd) => ctl.command(cmd),
            },
            // Pinned peers are never charged an unpaired slot, so strangers stalling in pairing
            // cannot keep a paired computer out.
            Some(setup) = ctl.node.accept_with({
                let shared = ctl.shared.clone();
                move |fp| shared.pins().contains(fp)
            }) => {
                // Setup and gating run untracked, so strangers, probes and stalled
                // handshakes never make the controller busy.
                let (shared, claims) = (ctl.shared.clone(), claims_tx.clone());
                tokio::spawn(async move {
                    let pinned = |fp: &Fingerprint| shared.pins().contains(fp);
                    let notify = |notice| shared.notify(notice);
                    admit_inbound(setup, pinned, &shared.window, &claims, |_| true, notify).await;
                });
            }
            Some(link) = claims.recv() => ctl.claim(link, my_id),
        }
    }
    // The UI is gone: free the port rather than wait for every link handle to drop.
    ctl.node.close();
}

/// Queues `link` to be claimed by the controller loop, or turns it away as busy when the queue is full or gone.
fn queue_claim(claims: &mpsc::Sender<Link>, link: Link) {
    if let Err(TrySendError::Full(link) | TrySendError::Closed(link)) = claims.try_send(link) {
        link.close(CloseReason::Busy);
    }
}

/// Sees one inbound connection through its `setup` and queues it to be claimed. A link `allow` refuses is dropped
/// without a word, before the single-use pairing admission is spent; a stranger that may not pair is turned away, and
/// `notify` gets what the user should be told about that, if anything. `pinned` is asked once setup is over, so it
/// sees the pins of that moment.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub async fn admit_inbound(
    setup: impl Future<Output = Result<Link, NetError>>,
    pinned: impl FnOnce(&Fingerprint) -> bool,
    window: &trust::PairingWindow,
    claims: &mpsc::Sender<Link>,
    allow: impl FnOnce(&Link) -> bool,
    notify: impl FnOnce(String),
) {
    // Inbound setup failures are never published: any LAN host can cause them.
    let link = match setup.await {
        Ok(link) => link,
        Err(e) => return log_sparse(|| format!("inbound setup failed: {e}")),
    };
    if !allow(&link) {
        return;
    }
    let pinned = pinned(&link.peer_fingerprint());
    match window.admit_or_turn_away(link, pinned) {
        Ok(link) => queue_claim(claims, link),
        Err(Some(notice)) => notify(notice),
        Err(None) => {}
    }
}

/// How long the lines any host on the network can cause (a junk handshake, a refused stranger) stay quiet after one.
const SPARSE: Duration = Duration::from_secs(30);

/// Whether a line of that kind may be written at `now`, given when one last was; if so, notes it.
fn sparse_due(last: &mut Option<Instant>, now: Instant) -> bool {
    let due = last.is_none_or(|t| now >= t + SPARSE);
    if due {
        *last = Some(now);
    }
    due
}

/// Logs the line from `line` at most once every [`SPARSE`] per call site, whoever caused it: a
/// stranger who changes address on every attempt must not fill the log. The rest are dropped, not
/// counted.
#[doc(hidden)]
#[track_caller]
pub fn log_sparse(line: impl FnOnce() -> String) {
    if site_due(Location::caller(), Instant::now()) {
        log::info(line());
    }
}

/// [`sparse_due`] for the line written at `at`: each call site has its own window, so lines any
/// host can cause never use up the window of a paired peer's lines.
fn site_due(at: &'static Location<'static>, now: Instant) -> bool {
    // A handful of call sites, so a list beats a map.
    static LAST: Mutex<Vec<(&'static Location<'static>, Option<Instant>)>> = Mutex::new(Vec::new());
    let mut sites = LAST.relock();
    let i = sites.iter().position(|(l, _)| *l == at).unwrap_or_else(|| {
        sites.push((at, None));
        sites.len() - 1
    });
    sparse_due(&mut sites[i].1, now)
}

/// Whether forgetting `peer` ends what `phase` shows: its session, or an attempt that may be aimed
/// at it. An attempt aimed at someone else survives; one with no known target (`aimed`) may be this
/// peer. `busy` is whether an attempt or session is running at all.
fn forgetting_ends(phase: &Phase, busy: bool, aimed: Option<PeerId>, peer: PeerId) -> bool {
    match phase {
        Phase::Connected { peer: p, .. } => p.id == peer,
        p => ends_attempt(p) && busy && aimed.is_none_or(|t| t == peer),
    }
}

/// What a peer is told when this device ends its session on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Farewell {
    /// This device just leaves; the peer does not redial.
    Leave,
    /// This device unpaired the peer.
    Forget,
}

/// Ends the running attempt or session on the user's say-so and returns to idle, telling the peer
/// why with `farewell`.
fn disconnect(shared: &Shared, active: &mut Option<AbortOnDrop>, suppressed: &mut bool, farewell: Farewell) {
    // Only ending a live attempt means "leave me alone"; dismissing a Lost or
    // Error screen must not switch off auto-reconnect for every paired device.
    if ends_attempt(&shared.state.borrow().phase) {
        *suppressed = true;
        // Tell the peer this is deliberate, so it does not redial us; or that we unpaired it.
        if let Some(closer) = shared.closer.relock().take() {
            match farewell {
                Farewell::Forget => closer.forget(),
                Farewell::Leave => closer.leave(),
            }
        }
    }
    // The session's `Cleanup` guard is the single owner of swallow-off and release-all; it
    // runs when the aborted future is dropped.
    drop(active.take());
    shared.begin(Phase::Idle);
}

/// Starts a dial in its own task, so a slow peer never blocks Disconnect. `auto` marks
/// an automatic reconnect, whose failures are silent. A paired device is dialed at every one of
/// `addresses`, raced in that order (see [`first_link`]); any other at the first only. `addresses` is never empty.
/// An `expect`ed computer that is no longer paired is not dialed at all: the attempt fails.
fn dial(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    addresses: Vec<SocketAddrV4>,
    side: Option<Side>,
    expect: Option<PeerId>,
    auto: Option<Auto>,
) -> JoinHandle<()> {
    let address = addresses[0];
    log::info(format_args!(
        "dialing {address}{} ({})",
        match addresses.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        },
        if auto.is_some() { "automatic" } else { "manual" }
    ));
    let host = address.ip().to_string();
    // Which one answers is known only once the link is up; an automatic dial shows nothing before then.
    let raced = auto.is_some() || addresses.len() > 1;
    // An automatic dial shows nothing until it reaches the peer, so an unreachable one never flickers
    // the window.
    let generation = shared.begin(match &auto {
        Some(a) => a.restore.clone(),
        None => Phase::Connecting { host, inbound: false },
    });
    // Before connecting: a Forget during the connect must make this attempt stale.
    let trust = shared.book.generation();
    let (node, task_shared) = (node.clone(), shared.clone());
    spawn_session(shared, generation, async move {
        let link = link_to(
            addresses,
            expect,
            || task_shared.pins_and_keys().1,
            |at, peer, key| {
                let node = node.clone();
                async move { node.connect_paired(at, peer, key).await }
            },
            |at| node.connect(at),
        )
        .await;
        // `None`: what is saved for the peer (the right for one never connected). Read once the link is up, as
        // only then is it known which computer answers at a typed address.
        let peer = expect.or_else(|| link.as_ref().ok().map(|l| peer_id(&l.peer_fingerprint())));
        let place = match (side, peer) {
            (None, Some(id)) => task_shared.arrangement(id),
            (side, _) => Arrangement::Side(side.unwrap_or(Side::Right)),
        };
        if let (true, Ok(l)) = (raced, &link) {
            // The address that answered, of all those dialed.
            let host = l.remote_address().ip().to_string();
            task_shared.set(generation, Phase::Connecting { host, inbound: false }, None);
        }
        Dial::new(task_shared, generation, trust, auto)
            .run(link, place, Direction::Outbound, expect)
            .await;
    })
}

/// How many announced addresses of a paired device are raced together, on each turn that is not the
/// address that worked last. Anyone on the network can add addresses to an announcement, so they are
/// raced in batches: each forged one that stays silent costs a quarter of a second (`RACE_STAGGER`), and
/// none is dropped.
///
/// Not part of the stable API: Overdesk Pro's controller dials in batches of the same size.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub const ANNOUNCED_AT_ONCE: usize = 8;

/// Where the user's Connect to a paired computer goes, raced: the address that worked last (`good`), then the one
/// `typed`, then the first batch of the other `announced` ones, each once. So a forged address announced first cannot
/// make every press fail.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn manual_addresses<A: Copy + Eq>(good: Option<A>, typed: Option<A>, announced: &[A]) -> Vec<A> {
    let mut addresses: Vec<A> = good.into_iter().chain(typed).collect();
    addresses.dedup();
    let limit = addresses.len() + ANNOUNCED_AT_ONCE;
    for &at in announced {
        if addresses.len() < limit && !addresses.contains(&at) {
            addresses.push(at);
        }
    }
    addresses
}

/// Whether the automatic dial after `strikes` failures in a row goes to the address that worked last (when
/// there is one), as against a batch of the announced ones: every second turn, starting with the first.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn good_turn(strikes: u32) -> bool {
    strikes.is_multiple_of(2)
}

/// The addresses one automatic dial to a device tries, and whether the list goes on after them
/// (`cycling`): the one that worked last (`good`) on every second turn, and otherwise the next batch
/// of the announced ones, starting again once every batch has had a turn. `strikes` is how many
/// dials have failed since one worked; `fallback` is used when nothing is announced.
///
/// Overdesk Pro's controller calls this too, so the rotation is the same in both.
pub fn auto_addresses<A: Copy + Eq>(strikes: u32, good: Option<A>, announced: &[A], fallback: A) -> (Vec<A>, bool) {
    // With an address that worked, the announced ones get every second turn. Each turn takes the
    // next batch, and the list starts again once every batch has had one.
    let batches = announced.len().div_ceil(ANNOUNCED_AT_ONCE).max(1);
    let turn = if good.is_some() { strikes / 2 } else { strikes } as usize % batches;
    let good_turn = good.is_some() && good_turn(strikes);
    let addresses = match good {
        Some(at) if good_turn => vec![at],
        // Otherwise the next batch of announced ones, raced, so each forged address costs a
        // fraction of a handshake: one that worked may have gone stale (a new lease, or one saved
        // before a restart), and forged ones sorted first must not hide the real one.
        _ if !announced.is_empty() => announced
            .iter()
            .copied()
            .skip(turn * ANNOUNCED_AT_ONCE)
            .take(ANNOUNCED_AT_ONCE)
            .collect(),
        _ => vec![fallback],
    };
    // The address that worked is tried between announced batches, so its failure never waits while
    // one follows, even when it is announced too.
    (
        addresses,
        if good_turn {
            !announced.is_empty()
        } else {
            turn + 1 < batches
        },
    )
}

/// How long [`first_link`] gives a dial to its peer before it starts the next. Two addresses of one computer
/// (Ethernet and Wi-Fi) both answer, and two handshakes at once could leave each side keeping a different
/// link; a dial that has not answered by then is most likely to a silent address.
const RACE_STAGGER: Duration = Duration::from_millis(250);

/// The first of `dials` to connect. They start in order, the next one `RACE_STAGGER` after the last or at once
/// when one fails, and run side by side; the rest are dropped, which aborts them. When none connects, the last
/// error to come back, except that what a device answered ([`NetError::NotThePairedDevice`] or
/// [`NetError::Refused`]) is not replaced by a later failure: it says more than a silent address does.
async fn first_link<Fut>(dials: impl IntoIterator<Item = Fut>) -> Result<Link, NetError>
where
    Fut: Future<Output = Result<Link, NetError>> + Send + 'static,
{
    let mut dials = dials.into_iter().peekable();
    let mut tries = tokio::task::JoinSet::new();
    let mut failed = NetError::Io("no address to dial".into());
    loop {
        match dials.next() {
            Some(dial) => {
                tries.spawn(dial);
            }
            None if tries.is_empty() => return Err(failed),
            None => {}
        }
        tokio::select! {
            Some(tried) = tries.join_next() => match tried {
                Ok(Ok(link)) => return Ok(link),
                Ok(Err(e)) => {
                    if !matches!(failed, NetError::NotThePairedDevice | NetError::Refused(_)) {
                        failed = e;
                    }
                }
                Err(e) => log::warn(format_args!("a dial's task failed: {e}")),
            },
            () = tokio::time::sleep(RACE_STAGGER), if dials.peek().is_some() => {}
        }
    }
}

/// Connects the dial of a controller to `addresses` (never empty), and decides whom it may reach.
///
/// A paired device `expect`ed is raced over all of them, its certificate checked in the handshake, before ours is
/// sent. One forgotten since it was picked is not dialed at all: whatever answers would get our certificate.
///
/// With no device in mind (typed, or from the command line) only the first address is dialed. A paired device
/// shows its certificate only to a dial that carries its pairing's key, so every keyed pin is tried, a few at a
/// time (a wrong one aborts at the first reply). A device that answers to none of them is dialed plainly, to
/// pair; one that does not answer at all costs one timeout.
///
/// `keyed` reads the pins, without the devices being forgotten. A Forget made after that reading is the caller's
/// to act on.
///
/// Not part of the stable API: Overdesk Pro's controller dials through it too.
///
/// # Errors
///
/// [`NetError::Untrusted`] for an expected device that is no longer paired, else what the dials failed with.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub async fn link_to<A: Copy, Paired, Plain>(
    addresses: Vec<A>,
    expect: Option<PeerId>,
    keyed: impl FnOnce() -> Arc<PinMap>,
    connect_paired: impl Fn(A, Fingerprint, Option<PairKey>) -> Paired,
    connect: impl FnOnce(A) -> Plain,
) -> Result<Link, NetError>
where
    Paired: Future<Output = Result<Link, NetError>> + Send + 'static,
    Plain: Future<Output = Result<Link, NetError>>,
{
    let pins = keyed();
    if let Some(id) = expect {
        let Some((peer, key)) = pin_of(&pins, id) else {
            return Err(NetError::Untrusted);
        };
        // Owned: a borrowing iterator lives across the race's awaits and is not `Send` for every lifetime.
        return first_link(addresses.into_iter().map(|at| connect_paired(at, peer, key))).await;
    }
    let address = addresses[0];
    let keyed = pins.iter().filter_map(|(fp, key)| Some((*fp, (*key)?)));
    match first_keyed(keyed, |peer, key| connect_paired(address, peer, Some(key))).await? {
        Some(link) => Ok(link),
        None => connect(address).await,
    }
}

/// How many keyed dials [`first_keyed`] runs at once. A listener refuses more than [`MAX_HANDSHAKES_PER_IP`]
/// handshakes from one address, and one refused may be the one with the right key. One slot stays free, for a
/// wrong dial whose end has not reached the listener yet.
const KEYED_AT_ONCE: usize = MAX_HANDSHAKES_PER_IP - 1;

/// The first of `connect(peer, key)` over every keyed pin to succeed, `KEYED_AT_ONCE` of them running at a
/// time. More start only once a device has answered, so a dead address costs one timeout however many are
/// paired. `None` when there are no keyed pins, or when a device answered that is none of them: worth a
/// plain dial. Dropping the set aborts the dials still running.
/// [`link_to`] uses it.
///
/// # Errors
///
/// The last dial's error when nothing answered as another device: a plain dial would only fail again.
async fn first_keyed<F, Fut>(
    keyed: impl IntoIterator<Item = (Fingerprint, PairKey)>,
    connect: F,
) -> Result<Option<Link>, NetError>
where
    F: Fn(Fingerprint, PairKey) -> Fut,
    Fut: Future<Output = Result<Link, NetError>> + Send + 'static,
{
    // Collected, so the future does not hold the caller's iterator while it waits.
    let mut keyed = keyed.into_iter().collect::<Vec<_>>().into_iter();
    let mut tries = tokio::task::JoinSet::new();
    for (peer, key) in keyed.by_ref().take(KEYED_AT_ONCE) {
        tries.spawn(connect(peer, key));
    }
    let (mut answered, mut failed) = (false, None);
    while let Some(tried) = tries.join_next().await {
        match tried {
            Ok(Ok(link)) => return Ok(Some(link)),
            Ok(Err(NetError::NotThePairedDevice)) => answered = true,
            Ok(Err(e)) => failed = Some(e),
            Err(e) => log::warn(format_args!("a dial's task failed: {e}")),
        }
        if answered {
            for (peer, key) in keyed.by_ref().take(KEYED_AT_ONCE - tries.len()) {
                tries.spawn(connect(peer, key));
            }
        }
    }
    match failed {
        Some(e) if !answered => Err(e),
        _ => Ok(None),
    }
}

/// Runs a session future under a supervisor: if it panics, the UI gets an error screen
/// instead of staying on the last phase forever. Aborting the returned handle aborts the session.
fn spawn_session(
    shared: &Arc<Shared>,
    generation: u64,
    session: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    let shared = shared.clone();
    supervise(session, move || {
        shared.set(generation, Phase::Error(SESSION_PANICKED.into()), None);
    })
}

/// What the user reads when a session task panicked.
#[doc(hidden)]
pub const SESSION_PANICKED: &str = "Something went wrong inside Overdesk. Please connect again.";

/// Runs `session` as a task that `on_panic` hears of if it panics, so the screen does not stay on the last
/// phase for good. Aborting the returned handle aborts the session too.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn supervise(
    session: impl Future<Output = ()> + Send + 'static,
    on_panic: impl FnOnce() + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut inner = AbortOnDrop(tokio::spawn(session));
        if let Err(e) = (&mut inner.0).await
            && e.is_panic()
        {
            log::warn(format_args!("a supervised task panicked: {e}"));
            on_panic();
        }
    })
}

#[cfg(test)]
mod tests;
