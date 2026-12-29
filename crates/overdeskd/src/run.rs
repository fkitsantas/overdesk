// SPDX-License-Identifier: AGPL-3.0-only
//! Running a session: the loop that feeds local input, the peer's messages and the clipboard to
//! the Desk engine and carries out what it decides.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use overdesk_core::Rect;
use overdesk_core::arrange::{Block, Placement};
use overdesk_core::engine::{Action, Engine, Event, Inject, Local, Mode};
use overdesk_net::transport::{CloseReason, Closer, LinkRx, LinkTx, MotionRx, MotionSender, NetError};
use overdesk_platform::input::Captured;
use overdesk_proto::log;
use overdesk_proto::{Control, Desk};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, UnboundedSender, channel};
use tokio::sync::oneshot;

use crate::clipboard::{ClipboardPump, Reading};
use crate::controller::{READ_TIMEOUT, blocking_within};
use crate::platform::DynPlatform;
use crate::rearrange::{DeskSync, Heard};
use crate::redact::{redact_action, redact_event};
use crate::task::AbortOnDrop;
use crate::{DaemonError, Platform, Session};

/// How long a control message may take to leave before the peer is treated as gone (also the Pro hub's).
pub const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The peer disconnected on purpose; do not dial it again (the controller says when that ends).
    PeerLeft,
    /// The link was lost (network, sleep, crash); reconnecting is worthwhile.
    Lost,
    /// This computer's screens changed in a way the open session cannot take up, so it ends to be agreed again on the new layout.
    Display,
    /// The peer closed the link because it forgot this device. Act on it only if the peer is pinned.
    Forgotten,
}

/// Leaves the platform safe when a session ends however it ends: a normal return, a panic
/// or the future being dropped by an abort. Not swallowing, no edge guarded, nothing held.
/// The Pro hub holds one too, so both editions leave the same state behind.
pub struct Cleanup<P: Platform + ?Sized>(pub Arc<P>);

impl<P: Platform + ?Sized> Drop for Cleanup<P> {
    fn drop(&mut self) {
        self.0.set_move_filter(None);
        self.0.swallow(false);
        self.0.set_neighbours(None);
        self.0.inject(Inject::ReleaseAll);
    }
}

/// Reads the peer's control messages into `events` until the link is lost, telling `why` how it
/// ended. A frame read must never be cancelled mid-way, hence its own task.
/// If the queue is full, reading waits for room: the peer is throttled by QUIC flow control, and
/// the session does not end. A stall ends the link only through [`SEND_TIMEOUT`] (the peer does
/// the same on its side), so two peers stuck on each other cannot wait for ever.
async fn read_control(mut rx: LinkRx, events: Sender<Event>, why: oneshot::Sender<Ended>) {
    let e = loop {
        match rx.recv_control().await {
            Ok(msg) => {
                if events.send(Event::Peer(msg)).await.is_err() {
                    return;
                }
            }
            Err(e) => break e,
        }
    };
    log::info(format_args!("link ended: {e}"));
    let _ = why.send(ended_by(&e));
    // After a loss there is nothing more to read; the engine needs `PeerLost` only once.
    let _ = events.send(Event::PeerLost).await;
}

/// How a session whose link failed with `e` ended: the peer's own goodbye or forget, else lost.
#[doc(hidden)]
pub fn ended_by(e: &NetError) -> Ended {
    match e {
        NetError::PeerLeft => Ended::PeerLeft,
        NetError::Forgotten => Ended::Forgotten,
        _ => Ended::Lost,
    }
}

/// How often the display layout is compared with the one the session started with.
pub const DISPLAY_EVERY: Duration = Duration::from_millis(2000);

/// The screen size and monitors a session was agreed on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    /// The main display size, if the platform reports one.
    pub size: Option<(u32, u32)>,
    /// The monitors, relative to the screen on the Desk (empty: one monitor).
    pub monitors: Vec<Rect>,
}

impl Layout {
    /// The layout as the platform reports it now. May block (X11 holds a lock across a connect):
    /// off the async workers use [`Layout::read_dyn`].
    pub fn read_now(platform: &(impl Platform + ?Sized)) -> Self {
        Self {
            size: platform.display_size(),
            monitors: platform.monitors(),
        }
    }

    /// [`Layout::read_now`] of a platform held as the controller holds it, on the blocking pool.
    #[doc(hidden)]
    pub async fn read_dyn(platform: Arc<dyn Platform>) -> Self {
        static PANICKED: log::Latch = log::Latch::new();
        tokio::task::spawn_blocking(move || Self::read_now(&*platform))
            .await
            .unwrap_or_else(|e| {
                PANICKED.warn_once(format_args!("reading the display failed ({e}); using an empty layout"));
                Self::default()
            })
    }

    /// The monitors as a block (the whole screen as one monitor when none are listed), as they are announced.
    /// `None` when there is nothing usable in it.
    fn block(&self) -> Option<Block> {
        Block::new(crate::session::or_whole(self.monitors.clone(), self.size)).ok()
    }

    /// Whether the platform had nothing to say yet (no size or a zero one, no monitors): Wayland
    /// before the portal has given its zones. Such a reading is never a baseline.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.size.is_none_or(|(w, h)| w == 0 || h == 0) && self.monitors.is_empty()
    }
}

/// Whether `now` differs from `base` in two readings in a row: one odd reading (a display
/// server that answered badly once) never ends a session. `seen` is the differing reading so far.
/// An empty `base` is replaced by the first reading that has something in it, and an empty
/// reading never counts as a change.
#[doc(hidden)]
pub fn changed_twice(seen: &mut Option<Layout>, base: &mut Layout, now: Layout) -> bool {
    if now.is_empty() {
        return false;
    }
    if base.is_empty() {
        *base = now;
        *seen = None;
        return false;
    }
    if now == *base {
        *seen = None;
        return false;
    }
    seen.replace(now.clone()).is_some_and(|before| before == now)
}

/// How many peer events may wait for the session loop before reading from the peer pauses. Small,
/// because one clipboard event can hold a megabyte.
const EVENT_QUEUE: usize = 8;
/// The next local input. A run of moves already queued is merged into one (deltas added,
/// position of the last) so a burst costs the engine one wake-up; the event that ends the run
/// is parked in `carry` and comes out next, so order is kept. A move that turns back against the
/// sum so far also ends the run: merged, "+60 into the edge, then -10" would hide the crossing.
/// Exported for the Pro session loop, which merges the same way.
pub async fn next_local(local: &mut UnboundedReceiver<Captured>, carry: &mut Option<Captured>) -> Option<Captured> {
    // A carried move is merged with the moves queued behind it, too.
    let mut c = match carry.take() {
        Some(c) => c,
        None => local.recv().await?,
    };
    if let Captured::Moved { dx, dy, x, y } = &mut c {
        while let Ok(next) = local.try_recv() {
            match next {
                Captured::Moved {
                    dx: ndx,
                    dy: ndy,
                    x: nx,
                    y: ny,
                } if dx.signum() * ndx.signum() >= 0 && dy.signum() * ndy.signum() >= 0 => {
                    (*dx, *dy, *x, *y) = (dx.saturating_add(ndx), dy.saturating_add(ndy), nx, ny);
                }
                other => {
                    *carry = Some(other);
                    break;
                }
            }
        }
    }
    Some(c)
}

/// Everything the session loop owns apart from the clipboard pump and the Desk sync: the state
/// [`SessionLoop::flush`] needs to keep the engine fed while a control send is stalled.
struct SessionLoop<'a> {
    /// The engine, which local input reaches while a send waits.
    engine: Engine,
    /// The control stream's writing half.
    tx: LinkTx,
    /// Where local input comes from.
    sources: Sources,
    /// What the engine decided and has not been performed yet.
    actions: VecDeque<Action>,
    /// Where the engine's actions land before they join the queue.
    scratch: Vec<Action>,
    /// Closes the link from outside `tx`, which a pending send borrows.
    closer: Closer,
    /// Sends motion datagrams, cloned once per session.
    motion: MotionSender,
    /// Start of the session, for the engine's clock.
    epoch: Instant,
    /// How long a control send may take before the link is closed ([`SEND_TIMEOUT`] outside tests).
    send_timeout: Duration,
    /// Hears every cursor-mode change.
    on_mode: &'a mut (dyn FnMut(Mode) + Send),
    /// This device's input and screen.
    platform: &'a dyn Platform,
}

/// Gives `event` to the engine at its clock time, leaving what it made in `scratch`, and tells
/// `on_mode` if the cursor mode changed. Returns the mode before. A Desk the engine held until the
/// cursor came home is in place by now, and the platform is told which edges have the peer across them.
fn step(
    engine: &mut Engine,
    event: Event,
    epoch: Instant,
    scratch: &mut Vec<Action>,
    on_mode: &mut dyn FnMut(Mode),
    platform: &dyn Platform,
) -> Mode {
    let (before, laid) = (engine.mode(), engine.laid());
    scratch.clear();
    engine.handle_into(event, epoch.elapsed().as_millis() as u64, scratch);
    let relaid = engine.laid() != laid;
    if relaid {
        platform.set_neighbours(Some(engine.neighbours()));
    }
    if relaid || engine.mode() != before {
        publish_filter(engine, platform);
    }
    if engine.mode() != before {
        on_mode(engine.mode());
    }
    before
}

/// Tells the platform which plain local moves the engine can do without (see [`Platform::set_move_filter`]).
/// Plain moves matter to the engine only while it is `Local`: in `Driven` a local move is the takeover, and
/// `Driving` swallows. So every mode change withdraws or restores the filter, and a new Desk may change its monitors.
fn publish_filter(engine: &Engine, platform: &dyn Platform) {
    platform.set_move_filter(matches!(engine.mode(), Mode::Local).then(|| engine.monitors()));
}

/// Sorts what the engine made: sends join the `queue` in order, and everything else (Swallow,
/// Inject) runs now, so a stalled send never delays handing input back to this device or taking
/// it. Only the newest motion stays queued: a position is
/// absolute, so an older one is worth nothing once a send that stalled recovers (it would be a burst of stale places).
fn route(made: &mut dyn Iterator<Item = Action>, queue: &mut VecDeque<Action>, platform: &dyn Platform) {
    for action in made {
        match action {
            Action::Send(_) => queue.push_back(action),
            Action::SendMotion(_) => {
                queue.retain(|a| !matches!(a, Action::SendMotion(_)));
                queue.push_back(action);
            }
            Action::Swallow(on) => platform.swallow(on),
            Action::Inject(input) => platform.inject(input),
        }
    }
}

impl SessionLoop<'_> {
    /// Puts a Desk this computer wrote in place ([`lay`]) and sends it to the peer. `Some` ends the
    /// session, for that reason; a Desk that cannot be laid out here is not sent.
    async fn lay_and_send(&mut self, desk: Desk, on_desk: &mut (dyn FnMut(&Desk) + Send)) -> Option<Ended> {
        if let ended @ Some(_) = lay(&mut self.engine, self.platform, &desk, on_desk) {
            return ended;
        }
        self.actions.push_back(Action::Send(Control::Desk(desk)));
        self.flush().await
    }

    /// Lays the peer's Desk, if there is one to lay now ([`lay`]), or logs why it was refused. `Some` ends
    /// the session, for that reason.
    fn heard_desk(
        &mut self,
        heard: Result<Option<Desk>, DaemonError>,
        on_desk: &mut dyn FnMut(&Desk),
    ) -> Option<Ended> {
        match heard {
            Ok(Some(desk)) => lay(&mut self.engine, self.platform, &desk, on_desk),
            Ok(None) => None,
            Err(e) => {
                crate::controller::log_sparse(|| format!("refused a Desk from the peer: {e}"));
                None
            }
        }
    }

    /// Performs the queued `actions` in order, and the ones local input makes while a send waits.
    /// A failed send does not stop the rest of the queue. Returns why the link is down, if a send
    /// found it so (the reader task may not have stored its own result yet, so a deliberate leave
    /// must not be lost here).
    ///
    /// A control send may take up to [`SEND_TIMEOUT`] against a peer that stopped reading. Local
    /// input is still handled meanwhile (sends it makes join the queue, the Swallow and Inject
    /// actions run at once), and when
    /// the engine leaves `Driving` (the escape chord, the cursor back across the edge) the link is
    /// closed at once: this device must not wait for a dead peer to hand input back. Dropping the
    /// pending write leaves the stream mid-frame, so that link is closed and never used again.
    async fn flush(&mut self) -> Option<Ended> {
        let mut link_down = None;
        while let Some(action) = self.actions.pop_front() {
            match action {
                Action::Send(msg) => {
                    let send = self.tx.send_control_timeout(&msg, self.send_timeout);
                    tokio::pin!(send);
                    let sent = loop {
                        tokio::select! {
                            biased;
                            r = &mut send => break r,
                            event = self.sources.local_event() => {
                                let before = step(&mut self.engine, event, self.epoch, &mut self.scratch, &mut *self.on_mode, self.platform);
                                route(&mut self.scratch.drain(..), &mut self.actions, self.platform);
                                if matches!(before, Mode::Driving) && self.engine.mode() != before {
                                    // The write is dropped with `send`; the stream is now garbage.
                                    self.closer.close(CloseReason::Other);
                                    break Err(NetError::Closed("send abandoned".into()));
                                }
                            }
                        }
                    };
                    // A peer that stops reading must not freeze the loop: a stalled send closes the link.
                    // Any error but a bad frame or an unpaired peer means the link is closed (refused included).
                    if let Err(e) = sent
                        && !matches!(e, NetError::Frame(_) | NetError::Untrusted)
                    {
                        if link_down.is_none() {
                            log::info(format_args!("link ended: {e}"));
                        }
                        link_down.get_or_insert(ended_by(&e));
                    }
                }
                Action::SendMotion(motion) => {
                    // Motion travels as datagrams and is best-effort: the next sample supersedes a lost one.
                    let _ = self.motion.send(&motion);
                }
                // Not a send, so `route` runs it now rather than queueing it again.
                other => route(&mut std::iter::once(other), &mut self.actions, self.platform),
            }
        }
        link_down
    }
}

/// Handles what the session loop must not give the engine: the peer's clipboard text goes to
/// `pump`, and the Pro-only image and file offers are dropped. Anything else is returned.
fn intercept(event: Event, pump: &mut ClipboardPump) -> Option<Event> {
    match event {
        // The engine has no use for clipboard text, so it is handled here.
        Event::Peer(Control::Clipboard { text }) => {
            pump.received(text);
            None
        }
        // Image and file offers are Pro-only: Free neither answers nor forwards them, and
        // ignoring them keeps the link and the session intact.
        Event::Peer(Control::ClipOffer { .. } | Control::ClipGet { .. } | Control::ClipCancel { .. }) => None,
        event => Some(event),
    }
}

/// What the session loop does after one wait.
enum Step {
    /// Feed this event to the engine.
    Event(Event),
    /// A reading of the local clipboard to consider sending.
    Reading(Reading),
    /// Nothing to act on; wait again.
    Skip,
    /// Every source of events is gone.
    Stop,
    /// The display layout changed to this one since the session was agreed.
    Display(Layout),
    /// The user arranged the other computer anew.
    Arrange(Placement),
    /// A Desk or monitor list held for coming too soon may be taken now.
    DeskDue,
}

/// Compares the display layout with `layout` every `period` and sends each lasting difference down `changed`. Its own task: a slow display server (X11) stalls only this, never input.
async fn watch_display(platform: DynPlatform, mut layout: Layout, period: Duration, changed: UnboundedSender<Layout>) {
    // Held while a reading runs, across sessions: a hung display server keeps one thread, not one more per session.
    static READING: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);
    let mut seen = None;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        // A failed reading is empty, which `changed_twice` never counts.
        let p = platform.clone();
        let read = move || Layout::read_now(&*p);
        let now = blocking_within(&READING, READ_TIMEOUT, read, Layout::default()).await;
        if changed_twice(&mut seen, &mut layout, now.clone()) {
            // The new layout is the baseline from here on, so the next change is reported once more.
            layout = now.clone();
            seen = None;
            if changed.send(now).is_err() {
                return;
            }
        }
    }
}

/// What the session loop waits on: local input, the peer's motion datagrams and its queued
/// control messages.
struct Sources {
    /// Local input.
    local: UnboundedReceiver<Captured>,
    /// The event that ended a merged run of moves, to come out next.
    carry: Option<Captured>,
    /// Whether `local` may still deliver.
    local_open: bool,
    /// The peer's motion datagrams.
    motion: MotionRx,
    /// Whether `motion` may still deliver.
    motion_open: bool,
    /// The peer's control messages, queued by [`read_control`].
    queue: Receiver<Event>,
    /// The layouts [`watch_display`] saw take hold.
    display_changed: UnboundedReceiver<Layout>,
    /// Whether `display_changed` may still deliver.
    display_open: bool,
    /// The user's arrangements from the controller.
    edits: UnboundedReceiver<Placement>,
    /// Whether `edits` may still deliver.
    edits_open: bool,
    /// When a Desk or monitor list held for coming too soon is due.
    desk_due: Option<tokio::time::Instant>,
}

/// The next local event from `local`, or never once it is closed (`open` goes false). Cancel-safe.
async fn local_event(local: &mut UnboundedReceiver<Captured>, carry: &mut Option<Captured>, open: &mut bool) -> Event {
    loop {
        if !*open {
            return std::future::pending().await;
        }
        match next_local(local, carry).await {
            // Trackpad gestures are Pro-only: Free never forwards them.
            Some(Captured::Gesture { .. }) => {}
            Some(c) => return to_local(c).map_or(Event::Escape, Event::Local),
            None => *open = false,
        }
    }
}

impl Sources {
    /// The next local event, for a caller waiting on something else too. Cancel-safe.
    async fn local_event(&mut self) -> Event {
        local_event(&mut self.local, &mut self.carry, &mut self.local_open).await
    }

    /// Waits for the next thing to act on. Local input comes first: it is the latency-critical
    /// path and the engine decides the rest.
    async fn next(&mut self, clip: &mut ClipboardPump) -> Step {
        let due = self.desk_due;
        tokio::select! {
            biased;
            e = local_event(&mut self.local, &mut self.carry, &mut self.local_open) => Step::Event(e),
            m = self.motion.recv(), if self.motion_open => match m {
                Ok(motion) => Step::Event(Event::PeerMotion(motion)),
                Err(_) => {
                    self.motion_open = false;
                    Step::Skip
                }
            },
            event = self.queue.recv() => event.map_or(Step::Stop, Step::Event),
            p = self.edits.recv(), if self.edits_open => p.map_or_else(
                || {
                    self.edits_open = false;
                    Step::Skip
                },
                Step::Arrange,
            ),
            // Built lazily: select! makes every branch's future on each call, and this runs once per input event.
            () = async move {
                match due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                self.desk_due = None;
                Step::DeskDue
            }
            Some(now) = clip.next_reading() => Step::Reading(now),
            l = self.display_changed.recv(), if self.display_open => l.map_or_else(
                || {
                    self.display_open = false;
                    Step::Skip
                },
                Step::Display,
            ),
        }
    }
}

/// Prints `line` to stderr when `on` (`OVERDESK_DEBUG`); it is only built then. Deliberately not the
/// log file: these lines carry every pointer move, which the log must never hold.
fn trace(on: bool, line: impl FnOnce() -> String) {
    if on {
        // Not eprintln!: it panics on a closed stderr (a broken pipe), which would end the session.
        let _ = writeln!(std::io::stderr(), "[debug] {}", line());
    }
}

/// Runs a session until the peer is lost. Leaves the platform safe: not swallowing, nothing held
/// (also if the session panics or is aborted). `on_mode` hears every cursor-mode change and
/// `on_notice` each problem worth telling the user (a copy too large to share). Returns why it ended.
/// `layout` is what this device announced in the session's `Hello` and Desk, read before it was
/// set up (see [`Layout::read_dyn`]); a lasting change from it is announced to the peer, and the session ends
/// ([`Ended::Display`]) only if the new layout cannot be laid out.
#[cfg(feature = "testing")]
pub async fn run_with(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: impl Platform + 'static,
    layout: Layout,
    hear_mode: impl FnMut(Mode) + Send,
    on_notice: impl FnMut(String) + Send,
) -> Ended {
    run_with_send_timeout(session, local, platform, layout, SEND_TIMEOUT, hear_mode, on_notice).await
}

/// [`run_with`] with the ceiling for a control send given, so a test of a stalled send need not wait [`SEND_TIMEOUT`].
#[cfg(feature = "testing")]
pub async fn run_with_send_timeout(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: impl Platform + 'static,
    layout: Layout,
    send_timeout: Duration,
    mut hear_mode: impl FnMut(Mode) + Send,
    mut on_notice: impl FnMut(String) + Send,
) -> Ended {
    // Nobody arranges from here; a Desk the peer sends is still taken and applied.
    let (_edits, edits) = tokio::sync::mpsc::unbounded_channel();
    let live = Live {
        edits,
        on_desk: &mut |_| {},
        send_timeout,
    };
    run_session(
        session,
        local,
        Arc::new(platform),
        layout,
        live,
        &mut hear_mode,
        &mut on_notice,
    )
    .await
}

/// What a controller lends a session so the Desk can change while it runs.
pub(crate) struct Live<'a> {
    /// The user's arrangements, to be built into a Desk and sent.
    pub(crate) edits: UnboundedReceiver<Placement>,
    /// Told of every Desk that takes the place of the one in force, whoever wrote it.
    pub(crate) on_desk: &'a mut (dyn FnMut(&Desk) + Send),
    /// How long a control send may take before the link is closed: [`SEND_TIMEOUT`], shorter only in tests.
    pub(crate) send_timeout: Duration,
}

/// Puts `desk` in place on the engine and platform, and tells `on_desk`. `Some(Ended::Display)` when the
/// engine cannot lay it out: the two computers would then disagree, so the session ends (and the
/// reconnect agrees afresh) instead of carrying on.
fn lay(engine: &mut Engine, platform: &dyn Platform, desk: &Desk, on_desk: &mut dyn FnMut(&Desk)) -> Option<Ended> {
    let laid = engine.laid();
    if let Err(e) = engine.set_desk(desk) {
        log::warn(format_args!("a Desk could not be laid out, so the session ends: {e}"));
        return Some(Ended::Display);
    }
    if engine.laid() != laid {
        platform.set_neighbours(Some(engine.neighbours()));
        publish_filter(engine, platform);
    }
    on_desk(desk);
    None
}

/// `run_with` (test builds only) on the one platform type and the one pair of listeners the controller uses, so the loop
/// is compiled once instead of once per caller.
pub(crate) async fn run_session(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: DynPlatform,
    layout: Layout,
    live: Live<'_>,
    hear_mode: &mut (dyn FnMut(Mode) + Send),
    on_notice: &mut (dyn FnMut(String) + Send),
) -> Ended {
    let Live {
        edits,
        on_desk,
        send_timeout,
    } = live;
    let mut sync = DeskSync::new(&session.desk, session.me, session.peer);
    if sync.is_none() {
        log::warn("the agreed Desk cannot be read back, so arranging while connected is off for this session");
    }
    let Session { engine, tx, rx, .. } = session;
    let _cleanup = Cleanup(platform.clone());
    // The screen edges that have the peer's screen across them; an edge without one needs no guard.
    platform.set_neighbours(Some(engine.neighbours()));
    publish_filter(&engine, &*platform);
    // Control messages are read by their own task and queue here; local input and motion
    // datagrams are cancel-safe and are awaited by the loop directly, with no task or channel
    // hop between them and the engine.
    let (events, queue) = channel::<Event>(EVENT_QUEUE);
    let (why, mut ended) = oneshot::channel();
    let (display_tx, display_changed) = tokio::sync::mpsc::unbounded_channel();
    let sources = Sources {
        local,
        carry: None,
        local_open: true,
        motion: rx.motion(),
        motion_open: true,
        queue,
        display_changed,
        display_open: true,
        edits,
        edits_open: true,
        desk_due: None,
    };
    // The screen size and monitors this session was agreed on: a lasting change is announced to the peer,
    // which writes a new Desk around it, so the link stays up.
    let _display = AbortOnDrop(tokio::spawn(watch_display(
        platform.clone(),
        layout,
        DISPLAY_EVERY,
        display_tx,
    )));
    let _reader = AbortOnDrop(tokio::spawn(read_control(rx, events, why)));
    let mut clip = ClipboardPump::start(platform.clone());
    let epoch = Instant::now();
    let debug = std::env::var_os("OVERDESK_DEBUG").is_some();
    // `lp.flush()` performs `lp.actions`, keeping the engine fed meanwhile; why the link is down, if a send found it so.
    let mut lp = SessionLoop {
        closer: tx.closer(),
        motion: tx.motion_sender(),
        engine,
        tx,
        sources,
        actions: VecDeque::new(),
        scratch: Vec::new(),
        epoch,
        send_timeout,
        on_mode: hear_mode,
        platform: &*platform,
    };
    let ms = || epoch.elapsed().as_millis() as u64;
    // Every exit says why a send or the Desk ended the session (`None` if neither did), in case the reader has not
    // reported yet.
    let from_send = loop {
        lp.sources.desk_due = sync
            .as_ref()
            .and_then(|s| s.due().into_iter().chain(s.monitors_due()).chain(s.answer_due()).min())
            .map(|due| tokio::time::Instant::from_std(epoch + Duration::from_millis(due)));
        let event = match lp.sources.next(&mut clip).await {
            Step::Event(event) => event,
            Step::Arrange(placement) => {
                match sync.as_mut().map(|s| s.local(placement)) {
                    Some(Ok(Some(desk))) => {
                        if let ended @ Some(_) = lp.lay_and_send(desk, on_desk).await {
                            break ended;
                        }
                    }
                    Some(Err(e)) => log::warn(format_args!("that arrangement does not fit: {e}")),
                    _ => {}
                }
                continue;
            }
            Step::DeskDue => {
                if sync.as_ref().is_some_and(|s| s.unanswered(ms())) {
                    log::warn("the peer did not lay out our new monitors, so the session ends");
                    break Some(Ended::Display);
                }
                // A held monitor list goes on as if it had just arrived; a held Desk is due on the next turn.
                if let Some(theirs) = sync.as_mut().and_then(|s| s.take_due_monitors(ms())) {
                    Event::Peer(Control::Monitors {
                        list: theirs.monitors().to_vec(),
                    })
                } else {
                    if let Some(heard) = sync.as_mut().map(|s| s.take_due(ms()))
                        && let ended @ Some(_) = lp.heard_desk(heard, on_desk)
                    {
                        break ended;
                    }
                    continue;
                }
            }
            Step::Reading(now) => {
                if let Some(text) = clip.on_reading(now, on_notice) {
                    lp.actions.push_back(Action::Send(Control::Clipboard { text }));
                    // A failed send means the link is going down; the reader reports the loss.
                    if let Some(e) = lp.flush().await {
                        break Some(e);
                    }
                }
                continue;
            }
            Step::Skip => continue,
            Step::Stop => break None,
            Step::Display(now) => {
                match (sync.as_mut(), now.block()) {
                    (Some(sync), Some(mine)) => {
                        if sync.mine_changed(mine.clone(), ms()) {
                            log::info("the display layout changed; telling the peer");
                            let list = mine.monitors().to_vec();
                            lp.actions.push_back(Action::Send(Control::Monitors { list }));
                            if let Some(e) = lp.flush().await {
                                break Some(e);
                            }
                        }
                    }
                    // Arranging is off for this session, or the new layout is unusable: the reconnect agrees afresh.
                    _ => {
                        break Some(Ended::Display);
                    }
                }
                continue;
            }
        };
        // What the peer sends is judged by the rules in `rearrange`, and never sent back.
        if let Event::Peer(Control::Desk(desk)) = event {
            // A held or stale one is nothing to lay.
            let adopted = |heard| match heard {
                Heard::Adopted(desk) => Some(desk),
                _ => None,
            };
            if let Some(heard) = sync.as_mut().map(|s| s.incoming(desk, ms()).map(adopted))
                && let ended @ Some(_) = lp.heard_desk(heard, on_desk)
            {
                break ended;
            }
            continue;
        }
        // The peer's monitors changed: the Desk around them is ours to write.
        if let Event::Peer(Control::Monitors { list }) = event {
            match sync.as_mut().map(|s| {
                Block::new(list)
                    .map_err(|e| e.to_string())
                    .and_then(|b| s.incoming_monitors(b, ms()).map_err(|e| e.to_string()))
            }) {
                Some(Ok(None)) => {}
                Some(Ok(Some(desk))) => {
                    if let ended @ Some(_) = lp.lay_and_send(desk, on_desk).await {
                        break ended;
                    }
                }
                other => {
                    log::warn(format_args!(
                        "the peer's new monitors cannot be laid out ({}), so the session ends",
                        other.and_then(Result::err).unwrap_or_else(|| "arranging is off".into())
                    ));
                    break Some(Ended::Display);
                }
            }
            continue;
        }
        let Some(event) = intercept(event, &mut clip) else {
            continue;
        };
        // Note the loss now: the engine consumes the event, and its cleanup actions must
        // still run before the loop stops.
        let lost = event == Event::PeerLost;
        trace(debug, || {
            format!("{:?} <- {:?}", lp.engine.mode(), redact_event(&event))
        });
        step(
            &mut lp.engine,
            event,
            epoch,
            &mut lp.scratch,
            &mut *lp.on_mode,
            &*platform,
        );
        if !lp.scratch.is_empty() {
            trace(debug, || {
                format!("  -> {:?}", lp.scratch.iter().map(redact_action).collect::<Vec<_>>())
            });
        }
        // Not a plain extend: crossing to the peer makes a send and then a Swallow, which must not wait for it.
        route(&mut lp.scratch.drain(..), &mut lp.actions, &*platform);
        // A failed send ends the session after the local actions finish.
        let down = lp.flush().await;
        if lost || down.is_some() {
            break down;
        }
    };
    // `_cleanup` leaves this device usable, whatever happened.
    // The reader's verdict wins; a send error is the fallback while it has not stored one.
    ended.try_recv().ok().or(from_send).unwrap_or(Ended::Lost)
}

/// Platform capture event to local input; `None` for the Escape chord, which is no input.
#[doc(hidden)]
pub fn to_local(c: Captured) -> Option<Local> {
    Some(match c {
        Captured::Moved { dx, dy, x, y } => Local::Move { dx, dy, x, y },
        Captured::Button { button, pressed } => Local::Button { button, pressed },
        Captured::Key { code, pressed } => Local::Key { code, pressed },
        Captured::Scroll { dx, dy, unit, phase } => Local::Scroll { dx, dy, unit, phase },
        Captured::Gesture { gesture, phase } => Local::Gesture { gesture, phase },
        Captured::Escape => return None,
    })
}

#[cfg(test)]
mod tests;
