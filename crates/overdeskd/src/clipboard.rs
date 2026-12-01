// SPDX-License-Identifier: AGPL-3.0-only
//! Clipboard sharing: which local copies go to the peer, how a read is made safe against a
//! private copy, and the per-session [`ClipboardPump`] that watches, reads and writes it.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;

use overdesk_net::sync::Relock;

use crate::Clipboard;
use crate::task::AbortOnDrop;

/// How often the clipboard is checked where the OS gives no change notification but a change
/// counter (macOS `changeCount`): a tick reads only the counter, contents when it moves.
pub const CLIPBOARD_POLL: Duration = Duration::from_millis(500);

/// How often `p`'s clipboard is polled where it gives no change notification: [`CLIPBOARD_POLL`]
/// with a change counter, [`CLIPBOARD_POLL_BLIND`] without.
pub fn poll_interval<P: Clipboard + ?Sized>(p: &P) -> Duration {
    if p.clipboard_change_count().is_some() {
        CLIPBOARD_POLL
    } else {
        CLIPBOARD_POLL_BLIND
    }
}

/// The same where there is no counter either (Wayland): every tick reads the clipboard
/// through the portal or data-control, so it is slower.
pub const CLIPBOARD_POLL_BLIND: Duration = Duration::from_secs(1);

/// How often a blind poll (no change counter, no notifications) reads once a read found the
/// clipboard unchanged: reading and hashing the whole text every second for nothing is wasteful. The
/// next read that differs brings the faster poll back.
const CLIPBOARD_POLL_IDLE: Duration = Duration::from_secs(5);

/// The period of the next blind poll: `every` after a read that found a change, the slow idle one after
/// an unchanged read. Shared with the embedder's own poller so both slow down alike.
#[doc(hidden)]
pub const fn blind_period(every: Duration, changed: bool) -> Duration {
    if changed { every } else { CLIPBOARD_POLL_IDLE }
}

/// Longest the session start waits for the baseline clipboard read; a clipboard owner that
/// never answers then counts as an unknown clipboard instead of hanging the session.
const BASELINE_TIMEOUT: Duration = Duration::from_secs(2);

/// One clipboard read, or `None` to skip it. The read is trusted only if the copy was not
/// private before or after it, and nothing was copied during it: the change tokens match, or
/// without tokens `second`, an immediate re-read, equals `first`. This closes the window where
/// a password manager copies a secret between the privacy check and the read.
fn trusted_read<T: PartialEq>(
    private: (bool, bool),
    tokens: (Option<i64>, Option<i64>),
    first: T,
    second: Option<&T>,
) -> Option<T> {
    let stable = match tokens {
        (Some(before), Some(after)) => before == after,
        _ => second == Some(&first),
    };
    (!private.0 && !private.1 && stable).then_some(first)
}

/// Runs `read` on the clipboard only when the copy is not private, guarding against a copy
/// landing mid-read: privacy, read, privacy again, with a change token (or a second read where
/// the OS has none). `None` means skip this time. Blocks. Every outbound clipboard read, text,
/// image or files, must go through this, in the open daemon and in the Pro hub alike.
pub fn read_checked<P: Clipboard + ?Sized, T: PartialEq>(p: &P, read: impl Fn(&P) -> T) -> Option<T> {
    read_checked_unless(p, read, |_| false, |_| false)
}

/// [`read_checked`], but a first reading for which `unsendable` holds is returned as it is, with
/// no re-read: a copy that can never be sent needs no change check, and reading a huge text
/// twice per poll would spike memory. Likewise a first reading for which `unchanged` holds (it
/// equals the last trusted one) is returned at once: nothing new can be sent, so an idle poll
/// skips the stability read and the second privacy check.
fn read_checked_unless<P: Clipboard + ?Sized, T: PartialEq>(
    p: &P,
    read: impl Fn(&P) -> T,
    unsendable: impl Fn(&T) -> bool,
    unchanged: impl Fn(&T) -> bool,
) -> Option<T> {
    let token_before = p.clipboard_change_count();
    if p.clipboard_is_private() {
        return None;
    }
    let first = read(p);
    if unchanged(&first) {
        return Some(first);
    }
    if unsendable(&first) {
        return (!p.clipboard_is_private()).then_some(first);
    }
    let token_after = p.clipboard_change_count();
    let second = (token_before.is_none() || token_after.is_none()).then(|| read(p));
    trusted_read(
        (false, p.clipboard_is_private()),
        (token_before, token_after),
        first,
        second.as_ref(),
    )
}

/// Whether a poll tick must read the clipboard: when the OS has no change counter, or the
/// counter moved since the last read. Remembers `now` as the last counter seen.
pub fn clipboard_moved(last: &mut Option<i64>, now: Option<i64>) -> bool {
    let moved = now.is_none() || now != *last;
    *last = now;
    moved
}
/// Room kept below `MAX_FRAME_LEN` for the message tag and the text's length prefix.
const CLIPBOARD_FRAME_OVERHEAD: usize = 16;

/// A text's 64-bit hash and length: enough to tell copies apart without holding up to 1 MiB each.
type Digest = (u64, usize);

/// How many received texts [`ClipboardSync`] remembers to keep them from being sent back.
const REMOTE_KEPT: usize = 4;

/// The [`Digest`] of `text`.
fn digest(text: &str) -> Digest {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    (h.finish(), text.len())
}

/// Decides which local clipboard changes go to the peer.
/// The free tier shares plain text only; images and files are Pro.
pub struct ClipboardSync {
    /// The text seen on the local clipboard at the last check.
    seen: Option<Digest>,
    /// The newest texts peers sent that did not come back yet, oldest first (at most [`REMOTE_KEPT`]);
    /// never echoed back. Several, so two peers' texts close together are both recognised.
    remote: VecDeque<Digest>,
    /// Whether the last copy was too large to share and has not been reported yet.
    too_large: bool,
    /// Whether the starting clipboard could not be read cleanly (private, changing, unreadable):
    /// the first clean text read then becomes the baseline instead of being sent.
    baseline_unknown: bool,
}

impl ClipboardSync {
    /// Starts from `initial`, the clipboard as it was before the session: whatever was
    /// copied earlier is private until the user copies something during the session.
    pub fn new(initial: Option<String>) -> Self {
        Self {
            seen: initial.as_deref().map(digest),
            remote: VecDeque::new(),
            too_large: false,
            baseline_unknown: false,
        }
    }

    /// Starts when the clipboard could not be read cleanly. The copy sitting there may be a
    /// secret, so the first text read becomes the baseline and is never sent.
    pub fn unknown() -> Self {
        Self {
            baseline_unknown: true,
            ..Self::new(None)
        }
    }

    /// Starts over from `initial` like [`ClipboardSync::new`], but keeps the texts peers sent, so one
    /// still on its way back is not taken for a copy by the user.
    pub fn rebase(&mut self, initial: Option<String>) {
        *self = Self {
            remote: std::mem::take(&mut self.remote),
            ..Self::new(initial)
        };
    }

    /// [`ClipboardSync::rebase`] when the clipboard could not be read cleanly, as [`ClipboardSync::unknown`].
    pub fn rebase_unknown(&mut self) {
        *self = Self {
            remote: std::mem::take(&mut self.remote),
            ..Self::unknown()
        };
    }

    /// Feeds one local reading; returns the text to send if it is a new, sendable copy.
    pub fn local_changed(&mut self, text: Option<String>) -> Option<String> {
        if self.baseline_unknown {
            // `None` cannot tell "empty" from "skipped as private", so keep waiting for text.
            self.baseline_unknown = text.is_none();
            self.seen = text.as_deref().map(digest);
            return None;
        }
        let now = text.as_deref().map(digest);
        if now == self.seen {
            return None;
        }
        self.seen = now;
        // Only the peer's own text is an echo; a different reading must not forget it.
        let echo = now
            .and_then(|d| self.remote.iter().position(|r| *r == d))
            .is_some_and(|i| self.remote.remove(i).is_some());
        let sendable = text.filter(|t| !echo && !t.is_empty());
        self.too_large = sendable.as_ref().is_some_and(|t| !fits_frame(t));
        sendable.filter(|t| fits_frame(t))
    }

    /// Whether the copy just fed to [`ClipboardSync::local_changed`] was refused for its size;
    /// true once per such copy, so the user can be told instead of left wondering.
    pub fn take_too_large(&mut self) -> bool {
        std::mem::take(&mut self.too_large)
    }

    /// Feeds a reading of a copy too large to share, known only by its `digest`: reported once.
    fn local_too_large(&mut self, digest: Digest) {
        let was_baseline = std::mem::take(&mut self.baseline_unknown);
        if self.seen != Some(digest) {
            self.seen = Some(digest);
            self.too_large = !was_baseline;
        }
    }

    /// Records text the peer sent, so the change it causes here is not sent back.
    pub fn received(&mut self, text: &str) {
        let d = digest(text);
        // Already what this device holds: writing it changes nothing, so no echo will come and the
        // digest would later swallow the user's own copy of the same text.
        if self.seen == Some(d) {
            return;
        }
        if self.remote.len() == REMOTE_KEPT {
            self.remote.pop_front();
        }
        self.remote.push_back(d);
    }

    /// Forgets a text from [`received`](Self::received) that was replaced before it was ever
    /// written: it never reaches the clipboard, so copying it later is a real copy, not an echo.
    pub fn unreceive(&mut self, text: &str) {
        let d = digest(text);
        if let Some(i) = self.remote.iter().rposition(|r| *r == d) {
            self.remote.remove(i);
        }
    }
}

/// One reading of the local clipboard. Text too large to share is never kept: only its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The text, or `None` when there is none or the read was skipped (private, changing, failed).
    Text(Option<String>),
    /// A copy over the frame limit, dropped right after the read; this is its digest.
    TooLarge(Digest),
    /// The session's first reading could not be taken cleanly (private, changing, too slow).
    Unreadable,
}

/// What identifies a [`Reading`] without holding its text: the kind and the text's digest.
type Key = (u8, Option<Digest>);

/// The [`Key`] of `r`.
fn key(r: &Reading) -> Key {
    match r {
        Reading::Text(t) => (0, t.as_deref().map(digest)),
        Reading::TooLarge(d) => (1, Some(*d)),
        Reading::Unreadable => (2, None),
    }
}

/// The latest-wins slot between the watcher and the pump: at most one reading, taken (not cloned)
/// by the reader, so a 1 MiB copy is held once.
#[derive(Default)]
struct Readings {
    /// The newest reading not yet taken.
    slot: Mutex<Option<Reading>>,
    /// Wakes the reader; a permit is kept if it was not waiting.
    wake: Notify,
    /// Set when the watcher ends.
    closed: AtomicBool,
}

impl Readings {
    /// Replaces the reading not yet taken.
    fn put(&self, r: Reading) {
        *self.slot.relock() = Some(r);
        self.wake.notify_one();
    }
}

/// Closes the slot when the watcher ends, however it ends.
struct CloseOnDrop(Arc<Readings>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::SeqCst);
        self.0.wake.notify_one();
    }
}

/// Whether clipboard `text` fits one frame.
fn fits_frame(text: &str) -> bool {
    text.len() + CLIPBOARD_FRAME_OVERHEAD <= overdesk_proto::MAX_FRAME_LEN
}

/// What the user is told when a copy is too large to share.
const CLIPBOARD_TOO_LARGE: &str = "That copy is too big to share (over 1 MB), so it stayed on this computer.";

/// One checked clipboard read on the blocking pool: the OS may hold the clipboard or the text
/// may be large, and a slow read must never delay injecting input. `None` when the read was not
/// clean (private, changing, failed), as opposed to `Some(Reading::Text(None))` for a clean read
/// of no text. An oversize text is dropped here, right after the read. A text whose key is `last` is
/// returned without the second read, since the caller will not publish it again.
async fn read_clean<P: Clipboard + Sync>(p: Arc<P>, last: Option<Key>) -> Option<Reading> {
    tokio::task::spawn_blocking(move || {
        read_checked_unless(
            &*p,
            |q: &P| q.clipboard_text(),
            |t| t.as_deref().is_some_and(|t| !fits_frame(t)),
            |t| last == Some((0, t.as_deref().map(digest))),
        )
        .map(|t| match t {
            Some(t) if !fits_frame(&t) => Reading::TooLarge(digest(&t)),
            t => Reading::Text(t),
        })
    })
    .await
    .unwrap_or_else(|e| {
        overdesk_proto::log::warn(format_args!("the clipboard read task failed: {e}"));
        None
    })
}

/// Publishes readings of the local clipboard to `readings`, a latest-wins slot. The first is the
/// session's baseline (never sent, [`Reading::Unreadable`] if it could not be read cleanly); later
/// ones follow whenever it may have changed: on the watcher's notification (`watch` is held here so
/// it stops with the task), else by polling.
async fn watch_clipboard<P: Clipboard + Sync>(
    platform: Arc<P>,
    watch: Option<Box<dyn Send>>,
    wake: Arc<Notify>,
    readings: Arc<Readings>,
) {
    let _close = CloseOnDrop(readings.clone());
    // A change counter makes a tick nearly free; without one every tick reads the clipboard.
    let every = poll_interval(&*platform);
    // Taken before the baseline, so a copy landing during it is read on the first tick.
    let mut last = platform.clipboard_change_count();
    let baseline = tokio::time::timeout(BASELINE_TIMEOUT, read_clean(platform.clone(), None))
        .await
        .ok()
        .flatten()
        .unwrap_or(Reading::Unreadable);
    let mut published = Some(key(&baseline));
    readings.put(baseline);
    let mut pacer = Pacer::new(every, watch.is_none() && last.is_none());
    loop {
        if watch.is_some() {
            wake.notified().await; // one read covers a burst of notifications
        } else {
            pacer.tick().await;
            if !clipboard_moved(&mut last, platform.clipboard_change_count()) {
                continue;
            }
        }
        let reading = read_clean(platform.clone(), published)
            .await
            .unwrap_or(Reading::Text(None));
        // Where nothing moves the session is not woken for an unchanged clipboard.
        let changed = published != Some(key(&reading));
        if changed {
            published = Some(key(&reading));
            readings.put(reading);
        }
        pacer.observe(changed);
    }
}

/// The clipboard poll clock: ticks every `every` (a late tick delays the next, never bursts), and
/// when `blind` (no change counter, no watcher) slows or speeds up by [`blind_period`].
pub struct Pacer {
    /// The base period, which the blind period backs off from.
    every: Duration,
    /// The period now ticking.
    period: Duration,
    /// Whether the period follows [`blind_period`].
    blind: bool,
    /// The running clock.
    tick: tokio::time::Interval,
}

impl Pacer {
    /// A clock whose first tick comes after `every`.
    pub fn new(every: Duration, blind: bool) -> Self {
        Self {
            every,
            period: every,
            blind,
            tick: Self::clock(every),
        }
    }

    /// An interval first ticking one `period` from now.
    fn clock(period: Duration) -> tokio::time::Interval {
        let mut t = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        t
    }

    /// Waits for the next tick.
    pub async fn tick(&mut self) {
        self.tick.tick().await;
    }

    /// Tells the clock whether the last read found a change; a blind clock restarts at the new period.
    pub fn observe(&mut self, changed: bool) {
        let want = blind_period(self.every, changed);
        if self.blind && want != self.period {
            self.period = want;
            self.tick = Self::clock(want);
        }
    }
}

/// The shortest time between two writes of the peer's text to the OS clipboard.
pub const WRITE_EVERY: Duration = Duration::from_millis(250);

/// What the clipboard writer thread waits on: the newest payload not yet applied, and whether the
/// owner is gone.
struct WriteSlot<W> {
    /// The newest payload from the peer; a newer one replaces it, so memory stays at one payload even
    /// while the OS clipboard is held by another app.
    next: Option<W>,
    /// Set when the [`ClipboardWriter`] drops: the thread ends.
    closed: bool,
}

/// Applies what the peer sent to the OS clipboard off the async threads through a latest-wins slot: a
/// blocked write holds at most one pending payload. The thread ends when this drops. The open daemon
/// writes texts; the Pro hub writes its own payload type through [`ClipboardWriter::with`].
pub struct ClipboardWriter<W>(Arc<(Mutex<WriteSlot<W>>, Condvar)>);

impl ClipboardWriter<String> {
    /// Starts a writer of texts for `platform`.
    fn spawn<P: Clipboard + Sync>(platform: Arc<P>) -> Self {
        Self::with(move |text: String| {
            platform.set_clipboard_text(&text);
            true
        })
    }
}

impl<W: Send + 'static> ClipboardWriter<W> {
    /// Starts the writer thread. `apply` puts one payload on the clipboard and says whether to pause
    /// [`WRITE_EVERY`] before the next.
    pub fn with(mut apply: impl FnMut(W) -> bool + Send + 'static) -> Self {
        let shared = Arc::new((
            Mutex::new(WriteSlot {
                next: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let slot = shared.clone();
        // Its own thread: a write blocked by another app must not pin one of the blocking pool's. A
        // write that never returns keeps this thread (and its payload) past the session; the OS call
        // is the only thing that can end it, and it holds nothing else, so it is left to finish.
        drop(std::thread::spawn(move || {
            let (lock, wake) = &*slot;
            loop {
                let mut state = lock.relock();
                while state.next.is_none() && !state.closed {
                    state = wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                if state.closed {
                    return;
                }
                let next = state.next.take();
                drop(state); // never hold the slot across the (possibly blocked) write
                if let Some(next) = next
                    && apply(next)
                {
                    // A peer cannot make this device write the clipboard faster than this: payloads that
                    // arrive meanwhile replace each other, and the newest is written next.
                    drop(wake.wait_timeout_while(lock.relock(), WRITE_EVERY, |s| !s.closed));
                }
            }
        }));
        Self(shared)
    }

    /// Queues `next` to be applied, replacing one still waiting, which is returned: it will
    /// never be written.
    pub fn write(&self, next: W) -> Option<W> {
        let replaced = self.0.0.relock().next.replace(next);
        self.0.1.notify_one();
        replaced
    }
}

impl<W> Drop for ClipboardWriter<W> {
    fn drop(&mut self) {
        self.0.0.relock().closed = true;
        self.0.1.notify_one();
    }
}

/// The clipboard half of a running session: a watcher feeding readings in, a writer applying
/// the peer's text, and the [`ClipboardSync`] that decides what is worth sending.
pub(crate) struct ClipboardPump {
    /// Applies the peer's text off the async threads; ends when this drops.
    writes: ClipboardWriter<String>,
    /// Watches or polls the local clipboard; aborted on drop.
    _poll: AbortOnDrop,
    /// The newest reading of the local clipboard, from [`watch_clipboard`]; a newer one replaces
    /// one not yet taken, so memory stays at one text.
    readings: Arc<Readings>,
    /// Decides which readings go to the peer.
    sync: ClipboardSync,
    /// Whether the next reading is the baseline, taken by the watcher at the start.
    baseline: bool,
}

impl ClipboardPump {
    /// Starts watching the clipboard of `platform`. Its first reading, taken in the watcher so
    /// the session does not wait for it, is the baseline (never sent).
    pub(crate) fn start<P: Clipboard + Sync>(platform: Arc<P>) -> Self {
        // Watch before the baseline read, so a copy landing between the two is not missed.
        let wake = Arc::new(Notify::new());
        let notify = wake.clone();
        let watch = platform.watch_clipboard(Box::new(move || notify.notify_one()));
        let readings = Arc::<Readings>::default();
        let poll = AbortOnDrop(tokio::spawn(watch_clipboard(
            platform.clone(),
            watch,
            wake,
            readings.clone(),
        )));
        let writes = ClipboardWriter::spawn(platform);
        Self {
            writes,
            _poll: poll,
            readings,
            sync: ClipboardSync::unknown(),
            baseline: true,
        }
    }

    /// The next reading of the local clipboard; `None` once the watcher is gone. Cancel-safe.
    pub(crate) async fn next_reading(&mut self) -> Option<Reading> {
        loop {
            let closed = self.readings.closed.load(Ordering::SeqCst);
            if let Some(r) = self.readings.slot.relock().take() {
                return Some(r);
            }
            if closed {
                return None;
            }
            self.readings.wake.notified().await;
        }
    }

    /// Feeds one reading. Returns the text to send to the peer if it is a new, sendable copy;
    /// `on_notice` hears when a copy is too large to share.
    pub(crate) fn on_reading(&mut self, now: Reading, on_notice: &mut impl FnMut(String)) -> Option<String> {
        if std::mem::take(&mut self.baseline) {
            self.sync = match now {
                Reading::Unreadable => ClipboardSync::unknown(),
                Reading::Text(t) => ClipboardSync::new(t),
                Reading::TooLarge(d) => ClipboardSync {
                    seen: Some(d),
                    ..ClipboardSync::new(None)
                },
            };
            return None;
        }
        let to_send = match now {
            Reading::Text(t) => self.sync.local_changed(t),
            Reading::Unreadable => self.sync.local_changed(None),
            Reading::TooLarge(d) => {
                self.sync.local_too_large(d);
                None
            }
        };
        if self.sync.take_too_large() {
            on_notice(CLIPBOARD_TOO_LARGE.into());
        }
        to_send
    }

    /// Applies text the peer sent, without echoing it back.
    pub(crate) fn received(&mut self, text: String) {
        self.sync.received(&text);
        if let Some(dropped) = self.writes.write(text) {
            self.sync.unreceive(&dropped);
        }
    }
}

#[cfg(test)]
mod tests {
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
        /// How many texts `clipboard_text` returned.
        reads: std::sync::atomic::AtomicUsize,
        /// What `clipboard_text` returns.
        text: String,
    }
    impl Clipboard for Held {
        fn set_clipboard_text(&self, text: &str) {
            let (m, c) = &self.open;
            drop(c.wait_while(m.lock().unwrap(), |open| !*open).unwrap());
            self.written.lock().unwrap().push(text.into());
        }
        fn clipboard_text(&self) -> Option<String> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(self.text.clone())
        }
    }
    fn held(text: String) -> Arc<Held> {
        Arc::new(Held {
            written: Mutex::default(),
            open: (Mutex::new(false), Condvar::new()),
            reads: 0.into(),
            text,
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_blocked_clipboard_keeps_only_the_newest_pending_text() {
        let p = held(String::new());
        let writer = ClipboardWriter::spawn(p.clone());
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
            |q| q.clipboard_text(),
            |t| t.as_deref().is_some_and(|t| !fits_frame(t)),
            |_| false,
        );
        assert!(got.is_some(), "reported as a copy, so the user can be told");
        assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A small text with no tokens is still confirmed by a second read.
        let p = held("ok".into());
        assert!(read_checked(&*p, |q| q.clipboard_text()).is_some());
        assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_unchanged_reading_is_not_read_again() {
        let p = held("same".into());
        let last = Some(key(&Reading::Text(some("same"))));
        let got = read_clean(p.clone(), last).await;
        assert_eq!(got, Some(Reading::Text(some("same"))));
        assert_eq!(p.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A different previous reading gets the full stability check.
        read_clean(p.clone(), Some(key(&Reading::Text(None)))).await;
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
    fn writing_over_a_pending_text_reports_the_one_replaced() {
        // Closed: the thread takes "a" and blocks in the write, so "b" and "c" queue behind it.
        let p = held(String::new());
        let writer = ClipboardWriter::spawn(p.clone());
        assert_eq!(writer.write("a".into()), None);
        std::thread::sleep(Duration::from_millis(100));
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
        for t in ["a", "c", "b"] {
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

    #[tokio::test(flavor = "multi_thread")]
    async fn the_peers_text_is_written_at_most_once_per_interval_and_the_newest_wins() {
        let p = held(String::new());
        *p.open.0.lock().unwrap() = true;
        let writer = ClipboardWriter::spawn(p.clone());
        writer.write("a".into());
        tokio::time::sleep(WRITE_EVERY / 5).await;
        for t in ["b", "c", "d"] {
            writer.write(t.into());
        }
        tokio::time::sleep(WRITE_EVERY / 5).await;
        assert_eq!(*p.written.lock().unwrap(), ["a"], "too soon after the last write");
        tokio::time::sleep(WRITE_EVERY).await;
        assert_eq!(*p.written.lock().unwrap(), ["a", "d"]);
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
        assert_eq!(read_clean(p, None).await, Some(Reading::TooLarge(digest(&big))));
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
            readings.put(Reading::Text(Some(format!("t{i}"))));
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
}
