// SPDX-License-Identifier: AGPL-3.0-only
//! One connection attempt, from a link to the end of its session.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use overdesk_core::engine::Mode;
use overdesk_net::pairing::Fingerprint;
use overdesk_net::session::{Me, SessionError};
use overdesk_net::transport::{CloseReason, Closer, Link, NetError, SETUP_TIMEOUT};
use overdesk_proto::PeerId;
use overdesk_proto::log::{self, short_id};
use overdesk_proto::sync::Relock;
use tokio::time::Instant;

use super::model::{DeskView, PeerView, Phase};
use super::shared::{Shared, backoff};
use super::trust::{Direction, Unpaired, check_expected, pair_with_user};
use crate::run::{Live, run_session};
use crate::session::Seen;
use crate::{Arrangement, DaemonError, Ended, Layout, Session, establish};

/// How long to leave a paired device alone after a failed automatic dial; each failure in a row
/// doubles it (see `backoff`) up to [`RETRY_AFTER_UNEXPECTED`].
pub const RETRY_AFTER: Duration = Duration::from_secs(5);
/// How long after an automatic dial reached the wrong device (stale or spoofed mDNS).
pub const RETRY_AFTER_UNEXPECTED: Duration = Duration::from_secs(60);

/// How long the display and the device name may take to read while a session is set up. The peer waits
/// [`SETUP_TIMEOUT`] for our `Hello`, so it must leave before that. The Pro links use it too.
pub const READ_TIMEOUT: Duration = SETUP_TIMEOUT.saturating_sub(Duration::from_secs(1));

/// What the user reads when a VPN is up and a computer cannot be reached.
pub const VPN_HINT: &str =
    "Your VPN may be blocking your local network. Turn on Allow LAN access (or Local network sharing) in your VPN app.";

/// An automatic dial's context: who it targets and the phase to return to if it fails,
/// so a failed attempt never leaves an error screen.
pub(super) struct Auto {
    /// The paired device being dialed.
    pub(super) peer: PeerId,
    /// The phase the user was on before the attempt (`Idle`, `Lost` or `Error`).
    pub(super) restore: Phase,
    /// Whether the address dialed is a remembered one that differs from every announced one: its
    /// failure says nothing about the announced address, which is tried at once.
    pub(super) stale: bool,
    /// Whether the dial is the address that worked last, between announced batches, or a batch of the
    /// announced ones before every one of them has been tried in this pass: what follows is tried at
    /// once, so addresses a forger sorted first cost a share of one handshake each, not a growing wait.
    /// The wait applies after a full pass.
    pub(super) cycling: bool,
}

/// What the user reads when the other computer left a dial or its `Hello` unanswered.
const DIDNT_ANSWER: &str = "The other computer didn't answer in time.";

/// What a person should read for a failed dial, in place of the transport's wording. Every
/// sentence is this device's own: nothing the peer wrote is ever shown.
fn friendly(e: &NetError) -> &'static str {
    match e {
        NetError::Refused(CloseReason::NotPaired) => {
            "Bring Overdesk's window to the front on the other computer, then try again."
        }
        NetError::Refused(CloseReason::Busy) => "The other computer is busy with another connection.",
        NetError::Refused(CloseReason::PairingPaused) => {
            "The other computer isn't accepting pairing right now. Try again in a few minutes."
        }
        NetError::Refused(CloseReason::NeedsPro) => "Connecting to that device needs Overdesk Pro.",
        NetError::Refused(CloseReason::HelloTimedOut) => DIDNT_ANSWER,
        NetError::Refused(CloseReason::PairingFailed) => "Pairing didn't work. Try again.",
        NetError::Untrusted => "This computer isn't paired with that one. Pair them first.",
        NetError::NotThePairedDevice => {
            "That computer didn't recognise this connection. Check that the date is right on both computers. If you reach it through a port forward or a virtual machine, connect to its own address instead, or pair them again."
        }
        _ => {
            "Couldn't reach the other computer. Check that Overdesk is open there and that both are on the same network."
        }
    }
}

/// What the notice reads on a device whose [`crate::Admit`] hook turned a peer away. Written here, never by
/// the peer. `dialed` is true when this device made the call, so the peer did not try to connect.
fn turned_away(why: CloseReason, dialed: bool) -> &'static str {
    match why {
        CloseReason::NeedsPro if dialed => "That device needs Overdesk Pro to connect to this one.",
        CloseReason::NeedsPro => "A computer without Overdesk Pro tried to connect to this computer.",
        _ => "A device was turned away.",
    }
}

/// What the user reads when the link could not be set up after it came up. A peer that is not
/// the same version of Overdesk, or cannot arrange monitors, is named (its `Hello` name, made
/// safe to show) with the computer to update: a newer peer means this one.
pub fn setup_text(e: &DaemonError) -> String {
    match e {
        DaemonError::Session(SessionError::VersionMismatch { ours, theirs, name }) if theirs > ours => {
            format!("{name} has a newer Overdesk. Update Overdesk on this computer, then try again.")
        }
        DaemonError::Session(SessionError::VersionMismatch { name, .. }) | DaemonError::NeedsUpdate { name } => {
            format!("Update Overdesk on {name}, then try again.")
        }
        _ => "Couldn't connect to the other computer. Try again.".to_owned(),
    }
}

/// What the user reads for a session that could not be set up: the timeout and the transport's failures in
/// their own words ([`dial_failed`], which logs), anything else as [`setup_text`] has it.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn daemon_error_text(e: &DaemonError) -> String {
    match e {
        DaemonError::Session(SessionError::TimedOut) => DIDNT_ANSWER.to_owned(),
        DaemonError::Session(SessionError::Net(e)) => dial_failed(e),
        _ => setup_text(e),
    }
}

/// Runs `f` on the blocking pool for at most `limit`; `fallback` when it takes longer or panics.
/// The thread of a call that hangs stays with it: only the wait is bounded. So that hung calls never pile
/// up on the pool, `busy` is held while `f` runs; a call made meanwhile waits its turn within its own `limit`,
/// so healthy calls that overlap all get a real result, and only a hung one makes the others fall back.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub async fn blocking_within<T: Send + 'static>(
    busy: &Arc<tokio::sync::Mutex<()>>,
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
    fallback: T,
) -> T {
    let deadline = Instant::now() + limit;
    let Ok(held) = tokio::time::timeout_at(deadline, busy.clone().lock_owned()).await else {
        log::warn("a platform reading is still running; using the start-up value");
        return fallback;
    };
    // The guard goes with `f`, so it is let go when `f` returns or panics, not when the wait ends.
    let run = move || {
        let _held = held;
        f()
    };
    match tokio::time::timeout_at(deadline, tokio::task::spawn_blocking(run)).await {
        Ok(Ok(done)) => done,
        _ => {
            log::warn("a platform reading did not finish in time; using the start-up value");
            fallback
        }
    }
}

/// Logs a failed dial once, where it is handled, and returns what the user reads.
pub fn dial_failed(e: &NetError) -> String {
    log::warn(format_args!("connection failed: {e}"));
    friendly(e).to_owned()
}

/// Closes the session's connection when dropped (the session ended, panicked or was aborted), and
/// clears the shared closer unless a newer session owns it by then. It holds its own closer, so a
/// Disconnect that raced the session's start and found none cannot leave the link open.
struct CloseOnDrop<'a>(&'a Shared, u64, Closer);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        if self.0.generation.load(Ordering::SeqCst) == self.1 {
            *self.0.closer.relock() = None;
            *self.0.edits.relock() = None;
        }
        // Closing a link that is already closed changes nothing, so this is always safe.
        self.2.close(CloseReason::Other);
    }
}

/// The screens of `desk` as `WxH at x,y` each: the layout, which says nothing of what is on them.
fn desk_text(desk: &overdesk_proto::Desk) -> String {
    let screens: Vec<String> = desk
        .screens
        .iter()
        .map(|s| format!("{}x{} at {},{}", s.w, s.h, s.x, s.y))
        .collect();
    screens.join("; ")
}

/// One connection attempt, from a link to the end of its session. All state writes are
/// dropped once `generation` is stale.
pub(super) struct Dial {
    /// State shared with the controller.
    shared: Arc<Shared>,
    /// The generation this attempt may publish under.
    generation: u64,
    /// `Some` for an automatic reconnect, whose failures are silent.
    auto: Option<Auto>,
    /// [`PinBook::generation`](super::trust::PinBook::generation) when the attempt began; a Forget since then makes it stale.
    trust: u64,
    /// How long the display and the device name may take to read before the start-up values are announced.
    read_timeout: Duration,
}

impl Dial {
    /// An attempt under `generation`, begun when the trust generation was `trust`.
    pub(super) fn new(shared: Arc<Shared>, generation: u64, trust: u64, auto: Option<Auto>) -> Self {
        Self {
            shared,
            generation,
            auto,
            trust,
            read_timeout: READ_TIMEOUT,
        }
    }

    /// The same attempt with `read_timeout` instead of [`READ_TIMEOUT`], so a test need not wait seconds for a hung read.
    #[cfg(test)]
    fn reading_within(mut self, read_timeout: Duration) -> Self {
        self.read_timeout = read_timeout;
        self
    }

    /// Publishes `phase`, with a new Desk view if given.
    fn set(&self, phase: Phase, desk: Option<DeskView>) {
        self.shared.set(self.generation, phase, desk);
    }

    /// Publishes `phase` and a notice in one update.
    fn set_noticing(&self, phase: Phase, notice: String) {
        self.shared.set_noticing(self.generation, phase, None, Some(notice));
    }

    /// Publishes an error screen.
    fn error(&self, msg: String) {
        self.set(Phase::Error(msg), None);
    }

    /// Reports a failed dial: an error screen, or for an automatic one a quiet retreat that
    /// leaves the peer alone for [`backoff`] (at least `wait`).
    fn fail(&self, msg: String, wait: Duration) {
        // An automatic retry every few seconds would fill the log; its raw error is logged once already.
        if self.auto.is_none() {
            log::info(format_args!("attempt failed: {msg}"));
        }
        match &self.auto {
            None => self.error(msg),
            Some(a) => {
                let strikes = {
                    let mut all = self.shared.strikes.relock();
                    let n = all.entry(a.peer).or_insert(0);
                    *n = n.saturating_add(1);
                    *n
                };
                if a.stale || a.cycling {
                    // The dial's own hold goes: the next announced address is tried at once.
                    self.shared.retry_after.relock().remove(&a.peer);
                } else {
                    let until = Instant::now() + backoff(strikes, wait);
                    self.shared.retry_after.relock().insert(a.peer, until);
                }
                self.set(a.restore.clone(), None);
                // The phase may not have changed, so the loop is told to sleep until the backoff ends.
                self.shared.backoff_set.notify_one();
            }
        }
    }

    /// [`Dial::fail`] for a computer that could not be reached, adding [`VPN_HINT`] while a VPN is up:
    /// to a manual dial's error, and once (until a session connects) as a notice for an automatic one to a
    /// computer announced here. One reached only by address may be on another network, where the hint is wrong.
    fn unreachable(&self, msg: String, wait: Duration) {
        let shared = &self.shared;
        let vpn = (shared.vpn)();
        let announced = |a: &Auto| shared.found.relock().contains_key(&a.peer);
        if vpn && self.auto.as_ref().is_some_and(announced) && !shared.vpn_warned.swap(true, Ordering::SeqCst) {
            shared.notify(VPN_HINT.to_owned());
        }
        // Not at the address it announced either (a stale one says nothing about that).
        if let Some(a) = self.auto.as_ref().filter(|a| !a.stale) {
            shared.drop_gone(a.peer);
        }
        self.fail(
            if vpn && self.auto.is_none() {
                format!("{msg} {VPN_HINT}")
            } else {
                msg
            },
            wait,
        );
    }

    /// Pairs if needed, establishes the Desk, runs until the peer is lost.
    /// `Inbound` connections from unknown devices pair only while pairing is open. A dial with
    /// `expect` set connects only to a pinned peer with that id and never falls back to
    /// pairing. An automatic dial that fails restores the previous phase and backs off
    /// instead of showing an error.
    pub(super) async fn run(
        self,
        link: Result<Link, NetError>,
        place: impl Into<Arrangement>,
        direction: Direction,
        expect: Option<PeerId>,
    ) {
        let mut link = match link {
            Ok(l) => l,
            // The other computer answered and said no, or was not dialed: a VPN is not the cause, so no VPN hint.
            Err(e @ (NetError::Refused(_) | NetError::NotThePairedDevice | NetError::Untrusted)) => {
                return self.fail(dial_failed(&e), RETRY_AFTER);
            }
            Err(e) => return self.unreachable(dial_failed(&e), RETRY_AFTER),
        };
        let peer_fp = link.peer_fingerprint();
        let from = link.remote_address();
        let pins = self.shared.pins();
        if let Err(unexpected) = check_expected(expect, &peer_fp, &pins) {
            // Someone else answered at the announced address: never offer to pair with them.
            link.close(CloseReason::UnexpectedPeer);
            return self.fail(unexpected.to_string(), RETRY_AFTER_UNEXPECTED);
        }
        // An unknown device: pairing is the only way in.
        let known = pins.contains(&peer_fp);
        if !known && !self.pair(&mut link, direction).await {
            return;
        }
        // A paired computer that dialed in by itself and stalled did nothing the user should read about.
        let quiet = known && direction == Direction::Inbound;
        let shared = &self.shared;
        let Some((session, layout, name)) = self.establish(link, place.into(), &peer_fp, quiet).await else {
            return;
        };
        // This session starts, so a lost goodbye from before no longer stops reconnecting.
        shared.left.relock().remove(&session.peer);
        // Failures stay counted until the session proves stable (see `Shared::session_ended`).
        shared.retry_after.relock().remove(&session.peer);
        if let (Direction::Outbound, SocketAddr::V4(at)) = (direction, from) {
            let mut good = shared.good.relock();
            // Not once the user has disconnected: Disconnect ends this attempt, then clears the map.
            if shared.generation.load(Ordering::SeqCst) == self.generation {
                good.insert(session.peer, at);
            }
        }
        self.serve(session, layout, &name, &peer_fp).await;
    }

    /// Pairs with the device on `link` after the user confirms the code. `false` when the
    /// attempt is over (refused, declined or failed), with the screen already set.
    async fn pair(&self, link: &mut Link, direction: Direction) -> bool {
        let shared = &self.shared;
        let on_paired = || {
            // Close the window only if this pairing used it, not the user's own dial.
            if direction == Direction::Inbound {
                shared.set_pairing(None);
            }
        };
        match pair_with_user(
            link,
            direction,
            &shared.book,
            &shared.window,
            // shortcut: a code for a stale generation still counts as shown and waits out its time limit; have
            // `Shared::set` report its generation check if that is ever seen.
            |p| {
                self.set(p, None);
                true
            },
            on_paired,
        )
        .await
        {
            Ok(()) => {
                shared.refresh_nearby();
                true
            }
            Err(Unpaired::Refused | Unpaired::Cancelled) => {
                self.set(Phase::Idle, None);
                false
            }
            Err(Unpaired::Failed(msg)) => {
                self.error(msg);
                false
            }
        }
    }

    /// Logs a failed setup of the link (an automatic dial more quietly) and says what the user reads.
    fn setup_failed(&self, e: &DaemonError) -> String {
        if self.auto.is_some() {
            // Identity and unexpected-peer cases are security-relevant; the rest is routine.
            let security = matches!(
                e,
                DaemonError::Session(SessionError::IdentityMismatch | SessionError::NoHello)
            );
            let line = format_args!("automatic dial failed: {e}");
            if security { log::warn(line) } else { log::info(line) }
        } else if matches!(
            e,
            DaemonError::Session(SessionError::VersionMismatch { .. }) | DaemonError::NeedsUpdate { .. }
        ) {
            log::info(format_args!("attempt failed: {e}"));
        } else {
            log::warn(format_args!("could not set up the link: {e}"));
        }
        setup_text(e)
    }

    /// A failed setup: for a `quiet` (peer-initiated, paired) attempt back to idle with no error screen, else
    /// [`Dial::fail`]. The other computer was reached, so a VPN is not the cause and no VPN hint is added.
    fn give_up(&self, quiet: bool, msg: String) {
        if quiet {
            log::info(format_args!("inbound attempt failed: {msg}"));
            self.set(Phase::Idle, None);
        } else {
            self.fail(msg, RETRY_AFTER);
        }
    }

    /// Exchanges `Hello` and agrees on a Desk. `None` when it failed or the peer was forgotten
    /// meanwhile, with the screen already set. The string is this computer's name as announced.
    async fn establish(
        &self,
        link: Link,
        place: Arrangement,
        peer_fp: &Fingerprint,
        quiet: bool,
    ) -> Option<(Session, Layout, String)> {
        let shared = &self.shared;
        // Read the pins again: pairing may have just added this peer.
        let pins = shared.pins();
        // The display may have changed since the last session (a monitor, a resolution): announce it as it is now.
        // The device walk behind the features is blocking IOKit work on a Mac: keep it off the async worker.
        // A platform call that hangs must not stall dialing for good: each reading falls back on its own to the
        // start-up values, and both share one deadline.
        let deadline = Instant::now() + self.read_timeout;
        let platform = shared.platform.clone();
        // Exactly what is announced, so the session sees that the real monitors differ from it.
        let stand_in = Layout {
            size: Some((shared.me.width, shared.me.height)),
            monitors: Vec::new(),
        };
        let layout = blocking_within(
            &shared.reading,
            self.read_timeout,
            move || Layout::read_now(&*platform),
            stand_in,
        )
        .await;
        let sized = with_size(&shared.me, layout.size);
        let (base, platform) = (sized.clone(), shared.platform.clone());
        let left = deadline.saturating_duration_since(Instant::now());
        let read = move || session_me(&base, None, platform.device_name());
        let me = blocking_within(&shared.reading, left, read, sized).await;
        // Also what the idle desk draws: the monitors as they are now.
        shared.set_mine(layout.monitors.clone());
        let s = match establish(
            link,
            |fp| pins.contains(fp),
            &me,
            place,
            shared.admit.as_deref(),
            layout.monitors.clone(),
        )
        .await
        {
            Ok(s) => s,
            Err(e @ DaemonError::Session(SessionError::TimedOut | SessionError::Net(_))) => {
                self.give_up(quiet, daemon_error_text(&e));
                return None;
            }
            // The embedder's hook turned the peer away: say why, whoever dialed.
            Err(DaemonError::Refused(why)) => {
                if let Some(a) = &self.auto {
                    // The hook may say yes later (a lease renewed), so back off instead of redialing every
                    // few seconds. A notice still on screen is not posted twice.
                    log::warn(format_args!("automatic dial turned away by this device: {why:?}"));
                    shared.notify(turned_away(why, true).to_owned());
                    // Not `fail`, which tries the next address at once: the computer answered at this one. The
                    // hold is set before the screen is restored, so no redial slips in between.
                    let until = Instant::now() + RETRY_AFTER_UNEXPECTED;
                    shared.retry_after.relock().insert(a.peer, until);
                    self.set(a.restore.clone(), None);
                    shared.backoff_set.notify_one();
                } else {
                    self.set_noticing(Phase::Idle, turned_away(why, false).to_owned());
                }
                return None;
            }
            // Not transient: leave the TV alone for a while instead of redialing every few seconds.
            Err(e @ DaemonError::NeedsPro) => {
                if let Some(a) = &self.auto {
                    // An automatic dial is silent, but this one will never work: say why, and stop
                    // (a Connect from the user clears `left`).
                    log::warn(format_args!("automatic dial will not work: {e}"));
                    shared.notify("That device needs Overdesk Pro, so Overdesk won't try again on its own.".into());
                    shared.leave(a.peer);
                    self.set(a.restore.clone(), None);
                } else if quiet {
                    self.give_up(quiet, e.to_string());
                } else {
                    self.fail(e.to_string(), RETRY_AFTER_UNEXPECTED);
                }
                return None;
            }
            Err(e) => {
                let msg = self.setup_failed(&e);
                self.give_up(quiet, msg);
                return None;
            }
        };
        // Forgotten while setting up: drop the link instead of connecting with the old trust.
        if !shared.book.still_trusted(self.trust, peer_fp) {
            self.set(Phase::Idle, None);
            return None;
        }
        Some((s, layout, me.name))
    }

    /// Publishes the connected session, runs it until the peer is lost, then publishes how it ended.
    async fn serve(&self, mut s: Session, layout: Layout, my_name: &str, peer_fp: &Fingerprint) {
        let (shared, generation) = (&self.shared, self.generation);
        // Forgotten or disconnected meanwhile: write nothing back and leave no stale closer.
        if shared.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        // Remember where the peer's monitors are and where they sit, for automatic reconnects and the idle desk.
        let seen = Seen::of(&s.desk, s.me, s.peer);
        if let Some(p) = seen.as_ref().and_then(Seen::placement) {
            shared.want(s.peer, p);
        }
        // The name and OS the peer gave over the authenticated link are the ones to keep. The files
        // are written on the blocking pool, in one hop: fsync must not stall the async workers or Connected.
        let saver = shared.clone();
        let (id, name, os) = (s.peer, s.peer_name.clone(), s.peer_os);
        let monitors = seen.map(|s| s.theirs.monitors().to_vec()).unwrap_or_default();
        let mut theirs = monitors.clone();
        let fp = *peer_fp;
        // Not awaited: a stale generation makes the write a no-op, and Connected must not wait on fsync.
        drop(tokio::task::spawn_blocking(move || {
            saver.learn_peer_of(generation, &fp, id, (&name, os), monitors);
        }));
        // A peer that sent no usable name is shown as "the other computer".
        let named = !s.peer_name.trim().is_empty();
        if !named {
            s.peer_name = "the other computer".to_owned();
        }
        // Connected again: a later failure under a VPN is news again.
        shared.vpn_warned.store(false, Ordering::SeqCst);
        let closer = s.tx.closer();
        *shared.closer.relock() = Some(closer.clone());
        let (edits, edited) = tokio::sync::mpsc::unbounded_channel();
        *shared.edits.relock() = Some((s.peer, edits.clone()));
        // A Disconnect between the first check and the installs saw no closer: say goodbye here, so the peer sees "left", not a loss.
        if shared.generation.load(Ordering::SeqCst) != generation {
            closer.leave();
            return;
        }
        // Moved while offline and not agreed by this session's first Desk (the other computer dialed): offer it as an edit.
        if let Some(moved) = shared.moved.relock().remove(&s.peer)
            && Seen::of(&s.desk, s.me, s.peer).and_then(|v| v.placement()) != Some(moved)
        {
            let _ = edits.send(moved);
        }
        // A panic or abort must not leave the connection up for a peer that sees no loss.
        let _closing = CloseOnDrop(shared, generation, closer);
        let peer_id = s.peer;
        let peer = s.peer_name.clone();
        log::info(format_args!(
            "session with {} started; desk: {}",
            short_id(&peer_id),
            desk_text(&s.desk)
        ));
        self.set(
            Phase::Connected {
                peer: PeerView {
                    id: s.peer,
                    name: peer.clone(),
                    os: s.peer_os,
                    features: s.peer_features,
                },
                mode: Mode::Local,
            },
            shared.live_desk(&s.desk, (s.me, my_name), (s.peer, &peer, s.peer_os)),
        );
        let watcher = shared.clone();
        let mut on_mode = move |mode: Mode| {
            watcher.state.send_if_modified(|st| {
                if watcher.generation.load(Ordering::SeqCst) != generation {
                    return false;
                }
                // Mode changes only patch a running session; a later phase must never be overwritten.
                if let Phase::Connected { mode: m, .. } = &mut st.phase {
                    *m = mode;
                }
                matches!(st.phase, Phase::Connected { .. })
            });
        };
        let noticer = shared.clone();
        let mut on_notice = move |text: String| {
            if noticer.generation.load(Ordering::SeqCst) == generation {
                noticer.notify(text);
            }
        };
        let mut on_desk = {
            let (shared, peer, my_name) = (shared.clone(), peer.clone(), my_name.to_owned());
            let (me, id, os) = (s.me, peer_id, s.peer_os);
            move |desk: &overdesk_proto::Desk| {
                shared.desk_changed(generation, desk, (me, &my_name), (id, &peer, os));
                // A display changed mid-session: the idle desk draws the lists this Desk was written from.
                let Some(seen) = Seen::of(desk, me, id) else { return };
                shared.set_mine(seen.mine.monitors().to_vec());
                // Only a new list is written, so a drag stays on the batched placement write.
                if seen.theirs.monitors() != theirs {
                    theirs = seen.theirs.monitors().to_vec();
                    let (saver, list) = (shared.clone(), theirs.clone());
                    // No name: the saved one stays.
                    drop(tokio::task::spawn_blocking(move || {
                        saver.learn_peer_of(generation, &fp, id, ("", os), list);
                    }));
                }
            }
        };
        let started = Instant::now();
        let ended = run_session(
            s,
            shared.platform.capture(),
            shared.platform.clone(),
            layout,
            Live {
                edits: edited,
                on_desk: &mut on_desk,
                send_timeout: crate::SEND_TIMEOUT,
            },
            &mut on_mode,
            &mut on_notice,
        )
        .await;
        shared.session_ended(peer_id, ended, started.elapsed());
        // Write where the peer sat now, without waiting for it: reconnects read `placed` from memory.
        tokio::spawn(shared.clone().flush_now());
        // The link is gone: a later Disconnect must not "leave" a dead connection, or a newer one.
        if shared.generation.load(Ordering::SeqCst) == generation {
            *shared.closer.relock() = None;
        }
        log::info(format_args!("session with {} ended: {ended:?}", short_id(&peer_id)));
        match ended {
            Ended::PeerLeft => {
                shared.leave(peer_id);
                if shared.drop_gone(peer_id) {
                    // Its goodbye on the network came during the session, so it is off already: its next announcement is its return.
                    shared.left.relock().remove(&peer_id);
                }
                let who = if named { peer } else { "The other computer".to_owned() };
                return self.set_noticing(Phase::Idle, format!("{who} disconnected."));
            }
            // Deliberate and quiet: Idle lets the automatic dial agree the new layout.
            Ended::Display => return self.set(Phase::Idle, None),
            // Only a pinned peer may unpair us (the link was authenticated against the pins when it was set up).
            Ended::Forgotten if shared.pins().contains(peer_fp) => {
                shared.unpair(peer_id).await;
                let who = if named { peer } else { "The other computer".to_owned() };
                return self.set_noticing(
                    Phase::Idle,
                    format!("{who} forgot this computer. Pair again to reconnect."),
                );
            }
            Ended::Forgotten | Ended::Lost => {}
        }
        self.set(Phase::Lost { peer }, None);
    }
}

/// `base` with the display size `size`, if there is one.
pub fn with_size(base: &Me, size: Option<(u32, u32)>) -> Me {
    let mut me = base.clone();
    if let Some((width, height)) = size.filter(|&(w, h)| w > 0 && h > 0) {
        me.width = width;
        me.height = height;
    }
    me
}

/// `base` with the display size and device name read for this session, if the platform reports them.
pub fn session_me(base: &Me, size: Option<(u32, u32)>, name: Option<String>) -> Me {
    let mut me = with_size(base, size);
    if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
        me.name = name;
    }
    // Read per session: a Magic Mouse may have been paired since the last one.
    #[cfg(any(target_os = "macos", windows, free_unix))]
    {
        me.features |= crate::native::input_features();
    }
    me
}

#[cfg(test)]
mod tests;
