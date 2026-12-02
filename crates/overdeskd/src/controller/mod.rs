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
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_net::discovery::rid::today;
use overdesk_net::discovery::{Advertiser, Browser, Mdns};
use overdesk_net::pairing::peer_id;
use overdesk_net::store::Store;
use overdesk_net::sync::Relock;
use overdesk_net::transport::{CloseReason, DialNames, Link, NetError, Node};
use overdesk_proto::PeerId;
use overdesk_proto::log;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::Platform;
use crate::task::AbortOnDrop;
use dial::{Auto, Dial};
use persist::{load_peers, load_side};
use shared::Shared;
pub use shared::pins_or_warn;
use trust::{Direction, PinBook};

pub use dial::{RETRY_AFTER, RETRY_AFTER_UNEXPECTED, VPN_HINT, dial_failed, session_me, setup_text};
pub use model::{
    AppState, Command, Config, DeskPair, NearbyDevice, PAIRING_WINDOW, PairedDevice, PeerView, Phase, ScreenView, Side,
    StartError, UnknownSide, ends_attempt,
};
pub use nearby::{apply, auto_target, kind_name, nearby_list, paired_list, pick};

/// How long without a session before the higher id dials too, for the case where the lower one
/// cannot be reached from outside (a firewall that drops inbound UDP) and never gets through.
const HIGHER_DIALS_AFTER: Duration = Duration::from_secs(30);

/// How long an automatic dial that has started holds off another to the same peer, until it fails
/// (which sets the real backoff) or the session starts (which clears it).
const DIAL_HOLD: Duration = Duration::from_secs(15);

/// How many inbound links that passed setup may wait for the controller to claim them.
const CLAIMS_QUEUED: usize = 8;

/// Starts the controller. Returns its command sender and live state.
pub async fn spawn<P: Platform + Clone + Sync>(
    config: Config,
    platform: P,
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
        config.me,
        config.admit,
        platform,
    ));
    // The real certificate goes to a paired device that proves its key and to anyone while pairing is
    // open; every other dialer gets a throwaway one, so the permanent id stays hidden.
    {
        let (shared, local, names) = (shared.clone(), identity.fingerprint(), Mutex::new(DialNames::default()));
        node.set_gate(move |name| {
            shared.window.allowed() || names.relock().knows(today(), &local, &shared.pins_and_keys().1, name)
        });
    }
    // Devices paired in an earlier run are listed before anything is heard.
    shared.refresh_nearby();
    // A device that cannot use mDNS (no interface) has no nearby list; it is told so.
    let started = config.discovery.then(|| -> Result<_, String> {
        let port = node.local_addr().map_err(|e| e.to_string())?.port();
        let fp = identity.fingerprint();
        let mdns = Mdns::start().map_err(|e| e.to_string())?;
        let advertiser =
            Advertiser::start(&mdns, &fp, &shared.me.name, shared.me.os, port).map_err(|e| e.to_string())?;
        let (browser, changes) = Browser::start(&mdns).map_err(|e| e.to_string())?;
        // The name is announced only while pairing is open; the task ends when the state is dropped.
        let pairable = advertiser.pairable();
        shared.book.announce_to(pairable.clone());
        let mut open = shared.state.subscribe();
        tokio::spawn(async move {
            let mut was = false;
            while open.changed().await.is_ok() {
                let now = open.borrow_and_update().pairing_open;
                if std::mem::replace(&mut was, now) != now {
                    pairable.set(now);
                }
            }
        });
        let shared = shared.clone();
        // Ends when the browser drops with the controller and closes the channel.
        std::thread::spawn(move || {
            while let Ok(change) = changes.recv() {
                shared.on_change(change);
            }
        });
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
        weak.upgrade()
            .map(|shared| text.map(|t| shared.notify(t.into())))
            .is_some()
    })));
    tokio::spawn(async move {
        let _notices = notices;
        control(Arc::new(node), shared, rx, peer_id(&identity.fingerprint())).await;
        drop(discovery); // announced and browsing for exactly as long as the controller runs
    });
    Ok((commands, state_rx))
}

/// Hands each platform notice (see [`crate::native::notices`]) to `deliver` (`None`: the notice
/// was cleared) until it answers false, which it does once the controller is gone.
#[doc(hidden)]
pub async fn forward_notices(mut deliver: impl FnMut(Option<&'static str>) -> bool) {
    let mut notices = crate::native::notices();
    while notices.changed().await.is_ok() {
        if !deliver(*notices.borrow_and_update()) {
            return;
        }
    }
}

/// The controller's main loop state: at most one session task runs at a time.
struct Supervisor<P> {
    /// The listening socket and dialer.
    node: Arc<Node>,
    /// State shared with the session tasks.
    shared: Arc<Shared<P>>,
    /// The running attempt or session (one at a time); a finished handle counts as idle (it ended on its own).
    active: Option<AbortOnDrop>,
    /// Set by a local Disconnect; only a manual Connect lifts it.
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

impl<P: Platform + Clone + Sync> Supervisor<P> {
    /// Whether an attempt or session is running.
    fn busy(&self) -> bool {
        self.active.as_ref().is_some_and(|h| !h.0.is_finished())
    }

    /// Whether the running task may be displaced by the user's Connect or an inbound link: an
    /// unpaired device's attempt (still connecting or pairing), so a stranger stalling at the code
    /// does not keep the one supervisor slot, or an automatic dial, which is invisible (the phase
    /// stays Idle or Lost) and only this one can run then.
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
        self.busy()
            && matches!(
                self.shared.state.borrow().phase,
                Phase::Idle | Phase::Lost { .. } | Phase::Error(_)
            )
    }

    /// Dials the paired device that should be reconnected to, if any. Does nothing while a
    /// session runs or pairing or connecting is under way, or after the user disconnected; it also dials from Idle, Lost and Error.
    fn auto_dial(&mut self, my_id: PeerId) {
        let picked = {
            let state = self.shared.state.borrow();
            if matches!(state.phase, Phase::Connected { .. }) {
                return;
            }
            // An error screen waits for the user, but the computers already paired keep reconnecting behind it.
            if self.suppressed || !matches!(state.phase, Phase::Idle | Phase::Lost { .. } | Phase::Error(_)) {
                return;
            }
            let now = Instant::now();
            pick(
                my_id,
                &state.nearby,
                &self.shared.retry_after.relock(),
                &self.shared.left.relock(),
                now,
                self.down_since.is_some_and(|t| now >= t + HIGHER_DIALS_AFTER),
            )
            .map(|t| (t, state.phase.clone()))
        };
        if let Some((t, restore)) = picked {
            // Another computer's automatic dial is under way: let it finish instead of aborting it.
            if self.auto_dialing() && self.aimed.is_some_and(|a| a != t.id) {
                return;
            }
            self.shared
                .retry_after
                .relock()
                .insert(t.id, Instant::now() + DIAL_HOLD);
            let good = self.shared.good.relock().get(&t.id).copied();
            let address = good.unwrap_or(t.address);
            self.aimed = Some(t.id);
            self.stranger = false;
            let auto = Auto {
                peer: t.id,
                restore,
                stale: address != t.address,
            };
            self.active = Some(AbortOnDrop(dial(
                &self.node,
                &self.shared,
                address,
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
        self.auto_dial(my_id);
    }

    /// Carries out one UI command.
    fn command(&mut self, cmd: Command) {
        let shared = &self.shared;
        match cmd {
            Command::Connect { address, side, expect } if !self.busy() || self.displaceable() => {
                self.suppressed = false;
                shared.left.relock().clear();
                shared.reset_backoff(expect);
                self.aimed = expect;
                self.stranger = false;
                self.active = Some(AbortOnDrop(dial(&self.node, shared, address, side, expect, None)));
            }
            // Already in a session: the UI only offers Connect when idle, and
            // replacing a live session's screen with an error would hide it.
            Command::Connect { .. } => {}
            Command::Answer { code, matches } => {
                // Only the code the user saw: a click on an old prompt is ignored.
                // Set before the answer is sent: the dial reads it as soon as it hears a "no".
                shared.declined_here.store(!matches, Ordering::SeqCst);
                if !shared.window.answer(Some(code), matches) {
                    shared.declined_here.store(false, Ordering::SeqCst);
                }
            }
            Command::AllowPairing(open) => {
                let until = open.then(|| tokio::time::Instant::now() + PAIRING_WINDOW);
                shared.set_pairing(until);
                // One timer at a time: a new one replaces (and aborts) the last.
                self.pairing_timer = until.map(|deadline| {
                    let shared = shared.clone();
                    AbortOnDrop(tokio::spawn(async move {
                        tokio::time::sleep_until(deadline).await;
                        // Only the window this timer opened: a later one has its own timer.
                        if shared.window.closes_at(deadline) {
                            shared.set_pairing(None);
                        }
                    }))
                });
            }
            Command::DismissNotice => {
                shared.state.send_if_modified(|s| s.notice.take().is_some());
            }
            Command::Disconnect => {
                log::info("disconnect requested by the user");
                let was = self.suppressed;
                let pairing = matches!(shared.state.borrow().phase, Phase::Pairing { .. });
                disconnect(shared, &mut self.active, &mut self.suppressed, Farewell::Leave);
                // Cancelling a pairing is not "leave me alone" for the computers already paired.
                if pairing {
                    self.suppressed = was;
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
        // An automatic dial shows no phase until it has connected, hence Idle and Lost count too.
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
        // Show the attempt right away, so a stalled inbound setup is not invisible.
        self.aimed = None;
        self.stranger = !pinned;
        log::info(format_args!("incoming connection from {}", link.remote_address().ip()));
        let generation = self.shared.begin(Phase::Connecting {
            host: link.remote_address().ip().to_string(),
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
async fn control<P: Platform + Clone + Sync>(
    node: Arc<Node>,
    shared: Arc<Shared<P>>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    my_id: PeerId,
) {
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
    // covers every announcement, session end and command; a network change) and sleeps until the
    // next backoff ends. With nobody paired in view it does not wake at all.
    let mut phase = ctl.shared.state.subscribe();
    loop {
        let connected = matches!(phase.borrow_and_update().phase, Phase::Connected { .. });
        ctl.down_since = if connected {
            None
        } else {
            Some(ctl.down_since.unwrap_or_else(Instant::now))
        };
        if connected {
            // As `auto_dial` used to find out at a tick: the user wants these two together.
            ctl.suppressed = false;
        } else {
            ctl.auto_dial(my_id);
        }
        let retry_at = (!connected)
            .then(|| {
                let now = Instant::now();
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
                *t > Instant::now()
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
                    // Inbound setup failures are never published: any LAN host can cause them.
                    let link = match setup.await {
                        Ok(link) => link,
                        Err(e) => return log_sparse(|| format!("inbound setup failed: {e}")),
                    };
                    let pinned = shared.pins().contains(&link.peer_fingerprint());
                    if !pinned && !shared.window.admit(link.remote_address()) {
                        // Deny by default: no prompt, no state change, nothing to probe.
                        log_sparse(|| format!("refused {}: not paired, pairing closed", link.remote_address().ip()));
                        // An open window that is delayed says so, at most every SPARSE (any host can cause it).
                        if let Some(left) = shared.window.delay_left(link.remote_address().ip())
                            && sparse_due(&mut NOTICED.relock(), Instant::now())
                        {
                            shared.notify(trust::delay_notice(left));
                        }
                        link.close(shared.window.refusal(link.remote_address().ip()));
                        return;
                    }
                    if let Err(TrySendError::Full(link) | TrySendError::Closed(link)) = claims.try_send(link) {
                        link.close(CloseReason::Busy);
                    }
                });
            }
            Some(link) = claims.recv() => ctl.claim(link, my_id),
        }
    }
    // The UI is gone: free the port rather than wait for every link handle to drop.
    ctl.node.close();
}

/// How long the lines any host on the network can cause (a junk handshake, a refused stranger) stay quiet after one.
const SPARSE: Duration = Duration::from_secs(30);

/// When the user was last told that pairing is delayed.
static NOTICED: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether a line of that kind may be written at `now`, given when one last was; if so, notes it.
#[doc(hidden)]
pub fn sparse_due(last: &mut Option<Instant>, now: Instant) -> bool {
    let due = last.is_none_or(|t| now >= t + SPARSE);
    if due {
        *last = Some(now);
    }
    due
}

/// Logs the line from `line` at most once every [`SPARSE`], whoever caused it: a stranger who changes
/// address on every attempt must not fill the log. The rest are dropped, not counted.
fn log_sparse(line: impl FnOnce() -> String) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if sparse_due(&mut LAST.relock(), Instant::now()) {
        log::info(line());
    }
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
fn disconnect<P: Platform + Clone + Sync>(
    shared: &Shared<P>,
    active: &mut Option<AbortOnDrop>,
    suppressed: &mut bool,
    farewell: Farewell,
) {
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
/// an automatic reconnect, whose failures are silent.
fn dial<P: Platform + Clone + Sync>(
    node: &Arc<Node>,
    shared: &Arc<Shared<P>>,
    address: SocketAddrV4,
    side: Option<Side>,
    expect: Option<PeerId>,
    auto: Option<Auto>,
) -> JoinHandle<()> {
    log::info(format_args!(
        "dialing {address} ({})",
        if auto.is_some() { "automatic" } else { "manual" }
    ));
    let host = address.ip().to_string();
    // An automatic dial shows nothing until it reaches the peer, so an unreachable one never flickers
    // the window.
    let generation = shared.begin(match &auto {
        Some(a) => a.restore.clone(),
        None => Phase::Connecting { host: host.clone() },
    });
    // Before connecting: a Forget during the connect must make this attempt stale.
    let trust = shared.book.generation();
    let (node, task_shared) = (node.clone(), shared.clone());
    spawn_session(shared, generation, async move {
        // `None`: the side saved for the peer, read on the blocking pool.
        let side = match (side, expect) {
            (Some(side), _) => side,
            (None, Some(id)) => {
                let (dir, id) = (task_shared.dir.clone(), id);
                tokio::task::spawn_blocking(move || load_side(&dir, &id))
                    .await
                    .unwrap_or(Side::Right)
            }
            (None, None) => Side::Right,
        };
        // A paired device's certificate is checked in the handshake, before ours is sent.
        let link = match expect.and_then(|id| task_shared.pin_of(id)) {
            Some((peer, key)) => node.connect_paired(address, peer, key).await,
            None => typed(&node, &task_shared, address).await,
        };
        if auto.is_some() && link.is_ok() {
            task_shared.set(generation, Phase::Connecting { host }, None);
        }
        Dial::new(task_shared, generation, trust, auto)
            .run(link, side, Direction::Outbound, expect)
            .await;
    })
}

/// Dials an address with no device in mind (typed, or from the command line). A paired device only shows
/// its certificate to a dial that carries its pairing's key, so each keyed pin is tried first (each wrong
/// one aborts at the first reply); none answering means a new device, dialed plainly to pair.
async fn typed<P: Platform + Clone + Sync>(
    node: &Node,
    shared: &Shared<P>,
    address: SocketAddrV4,
) -> Result<Link, NetError> {
    let (_, keyed) = shared.pins_and_keys();
    for (peer, key) in keyed.iter().filter_map(|(fp, key)| Some((*fp, (*key)?))) {
        if let Ok(link) = node.connect_paired(address, peer, Some(key)).await {
            return Ok(link);
        }
    }
    node.connect(address).await
}

/// Runs a session future under a supervisor: if it panics, the UI gets an error screen
/// instead of staying on the last phase forever. Aborting the returned handle aborts the session.
fn spawn_session<P: Platform + Clone + Sync>(
    shared: &Arc<Shared<P>>,
    generation: u64,
    session: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    let shared = shared.clone();
    tokio::spawn(async move {
        let mut inner = AbortOnDrop(tokio::spawn(session));
        if let Err(e) = (&mut inner.0).await
            && e.is_panic()
        {
            log::warn(format_args!("session task panicked: {e}"));
            shared.set(
                generation,
                Phase::Error("Something went wrong inside Overdesk. Please connect again.".into()),
                None,
            );
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Silent;
    use overdesk_core::engine::Mode;
    use overdesk_net::transport::NetError;
    use overdesk_proto::Os;
    use std::net::Ipv4Addr;
    use std::sync::atomic::Ordering;

    use super::model::PeerView;

    const ME: PeerId = PeerId([1; 16]);
    const OTHER: PeerId = PeerId([2; 16]);

    fn connected_to(id: PeerId) -> Phase {
        Phase::Connected {
            peer: PeerView {
                id,
                name: "peer".into(),
                os: Os::Linux,
                features: 0,
            },
            mode: Mode::Local,
        }
    }

    fn connecting() -> Phase {
        Phase::Connecting {
            host: "127.0.0.1".into(),
        }
    }

    #[test]
    fn forgetting_ends_only_what_may_involve_that_peer() {
        // A session with the peer ends; one with another computer does not, whatever was aimed at.
        assert!(forgetting_ends(&connected_to(ME), true, None, ME));
        assert!(!forgetting_ends(&connected_to(OTHER), true, Some(ME), ME));
        // An attempt aimed at the peer, or at no one known yet, ends; one aimed elsewhere survives.
        assert!(forgetting_ends(&connecting(), true, Some(ME), ME));
        assert!(forgetting_ends(&connecting(), true, None, ME));
        assert!(!forgetting_ends(&connecting(), true, Some(OTHER), ME));
        // Nothing running, or a screen that is not an attempt: nothing to end.
        assert!(!forgetting_ends(&connecting(), false, None, ME));
        assert!(!forgetting_ends(&Phase::Idle, true, None, ME));
        assert!(!forgetting_ends(&Phase::Lost { peer: "x".into() }, true, None, ME));
    }

    /// A [`Shared`] on a fresh folder, and a receiver of what it publishes.
    fn shared(name: &str) -> (Shared<Silent>, watch::Receiver<AppState>) {
        let dir = std::env::temp_dir().join(format!("overdesk-ctl-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).expect("store");
        let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
        let mut shared = Shared::new(
            dir.clone(),
            state,
            PinBook::new(dir, Arc::new(store)),
            Ok(Default::default()),
            crate::Me {
                name: "me".into(),
                os: Os::Linux,
                width: 1,
                height: 1,
                features: 0,
            },
            None,
            Silent,
        );
        shared.vpn = || false;
        (shared, rx)
    }

    #[tokio::test]
    async fn only_the_newest_generation_may_write_the_phase() {
        let (shared, rx) = shared("generation");
        let old = shared.begin(connecting());
        shared.set(old, Phase::Error("first".into()), None);
        assert_eq!(rx.borrow().phase, Phase::Error("first".into()));
        let new = shared.begin(Phase::Idle);
        assert_ne!(old, new);
        shared.set(old, Phase::Error("stale".into()), None);
        assert_eq!(
            rx.borrow().phase,
            Phase::Idle,
            "a session that outlived its abort wrote nothing"
        );
        shared.set(new, connecting(), None);
        assert_eq!(rx.borrow().phase, connecting());
    }

    #[test]
    fn a_line_any_host_can_cause_is_written_once_per_quiet_period() {
        let (mut last, t0) = (None, Instant::now());
        assert!(sparse_due(&mut last, t0));
        assert!(!sparse_due(&mut last, t0 + SPARSE - Duration::from_secs(1)));
        assert!(sparse_due(&mut last, t0 + SPARSE));
    }

    #[tokio::test]
    async fn disconnecting_means_leave_me_alone_only_for_a_live_attempt() {
        for (phase, ends) in [
            (connecting(), true),
            (connected_to(ME), true),
            (Phase::Idle, false),
            (Phase::Lost { peer: "x".into() }, false),
            (Phase::Error("x".into()), false),
        ] {
            let (shared, rx) = shared("disconnect");
            // With no link to say goodbye on, either farewell must behave the same.
            for farewell in [Farewell::Leave, Farewell::Forget] {
                let generation = shared.begin(phase.clone());
                let mut active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
                let mut suppressed = false;
                disconnect(&shared, &mut active, &mut suppressed, farewell);
                assert_eq!(suppressed, ends, "{phase:?} {farewell:?}");
                assert!(active.is_none(), "the task is aborted either way");
                assert_eq!(rx.borrow().phase, Phase::Idle);
                shared.set(generation, connecting(), None);
                assert_eq!(rx.borrow().phase, Phase::Idle, "the old attempt can no longer write");
            }
        }
    }

    /// A supervisor with a paired, nearby `OTHER` (the higher id, so this device dials) that is
    /// backing off for an hour, in `phase`; `name` keeps parallel tests' folders apart.
    fn backing_off(name: &str, phase: Phase) -> (Supervisor<Silent>, watch::Receiver<AppState>) {
        let (shared, rx) = shared(name);
        let peer = NearbyDevice {
            name: "peer".into(),
            os: Os::Linux,
            address: "127.0.0.1:9".parse().unwrap(),
            id: OTHER,
            paired: true,
        };
        shared.state.send_modify(|s| {
            s.phase = phase;
            s.nearby = vec![peer];
        });
        shared
            .retry_after
            .relock()
            .insert(OTHER, Instant::now() + Duration::from_secs(3600));
        let node = Node::bind(
            &overdesk_net::transport::Identity::generate().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let sup = Supervisor {
            node: Arc::new(node),
            shared: Arc::new(shared),
            active: None,
            suppressed: false,
            aimed: None,
            stranger: false,
            pairing_timer: None,
            down_since: None,
        };
        (sup, rx)
    }

    #[tokio::test]
    async fn closing_pairing_always_closes_even_while_an_inbound_device_stalls_and_one_timer_is_kept() {
        let (mut sup, _rx) = backing_off("pairing", Phase::Idle);
        sup.command(Command::AllowPairing(true));
        assert!(sup.shared.window.allowed());
        // An inbound claim: busy, aimed at nobody known.
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        sup.aimed = None;
        sup.command(Command::AllowPairing(false));
        assert!(
            !sup.shared.window.allowed(),
            "a stranger stalling at the prompt cannot keep the window open"
        );
        assert!(!sup.shared.state.borrow().pairing_open);
        assert!(sup.pairing_timer.is_none());
        // Opening twice leaves one timer, and the first is aborted.
        sup.command(Command::AllowPairing(true));
        let first = sup.pairing_timer.as_ref().map(|t| t.0.abort_handle()).unwrap();
        sup.command(Command::AllowPairing(true));
        tokio::task::yield_now().await;
        assert!(first.is_finished(), "the replaced timer is gone");
    }

    #[tokio::test]
    async fn crossed_dials_end_with_the_higher_ids_link_and_the_lower_ones_dial_aborted() {
        use overdesk_net::transport::Identity;
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (low, high) = if peer_id(&a.fingerprint()) < peer_id(&b.fingerprint()) {
            (a, b)
        } else {
            (b, a)
        };
        let (my_id, their_id) = (peer_id(&low.fingerprint()), peer_id(&high.fingerprint()));
        let (mut sup, rx) = backing_off("crossed", Phase::Idle);
        let low_node = Node::bind(&low, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = low_node.local_addr().unwrap();
        sup.node = Arc::new(low_node);
        sup.shared.book.pin_blocking(high.fingerprint(), None).await.unwrap();
        let high_node = Node::bind(&high, "127.0.0.1:0".parse().unwrap()).unwrap();
        let (dialed, inbound) = tokio::join!(high_node.connect(addr), async {
            sup.node.accept().await.unwrap().await
        });
        let (_dialed, inbound) = (dialed.unwrap(), inbound.unwrap());
        // This computer is dialing the pinned peer; the lower id gives way only when it is the lower.
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        let old = sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap();
        sup.aimed = Some(their_id);
        sup.shared.state.send_modify(|s| s.phase = connecting());
        sup.claim(inbound, PeerId([255; 16]));
        tokio::task::yield_now().await;
        assert!(!old.is_finished(), "the higher id keeps its own dial");
        assert_eq!(sup.aimed, Some(their_id));
        // The same pair, seen from the lower id, which takes the other's link.
        let (_dialed, inbound) = {
            let (d, i) = tokio::join!(high_node.connect(addr), async {
                sup.node.accept().await.unwrap().await
            });
            (d.unwrap(), i.unwrap())
        };
        sup.claim(inbound, my_id);
        tokio::task::yield_now().await;
        assert!(old.is_finished(), "the old dial is aborted");
        assert_eq!(sup.aimed, None);
        assert!(!sup.stranger && sup.busy(), "a pinned peer's link is now the attempt");
        assert!(matches!(rx.borrow().phase, Phase::Connecting { .. }));
    }

    #[tokio::test]
    async fn an_invisible_automatic_dial_yields_unless_aimed_at_the_caller_and_a_stranger_keeps_its_slot() {
        use overdesk_net::transport::Identity;
        let (me, them) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let their_id = peer_id(&them.fingerprint());
        let (mut sup, _rx) = backing_off("auto-yields", Phase::Idle);
        let my_node = Node::bind(&me, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = my_node.local_addr().unwrap();
        sup.node = Arc::new(my_node);
        let their_node = Node::bind(&them, "127.0.0.1:0".parse().unwrap()).unwrap();
        let mut keep = Vec::new();
        let running = |sup: &mut Supervisor<Silent>| {
            sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
            sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap()
        };
        // The higher id (255..) dialing this very peer keeps its dial when the peer dials in at once.
        let (d, inbound) = tokio::join!(their_node.connect(addr), async {
            sup.node.accept().await.unwrap().await
        });
        keep.push(d.unwrap());
        let old = running(&mut sup);
        sup.aimed = Some(their_id);
        sup.claim(inbound.unwrap(), PeerId([255; 16]));
        tokio::task::yield_now().await;
        assert!(!old.is_finished(), "an automatic dial aimed at the caller stays");
        // Aimed at someone else, it gives way to a stranger's link.
        let (d, inbound) = tokio::join!(their_node.connect(addr), async {
            sup.node.accept().await.unwrap().await
        });
        keep.push(d.unwrap());
        sup.aimed = Some(OTHER);
        sup.claim(inbound.unwrap(), PeerId([255; 16]));
        tokio::task::yield_now().await;
        assert!(old.is_finished(), "an invisible dial does not turn a caller away");
        assert!(sup.stranger, "the new link is a stranger's attempt");
        // A stranger stalling at the code is not displaced by another stranger.
        sup.shared.state.send_modify(|s| s.phase = connecting());
        let hold = running(&mut sup);
        let (d, inbound) = tokio::join!(their_node.connect(addr), async {
            sup.node.accept().await.unwrap().await
        });
        keep.push(d.unwrap());
        sup.claim(inbound.unwrap(), PeerId([255; 16]));
        tokio::task::yield_now().await;
        assert!(!hold.is_finished(), "one stranger does not kick another off the prompt");
        // The user's own Connect takes an invisible dial's place too.
        sup.shared.state.send_modify(|s| s.phase = Phase::Idle);
        sup.stranger = false;
        let old = running(&mut sup);
        sup.command(Command::Connect {
            address: "127.0.0.1:9".parse().unwrap(),
            side: Some(Side::Right),
            expect: None,
        });
        tokio::task::yield_now().await;
        assert!(old.is_finished(), "Connect replaces an invisible automatic dial");
    }

    #[tokio::test]
    async fn a_pinned_peer_redialing_while_shown_connected_replaces_its_dead_link() {
        use overdesk_net::transport::Identity;
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (mut sup, _rx) = backing_off("redial-live", Phase::Idle);
        let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = a_node.local_addr().unwrap();
        sup.node = Arc::new(a_node);
        sup.shared.book.pin_blocking(b.fingerprint(), None).await.unwrap();
        let their_id = peer_id(&b.fingerprint());
        let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
        let (dialed, inbound) = tokio::join!(b_node.connect(addr), async { sup.node.accept().await.unwrap().await });
        let (_dialed, inbound) = (dialed.unwrap(), inbound.unwrap());
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        let old = sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap();
        sup.shared.state.send_modify(|s| s.phase = connected_to(their_id));
        sup.claim(inbound, PeerId([255; 16]));
        tokio::task::yield_now().await;
        assert!(
            old.is_finished(),
            "the dead session is replaced, not the new link refused"
        );
        assert!(matches!(sup.shared.state.borrow().phase, Phase::Connecting { .. }));
    }

    #[tokio::test]
    async fn a_strangers_new_address_leaves_no_forgiven_entry() {
        use overdesk_net::discovery::{Change, Nearby};
        let (sup, _rx) = backing_off("stranger-moves", Phase::Idle);
        let at = |port| Nearby {
            id: OTHER,
            name: "x".into(),
            os: Os::Linux,
            address: std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            seen: 0,
        };
        sup.shared.hear(Change::Found(at(1)));
        sup.shared.hear(Change::Found(at(2)));
        assert!(sup.shared.forgiven.relock().is_empty());
    }

    #[tokio::test]
    async fn an_automatic_dial_that_meets_busy_leaves_no_notice_and_no_error() {
        let (sup, rx) = backing_off("busy-silent", Phase::Idle);
        let generation = sup.shared.begin(connecting());
        let auto = Auto {
            peer: OTHER,
            restore: Phase::Idle,
            stale: false,
        };
        Dial::new(sup.shared.clone(), generation, sup.shared.book.generation(), Some(auto))
            .run(
                Err(NetError::Refused(CloseReason::Busy)),
                Side::Right,
                Direction::Outbound,
                Some(OTHER),
            )
            .await;
        let state = rx.borrow();
        assert_eq!((&state.phase, &state.notice), (&Phase::Idle, &None));
    }

    #[tokio::test]
    async fn only_a_first_contact_attempt_can_be_displaced() {
        let (mut sup, _rx) = backing_off("displace", Phase::Idle);
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        let set = |sup: &Supervisor<Silent>, phase| sup.shared.state.send_modify(|s| s.phase = phase);
        set(
            &sup,
            Phase::Connecting {
                host: "10.0.0.9".into(),
            },
        );
        assert!(!sup.displaceable(), "the user's own attempt stays");
        sup.stranger = true;
        assert!(sup.displaceable(), "a stranger's attempt");
        sup.aimed = Some(OTHER);
        sup.stranger = false;
        assert!(!sup.displaceable(), "a dial to a paired peer stays");
        sup.aimed = None;
        sup.stranger = true;
        set(&sup, connected_to(OTHER));
        assert!(!sup.displaceable(), "a live session stays");
        // An automatic dial shows no phase: the user's Connect and any inbound link may take its place.
        sup.stranger = false;
        set(&sup, Phase::Idle);
        assert!(sup.displaceable(), "an invisible automatic dial");
        set(&sup, Phase::Lost { peer: "x".into() });
        assert!(sup.displaceable(), "an automatic dial after a loss");
        sup.active = None;
        assert!(!sup.displaceable(), "nothing running, nothing to displace");
    }

    #[tokio::test]
    async fn a_new_announced_address_ends_that_peers_backoff_only() {
        let (sup, _rx) = backing_off("moved", Phase::Idle);
        let shared = &sup.shared;
        let other = PeerId([8; 16]);
        shared.book.pin_blocking([2; 32], None).await.unwrap(); // OTHER is paired: only a paired device is forgiven
        shared
            .retry_after
            .relock()
            .insert(other, Instant::now() + Duration::from_secs(3600));
        let announce = |id: PeerId, port: u16| {
            overdesk_net::discovery::Change::Found(overdesk_net::discovery::Nearby {
                id,
                name: "peer".into(),
                os: Os::Linux,
                address: SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), port),
                seen: 0,
            })
        };
        shared.hear(announce(OTHER, 9));
        // Heard again after being gone counts as a move too; at most once a minute, like any other.
        shared.forgiven.relock().clear();
        shared
            .retry_after
            .relock()
            .insert(OTHER, Instant::now() + Duration::from_secs(3600));
        shared.hear(announce(OTHER, 9));
        assert!(
            shared.retry_after.relock().contains_key(&OTHER),
            "same address: still backing off"
        );
        shared.hear(announce(OTHER, 10));
        let retry = shared.retry_after.relock();
        assert!(!retry.contains_key(&OTHER), "moved: dial the new address at once");
        assert!(retry.contains_key(&other), "another peer's backoff is untouched");
    }

    #[tokio::test]
    async fn a_network_change_ends_the_backoff_and_redials_at_once() {
        let (mut sup, rx) = backing_off("redial", Phase::Idle);
        sup.auto_dial(ME);
        assert!(!sup.busy(), "still backing off");
        sup.network_changed(ME);
        assert!(sup.busy(), "dialing without waiting for the tick");
        assert_eq!(sup.aimed, Some(OTHER));
        // Only the hold of the dial that just started is left, and nothing is shown until it connects.
        assert!(sup.shared.retry_after.relock()[&OTHER] <= Instant::now() + DIAL_HOLD);
        assert_eq!(
            rx.borrow().phase,
            Phase::Idle,
            "an unreachable computer never flickers the window"
        );
    }

    #[tokio::test]
    async fn a_lost_phase_redials_even_while_the_old_attempt_has_not_finished() {
        let (mut sup, rx) = backing_off("unfinished", Phase::Idle);
        sup.shared.retry_after.relock().clear();
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending())));
        assert!(sup.busy());
        sup.auto_dial(ME);
        assert_eq!(sup.aimed, Some(OTHER), "the wake is not lost");
        assert_eq!(rx.borrow().phase, Phase::Idle);
    }

    #[tokio::test]
    async fn each_failed_automatic_dial_waits_longer_until_something_resets_it() {
        let (sh, rx) = shared("backoff");
        let sh = Arc::new(sh);
        for secs in [5, 10, 20, 40, 60, 60] {
            failed_dial(&sh, true).await;
            let left = sh.retry_after.relock()[&OTHER].saturating_duration_since(Instant::now());
            assert!(
                left <= Duration::from_secs(secs) && left > Duration::from_secs(secs - 2),
                "{secs}: {left:?}"
            );
            assert_eq!(rx.borrow().phase, Phase::Idle, "silent");
        }
        sh.reset_backoff(Some(OTHER));
        failed_dial(&sh, true).await;
        assert_eq!(
            sh.strikes.relock()[&OTHER],
            1,
            "a session, network change or manual Connect starts over"
        );
    }

    #[tokio::test]
    async fn cancelling_a_pairing_does_not_turn_off_reconnecting() {
        let pairing = Phase::Pairing {
            peer: "x".into(),
            code: 1,
        };
        let (mut sup, _rx) = backing_off("cancel-pairing", pairing);
        sup.command(Command::Disconnect);
        assert!(!sup.suppressed);
        sup.shared.begin(connected_to(OTHER));
        sup.command(Command::Disconnect);
        assert!(sup.suppressed, "leaving a live session still means leave me alone");
    }

    #[tokio::test]
    async fn a_network_change_never_touches_a_live_session() {
        let (mut sup, rx) = backing_off("live", connected_to(OTHER));
        sup.network_changed(ME);
        assert!(!sup.busy());
        assert_eq!(rx.borrow().phase, connected_to(OTHER));
    }

    #[tokio::test]
    async fn a_network_change_does_not_override_a_manual_disconnect() {
        let (mut sup, _rx) = backing_off("manual", Phase::Idle);
        sup.suppressed = true;
        sup.network_changed(ME);
        assert!(!sup.busy());
    }

    /// A failed dial to `OTHER`, automatic or manual, with a VPN up or not.
    async fn failed_dial(shared: &Arc<Shared<Silent>>, auto: bool) {
        failed_dial_stale(shared, auto, false).await;
    }

    /// [`failed_dial`], where an automatic one dialed a remembered address, if `stale`.
    async fn failed_dial_stale(shared: &Arc<Shared<Silent>>, auto: bool, stale: bool) {
        let auto = auto.then_some(Auto {
            peer: OTHER,
            restore: Phase::Idle,
            stale,
        });
        let dial = Dial::new(
            shared.clone(),
            shared.begin(Phase::Idle),
            shared.book.generation(),
            auto,
        );
        dial.run(
            Err(NetError::Io("down".into())),
            Side::Right,
            Direction::Outbound,
            Some(OTHER),
        )
        .await;
    }

    #[tokio::test]
    async fn a_failed_remembered_address_is_forgotten_and_the_announced_one_tried_at_once() {
        let (sh, _rx) = shared("stale-good");
        let sh = Arc::new(sh);
        let at = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 1);
        sh.good.relock().insert(OTHER, at);
        failed_dial_stale(&sh, true, true).await;
        assert!(sh.good.relock().is_empty() && sh.retry_after.relock().is_empty());
        failed_dial_stale(&sh, true, false).await;
        assert!(
            sh.retry_after.relock().contains_key(&OTHER),
            "the announced address backs off"
        );
    }

    #[tokio::test]
    async fn a_vpn_hint_is_shown_once_for_automatic_dials_until_a_session_connects() {
        let (mut sh, rx) = shared("vpn-auto");
        sh.vpn = || true;
        let sh = Arc::new(sh);
        failed_dial(&sh, true).await;
        assert_eq!(rx.borrow().notice.as_deref(), Some(VPN_HINT));
        sh.state.send_modify(|s| s.notice = None);
        failed_dial(&sh, true).await;
        assert_eq!(rx.borrow().notice, None, "not again after the user dismissed it");
        sh.vpn_warned.store(false, Ordering::SeqCst); // what a connected session does
        failed_dial(&sh, true).await;
        assert_eq!(rx.borrow().notice.as_deref(), Some(VPN_HINT));
    }

    #[tokio::test]
    async fn a_vpn_hint_ends_a_manual_error_and_never_shows_without_a_vpn() {
        let (mut sh, rx) = shared("vpn-manual");
        sh.vpn = || true;
        let sh = Arc::new(sh);
        failed_dial(&sh, false).await;
        assert!(matches!(&rx.borrow().phase, Phase::Error(m) if m.ends_with(VPN_HINT)));
        assert_eq!(rx.borrow().notice, None);
        let (sh, rx) = shared("no-vpn");
        let sh = Arc::new(sh);
        failed_dial(&sh, true).await;
        failed_dial(&sh, false).await;
        assert_eq!(rx.borrow().notice, None);
        assert!(matches!(&rx.borrow().phase, Phase::Error(m) if !m.contains("VPN")));
    }

    #[tokio::test]
    async fn a_failed_save_tells_the_user_once() {
        let (shared, rx) = shared("saves");
        let failure = || Err(NetError::Io("disk full".into()));
        shared.saved(Ok(()));
        assert_eq!(rx.borrow().notice, None);
        shared.saved(failure());
        let first = rx.borrow().notice.clone();
        assert!(first.is_some());
        shared.state.send_modify(|s| s.notice = None);
        shared.saved(failure());
        assert_eq!(rx.borrow().notice, None, "not again after the user dismissed it");
    }
}
