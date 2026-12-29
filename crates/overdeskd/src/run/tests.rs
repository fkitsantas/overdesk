use super::*;
use crate::testing::Display;
use overdesk_proto::{Os, PeerId};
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
    fn set_neighbours(&self, edges: Option<[bool; 4]>) {
        self.0.lock().unwrap().push(format!("neighbours {edges:?}"));
    }
}

#[test]
fn swallow_and_inject_run_at_once_and_only_sends_queue_in_order() {
    let spy = Spy::default();
    let mut queue = VecDeque::new();
    let send = |t: &str| Action::Send(Control::Clipboard { text: t.into() });
    route(
        &mut [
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
fn a_session_that_ends_gives_input_back_and_guards_no_edge() {
    let spy = Arc::new(Spy::default());
    drop(Cleanup(spy.clone()));
    assert_eq!(
        *spy.0.lock().unwrap(),
        ["swallow false", "neighbours None", "ReleaseAll"]
    );
}

#[test]
fn a_desk_the_engine_cannot_lay_out_is_not_applied_and_not_announced() {
    use overdesk_core::arrange::{Block, Placement, Side, desk_for};
    let (me, peer) = (PeerId([1; 16]), PeerId([2; 16]));
    let rect = |x| overdesk_proto::Rect {
        x,
        y: 0,
        w: 100,
        h: 100,
    };
    let (ours, theirs) = (Block::new(vec![rect(0)]).unwrap(), Block::new(vec![rect(0)]).unwrap());
    let good = desk_for(
        me,
        peer,
        &ours,
        &theirs,
        Placement::from_side(Side::Right, &ours, &theirs),
        None,
    )
    .unwrap();
    let mut engine = Engine::new((me, Os::MacOs), (peer, Os::Windows), &good).unwrap();
    let mut told = 0;
    assert_eq!(lay(&mut engine, &Spy::default(), &good, &mut |_| told += 1), None);
    let mut empty = good.clone();
    empty.screens.clear();
    assert_eq!(
        lay(&mut engine, &Spy::default(), &empty, &mut |_| told += 1),
        Some(Ended::Display)
    );
    assert_eq!(told, 1, "only the Desk that was laid out is announced");
}

#[test]
fn only_the_newest_motion_waits_behind_a_stalled_send() {
    let spy = Spy::default();
    let mut queue = VecDeque::new();
    let at = |seq| Action::SendMotion(overdesk_proto::Motion { seq, x: 1, y: 1 });
    let send = Action::Send(Control::Clipboard { text: "a".into() });
    route(&mut [at(1), send.clone(), at(2), at(3)].into_iter(), &mut queue, &spy);
    assert_eq!(queue, [send, at(3)]);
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
    a_node.set_gate(|_, _| true);
    let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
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
    let secs = |n| std::time::Duration::from_secs(n);
    // The reader fills the queue and then waits with the next frame in hand: it neither ends the session nor drops it.
    tokio::time::timeout(secs(10), async {
        while queue.len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the queue fills");
    assert!(
        !reader.is_finished() && ended.try_recv().is_err(),
        "a full queue ended the session"
    );
    // Draining lets every frame through, none dropped, and the session goes on.
    for _ in 0..5 {
        let frame = tokio::time::timeout(secs(10), queue.recv()).await;
        assert!(matches!(frame, Ok(Some(_))), "a frame was dropped");
    }
    b_tx.send_control(&Control::Clipboard { text: "y".into() })
        .await
        .unwrap();
    let sixth = tokio::time::timeout(secs(10), queue.recv()).await;
    assert!(matches!(sixth, Ok(Some(_))), "a sixth frame still arrives");
    assert!(
        !reader.is_finished() && ended.try_recv().is_err(),
        "the session is not ended"
    );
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

#[tokio::test]
async fn a_lasting_display_change_is_reported_by_the_watcher_task() {
    let platform = Arc::new(Display {
        delay: Duration::from_millis(30),
        ..Display::new(1920, 1080)
    });
    let base = Layout::read_now(&*platform);
    let (tx, mut rx) = unbounded_channel();
    let _watch = AbortOnDrop(tokio::spawn(watch_display(
        platform.clone(),
        base,
        Duration::from_millis(20),
        tx,
    )));
    // The slow reads never reach the caller: this task stays free while they run. Three reads of the
    // unchanged display have gone by, so "no report" is not just "not looked yet".
    while platform.reads.load(std::sync::atomic::Ordering::SeqCst) < 3 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(rx.try_recv().is_err(), "no change, no report");
    platform.width.store(2560, std::sync::atomic::Ordering::SeqCst);
    let now = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reported")
        .expect("sent");
    assert_eq!(now.size, Some((2560, 1080)));
    // The new layout is the baseline now: it is not reported again, and the next change is.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(rx.try_recv().is_err(), "reported once");
    platform.width.store(1920, std::sync::atomic::Ordering::SeqCst);
    let back = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    assert_eq!(back.unwrap().unwrap().size, Some((1920, 1080)));
}

#[tokio::test]
async fn a_hung_display_reading_is_not_joined_by_the_next_sessions_watcher() {
    let platform = Arc::new(Display {
        delay: Duration::from_millis(600),
        ..Display::new(1920, 1080)
    });
    let reads = || platform.reads.load(std::sync::atomic::Ordering::SeqCst);
    let watch = || {
        let (tx, rx) = unbounded_channel();
        let base = Layout::default();
        let task = tokio::spawn(watch_display(platform.clone(), base, Duration::from_millis(10), tx));
        (AbortOnDrop(task), rx)
    };
    let first = watch();
    while reads() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(first); // the session ends; its reading is still stuck in the display server
    let _second = watch();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        reads(),
        1,
        "the next watcher waits for the stuck reading instead of adding a thread"
    );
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

#[test]
fn every_captured_input_but_the_escape_chord_becomes_local_input() {
    let gesture = overdesk_proto::Gesture::Magnify { milli: 40 };
    assert_eq!(
        to_local(Captured::Gesture {
            gesture,
            phase: overdesk_proto::Phase::Began
        }),
        Some(Local::Gesture {
            gesture,
            phase: overdesk_proto::Phase::Began
        })
    );
    assert_eq!(to_local(Captured::Escape), None);
}

/// A platform whose first display read panics; later ones say the width in `.0`.
struct Flaky(std::sync::atomic::AtomicU32, std::sync::atomic::AtomicBool);
impl crate::Clipboard for Flaky {}
impl Platform for Flaky {
    fn swallow(&self, _: bool) {}
    fn inject(&self, _: Inject) {}
    fn display_size(&self) -> Option<(u32, u32)> {
        assert!(
            self.1.swap(true, std::sync::atomic::Ordering::SeqCst),
            "the OS call blew up"
        );
        Some((self.0.load(std::sync::atomic::Ordering::SeqCst), 1080))
    }
}

#[tokio::test]
async fn a_display_read_that_panics_does_not_end_the_watching() {
    let platform = Arc::new(Flaky(1920.into(), false.into()));
    let base = Layout {
        size: Some((1920, 1080)),
        monitors: Vec::new(),
    };
    let (tx, mut rx) = unbounded_channel();
    let _watch = AbortOnDrop(tokio::spawn(watch_display(
        platform.clone(),
        base,
        Duration::from_millis(20),
        tx,
    )));
    // The first read panics; the watcher goes on to the next, which now differs from the start.
    platform.0.store(2560, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("still watching")
        .expect("reported");
}

#[tokio::test]
async fn the_layout_is_read_off_the_async_threads_as_the_platform_reports_it() {
    let layout = Layout::read_dyn(Arc::new(Display::new(1280, 800))).await;
    assert_eq!((layout.size, layout.monitors.len()), (Some((1280, 800)), 0));
}

#[tokio::test]
async fn reading_stops_when_nobody_is_left_to_hear_the_peer() {
    use overdesk_net::transport::{Identity, Node};
    let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a_node = Node::bind(&a_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    a_node.set_gate(|_, _| true);
    let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
    let addr = b_node.local_addr().unwrap();
    let (a, b) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    let (mut a, mut b) = (a.unwrap(), b.unwrap());
    a.trust(|_| true).unwrap();
    b.trust(|_| true).unwrap();
    let (mut b_tx, _b_rx) = b.split().unwrap();
    let (_a_tx, a_rx) = a.split().unwrap();
    let (events, queue) = channel::<Event>(2);
    let (why, ended) = oneshot::channel();
    drop(queue); // the session loop is gone
    let reader = tokio::spawn(read_control(a_rx, events, why));
    b_tx.send_control(&Control::Clipboard { text: "x".into() })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), reader)
        .await
        .expect("the reader ends")
        .unwrap();
    assert!(ended.await.is_err(), "no loss was reported: the peer is still there");
}

/// Two established sessions over loopback: A (1000x600, the dialer, which put B on its right) and B (800x600).
async fn sessions() -> (Session, Session) {
    use crate::session::establish;
    use overdesk_net::session::Me;
    use overdesk_net::transport::{Identity, Node};
    let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a_node = Node::bind(&a_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    a_node.set_gate(|_, _| true);
    let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
    let addr = b_node.local_addr().unwrap();
    let (a, b) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    let (a, b) = (a.unwrap(), b.unwrap());
    let (a_fp, b_fp) = (a.local_fingerprint(), b.local_fingerprint());
    let (a_me, b_me) = (Me::new("a", Os::MacOs, 1000, 600), Me::new("b", Os::Windows, 800, 600));
    let (a, b) = tokio::join!(
        establish(a, move |f| *f == b_fp, &a_me, crate::Side::Right, None, vec![]),
        establish(b, move |f| *f == a_fp, &b_me, crate::Side::Right, None, vec![]),
    );
    (a.unwrap(), b.unwrap())
}

/// B's Desk at `version`, with A on B's left, `offset` down.
fn from_b((a, b): (PeerId, PeerId), version: u64, offset: i32) -> Desk {
    use overdesk_core::arrange::{Block, Side, desk_for};
    let (mine, theirs) = (
        Block::new(vec![Rect::whole(800, 600)]).unwrap(),
        Block::new(vec![Rect::whole(1000, 600)]).unwrap(),
    );
    let at = Placement {
        mine: 0,
        side: Side::Left,
        theirs: 0,
        offset,
    };
    Desk {
        version,
        ..desk_for(b, a, &mine, &theirs, at, None).unwrap()
    }
}

/// What B receives within `ms` milliseconds.
async fn heard(b: &mut Session, ms: u64) -> Vec<Control> {
    let mut got = Vec::new();
    while let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(ms), b.rx.recv_control()).await {
        got.push(msg);
    }
    got
}

#[tokio::test]
async fn a_change_mid_crossing_is_held_then_applied_and_a_peers_desk_is_never_echoed_or_flooded_through() {
    use overdesk_core::arrange::Side;
    let (a, mut b) = sessions().await;
    let ids = (a.me, a.peer);
    let (spy, seen) = (
        Arc::new(Spy::default()),
        Arc::new(std::sync::Mutex::new(Vec::<Desk>::new())),
    );
    let (local, capture) = unbounded_channel();
    let (edit, edits) = unbounded_channel();
    let task = tokio::spawn({
        let (spy, seen) = (spy.clone(), seen.clone());
        async move {
            let mut on_desk = move |d: &Desk| seen.lock().unwrap().push(d.clone());
            let live = Live {
                edits,
                on_desk: &mut on_desk,
                send_timeout: SEND_TIMEOUT,
            };
            run_session(a, capture, spy, Layout::default(), live, &mut |_| {}, &mut |_| {}).await
        }
    });
    // Push past A's right edge: the cursor is on B.
    local
        .send(Captured::Moved {
            dx: 5,
            dy: 0,
            x: 999,
            y: 300,
        })
        .unwrap();
    assert!(matches!(heard(&mut b, 300).await[..], [Control::Focus { .. }]));
    // The user moves B below A while it is there: sent and shown at once, but laid out only when the cursor is home.
    let below = Placement {
        mine: 0,
        side: Side::Below,
        theirs: 0,
        offset: 10,
    };
    edit.send(below).unwrap();
    let sent = heard(&mut b, 300).await;
    let [Control::Desk(mine)] = &sent[..] else {
        panic!("{sent:?}")
    };
    assert_eq!(mine.version, 2);
    assert_eq!(seen.lock().unwrap().len(), 1);
    let neighbours = || {
        spy.0
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("neighbours"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        neighbours(),
        ["neighbours Some([false, true, false, false])"],
        "still the old edges"
    );
    local.send(Captured::Escape).unwrap();
    crate::testing::wait_for("the held Desk is laid out", || neighbours().len() == 2).await;
    assert_eq!(
        neighbours()[1],
        "neighbours Some([false, false, false, true])",
        "B is below now"
    );
    assert!(!heard(&mut b, 200).await.iter().any(|m| matches!(m, Control::Desk(_))));

    // B's own edit is taken (it outranks) and shown, and nothing is sent back for it.
    let theirs = from_b(ids, 3, 5);
    b.tx.send_control(&Control::Desk(theirs.clone())).await.unwrap();
    crate::testing::wait_for("B's Desk adopted", || seen.lock().unwrap().last() == Some(&theirs)).await;
    assert!(
        !heard(&mut b, 300).await.iter().any(|m| matches!(m, Control::Desk(_))),
        "no echo"
    );
    // A flood inside the gap: one is taken, the newest of the rest after it, nothing in between.
    for v in 4..=7 {
        b.tx.send_control(&Control::Desk(from_b(ids, v, 5 + v as i32)))
            .await
            .unwrap();
    }
    crate::testing::wait_for("the newest of the flood", || {
        seen.lock().unwrap().last().is_some_and(|d| d.version == 7)
    })
    .await;
    let versions: Vec<u64> = seen.lock().unwrap().iter().map(|d| d.version).collect();
    assert!(
        versions.len() <= 5 && versions.windows(2).all(|w| w[0] < w[1]),
        "{versions:?}"
    );
    assert!(
        !heard(&mut b, 300).await.iter().any(|m| matches!(m, Control::Desk(_))),
        "no echo"
    );
    drop(edit);
    drop(local);
    drop(b);
    assert!(task.await.is_ok());
}

/// Runs `a` with what it lays out recorded: the user's edits go in through the sender returned.
#[allow(clippy::type_complexity)]
fn running(
    a: Session,
) -> (
    tokio::sync::mpsc::UnboundedSender<Captured>,
    tokio::sync::mpsc::UnboundedSender<Placement>,
    Arc<std::sync::Mutex<Vec<Desk>>>,
    tokio::task::JoinHandle<Ended>,
) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Desk>::new()));
    let (local, capture) = unbounded_channel();
    let (edit, edits) = unbounded_channel();
    let task = tokio::spawn({
        let seen = seen.clone();
        async move {
            let mut on_desk = move |d: &Desk| seen.lock().unwrap().push(d.clone());
            let live = Live {
                edits,
                on_desk: &mut on_desk,
                send_timeout: SEND_TIMEOUT,
            };
            let platform = Arc::new(Spy::default());
            run_session(a, capture, platform, Layout::default(), live, &mut |_| {}, &mut |_| {}).await
        }
    });
    (local, edit, seen, task)
}

#[tokio::test]
async fn an_arrangement_that_does_not_fit_and_desks_that_break_the_rules_are_refused_and_the_session_goes_on() {
    use overdesk_core::arrange::Side;
    use overdesk_proto::MAX_VERSION_JUMP;
    let (a, mut b) = sessions().await;
    let ids = (a.me, a.peer);
    let (local, edit, seen, task) = running(a);
    // A monitor B does not have.
    edit.send(Placement {
        mine: 0,
        side: Side::Below,
        theirs: 9,
        offset: 0,
    })
    .unwrap();
    assert!(heard(&mut b, 200).await.is_empty(), "nothing sent for it");
    // Too far ahead of the counter.
    let jump = from_b(ids, MAX_VERSION_JUMP + 2, 5);
    b.tx.send_control(&Control::Desk(jump)).await.unwrap();
    // Taken, then one written by A's id that comes too soon, so it is held and refused when due.
    let good = from_b(ids, 2, 5);
    let forged = Desk {
        author: ids.0,
        ..from_b(ids, 3, 7)
    };
    for d in [good.clone(), forged] {
        b.tx.send_control(&Control::Desk(d)).await.unwrap();
    }
    crate::testing::wait_for("B's Desk adopted", || !seen.lock().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*seen.lock().unwrap(), [good], "only the Desk that keeps the rules");
    assert!(!task.is_finished(), "the session goes on");
    drop((edit, local, b));
    assert!(task.await.is_ok());
}

#[tokio::test]
async fn a_session_whose_desk_cannot_be_read_back_runs_without_arranging() {
    use overdesk_core::arrange::Side;
    let (mut a, mut b) = sessions().await;
    a.desk.screens.clear();
    let (local, edit, seen, task) = running(a);
    edit.send(Placement {
        mine: 0,
        side: Side::Below,
        theirs: 0,
        offset: 0,
    })
    .unwrap();
    assert!(heard(&mut b, 300).await.is_empty(), "no Desk was sent");
    assert!(seen.lock().unwrap().is_empty());
    assert!(!task.is_finished(), "the session goes on");
    drop((edit, local, b));
    assert!(task.await.is_ok());
}

#[tokio::test]
async fn a_session_run_for_a_test_takes_the_peers_desk_without_echoing_it() {
    let (a, mut b) = sessions().await;
    let ids = (a.me, a.peer);
    /// A [`Spy`] the test can still read after the session took it.
    struct Shared(Arc<Spy>);
    impl crate::Clipboard for Shared {}
    impl Platform for Shared {
        fn swallow(&self, on: bool) {
            self.0.swallow(on);
        }
        fn inject(&self, action: Inject) {
            self.0.inject(action);
        }
        fn set_neighbours(&self, edges: Option<[bool; 4]>) {
            self.0.set_neighbours(edges);
        }
    }
    let spy = Arc::new(Spy::default());
    let laid = || {
        spy.0
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("neighbours Some"))
            .count()
    };
    let (local, capture) = unbounded_channel();
    let platform = Shared(spy.clone());
    let task = tokio::spawn(run_with(a, capture, platform, Layout::default(), |_| {}, |_| {}));
    crate::testing::wait_for("the first Desk laid out", || laid() == 1).await;
    b.tx.send_control(&Control::Desk(from_b(ids, 2, 5))).await.unwrap();
    crate::testing::wait_for("B's Desk laid out", || laid() == 2).await;
    assert!(
        !heard(&mut b, 300).await.iter().any(|m| matches!(m, Control::Desk(_))),
        "no echo"
    );
    assert!(!task.is_finished(), "laid out, so the session goes on");
    drop((local, b));
    assert!(task.await.is_ok());
}

#[tokio::test]
async fn an_arrangement_whose_desk_cannot_be_sent_ends_the_session_as_lost() {
    use overdesk_core::arrange::Side;
    let (a, b) = sessions().await;
    let closer = a.tx.closer();
    // Queued, and the link closed, before the session's task first runs.
    let (_local, edit, seen, task) = running(a);
    edit.send(Placement {
        mine: 0,
        side: Side::Below,
        theirs: 0,
        offset: 0,
    })
    .unwrap();
    closer.close(CloseReason::Other);
    let ended = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended, Ended::Lost);
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "shown here, though it never reached the peer"
    );
    drop(b);
}

#[tokio::test]
async fn a_monitor_list_that_comes_too_soon_is_laid_out_after_the_gap_and_the_newest_wins() {
    let (a, mut b) = sessions().await;
    let peer = a.peer;
    // All three are waiting before A's loop first runs, so the last two are well inside the gap after the first.
    for w in [900, 1100, 1200] {
        let list = vec![Rect::whole(w, 600)];
        b.tx.send_control(&Control::Monitors { list }).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (local, edit, seen, task) = running(a);
    let widths = |desks: &[&Desk]| {
        desks
            .iter()
            .filter_map(|d| d.screens.iter().find(|s| s.peer == peer).map(|s| s.w))
            .collect::<Vec<_>>()
    };
    let sent = heard(&mut b, 500).await;
    let relayed: Vec<&Desk> = sent
        .iter()
        .filter_map(|m| match m {
            Control::Desk(d) => Some(d),
            _ => None,
        })
        .collect();
    assert_eq!(
        widths(&relayed),
        [900, 1200],
        "one at once, then only the newest held one"
    );
    assert_eq!(widths(&seen.lock().unwrap().iter().collect::<Vec<_>>()), [900, 1200]);
    assert!(!task.is_finished(), "the session goes on");
    drop((edit, local, b));
    assert!(task.await.is_ok());
}
