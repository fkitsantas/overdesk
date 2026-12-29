// SPDX-License-Identifier: AGPL-3.0-only
//! Clipboard sharing: which local copies go to the peer, how a read is made safe against a
//! private copy, and the per-session [`ClipboardPump`] that watches, reads and writes it.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use overdesk_proto::sync::Relock;

use crate::Clipboard;
use crate::task::AbortOnDrop;

/// How often the clipboard is checked where the OS gives no change notification but a change
/// counter (macOS `changeCount`): a tick reads only the counter, contents when it moves.
const CLIPBOARD_POLL: Duration = Duration::from_millis(500);

/// How often `p`'s clipboard is polled where it gives no change notification: `CLIPBOARD_POLL`
/// with a change counter, `CLIPBOARD_POLL_BLIND` without.
pub fn poll_interval<P: Clipboard + ?Sized>(p: &P) -> Duration {
    poll_interval_for(p.clipboard_change_count())
}

/// [`poll_interval`] for a change counter already read (`None`: the system has none), for callers
/// that read it off the async workers.
pub(crate) fn poll_interval_for(count: Option<i64>) -> Duration {
    if count.is_some() {
        CLIPBOARD_POLL
    } else {
        CLIPBOARD_POLL_BLIND
    }
}

/// The same where there is no counter either (Wayland): every tick reads the clipboard
/// through the portal or data-control, so it is slower.
const CLIPBOARD_POLL_BLIND: Duration = Duration::from_secs(1);

/// How often a blind poll (no change counter, no notifications) reads once a read found the
/// clipboard unchanged: reading and hashing the whole text every second for nothing is wasteful. The
/// next read that differs brings the faster poll back.
const CLIPBOARD_POLL_IDLE: Duration = Duration::from_secs(5);

/// The period of the next blind poll: `every` after a read that found a change, the slow idle one after
/// an unchanged read.
const fn blind_period(every: Duration, changed: bool) -> Duration {
    if changed { every } else { CLIPBOARD_POLL_IDLE }
}

/// Longest the session start waits for the baseline clipboard read; a clipboard owner that
/// never answers then counts as an unknown clipboard instead of hanging the session.
const BASELINE_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a pump that trusts its watcher checks the watcher is still there. Exported for the Pro hub's poller.
pub const WATCHER_RECHECK: Duration = Duration::from_secs(30);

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
///
/// A first reading for which `unsendable` holds is returned as it is, with
/// no re-read: a copy that can never be sent needs no change check, and reading a huge text
/// twice per poll would spike memory. Likewise a first reading for which `unchanged` holds (it
/// equals the last trusted one) is returned at once: nothing new can be sent, so an idle poll
/// skips the stability read and the second privacy check.
pub fn read_checked_unless<P: Clipboard + ?Sized, T: PartialEq>(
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

/// How long such a text may take to come back: the write's gap, the slowest poll and a read's retries, with room
/// to spare. One that never does (the peer went back to the text already here between two polls, or the OS refused
/// the write) must not swallow the user's own copy of it later.
const REMOTE_FOR: Duration = Duration::from_secs(10);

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
    /// The newest texts peers sent that did not come back yet and when they came, oldest first (at most
    /// [`REMOTE_KEPT`], each for [`REMOTE_FOR`]); never echoed back. Several, so two peers' texts close together
    /// are both recognised.
    remote: VecDeque<(Digest, Instant)>,
    /// Whether the last copy was too large to share and has not been reported yet.
    too_large: bool,
    /// Whether the starting clipboard could not be read cleanly (private, changing, unreadable):
    /// the first clean text read then becomes the baseline instead of being sent, unless
    /// [`copied_since_start`](Self::copied_since_start) says it was copied later.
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
    /// secret, so the first text read becomes the baseline and is never sent, unless
    /// [`copied_since_start`](Self::copied_since_start) says it was copied later.
    pub fn unknown() -> Self {
        Self {
            baseline_unknown: true,
            ..Self::new(None)
        }
    }

    /// Starts over from `initial` like [`ClipboardSync::new`], but keeps the texts peers sent, so one
    /// still on its way back is not taken for a copy by the user. A kept text that is `initial` itself
    /// is dropped: it is the baseline now, no echo of it will come, and it would swallow a later copy.
    pub fn rebase(&mut self, initial: Option<String>) {
        *self = Self {
            remote: std::mem::take(&mut self.remote),
            ..Self::new(initial)
        };
        self.drop_baseline_echo();
    }

    /// Drops a kept peer text that is the baseline (`seen`): no echo of it will come, and it would
    /// swallow the user's later copy of the same text.
    fn drop_baseline_echo(&mut self) {
        let seen = self.seen;
        self.remote.retain(|(r, _)| Some(*r) != seen);
    }

    /// Drops the oldest kept texts no echo will come of: those past their time, and one this device already holds,
    /// as writing it changes nothing. (Behind another text it stays: by then that one is on the clipboard.)
    fn settle(&mut self) {
        while self
            .remote
            .front()
            .is_some_and(|(r, at)| Some(*r) == self.seen || at.elapsed() >= REMOTE_FOR)
        {
            self.remote.pop_front();
        }
    }

    /// [`ClipboardSync::rebase`] when the clipboard could not be read cleanly, as [`ClipboardSync::unknown`].
    pub fn rebase_unknown(&mut self) {
        *self = Self {
            remote: std::mem::take(&mut self.remote),
            ..Self::unknown()
        };
    }

    /// Call only for a start refused as private, once the clipboard's change counter has moved since: what is
    /// read next is then taken for a copy made during the session, not the one that start left there.
    pub fn copied_since_start(&mut self) {
        self.baseline_unknown = false;
    }

    /// Feeds one local reading; returns the text to send if it is a new, sendable copy.
    pub fn local_changed(&mut self, text: Option<String>) -> Option<String> {
        if self.baseline_unknown {
            // A baseline `None` cannot tell "empty" from "skipped as private", so keep waiting for text.
            self.baseline_unknown = text.is_none();
            self.seen = text.as_deref().map(digest);
            self.drop_baseline_echo();
            return None;
        }
        let now = text.as_deref().map(digest);
        if now == self.seen {
            return None;
        }
        self.settle();
        self.seen = now;
        // Only the peer's own text is an echo; a different reading must not forget it. Peers' texts are written in
        // the order they came, so those before this one were overwritten unread: no echo of them will come either.
        let echo = now
            .and_then(|d| self.remote.iter().position(|(r, _)| *r == d))
            .is_some_and(|i| self.remote.drain(..=i).next().is_some());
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
        if self.remote.len() == REMOTE_KEPT {
            self.remote.pop_front();
        }
        self.remote.push_back((digest(text), Instant::now()));
        self.settle();
    }

    /// Forgets a text from [`received`](Self::received) that was replaced before it was ever
    /// written: it never reaches the clipboard, so copying it later is a real copy, not an echo.
    pub fn unreceive(&mut self, text: &str) {
        let d = digest(text);
        if let Some(i) = self.remote.iter().rposition(|(r, _)| *r == d) {
            self.remote.remove(i);
        }
    }
}

/// One reading of the local clipboard. Text too large to share is never kept: only its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The text, or `None` when the clipboard holds none (a skipped read is not published at all).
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

/// The latest-wins slot between the watcher and the pump: the baseline and at most one later
/// reading, each taken (not cloned) by the reader, so a 1 MiB copy is held once.
#[derive(Default)]
struct Readings {
    /// The session's first reading until taken: kept apart from `slot`, so a copy read right after
    /// it cannot replace it and then be taken for the baseline (never sent).
    baseline: Mutex<Option<Reading>>,
    /// The newest later reading not yet taken, with whether the change counter had by then shown a
    /// copy made after the baseline: proof for this reading only, never for one read before it.
    slot: Mutex<Option<(Reading, bool)>>,
    /// Wakes the reader; a permit is kept if it was not waiting.
    wake: Notify,
    /// Set when the watcher ends.
    closed: AtomicBool,
}

impl Readings {
    /// Replaces the reading not yet taken.
    fn put(&self, r: Reading, copied: bool) {
        *self.slot.relock() = Some((r, copied));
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
#[doc(hidden)]
pub const CLIPBOARD_TOO_LARGE: &str = "That copy is too big to share (over 1 MB), so it stayed on this computer.";

/// How many times a read that failed (the clipboard held by another app) is made again; the Pro hub's reads too.
#[doc(hidden)]
pub const READ_RETRIES: u32 = 3;

/// The pause before each such retry, and before the second look at an empty baseline.
#[doc(hidden)]
pub const READ_RETRY_AFTER: Duration = Duration::from_millis(200);

/// One checked clipboard read on the blocking pool: the OS may hold the clipboard or the text
/// may be large, and a slow read must never delay injecting input. `Err(false)` when the read was not
/// clean (private, changing), `Err(true)` when it failed to read (worth trying again), as opposed to
/// `Ok(Reading::Text(None))` for a clean read of no text. An oversize text is dropped here, right
/// after the read. A text whose key is `last` is returned without the second read, since the caller
/// will not publish it again. The reading comes with its [`Key`], so this read digests the text once;
/// [`ClipboardSync::local_changed`] digests it again, but only for a real change, not on every poll.
async fn read_clean(p: Arc<dyn Clipboard>, last: Option<Key>) -> Result<(Reading, Key), bool> {
    tokio::task::spawn_blocking(move || {
        // A read that failed at all makes the copy "failed", not "changing": with no change counter
        // a failed half and a good half differ, and that must not end the retries.
        let failed = std::cell::Cell::new(false);
        // The digest `unchanged` takes of the first text read, which is the one returned.
        let seen = std::cell::Cell::new(None);
        match read_checked_unless(
            &*p,
            |q: &dyn Clipboard| {
                let r = q.try_clipboard_text();
                failed.set(failed.get() || r.is_none());
                r
            },
            |t| matches!(t, Some(Some(t)) if !fits_frame(t)),
            |t| {
                let d = t.as_ref().map(|t| t.as_deref().map(digest));
                seen.set(d);
                d.is_some_and(|d| last == Some((0, d)))
            },
        ) {
            None => Err(failed.get()),
            Some(None) => Err(true),
            Some(Some(t)) => {
                let d = seen.get().unwrap_or_else(|| t.as_deref().map(digest));
                Ok(match (t, d) {
                    (Some(t), Some(d)) if !fits_frame(&t) => (Reading::TooLarge(d), (1, Some(d))),
                    (t, d) => (Reading::Text(t), (0, d)),
                })
            }
        }
    })
    .await
    .unwrap_or_else(|e| {
        overdesk_proto::log::warn(format_args!("the clipboard read task failed: {e}"));
        Err(false)
    })
}

/// Makes `read` again up to [`READ_RETRIES`] times, [`READ_RETRY_AFTER`] apart, while it fails with
/// `Err(true)` (worth trying again): the OS gives no second notice of a copy it could not be read
/// for. `Err(false)` (a private or changing copy) is not retried. The Pro hub's reads use it too.
#[doc(hidden)]
pub async fn retrying<T, F: Future<Output = Result<T, bool>>>(mut read: impl FnMut() -> F) -> Option<T> {
    let mut r = read().await;
    for _ in 0..READ_RETRIES {
        if !matches!(r, Err(true)) {
            break;
        }
        tokio::time::sleep(READ_RETRY_AFTER).await;
        r = read().await;
    }
    r.ok()
}

/// The session's first look made twice: when the first reading is `empty`, it is read once more
/// after [`READ_RETRY_AFTER`], and the second is the baseline (no reading at all is returned as it
/// is). The OS reports a read that timed out or failed (X11, Windows) as "nothing there" too, and
/// taking that for empty would send the text that was on the clipboard before the session as a new
/// copy. The Pro hub's baseline uses it too.
#[doc(hidden)]
pub async fn baseline<T, F: Future<Output = Option<T>>>(
    mut read: impl FnMut() -> F,
    empty: impl Fn(&T) -> bool,
) -> Option<T> {
    let first = read().await;
    if !first.as_ref().is_some_and(&empty) {
        return first;
    }
    tokio::time::sleep(READ_RETRY_AFTER).await;
    read().await
}

/// The clipboard's change counter, read on the blocking pool: on macOS it takes the clipboard lock,
/// which a slow read elsewhere may hold, and that must not park an async worker.
pub async fn change_count(p: &Arc<dyn Clipboard>) -> Option<i64> {
    let p = p.clone();
    tokio::task::spawn_blocking(move || p.clipboard_change_count())
        .await
        .ok()
        .flatten()
}

/// Whether the clipboard holds a private copy now, asked on the blocking pool like [`change_count`].
/// A check that could not run says no. The Pro hub's baseline uses it too.
#[doc(hidden)]
pub async fn is_private(p: &Arc<dyn Clipboard>) -> bool {
    let p = p.clone();
    tokio::task::spawn_blocking(move || p.clipboard_is_private())
        .await
        .unwrap_or(false)
}

/// Whether a copy made after a start refused as private is now proven: the change counter has moved
/// past `since`, which is then cleared. Ask before a read, so what is read is no older than the change
/// seen. The Pro hub uses it too.
#[doc(hidden)]
pub async fn proven(p: &Arc<dyn Clipboard>, since: &mut Option<i64>) -> bool {
    let Some(was) = *since else { return false };
    let moved = change_count(p).await.is_some_and(|c| c != was);
    if moved {
        *since = None;
    }
    moved
}

/// Takes `since` again after a read: until a copy is proven, what the read moved itself (a delayed
/// render) is not one. The Pro hub uses it too.
#[doc(hidden)]
pub async fn rebase(p: &Arc<dyn Clipboard>, since: &mut Option<i64>) {
    if since.is_some() {
        *since = change_count(p).await;
    }
}

/// The change count to lift a private start from (see [`proven`]), where the first read was `refused` and the
/// clipboard is flagged private. Only such a start can be lifted: after a failed or changing read nobody knows what
/// was there, and the counter also moves when an app puts the same content back. Call it after that read, as reading
/// can move the counter (Windows renders a delayed copy then), and never after a timeout, as the read may still be
/// running. The Pro hub uses it too.
#[doc(hidden)]
pub async fn private_start(board: &Arc<dyn Clipboard>, refused: bool) -> Option<i64> {
    if refused && is_private(board).await {
        change_count(board).await
    } else {
        None
    }
}

/// Publishes readings of the local clipboard to `readings`, a latest-wins slot. The first is the
/// session's baseline (never sent, [`Reading::Unreadable`] if it could not be read cleanly; where it
/// was refused as private, the flag of a later reading lifts that once the change counter moves); later
/// ones follow whenever it may have changed: on the watcher's notification (`watch` is held here so
/// it stops with the task), else by polling.
async fn watch_clipboard(
    platform: Arc<dyn Clipboard>,
    watch: Option<Box<dyn Send>>,
    wake: Arc<Notify>,
    readings: Arc<Readings>,
) {
    let _close = CloseOnDrop(readings.clone());
    // Taken before the baseline, so a copy landing during it is read on the first tick.
    let mut last = change_count(&platform).await;
    // A change counter makes a tick nearly free; without one every tick reads the clipboard.
    let every = poll_interval_for(last);
    let first = tokio::time::timeout(BASELINE_TIMEOUT, baseline_reading(&platform)).await;
    let mut since = private_start(&platform, matches!(first, Ok(None))).await;
    let baseline = first
        .ok()
        .flatten()
        .unwrap_or_else(|| (Reading::Unreadable, key(&Reading::Unreadable)));
    let mut published = Some(baseline.1);
    *readings.baseline.relock() = Some(baseline.0);
    readings.wake.notify_one();
    let mut pacer = Pacer::new(every, watch.is_none() && last.is_none());
    let mut watching = watch.is_some();
    // Stays set, so a read that fails or is replaced does not take the proof with it.
    let mut copied = false;
    loop {
        // The watcher's thread owns the other clone of `wake` (inside its callback), so when only
        // this task holds it the thread has ended (a lost X connection) and nothing will notify
        // again: poll from then on. The timeout lets a death that happens while waiting be seen.
        if watching && Arc::strong_count(&wake) < 2 {
            watching = false;
            pacer = Pacer::new(every, last.is_none());
        }
        if watching {
            // One read covers a burst of notifications; a timeout just goes round to check again.
            if tokio::time::timeout(WATCHER_RECHECK, wake.notified()).await.is_err() {
                continue;
            }
        } else {
            pacer.tick().await;
            if !clipboard_moved(&mut last, change_count(&platform).await) {
                continue;
            }
        }
        if proven(&platform, &mut since).await {
            copied = true;
        }
        // Not a clean read (private, changing, failed): nothing is published, so a clipboard that
        // was merely held for a moment is not taken for cleared and its old text for a new copy.
        let read = read_retrying(&platform, published).await;
        rebase(&platform, &mut since).await;
        let Some((reading, k)) = read else {
            pacer.observe(false);
            continue;
        };
        // Where nothing moves the session is not woken for an unchanged clipboard.
        let k = Some(k);
        let changed = published != k;
        if changed {
            published = k;
            readings.put(reading, copied);
        }
        pacer.observe(changed);
    }
}

/// The session's first reading: "no text" is looked at twice (see [`baseline`]), so only a second
/// empty reading counts as empty; a text found then becomes the baseline.
async fn baseline_reading(p: &Arc<dyn Clipboard>) -> Option<(Reading, Key)> {
    baseline(|| read_retrying(p, None), |r| r.0 == Reading::Text(None)).await
}

/// [`read_clean`], made again while the read failed (see [`retrying`]).
async fn read_retrying(p: &Arc<dyn Clipboard>, last: Option<Key>) -> Option<(Reading, Key)> {
    retrying(|| read_clean(p.clone(), last)).await
}

/// The clipboard poll clock: ticks every `every` (a late tick delays the next, never bursts), and
/// when `blind` (no change counter, no watcher) slows or speeds up by `blind_period`.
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

/// What the writer thread waits on: the newest payload not yet applied, and whether the owner is gone.
struct WriteSlot<W> {
    /// The newest payload from the peer; a newer one replaces it, so memory stays at one payload even
    /// while the OS clipboard is held by another app.
    next: Option<W>,
    /// Set when the [`LatestWriter`] drops: the thread ends.
    closed: bool,
    /// Whether a payload still waiting at the close is applied first; see [`LatestWriter::draining`].
    drain: bool,
}

/// Applies payloads on a thread of its own through a latest-wins slot: a blocked apply holds at most one
/// pending payload, and a pause after each apply bounds how fast they are applied. The thread ends
/// when this drops, throwing a waiting payload away unless it is [`draining`](Self::draining). The
/// clipboards (the open daemon's texts, Pro's payloads) and the Pro cursor use it.
pub struct LatestWriter<W>(Arc<(Mutex<WriteSlot<W>>, Condvar)>);

impl LatestWriter<String> {
    /// Starts a writer of texts for `platform`.
    fn spawn(platform: Arc<dyn Clipboard>) -> Self {
        Self::paced("overdesk-clipboard", WRITE_EVERY, move |text: String| {
            platform.set_clipboard_text(&text);
            true
        })
        .draining()
    }
}

impl<W: Send + 'static> LatestWriter<W> {
    /// Starts the writer thread `name`. `apply` handles one payload and says whether to pause `gap`
    /// before the next; a close cuts the pause short. A thread the OS refuses is logged, and writes are then dropped.
    pub fn paced(name: &str, gap: Duration, apply: impl FnMut(W) -> bool + Send + 'static) -> Self {
        Self::paced_on(std::thread::Builder::new().name(name.into()), name, gap, apply)
    }

    /// [`paced`](Self::paced) on a thread from `thread`, so a test can have the OS refuse it.
    fn paced_on(
        thread: std::thread::Builder,
        name: &str,
        gap: Duration,
        mut apply: impl FnMut(W) -> bool + Send + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(WriteSlot {
                next: None,
                closed: false,
                drain: false,
            }),
            Condvar::new(),
        ));
        let slot = shared.clone();
        // Its own thread: a write blocked by another app must not pin one of the blocking pool's. A
        // write that never returns keeps this thread (and its payload) past the session; the OS call
        // is the only thing that can end it, and it holds nothing else, so it is left to finish.
        let spawned = thread.spawn(move || {
            let (lock, wake) = &*slot;
            loop {
                let mut state = lock.relock();
                while state.next.is_none() && !state.closed {
                    state = wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                if state.closed {
                    let last = if state.drain { state.next.take() } else { None };
                    drop(state);
                    if let Some(last) = last {
                        apply(last);
                    }
                    return;
                }
                let next = state.next.take();
                drop(state); // never hold the slot across the (possibly blocked) write
                if let Some(next) = next
                    && apply(next)
                {
                    // A peer cannot make this device apply faster than this: payloads that arrive
                    // meanwhile replace each other, and the newest is applied next.
                    drop(wake.wait_timeout_while(lock.relock(), gap, |s| !s.closed));
                }
            }
        });
        if let Err(e) = spawned {
            overdesk_proto::log::warn(format_args!("the {name} thread did not start: {e}"));
        }
        Self(shared)
    }

    /// Makes the close apply a payload still waiting (at once, without the pause), so a session that
    /// ends within the pause still leaves the peer's newest copy. Not for a payload that is stale once
    /// its owner is gone, such as a cursor position.
    pub fn draining(self) -> Self {
        self.0.0.relock().drain = true;
        self
    }

    /// Queues `next` to be applied, replacing one still waiting, which is returned: it will
    /// never be written.
    pub fn write(&self, next: W) -> Option<W> {
        let replaced = self.0.0.relock().next.replace(next);
        self.0.1.notify_one();
        replaced
    }
}

impl<W> Drop for LatestWriter<W> {
    fn drop(&mut self) {
        self.0.0.relock().closed = true;
        self.0.1.notify_one();
    }
}

/// The clipboard half of a running session: a watcher feeding readings in, a writer applying
/// the peer's text, and the [`ClipboardSync`] that decides what is worth sending.
pub(crate) struct ClipboardPump {
    /// Applies the peer's text off the async threads; ends when this drops.
    writes: LatestWriter<String>,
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
    pub(crate) fn start(platform: Arc<dyn Clipboard>) -> Self {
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
        let writes = LatestWriter::spawn(platform);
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
            let reading = {
                // Held while the slot is taken: else the watcher could publish the baseline and a later
                // copy in between, and the copy would be taken for the baseline.
                let mut first = self.readings.baseline.relock();
                first.take().or_else(|| {
                    let (reading, copied) = self.readings.slot.relock().take()?;
                    // Applied at the take: the caller feeds this reading before it takes another.
                    if copied {
                        self.sync.copied_since_start();
                    }
                    Some(reading)
                })
            };
            if reading.is_some() {
                return reading;
            }
            if closed {
                return None;
            }
            self.readings.wake.notified().await;
        }
    }

    /// Feeds one reading. Returns the text to send to the peer if it is a new, sendable copy;
    /// `on_notice` hears when a copy is too large to share.
    pub(crate) fn on_reading(&mut self, now: Reading, on_notice: &mut dyn FnMut(String)) -> Option<String> {
        if std::mem::take(&mut self.baseline) {
            // `rebase` keeps the texts a peer already sent, so one that arrived before the baseline is not echoed back.
            match now {
                Reading::Unreadable => self.sync.rebase_unknown(),
                Reading::Text(t) => self.sync.rebase(t),
                Reading::TooLarge(d) => {
                    self.sync.rebase(None);
                    self.sync.seen = Some(d);
                }
            }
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
mod tests;
