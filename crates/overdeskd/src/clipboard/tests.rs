use super::*;

fn some(s: &str) -> Option<String> {
    Some(s.into())
}

/// A clipboard whose writes block until released, as when another app holds it.
struct Held {
    /// Texts written so far.
    written: Mutex<Vec<String>>,
    /// Open while writes may proceed.
    open: (Mutex<bool>, Condvar),
    /// How many writes have begun (and may be waiting for `open`).
    entered: std::sync::atomic::AtomicUsize,
    /// How many texts `try_clipboard_text` returned.
    reads: std::sync::atomic::AtomicUsize,
    /// What `try_clipboard_text` returns.
    text: String,
}
impl Clipboard for Held {
    fn set_clipboard_text(&self, text: &str) {
        self.entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (m, c) = &self.open;
        drop(c.wait_while(m.lock().unwrap(), |open| !*open).unwrap());
        self.written.lock().unwrap().push(text.into());
    }
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(Some(self.text.clone()))
    }
}
fn held(text: String) -> Arc<Held> {
    Arc::new(Held {
        written: Mutex::default(),
        open: (Mutex::new(false), Condvar::new()),
        entered: 0.into(),
        reads: 0.into(),
        text,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_clipboard_keeps_only_the_newest_pending_text() {
    let p = held(String::new());
    let writer = LatestWriter::spawn(p.clone());
    for i in 0..1000 {
        writer.write(format!("t{i}"));
    }
    *p.open.0.lock().unwrap() = true;
    p.open.1.notify_all();
    for _ in 0..100 {
        if p.written.lock().unwrap().last().is_some_and(|t| t == "t999") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let written = p.written.lock().unwrap().clone();
    assert_eq!(written.last().map(String::as_str), Some("t999"));
    assert!(written.len() <= 2, "{} writes", written.len());
}

#[test]
fn a_copy_too_big_to_send_is_not_read_twice() {
    let big = "x".repeat(overdesk_proto::MAX_FRAME_LEN);
    let p = held(big);
    let got = read_checked_unless(
        &*p,
        |q| q.try_clipboard_text(),
        |t| matches!(t, Some(Some(t)) if !fits_frame(t)),
        |_| false,
    );
    assert!(got.is_some(), "reported as a copy, so the user can be told");
    assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A small text with no tokens is still confirmed by a second read.
    let p = held("ok".into());
    assert!(read_checked_unless(&*p, |q| q.try_clipboard_text(), |_| false, |_| false).is_some());
    assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_unchanged_reading_is_not_read_again() {
    let p = held("same".into());
    let same = key(&Reading::Text(some("same")));
    let got = read_clean(p.clone(), Some(same)).await;
    assert_eq!(got, Ok((Reading::Text(some("same")), same)));
    assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A different previous reading gets the full stability check.
    let got = read_clean(p.clone(), Some(key(&Reading::Text(None)))).await;
    assert_eq!(got, Ok((Reading::Text(some("same")), same)), "the key of what was read");
    assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[test]
fn a_different_reading_does_not_make_the_peers_text_sendable() {
    let mut sync = ClipboardSync::new(None);
    sync.received("from peer");
    // The clipboard reads empty first, then shows the peer's text: still the echo.
    assert_eq!(sync.local_changed(some("")), None);
    assert_eq!(sync.local_changed(some("from peer")), None);
    // Once seen, the echo is spent: copying it again by hand is a real copy.
    assert_eq!(sync.local_changed(some("other")), some("other"));
    assert_eq!(sync.local_changed(some("from peer")), some("from peer"));
}

#[test]
fn a_read_is_trusted_only_when_clean_and_unchanged() {
    let t = || some("secret?");
    // Tokens match and neither check was private: sent.
    assert_eq!(trusted_read((false, false), (Some(1), Some(1)), t(), None), Some(t()));
    // Private before or after the read: skipped.
    assert_eq!(trusted_read((true, false), (Some(1), Some(1)), t(), None), None);
    assert_eq!(trusted_read((false, true), (Some(1), Some(1)), t(), None), None);
    // Something was copied during the read: skipped.
    assert_eq!(trusted_read((false, false), (Some(1), Some(2)), t(), None), None);
    // No tokens: the immediate re-read must agree.
    assert_eq!(trusted_read((false, false), (None, None), t(), Some(&t())), Some(t()));
    assert_eq!(
        trusted_read((false, false), (None, None), t(), Some(&some("other"))),
        None
    );
    assert_eq!(trusted_read((false, false), (None, None), t(), None), None);
}

#[test]
fn polling_reads_only_when_the_counter_moves() {
    let mut last = None;
    assert!(clipboard_moved(&mut last, Some(7)));
    assert!(!clipboard_moved(&mut last, Some(7)));
    assert!(clipboard_moved(&mut last, Some(8)));
    // No counter: always read.
    assert!(clipboard_moved(&mut last, None));
    assert!(clipboard_moved(&mut last, None));
}

#[test]
fn existing_clipboard_is_not_sent_but_later_copies_are() {
    let mut c = ClipboardSync::new(some("old"));
    assert_eq!(c.local_changed(some("old")), None);
    assert_eq!(c.local_changed(some("new")), some("new"));
    assert_eq!(c.local_changed(some("new")), None, "unchanged text is sent once");
}

#[test]
fn an_unreadable_start_takes_the_first_text_as_baseline_without_sending_it() {
    let mut c = ClipboardSync::unknown();
    assert_eq!(c.local_changed(None), None, "a skipped read decides nothing");
    assert_eq!(c.local_changed(some("secret")), None, "baseline, never sent");
    assert_eq!(c.local_changed(some("secret")), None);
    assert_eq!(c.local_changed(some("new")), some("new"));
}

#[test]
fn peer_text_is_not_echoed_but_a_later_copy_of_it_is() {
    let mut c = ClipboardSync::new(None);
    c.received("from peer");
    assert_eq!(c.local_changed(some("from peer")), None);
    assert_eq!(c.local_changed(some("mine")), some("mine"));
    assert_eq!(c.local_changed(some("from peer")), some("from peer"));
}

#[test]
fn a_peer_text_replaced_before_it_was_written_is_not_an_echo_later() {
    let mut c = ClipboardSync::new(None);
    c.received("a");
    c.received("b");
    c.unreceive("a");
    assert_eq!(c.local_changed(some("b")), None);
    assert_eq!(
        c.local_changed(some("a")),
        some("a"),
        "never written, so the user's own copy"
    );
}

#[test]
fn unreceiving_a_text_that_never_came_forgets_nothing() {
    let mut c = ClipboardSync::new(None);
    c.received("a");
    c.unreceive("z");
    assert_eq!(c.local_changed(some("a")), None, "still the peer's echo");
}

#[test]
fn a_write_that_asks_for_no_pause_lets_the_next_one_through_at_once() {
    use std::sync::mpsc::channel;
    let (tx, written) = channel();
    let writer = LatestWriter::paced("overdesk-clipboard", Duration::from_secs(60), move |t: String| {
        tx.send(t).unwrap();
        false
    });
    let wait = Duration::from_secs(10);
    writer.write("a".into());
    assert_eq!(written.recv_timeout(wait).unwrap(), "a");
    writer.write("b".into());
    assert_eq!(
        written.recv_timeout(wait).unwrap(),
        "b",
        "not held for the minute's pause"
    );
}

#[test]
fn a_writer_whose_thread_the_os_refuses_drops_its_writes() {
    // More stack than any address space holds: the OS refuses the thread.
    let thread = std::thread::Builder::new().stack_size(1 << 62);
    let writer = LatestWriter::paced_on(thread, "overdesk-clipboard", WRITE_EVERY, |_: String| {
        unreachable!("no thread runs it")
    });
    assert_eq!(writer.write("a".into()), None);
    assert_eq!(
        writer.write("b".into()).as_deref(),
        Some("a"),
        "nobody takes the writes"
    );
}

#[test]
fn writing_over_a_pending_text_reports_the_one_replaced() {
    // Closed: the thread takes "a" and blocks in the write, so "b" and "c" queue behind it.
    let p = held(String::new());
    let writer = LatestWriter::spawn(p.clone());
    assert_eq!(writer.write("a".into()), None);
    // Until the thread has taken "a", "b" would replace it in the queue instead of waiting behind it.
    while p.entered.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(writer.write("b".into()), None);
    assert_eq!(writer.write("c".into()).as_deref(), Some("b"));
    *p.open.0.lock().unwrap() = true;
    p.open.1.notify_all();
}

#[test]
fn texts_from_several_peers_close_together_are_all_recognised_as_echoes() {
    let mut c = ClipboardSync::new(None);
    for t in ["a", "b", "c"] {
        c.received(t);
    }
    for t in ["a", "b", "c"] {
        assert_eq!(c.local_changed(some(t)), None, "{t}");
    }
    for t in ["1", "2", "3", "4", "5"] {
        c.received(t);
    }
    assert_eq!(
        c.local_changed(some("1")),
        some("1"),
        "only the newest few are remembered"
    );
    assert_eq!(c.local_changed(some("5")), None);
}

#[test]
fn a_peer_text_overwritten_before_it_was_read_is_not_an_echo_later() {
    let mut c = ClipboardSync::new(None);
    for t in ["a", "b", "c"] {
        c.received(t);
    }
    assert_eq!(
        c.local_changed(some("b")),
        None,
        "a was written and replaced between two readings"
    );
    assert_eq!(c.local_changed(some("a")), some("a"), "the user's own copy");
    assert_eq!(c.local_changed(some("c")), None, "a later text is still on its way");
}

#[test]
fn the_peers_text_is_written_at_most_once_per_interval_and_the_newest_wins() {
    use std::sync::mpsc::{channel, sync_channel};
    use std::time::Instant;
    let (started, begun) = channel();
    let (release, gate) = sync_channel::<()>(1);
    let writer = LatestWriter::paced("overdesk-clipboard", WRITE_EVERY, move |t: String| {
        let first = t == "a";
        started.send((t, Instant::now())).unwrap();
        if first {
            gate.recv().unwrap(); // the OS holds the first write while the others arrive
        }
        true
    });
    let wait = Duration::from_secs(10);
    writer.write("a".into());
    assert_eq!(begun.recv_timeout(wait).unwrap().0, "a");
    for t in ["b", "c", "d"] {
        writer.write(t.into());
    }
    let released = Instant::now();
    release.send(()).unwrap();
    let (text, at) = begun.recv_timeout(wait).unwrap();
    assert_eq!(text, "d", "the newest replaced the rest");
    assert!(at - released >= WRITE_EVERY, "too soon after the last write");
}

#[test]
fn a_draining_writer_applies_the_waiting_text_when_it_closes() {
    use std::sync::mpsc::{Sender, channel};
    // Writes "a", which the OS holds until "b" is waiting and the writer has closed.
    let close_behind = |drain: bool, tx: Sender<String>| {
        let (release, gate) = channel::<()>();
        let mut writer = LatestWriter::paced("overdesk-clipboard", WRITE_EVERY, move |t: String| {
            if t == "a" {
                gate.recv().unwrap();
            }
            tx.send(t).unwrap();
            true
        });
        if drain {
            writer = writer.draining();
        }
        writer.write("a".into());
        writer.write("b".into()); // replaces "a" if the thread has not taken it yet
        drop(writer);
        let _ = release.send(()); // gone with the thread if it never took "a"
    };
    let (tx, written) = channel();
    close_behind(true, tx);
    // The thread drops its sender when it ends, which ends these iterations.
    assert_eq!(
        written.iter().last().as_deref(),
        Some("b"),
        "the newest copy is not lost"
    );
    // Without it (the Pro cursor), a stale payload is dropped with the writer.
    let (tx, written) = channel();
    close_behind(false, tx);
    assert!(written.iter().all(|t| t != "b"), "a stale payload was applied");
}

#[test]
fn failed_write_does_not_send_the_old_text() {
    let mut c = ClipboardSync::new(some("old"));
    c.received("from peer");
    assert_eq!(c.local_changed(some("old")), None);
}

#[test]
fn empty_and_oversized_text_is_skipped() {
    let mut c = ClipboardSync::new(None);
    assert_eq!(c.local_changed(some("")), None);
    assert_eq!(c.local_changed(None), None);
    let max = overdesk_proto::MAX_FRAME_LEN - CLIPBOARD_FRAME_OVERHEAD;
    assert_eq!(c.local_changed(Some("x".repeat(max + 1))), None);
    assert!(c.local_changed(Some("y".repeat(max))).is_some());
}

#[test]
fn an_oversize_reading_is_a_digest_reported_once() {
    let mut c = ClipboardSync::new(None);
    let d = (7, 2_000_000);
    c.local_too_large(d);
    assert!(c.take_too_large());
    c.local_too_large(d);
    assert!(!c.take_too_large(), "the same copy read again is not new");
    // As the starting clipboard it is a baseline, not news.
    let mut c = ClipboardSync::unknown();
    c.local_too_large(d);
    assert!(!c.take_too_large());
    assert_eq!(c.local_changed(some("ok")), some("ok"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_read_keeps_a_digest_not_the_text() {
    let big = "x".repeat(overdesk_proto::MAX_FRAME_LEN);
    let p = held(big.clone());
    let large = Reading::TooLarge(digest(&big));
    assert_eq!(read_clean(p, None).await, Ok((large.clone(), key(&large))));
}

#[tokio::test]
async fn the_first_reading_is_the_baseline_even_when_empty_and_never_sent() {
    let mut notice = |_: String| {};
    let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
    assert_eq!(pump.on_reading(Reading::Text(some("old")), &mut notice), None);
    assert_eq!(pump.on_reading(Reading::Text(some("old")), &mut notice), None);
    assert_eq!(pump.on_reading(Reading::Text(some("new")), &mut notice), some("new"));
    // An empty clipboard at the start is a known baseline: the first copy is sent.
    let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
    assert_eq!(pump.on_reading(Reading::Text(None), &mut notice), None);
    assert_eq!(
        pump.on_reading(Reading::Text(some("first")), &mut notice),
        some("first")
    );
    // An unreadable start may hide a secret: the first text is then the baseline.
    let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
    assert_eq!(pump.on_reading(Reading::Unreadable, &mut notice), None);
    assert_eq!(pump.on_reading(Reading::Text(some("secret")), &mut notice), None);
    assert_eq!(pump.on_reading(Reading::Text(some("next")), &mut notice), some("next"));
}

#[tokio::test]
async fn readings_are_latest_wins_taken_once_and_end_with_the_watcher() {
    let readings = Arc::<Readings>::default();
    let (mut pump, _) = (ClipboardPump::start(Arc::new(crate::testing::Silent)), ());
    pump.readings = readings.clone();
    let guard = CloseOnDrop(readings.clone());
    for i in 0..1000 {
        readings.put(Reading::Text(Some(format!("t{i}"))), false);
    }
    assert_eq!(pump.next_reading().await, Some(Reading::Text(Some("t999".into()))));
    assert!(readings.slot.relock().is_none(), "taken, not cloned");
    drop(guard);
    assert_eq!(pump.next_reading().await, None, "ends with the watcher");
}

#[test]
fn text_already_on_the_clipboard_is_not_remembered_as_an_echo() {
    let mut sync = ClipboardSync::new(some("same"));
    sync.received("same");
    assert!(sync.remote.is_empty());
    sync.received("other");
    assert_eq!(sync.remote.len(), 1);
}

#[test]
fn a_peer_that_goes_back_to_the_text_already_here_gets_no_echo_of_it() {
    let mut c = ClipboardSync::new(some("x"));
    c.received("y");
    c.received("x");
    assert_eq!(c.local_changed(some("y")), None);
    assert_eq!(
        c.local_changed(some("x")),
        None,
        "written after y, so it is the peer's too"
    );
    assert_eq!(c.local_changed(some("mine")), some("mine"));
    assert_eq!(c.local_changed(some("x")), some("x"));
    // Replaced before it was written: what is left is what the clipboard holds, and no echo of that will come.
    c.received("y");
    c.received("x");
    c.unreceive("y");
    assert_eq!(c.local_changed(some("mine")), some("mine"));
    assert_eq!(c.local_changed(some("x")), some("x"), "the user's own copy");
}

#[tokio::test(start_paused = true)]
async fn a_peer_text_that_never_came_back_is_forgotten_after_a_while() {
    let mut c = ClipboardSync::new(some("x"));
    // Both written between two readings: the clipboard reads "x" as before and nothing is fed.
    c.received("y");
    c.received("x");
    tokio::time::advance(REMOTE_FOR - Duration::from_secs(1)).await;
    c.received("z");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(c.local_changed(some("y")), some("y"), "the user's own copy");
    assert_eq!(c.local_changed(some("z")), None, "a newer one is still awaited");
}

#[test]
fn an_oversized_copy_is_reported_once() {
    let mut c = ClipboardSync::new(None);
    let max = overdesk_proto::MAX_FRAME_LEN - CLIPBOARD_FRAME_OVERHEAD;
    assert_eq!(c.local_changed(Some("x".repeat(max + 1))), None);
    assert!(c.take_too_large());
    assert!(!c.take_too_large(), "reported once per copy");
    // The same text read again is not a new copy.
    assert_eq!(c.local_changed(Some("x".repeat(max + 1))), None);
    assert!(!c.take_too_large());
    // A later small copy clears nothing to report.
    assert!(c.local_changed(some("ok")).is_some());
    assert!(!c.take_too_large());
}

#[test]
fn starting_over_keeps_what_peers_sent_so_a_late_echo_is_still_an_echo() {
    let mut sync = ClipboardSync::new(some("old"));
    sync.received("from peer");
    sync.rebase(some("fresh"));
    assert_eq!(sync.local_changed(some("fresh")), None, "the new baseline is private");
    assert_eq!(sync.local_changed(some("from peer")), None, "the echo is still known");
    assert_eq!(sync.local_changed(some("mine")), some("mine"));
    // Unreadable: the first text read becomes the baseline and is never sent.
    sync.received("again");
    sync.rebase_unknown();
    assert_eq!(sync.local_changed(some("secret")), None);
    assert_eq!(sync.local_changed(some("typed")), some("typed"));
    assert_eq!(sync.local_changed(some("again")), None, "kept across the restart too");
    // A peer's text that became the baseline is no echo to wait for: copying it again is a copy.
    sync.received("same");
    sync.rebase(some("same"));
    assert_eq!(sync.local_changed(some("other")), some("other"));
    assert_eq!(sync.local_changed(some("same")), some("same"));
    // The same when the baseline was unknown and the peer's text is what then turns up.
    sync.rebase_unknown();
    sync.received("late");
    assert_eq!(sync.local_changed(some("late")), None);
    assert_eq!(sync.local_changed(some("other")), some("other"));
    assert_eq!(sync.local_changed(some("late")), some("late"));
}

#[test]
fn readings_are_told_apart_by_kind_and_text() {
    let big = Reading::TooLarge(digest("big"));
    assert_eq!(key(&big), (1, Some(digest("big"))));
    assert_eq!(key(&Reading::Unreadable), (2, None));
    assert_eq!(key(&Reading::Text(some("a"))), (0, Some(digest("a"))));
    assert_ne!(key(&Reading::Text(None)), key(&Reading::Unreadable));
}

/// A platform with a change counter, so it is polled at the faster rate.
struct Counted;
impl Clipboard for Counted {
    fn clipboard_change_count(&self) -> Option<i64> {
        Some(1)
    }
}

#[test]
fn a_change_counter_makes_polling_faster() {
    assert_eq!(poll_interval(&Counted), CLIPBOARD_POLL);
    assert_eq!(poll_interval(&crate::testing::Silent), CLIPBOARD_POLL_BLIND);
    assert_eq!(poll_interval_for(Some(0)), CLIPBOARD_POLL);
    assert_eq!(poll_interval_for(None), CLIPBOARD_POLL_BLIND);
    assert!(CLIPBOARD_POLL < CLIPBOARD_POLL_BLIND);
}

#[tokio::test]
async fn the_pump_tells_of_a_copy_too_big_once_and_never_sends_it() {
    let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
    let mut notices = Vec::new();
    let mut tell = |n: String| notices.push(n);
    let (first, second) = (digest("first big"), digest("second big"));
    // The first reading is the baseline, even a too large one.
    assert_eq!(pump.on_reading(Reading::TooLarge(first), &mut tell), None);
    assert_eq!(pump.on_reading(Reading::TooLarge(second), &mut tell), None);
    assert_eq!(pump.on_reading(Reading::TooLarge(second), &mut tell), None);
    assert_eq!(pump.on_reading(Reading::Unreadable, &mut tell), None);
    assert_eq!(pump.on_reading(Reading::Text(some("small")), &mut tell), some("small"));
    assert_eq!(notices, [CLIPBOARD_TOO_LARGE], "told once for the one big copy");
}

#[tokio::test]
async fn an_unreadable_first_reading_hides_whatever_was_on_the_clipboard() {
    let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
    let mut tell = |_: String| {};
    assert_eq!(pump.on_reading(Reading::Unreadable, &mut tell), None);
    assert_eq!(pump.on_reading(Reading::Text(some("was there")), &mut tell), None);
    assert_eq!(
        pump.on_reading(Reading::Text(some("copied")), &mut tell),
        some("copied")
    );
}

/// A clipboard a test drives: its text and counter are set by hand, and a watcher hook, if `watched`.
#[derive(Default)]
struct Live {
    /// The copy.
    text: Mutex<Option<String>>,
    /// The change counter; `None` has none.
    count: Mutex<Option<i64>>,
    /// Whether the OS notifies (so no polling).
    watched: bool,
    /// The hook the pump gave the OS.
    hook: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// How many times the text was read.
    reads: std::sync::atomic::AtomicUsize,
    /// Whether the copy is marked private.
    private: AtomicBool,
    /// How many reads still fail, each moving the counter as a delayed render does.
    failing: std::sync::atomic::AtomicUsize,
    /// How long the next read hangs before it moves the counter.
    stall: Mutex<Duration>,
}

impl Live {
    /// Copies `text`, bumping the counter if there is one.
    fn copy(&self, text: &str) {
        *self.text.lock().unwrap() = some(text);
        if let Some(n) = self.count.lock().unwrap().as_mut() {
            *n += 1;
        }
    }
}

impl Clipboard for Live {
    fn clipboard_is_private(&self) -> bool {
        self.private.load(Ordering::SeqCst)
    }
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let stall = std::mem::take(&mut *self.stall.lock().unwrap());
        if !stall.is_zero() {
            std::thread::sleep(stall);
            *self.count.lock().unwrap().as_mut().unwrap() += 1;
        }
        if self
            .failing
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            *self.count.lock().unwrap().as_mut().unwrap() += 1;
            return None;
        }
        Some(self.text.lock().unwrap().clone())
    }
    fn clipboard_change_count(&self) -> Option<i64> {
        *self.count.lock().unwrap()
    }
    fn watch_clipboard(&self, on_change: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        self.watched.then(|| {
            *self.hook.lock().unwrap() = Some(on_change);
            Box::new(()) as Box<dyn Send>
        })
    }
}

#[tokio::test]
async fn a_copy_is_read_when_the_os_says_the_clipboard_changed() {
    let live = Arc::new(Live {
        watched: true,
        ..Live::default()
    });
    live.copy("old");
    let mut pump = ClipboardPump::start(live.clone());
    assert_eq!(
        pump.next_reading().await,
        Some(Reading::Text(some("old"))),
        "the baseline"
    );
    live.copy("new");
    (live.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("new"))));
}

#[tokio::test]
async fn a_copy_read_before_the_baseline_is_taken_does_not_replace_it() {
    let live = Arc::new(Live {
        watched: true,
        ..Live::default()
    });
    live.copy("old");
    let mut pump = ClipboardPump::start(live.clone());
    let r = pump.readings.clone();
    let landed = |want: &str| r.slot.relock().as_ref() == Some(&(Reading::Text(some(want)), false));
    let wait = async |done: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the watcher read it");
    };
    wait(&|| r.baseline.relock().is_some() || landed("old")).await;
    // The session has not taken the baseline yet when the user copies.
    live.copy("new");
    (live.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    wait(&|| landed("new")).await;
    assert_eq!(
        pump.next_reading().await,
        Some(Reading::Text(some("old"))),
        "the baseline"
    );
    assert_eq!(
        pump.next_reading().await,
        Some(Reading::Text(some("new"))),
        "then the copy"
    );
}

#[tokio::test(start_paused = true)]
async fn a_watcher_that_has_ended_is_replaced_by_polling() {
    let live = Arc::new(Live {
        watched: true,
        count: Mutex::new(Some(1)),
        ..Live::default()
    });
    live.copy("old");
    let mut pump = ClipboardPump::start(live.clone());
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("old"))));
    // The watcher's thread ending drops the callback the pump gave it.
    drop(live.hook.lock().unwrap().take());
    live.copy("new");
    let next = tokio::time::timeout(Duration::from_secs(120), pump.next_reading()).await;
    assert_eq!(
        next,
        Ok(Some(Reading::Text(some("new")))),
        "no notification will ever come"
    );
}

#[tokio::test]
async fn an_unmoved_change_counter_costs_no_read() {
    let live = Arc::new(Live {
        count: Mutex::new(Some(1)),
        ..Live::default()
    });
    live.copy("old");
    let mut pump = ClipboardPump::start(live.clone());
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("old"))));
    let reads = live.reads.load(Ordering::SeqCst);
    tokio::time::sleep(CLIPBOARD_POLL * 2 + CLIPBOARD_POLL / 2).await;
    assert_eq!(live.reads.load(Ordering::SeqCst), reads, "a tick read only the counter");
    live.copy("new");
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("new"))));
}

/// A watched clipboard with a change counter that holds "old" when a pump starts, after `set`.
fn counted(set: impl Fn(&Live)) -> (Arc<Live>, ClipboardPump) {
    let live = Arc::new(Live {
        watched: true,
        count: Mutex::new(Some(1)),
        ..Live::default()
    });
    live.copy("old");
    set(&live);
    let pump = ClipboardPump::start(live.clone());
    (live, pump)
}

/// Notifies the pump, and returns what it then sends; `None` too when nothing was read.
async fn sent_after_notice(live: &Live, pump: &mut ClipboardPump) -> Option<String> {
    (live.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    let next = tokio::time::timeout(Duration::from_millis(500), pump.next_reading()).await;
    pump.on_reading(next.ok()??, &mut |_| {})
}

/// The baseline of a start that could not be read, fed to the pump.
async fn unreadable_start(pump: &mut ClipboardPump) {
    let first = pump.next_reading().await.unwrap();
    assert_eq!(first, Reading::Unreadable);
    assert_eq!(pump.on_reading(first, &mut |_| {}), None);
}

#[tokio::test]
async fn after_a_private_start_the_next_copy_is_sent_and_private_ones_never_are() {
    let (live, mut pump) = counted(|l| l.private.store(true, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    live.copy("another secret");
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    assert_eq!(live.reads.load(Ordering::SeqCst), 0, "a private copy is not even read");
    live.private.store(false, Ordering::SeqCst);
    live.copy("url");
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

#[tokio::test]
async fn after_a_private_start_and_an_auto_clear_the_next_copy_is_sent() {
    let (live, mut pump) = counted(|l| l.private.store(true, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    live.private.store(false, Ordering::SeqCst);
    *live.text.lock().unwrap() = None;
    *live.count.lock().unwrap() = Some(3);
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    live.copy("url");
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

#[tokio::test]
async fn what_sat_there_at_the_start_is_not_sent_however_it_turns_readable() {
    // Looked private (a marker that could not be read), then reads as normal text, nothing copied.
    let (live, mut pump) = counted(|l| l.private.store(true, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    live.private.store(false, Ordering::SeqCst);
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    // A start whose reads failed is not lifted: the first clean text is the baseline.
    let (live, mut pump) = counted(|l| l.failing.store(1 + READ_RETRIES as usize, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    live.copy("url");
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

#[tokio::test]
async fn after_a_failed_start_a_moved_counter_does_not_make_what_sat_there_a_new_copy() {
    let (live, mut pump) = counted(|l| l.failing.store(1 + READ_RETRIES as usize, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    // The app puts the same content back: the counter moves, but nobody copied anything.
    live.copy("old");
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    live.copy("url");
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

#[tokio::test]
async fn a_later_read_that_moves_the_counter_itself_is_no_new_copy() {
    let (live, mut pump) = counted(|l| l.private.store(true, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    live.private.store(false, Ordering::SeqCst);
    *live.stall.lock().unwrap() = Duration::from_millis(1);
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
    live.copy("url");
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_read_that_timed_out_may_move_the_counter_later_and_sends_nothing() {
    let late = BASELINE_TIMEOUT + Duration::from_millis(500);
    let (live, mut pump) = counted(|l| *l.stall.lock().unwrap() = late);
    unreadable_start(&mut pump).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(sent_after_notice(&live, &mut pump).await, None);
}

#[tokio::test]
async fn a_reading_taken_before_the_copy_is_not_sent_on_its_proof() {
    let (live, mut pump) = counted(|l| l.private.store(true, Ordering::SeqCst));
    unreadable_start(&mut pump).await;
    let r = pump.readings.clone();
    let notify = || (live.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    let wait = async |done: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the watcher read it");
    };
    // What sat there all along is read, and waits in the slot while the user copies.
    live.private.store(false, Ordering::SeqCst);
    notify();
    wait(&|| r.slot.relock().is_some()).await;
    let failing = 1 + READ_RETRIES as usize;
    live.failing.store(failing, Ordering::SeqCst);
    live.copy("url");
    notify();
    // The counter has been seen to move, and the copy is not read yet.
    wait(&|| live.failing.load(Ordering::SeqCst) < failing).await;
    let old = pump.next_reading().await.unwrap();
    assert_eq!(pump.on_reading(old, &mut |_| {}), None, "read before the copy");
    // The reads of the copy failed; a later notice reads and sends it.
    wait(&|| live.failing.load(Ordering::SeqCst) == 0).await;
    tokio::time::sleep(READ_RETRY_AFTER).await;
    assert_eq!(sent_after_notice(&live, &mut pump).await, some("url"));
}

/// A clipboard that is private, and counts reads.
struct Private(std::sync::atomic::AtomicUsize);
impl Clipboard for Private {
    fn clipboard_is_private(&self) -> bool {
        true
    }
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(some("secret"))
    }
}

#[tokio::test]
async fn a_private_copy_is_not_even_read() {
    let p = Arc::new(Private(0.into()));
    assert_eq!(
        read_clean(p.clone(), None).await,
        Err(false),
        "private is not a failure"
    );
    assert_eq!(p.0.load(Ordering::SeqCst), 0);
}

/// A clipboard without a change counter where a private copy of the same text lands during the read.
#[derive(Default)]
struct TurnsPrivate(std::sync::atomic::AtomicBool);
impl Clipboard for TurnsPrivate {
    fn clipboard_is_private(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.0.store(true, Ordering::SeqCst);
        Some(some("secret"))
    }
}

#[test]
fn a_copy_that_turns_private_during_the_read_is_dropped() {
    for unsendable in [false, true] {
        let read = read_checked_unless(
            &TurnsPrivate::default(),
            Clipboard::try_clipboard_text,
            |_| unsendable,
            |_| false,
        );
        assert_eq!(read, None, "unsendable: {unsendable}");
    }
}

/// A clipboard whose read panics.
struct Panics;
impl Clipboard for Panics {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        panic!("the OS call blew up");
    }
}

#[tokio::test]
async fn a_clipboard_read_that_panics_is_an_unclean_read_not_a_crash() {
    assert_eq!(read_clean(Arc::new(Panics), None).await, Err(false));
}

#[test]
fn dropping_the_writer_ends_its_thread() {
    /// Tells the test when the writer's thread has let go of what it owns.
    struct Gone(std::sync::mpsc::Sender<()>);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let gone = Gone(tx);
    let writer = LatestWriter::paced("overdesk-clipboard", WRITE_EVERY, move |_: String| {
        let _ = &gone;
        false
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "alive while the writer is"
    );
    drop(writer);
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "the thread returned");
}

/// A clipboard holding `"A"` whose read can be made to fail, as when another app holds it open.
#[derive(Default)]
struct Flaky {
    /// Whether reads fail.
    failing: std::sync::atomic::AtomicBool,
    /// The hook the pump gave the OS.
    hook: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Clipboard for Flaky {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        (!self.failing.load(Ordering::SeqCst)).then(|| some("A"))
    }
    fn watch_clipboard(&self, on_change: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        *self.hook.lock().unwrap() = Some(on_change);
        Some(Box::new(()))
    }
}

#[tokio::test]
async fn a_failed_read_is_not_a_cleared_clipboard() {
    let p = Arc::new(Flaky::default());
    let mut pump = ClipboardPump::start(p.clone());
    assert_eq!(
        pump.next_reading().await,
        Some(Reading::Text(some("A"))),
        "the baseline"
    );
    let poke = || (p.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    p.failing.store(true, Ordering::SeqCst);
    poke();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), pump.next_reading())
            .await
            .is_err(),
        "a read that failed publishes nothing, so the baseline text A is not seen as new later"
    );
    p.failing.store(false, Ordering::SeqCst);
    poke();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), pump.next_reading())
            .await
            .is_err(),
        "the same text A again is no change"
    );
}

/// A clipboard whose reads answer from a script, the last answer repeating; it can be poked like the OS does.
struct Scripted {
    /// The answers still to give.
    answers: Mutex<VecDeque<Option<Option<String>>>>,
    /// The hook the pump gave the OS.
    hook: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Scripted {
    /// A clipboard giving `answers` in order.
    fn new(answers: Vec<Option<Option<String>>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            hook: Mutex::default(),
        })
    }
}

impl Clipboard for Scripted {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        let mut a = self.answers.lock().unwrap();
        if a.len() > 1 {
            a.pop_front().unwrap()
        } else {
            a[0].clone()
        }
    }
    // A counter that never moves, so one read is trusted without the second look that would eat the script.
    fn clipboard_change_count(&self) -> Option<i64> {
        Some(1)
    }
    fn watch_clipboard(&self, on_change: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        *self.hook.lock().unwrap() = Some(on_change);
        Some(Box::new(()))
    }
}

#[tokio::test]
async fn a_copy_whose_read_failed_is_read_again_shortly() {
    let p = Scripted::new(vec![Some(some("A")), None, None, Some(some("B"))]);
    let mut pump = ClipboardPump::start(p.clone());
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("A"))));
    (p.hook.lock().unwrap().as_ref().expect("the pump asked to be told"))();
    let got = tokio::time::timeout(Duration::from_secs(3), pump.next_reading()).await;
    assert_eq!(
        got,
        Ok(Some(Reading::Text(some("B")))),
        "the copy is not lost to two failed reads"
    );
}

#[tokio::test]
async fn an_empty_start_is_looked_at_twice_before_it_counts_as_empty() {
    // The first look says "nothing there" (a time-out reads like that); the second finds the old text.
    let p = Scripted::new(vec![Some(None), Some(some("old"))]);
    let mut pump = ClipboardPump::start(p);
    assert_eq!(
        pump.next_reading().await,
        Some(Reading::Text(some("old"))),
        "the old text is the baseline, not a copy to send"
    );
    // Empty both times is empty.
    let mut pump = ClipboardPump::start(Scripted::new(vec![Some(None)]));
    assert_eq!(pump.next_reading().await, Some(Reading::Text(None)));
}

/// A clipboard without a change counter that answers from a script, the last answer repeating.
struct NoCounter(Mutex<VecDeque<Option<Option<String>>>>);
impl Clipboard for NoCounter {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        let mut a = self.0.lock().unwrap();
        if a.len() > 1 {
            a.pop_front().unwrap()
        } else {
            a[0].clone()
        }
    }
}

#[tokio::test]
async fn a_read_with_one_failed_half_is_a_failed_read_not_a_changing_one() {
    // No counter, so the stability check reads twice: the first failed, the second is fine.
    let p = Arc::new(NoCounter(Mutex::new(vec![None, some_text("A")].into())));
    assert_eq!(read_clean(p, None).await, Err(true), "worth trying again");
    // Two clean reads that differ are a copy in motion: not retried.
    let p = Arc::new(NoCounter(Mutex::new(vec![some_text("A"), some_text("B")].into())));
    assert_eq!(read_clean(p, None).await, Err(false));
}

/// `Some(Some(text))`, a clean read of `text`.
fn some_text(t: &str) -> Option<Option<String>> {
    Some(some(t))
}

/// Adds one to `n` and gives the new count.
fn tick(n: &std::cell::Cell<u32>) -> u32 {
    n.set(n.get() + 1);
    n.get()
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_is_made_again_only_up_to_the_retry_limit() {
    let calls = std::cell::Cell::new(0u32);
    let always = || {
        tick(&calls);
        std::future::ready(Err::<u8, _>(true))
    };
    assert_eq!(retrying(always).await, None);
    assert_eq!(calls.get(), READ_RETRIES + 1, "the first read and the retries, no more");
    calls.set(0);
    let busy = || {
        tick(&calls);
        std::future::ready(Err::<u8, _>(false))
    };
    assert_eq!(retrying(busy).await, None);
    assert_eq!(calls.get(), 1, "a private or changing copy is not retried");
    calls.set(0);
    let heals = || std::future::ready(if tick(&calls) < 3 { Err(true) } else { Ok(7u8) });
    assert_eq!(retrying(heals).await, Some(7));
    assert_eq!(calls.get(), 3);
}

#[tokio::test(start_paused = true)]
async fn only_an_empty_first_look_is_looked_at_again() {
    let looks = std::cell::Cell::new(0u32);
    let read = || std::future::ready(Some(if tick(&looks) == 1 { 0u8 } else { 5 }));
    assert_eq!(
        baseline(read, |v| *v == 0).await,
        Some(5),
        "empty, so the second look counts"
    );
    looks.set(0);
    let read = || {
        tick(&looks);
        std::future::ready(Some(9u8))
    };
    assert_eq!(baseline(read, |v| *v == 0).await, Some(9));
    assert_eq!(looks.get(), 1, "text at once is the baseline");
    looks.set(0);
    let none = || {
        tick(&looks);
        std::future::ready(None::<u8>)
    };
    assert_eq!(baseline(none, |v| *v == 0).await, None);
    assert_eq!(looks.get(), 1, "no reading is not an empty one");
}

/// A clipboard with a counter that never moves; its first read gives `"A"` and every later one fails.
struct DiesAfterBaseline(std::sync::atomic::AtomicUsize, Mutex<Option<Box<dyn Fn() + Send>>>);
impl Clipboard for DiesAfterBaseline {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        (self.0.fetch_add(1, Ordering::SeqCst) == 0).then(|| some("A"))
    }
    fn clipboard_change_count(&self) -> Option<i64> {
        Some(1)
    }
    fn watch_clipboard(&self, on_change: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        *self.1.lock().unwrap() = Some(on_change);
        Some(Box::new(()))
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_that_keeps_failing_is_tried_the_limit_and_publishes_nothing() {
    let p = Arc::new(DiesAfterBaseline(0.into(), Mutex::default()));
    let mut pump = ClipboardPump::start(p.clone());
    assert_eq!(pump.next_reading().await, Some(Reading::Text(some("A"))));
    (p.1.lock().unwrap().as_ref().unwrap())();
    let wait = READ_RETRY_AFTER * (READ_RETRIES + 2);
    assert!(
        tokio::time::timeout(wait, pump.next_reading()).await.is_err(),
        "nothing published"
    );
    assert_eq!(
        p.0.load(Ordering::SeqCst),
        1 + READ_RETRIES as usize + 1,
        "the baseline, then the read and its retries"
    );
}

#[tokio::test]
async fn a_text_the_peer_sent_before_the_baseline_is_still_not_echoed_back() {
    for baseline in [Reading::Text(None), Reading::Unreadable, Reading::TooLarge((1, 9))] {
        let mut pump = ClipboardPump::start(Arc::new(crate::testing::Silent));
        let mut notice = |_| {};
        pump.received("from peer".into());
        assert_eq!(pump.on_reading(baseline, &mut notice), None);
        // The peer's text lands on the clipboard and is read back: that is the echo, not a copy.
        assert_eq!(pump.on_reading(Reading::Text(some("from peer")), &mut notice), None);
        assert_eq!(pump.on_reading(Reading::Text(some("mine")), &mut notice), some("mine"));
    }
}

/// A clipboard owner that never answers a read until released.
struct Parked {
    /// Open while reads may return.
    open: (Mutex<bool>, Condvar),
}
impl Clipboard for Parked {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        let (m, c) = &self.open;
        drop(c.wait_while(m.lock().unwrap(), |open| !*open).unwrap());
        Some(Some("late".into()))
    }
}

#[tokio::test]
async fn a_clipboard_owner_that_never_answers_gives_an_unreadable_baseline() {
    let p = Arc::new(Parked {
        open: (Mutex::new(false), Condvar::new()),
    });
    // Lets the parked read end however the test ends, so the runtime can shut down.
    struct Release(Arc<Parked>);
    impl Drop for Release {
        fn drop(&mut self) {
            *self.0.open.0.lock().unwrap() = true;
            self.0.open.1.notify_all();
        }
    }
    let _release = Release(p.clone());
    let pump = ClipboardPump::start(p);
    let r = pump.readings.clone();
    tokio::time::timeout(BASELINE_TIMEOUT * 3, async {
        while r.baseline.relock().is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the session start does not wait for the owner");
    assert_eq!(*r.baseline.relock(), Some(Reading::Unreadable));
}
