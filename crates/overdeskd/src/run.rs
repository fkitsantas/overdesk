// SPDX-License-Identifier: AGPL-3.0-only
//! Running a session: the loop that feeds local input, the peer's messages and the clipboard to
//! the Desk engine and carries out what it decides.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use overdesk_core::engine::{Action, Engine, Event, Inject, Local, Mode};
use overdesk_core::{Rect, desk_pair, touches};
use overdesk_net::transport::{CloseReason, Closer, LinkRx, LinkTx, MotionRx, NetError};
use overdesk_platform::input::Captured;
use overdesk_proto::Control;
use overdesk_proto::log;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, channel};
use tokio::sync::oneshot;

use crate::clipboard::{ClipboardPump, Reading};
use crate::redact::{redact_action, redact_event};
use crate::task::AbortOnDrop;
use crate::{Platform, Session};

/// How long a control message may take to leave before the peer is treated as gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The peer disconnected on purpose; do not dial it again until it reappears.
    PeerLeft,
    /// The link was lost (network, sleep, crash); reconnecting is worthwhile.
    Lost,
    /// This computer's screens changed, so the session ends to be agreed again on the new layout.
    Display,
    /// The peer closed the link because it forgot this device. Act on it only if the peer is pinned.
    Forgotten,
}

/// Leaves the platform safe when a session ends however it ends: a normal return, a panic
/// or the future being dropped by an abort. Not swallowing, nothing held.
struct Cleanup<P: Platform + Sync>(Arc<P>);

impl<P: Platform + Sync> Drop for Cleanup<P> {
    fn drop(&mut self) {
        self.0.set_move_filter(None);
        self.0.swallow(false);
        self.0.inject(Inject::ReleaseAll);
    }
}

/// Runs a session until the peer is lost. Leaves the platform safe: not swallowing,
/// nothing held (also if the session panics or is aborted). `on_mode` hears every
/// cursor-mode change. Returns why it ended.
pub async fn run(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: impl Platform + Send + Sync + 'static,
    on_mode: impl FnMut(Mode) + Send,
) -> Ended {
    let layout = Layout::read_now(&platform);
    run_with(session, local, platform, layout, on_mode, |_| {}).await
}
/// Reads the peer's control messages into `events` until the link is lost, telling `why` how it
/// ended. A frame read must never be cancelled mid-way, hence its own task.
/// If the queue is full, reading waits for room: the peer is throttled by QUIC flow control, and
/// the session does not end. A stall ends the link only through [`SEND_TIMEOUT`] (the peer does
/// the same on its side), so two peers stuck on each other cannot wait for ever.
async fn read_control(mut rx: LinkRx, events: Sender<Event>, why: oneshot::Sender<Ended>) {
    let mut why = Some(why);
    loop {
        let event = match rx.recv_control().await {
            Ok(msg) => Event::Peer(msg),
            Err(e) => {
                if let Some(why) = why.take() {
                    log::info(format_args!("link ended: {e}"));
                    let _ = why.send(ended_by(&e));
                }
                Event::PeerLost
            }
        };
        // After a loss there is nothing more to read; the engine needs `PeerLost` only once.
        let lost = event == Event::PeerLost;
        if events.send(event).await.is_err() || lost {
            break;
        }
    }
}

/// How a session whose link failed with `e` ended.
fn ended_by(e: &NetError) -> Ended {
    match e {
        NetError::PeerLeft => Ended::PeerLeft,
        NetError::Forgotten => Ended::Forgotten,
        _ => Ended::Lost,
    }
}

/// How often the display layout is compared with the one the session started with.
const DISPLAY_EVERY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

/// The screen size and monitors a session was agreed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The main display size, if the platform reports one.
    pub size: Option<(u32, u32)>,
    /// The monitors, relative to the screen on the Desk (empty: one monitor).
    pub monitors: Vec<Rect>,
}

impl Layout {
    /// The layout as the platform reports it now. May block (X11 holds a lock across a connect):
    /// off the async workers use [`Layout::read`].
    pub fn read_now(platform: &impl Platform) -> Self {
        Self {
            size: platform.display_size(),
            monitors: platform.monitors(),
        }
    }

    /// [`Layout::read_now`] on the blocking pool.
    pub async fn read(platform: &(impl Platform + Clone + Send + 'static)) -> Self {
        let platform = platform.clone();
        tokio::task::spawn_blocking(move || Self::read_now(&platform))
            .await
            .unwrap_or(Self {
                size: None,
                monitors: Vec::new(),
            })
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

/// What [`perform`] needs to keep the engine fed while a control send is stalled.
struct Feed<'a> {
    /// The engine, which local input reaches while the send waits.
    engine: &'a mut Engine,
    /// Where local input comes from.
    sources: &'a mut Sources,
    /// Closes the link from outside `tx`, which a pending send borrows.
    closer: &'a Closer,
    /// Start of the session, for the engine's clock.
    epoch: Instant,
    /// Hears every cursor-mode change.
    on_mode: &'a mut (dyn FnMut(Mode) + Send),
    /// Where the engine's actions land before they join the queue.
    scratch: &'a mut Vec<Action>,
}

/// Sorts what the engine made while a send is pending: sends join the `queue` in order, and
/// everything else (Swallow, Inject) runs now, so a stalled send never delays handing input
/// back to this device or taking it.
fn route<P: Platform + Sync>(made: impl Iterator<Item = Action>, queue: &mut VecDeque<Action>, platform: &P) {
    for action in made {
        match action {
            Action::Send(_) | Action::SendMotion(_) => queue.push_back(action),
            Action::Swallow(on) => platform.swallow(on),
            Action::Inject(input) => platform.inject(input),
        }
    }
}

/// Performs the engine's `actions` in order, and the ones local input makes while a send waits.
/// A failed send does not stop the rest: the Swallow and Inject actions still to run are what
/// hand input back to this device. Returns why the link is down, if a send found it so (the reader
/// task may not have stored its own result yet, so a deliberate leave must not be lost here).
///
/// A control send may take up to [`SEND_TIMEOUT`] against a peer that stopped reading. Local
/// input is still handled meanwhile (sends it makes join the queue, the Swallow and Inject
/// actions run at once), and when
/// the engine leaves `Driving` (the escape chord, the cursor back across the edge) the link is
/// closed at once: this device must not wait for a dead peer to hand input back. Dropping the
/// pending write leaves the stream mid-frame, so that link is closed and never used again.
async fn perform<P: Platform + Sync>(
    actions: &mut VecDeque<Action>,
    tx: &mut LinkTx,
    platform: &P,
    feed: &mut Feed<'_>,
) -> Option<Ended> {
    let mut link_down = None;
    while let Some(action) = actions.pop_front() {
        match action {
            Action::Send(msg) => {
                let send = tx.send_control_timeout(&msg, SEND_TIMEOUT);
                tokio::pin!(send);
                let sent = loop {
                    tokio::select! {
                        biased;
                        r = &mut send => break r,
                        event = feed.sources.local_event() => {
                            let before = feed.engine.mode();
                            let now = feed.epoch.elapsed().as_millis() as u64;
                            feed.scratch.clear();
                            feed.engine.handle_into(event, now, feed.scratch);
                            route(feed.scratch.drain(..), actions, platform);
                            let after = feed.engine.mode();
                            if after != before {
                                (feed.on_mode)(after);
                                if matches!(before, Mode::Driving) {
                                    // The write is dropped with `send`; the stream is now garbage.
                                    feed.closer.close(CloseReason::Other);
                                    break Err(NetError::Closed("send abandoned".into()));
                                }
                            }
                        }
                    }
                };
                // A peer that stops reading must not freeze the loop: a stalled send closes the link.
                if let Err(e @ (NetError::Closed(_) | NetError::PeerLeft | NetError::Forgotten)) = sent {
                    if link_down.is_none() {
                        log::info(format_args!("link ended: {e}"));
                    }
                    link_down.get_or_insert(ended_by(&e));
                }
            }
            Action::SendMotion(motion) => {
                // Motion travels as datagrams and is best-effort: the next sample supersedes a lost one.
                let _ = tx.motion_sender().send(&motion);
            }
            // Not a send, so `route` runs it now rather than queueing it again.
            other => route(std::iter::once(other), actions, platform),
        }
    }
    link_down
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
    /// The display layout changed since the session was agreed.
    Display,
}

/// Compares the display layout with `layout` every [`DISPLAY_EVERY`] and fires `changed` on a
/// lasting difference. Its own task: a slow display server (X11) stalls only this, never input.
async fn watch_display<P: Platform + Send + Sync + 'static>(
    platform: Arc<P>,
    mut layout: Layout,
    changed: oneshot::Sender<()>,
) {
    let mut seen = None;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + DISPLAY_EVERY, DISPLAY_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let p = platform.clone();
        let Ok(now) = tokio::task::spawn_blocking(move || Layout::read_now(&*p)).await else {
            continue;
        };
        if changed_twice(&mut seen, &mut layout, now) {
            log::info("the display layout changed; reconnecting to announce it");
            let _ = changed.send(());
            return;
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
    /// Fires when [`watch_display`] saw a lasting change.
    display_changed: oneshot::Receiver<()>,
    /// Whether `display_changed` may still fire (a oneshot must not be polled after it completed).
    display_open: bool,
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
            Some(now) = clip.next_reading() => Step::Reading(now),
            r = &mut self.display_changed, if self.display_open => {
                self.display_open = false;
                if r.is_ok() { Step::Display } else { Step::Skip }
            }
        }
    }
}

/// Prints `line` to stderr when `on` (`OVERDESK_DEBUG`); it is only built then. Deliberately not the
/// log file: these lines carry every pointer move, which the log must never hold.
fn trace(on: bool, line: impl FnOnce() -> String) {
    if on {
        eprintln!("[debug] {}", line());
    }
}

/// [`run`], and `on_notice` hears each problem worth telling the user (a copy too large to share).
/// `layout` is what this device announced in the session's `Hello` and Desk, read before it was
/// set up (see [`Layout::read`]); a lasting change from it ends the session.
pub async fn run_with(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: impl Platform + Send + Sync + 'static,
    layout: Layout,
    mut hear_mode: impl FnMut(Mode) + Send,
    mut on_notice: impl FnMut(String) + Send,
) -> Ended {
    // The screen edges that have the peer's screen across them; an edge without one needs no guard.
    let neighbours = desk_pair(&session.desk, session.me, session.peer)
        .ok()
        .map(|(mine, theirs)| [(-1, 0), (1, 0), (0, -1), (0, 1)].map(|(sx, sy)| touches(&mine, &theirs, sx, sy)));
    let Session {
        mut engine, mut tx, rx, ..
    } = session;
    let platform = Arc::new(platform);
    let _cleanup = Cleanup(platform.clone());
    platform.set_neighbours(neighbours);
    platform.set_move_filter(Some(engine.monitors()));
    // Plain moves matter to the engine only while it is `Local` (see `Platform::set_move_filter`);
    // in `Driven` a local move is the takeover, and `Driving` swallows. So every mode change
    // withdraws or restores the filter, here and in `perform`, before anything else hears of it.
    let monitors = engine.monitors().to_vec();
    let mut on_mode = {
        let platform = platform.clone();
        move |mode: Mode| {
            platform.set_move_filter(matches!(mode, Mode::Local).then_some(&monitors[..]));
            hear_mode(mode);
        }
    };
    // Control messages are read by their own task and queue here; local input and motion
    // datagrams are cancel-safe and are awaited by the loop directly, with no task or channel
    // hop between them and the engine.
    let (events, queue) = channel::<Event>(EVENT_QUEUE);
    let (why, mut ended) = oneshot::channel();
    // Why a send found the link down, in case the reader has not reported yet.
    let mut from_send = None;
    let (display_tx, display_changed) = oneshot::channel();
    let mut sources = Sources {
        local,
        carry: None,
        local_open: true,
        motion: rx.motion(),
        motion_open: true,
        queue,
        display_changed,
        display_open: true,
    };
    // The screen size and monitors this session was agreed on: the peer was told them, and the
    // protocol has no message to change them mid-session, so a change ends the session and the
    // reconnect announces the new layout.
    let _display = AbortOnDrop(tokio::spawn(watch_display(platform.clone(), layout, display_tx)));
    let _reader = AbortOnDrop(tokio::spawn(read_control(rx, events, why)));
    let mut clip = ClipboardPump::start(platform.clone());
    let epoch = Instant::now();
    let debug = std::env::var_os("OVERDESK_DEBUG").is_some();
    let mut actions: VecDeque<Action> = VecDeque::new();
    let mut scratch: Vec<Action> = Vec::new();
    let closer = tx.closer();
    // Performs `actions`, keeping the engine fed meanwhile; why the link is down, if a send found it so.
    macro_rules! flush {
        () => {
            perform(
                &mut actions,
                &mut tx,
                &*platform,
                &mut Feed {
                    engine: &mut engine,
                    sources: &mut sources,
                    closer: &closer,
                    epoch,
                    on_mode: &mut on_mode,
                    scratch: &mut scratch,
                },
            )
            .await
        };
    }
    loop {
        let event = match sources.next(&mut clip).await {
            Step::Event(event) => event,
            Step::Reading(now) => {
                if let Some(text) = clip.on_reading(now, &mut on_notice) {
                    actions.push_back(Action::Send(Control::Clipboard { text }));
                    // A failed send means the link is going down; the reader reports the loss.
                    if let Some(e) = flush!() {
                        from_send = Some(e);
                        break;
                    }
                }
                continue;
            }
            Step::Skip => continue,
            Step::Stop => break,
            Step::Display => {
                from_send = Some(Ended::Display);
                break;
            }
        };
        let Some(event) = intercept(event, &mut clip) else {
            continue;
        };
        // Note the loss now: the engine consumes the event, and its cleanup actions must
        // still run before the loop stops.
        let lost = event == Event::PeerLost;
        trace(debug, || format!("{:?} <- {:?}", engine.mode(), redact_event(&event)));
        let before = engine.mode();
        scratch.clear();
        engine.handle_into(event, epoch.elapsed().as_millis() as u64, &mut scratch);
        if engine.mode() != before {
            on_mode(engine.mode());
        }
        if !scratch.is_empty() {
            trace(debug, || {
                format!("  -> {:?}", scratch.iter().map(redact_action).collect::<Vec<_>>())
            });
        }
        actions.extend(scratch.drain(..));
        // A failed send ends the session after the local actions finish.
        let down = flush!();
        if lost || down.is_some() {
            from_send = from_send.or(down);
            break;
        }
    }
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
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    /// A platform that records what it was asked to do.
    #[derive(Default)]
    struct Spy(std::sync::Mutex<Vec<String>>);
    impl crate::Clipboard for Spy {}
    impl Platform for Spy {
        fn swallow(&self, on: bool) {
            self.0.lock().unwrap().push(format!("swallow {on}"));
        }
        fn inject(&self, action: Inject) {
            self.0.lock().unwrap().push(format!("{action:?}"));
        }
    }

    #[test]
    fn swallow_and_inject_run_at_once_and_only_sends_queue_in_order() {
        let spy = Spy::default();
        let mut queue = VecDeque::new();
        let send = |t: &str| Action::Send(Control::Clipboard { text: t.into() });
        route(
            [
                send("a"),
                Action::Swallow(true),
                send("b"),
                Action::Inject(Inject::ReleaseAll),
            ]
            .into_iter(),
            &mut queue,
            &spy,
        );
        assert_eq!(*spy.0.lock().unwrap(), ["swallow true", "ReleaseAll"]);
        assert_eq!(queue, [send("a"), send("b")]);
    }

    #[test]
    fn a_send_that_hit_a_leave_or_forget_keeps_its_reason() {
        assert!(matches!(ended_by(&NetError::PeerLeft), Ended::PeerLeft));
        assert!(matches!(ended_by(&NetError::Forgotten), Ended::Forgotten));
        assert!(matches!(ended_by(&NetError::Closed("x".into())), Ended::Lost));
    }

    #[tokio::test]
    async fn a_full_queue_pauses_the_reader_instead_of_ending_the_session() {
        use overdesk_net::transport::{Identity, Node};
        let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let a_node = Node::bind(&a_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = b_node.local_addr().unwrap();
        let (a, b) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        a.trust(|_| true).unwrap();
        b.trust(|_| true).unwrap();
        let (mut b_tx, _b_rx) = b.split().unwrap();
        let (_a_tx, a_rx) = a.split().unwrap();
        let (events, mut queue) = channel::<Event>(2);
        let (why, mut ended) = oneshot::channel();
        let reader = tokio::spawn(read_control(a_rx, events, why));
        // More frames than the queue holds, with nobody consuming yet.
        for _ in 0..5 {
            b_tx.send_control(&Control::Clipboard { text: "x".into() })
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!reader.is_finished(), "the reader waits for room");
        assert!(ended.try_recv().is_err(), "the session is not ended");
        // Draining lets every frame through, none dropped.
        for _ in 0..5 {
            assert!(queue.recv().await.is_some());
        }
    }

    #[tokio::test]
    async fn a_run_of_moves_is_one_wake_up_and_order_is_kept() {
        let mv = |dx, dy, x, y| Captured::Moved { dx, dy, x, y };
        let key = Captured::Key { code: 4, pressed: true };
        let (tx, mut rx) = unbounded_channel();
        for c in [mv(1, 2, 10, 20), mv(3, 4, 13, 24), key.clone(), mv(5, 6, 18, 30)] {
            tx.send(c).unwrap();
        }
        drop(tx);
        let mut carry = None;
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(4, 6, 13, 24)));
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(key));
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(5, 6, 18, 30)));
        assert_eq!(next_local(&mut rx, &mut carry).await, None);
    }

    #[tokio::test]
    async fn a_carried_move_is_merged_with_the_moves_behind_it() {
        let mv = |dx, dy, x, y| Captured::Moved { dx, dy, x, y };
        let key = Captured::Key { code: 4, pressed: true };
        let (tx, mut rx) = unbounded_channel();
        for c in [mv(1, 0, 11, 5), key.clone(), mv(2, 0, 13, 5), mv(3, 0, 16, 5)] {
            tx.send(c).unwrap();
        }
        drop(tx);
        let mut carry = None;
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(1, 0, 11, 5)));
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(key));
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(5, 0, 16, 5)));
        // A move carried over (it ended an earlier run) also absorbs what queued behind it.
        let (tx, mut rx) = unbounded_channel();
        tx.send(mv(4, 0, 20, 5)).unwrap();
        let mut carry = Some(mv(1, 0, 17, 5));
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(5, 0, 20, 5)));
    }

    /// A platform whose display is slow to read and has the width in `.0`.
    struct Slow(std::sync::atomic::AtomicU32);
    impl crate::Clipboard for Slow {}
    impl Platform for Slow {
        fn swallow(&self, _: bool) {}
        fn inject(&self, _: Inject) {}
        fn display_size(&self) -> Option<(u32, u32)> {
            std::thread::sleep(Duration::from_millis(30));
            Some((self.0.load(std::sync::atomic::Ordering::SeqCst), 1080))
        }
    }

    #[tokio::test]
    async fn a_lasting_display_change_is_reported_by_the_watcher_task() {
        let platform = Arc::new(Slow(1920.into()));
        let base = Layout::read_now(&*platform);
        let (tx, mut rx) = oneshot::channel();
        let _watch = AbortOnDrop(tokio::spawn(watch_display(platform.clone(), base, tx)));
        // The slow reads never reach the caller: this task stays free while they run.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(rx.try_recv().is_err(), "no change, no report");
        platform.0.store(2560, std::sync::atomic::Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("reported")
            .expect("sent");
    }

    #[test]
    fn a_display_change_counts_only_when_two_readings_in_a_row_agree() {
        let layout = |w| Layout {
            size: Some((w, 1080)),
            monitors: vec![],
        };
        let (mut base, mut seen) = (layout(1920), None);
        let (base, seen) = (&mut base, &mut seen);
        assert!(!changed_twice(seen, base, layout(1920)));
        assert!(!changed_twice(seen, base, layout(2560)), "one odd reading is ignored");
        assert!(!changed_twice(seen, base, layout(1920)), "and forgotten");
        assert!(!changed_twice(seen, base, layout(2560)));
        assert!(
            changed_twice(seen, base, layout(2560)),
            "a lasting change ends the session"
        );
    }

    #[test]
    fn an_empty_start_reading_is_replaced_by_the_first_real_one() {
        let layout = |w| Layout {
            size: Some((w, 1080)),
            monitors: vec![],
        };
        let (mut base, mut seen) = (layout(0), None);
        assert!(
            !changed_twice(&mut seen, &mut base, layout(0)),
            "an empty reading is no change"
        );
        assert!(
            !changed_twice(&mut seen, &mut base, layout(1920)),
            "the first real one is the baseline"
        );
        assert_eq!(base, layout(1920));
        assert!(!changed_twice(&mut seen, &mut base, layout(1920)));
        assert!(
            !changed_twice(&mut seen, &mut base, layout(0)),
            "a later empty reading is ignored"
        );
    }

    #[tokio::test]
    async fn a_move_that_turns_back_is_not_merged_into_the_run() {
        let mv = |dx, dy, x, y| Captured::Moved { dx, dy, x, y };
        let (tx, mut rx) = unbounded_channel();
        for c in [mv(60, 0, 1439, 5), mv(-10, 0, 1429, 5), mv(-5, 3, 1424, 8)] {
            tx.send(c).unwrap();
        }
        drop(tx);
        let mut carry = None;
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(60, 0, 1439, 5)));
        // The carried turn-back then absorbs the move behind it, which goes the same way.
        assert_eq!(next_local(&mut rx, &mut carry).await, Some(mv(-15, 3, 1424, 8)));
        assert_eq!(next_local(&mut rx, &mut carry).await, None);
    }
}
