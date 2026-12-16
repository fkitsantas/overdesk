// SPDX-License-Identifier: AGPL-3.0-only
//! Platform-neutral captured input, shared by every OS adapter and the engine.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

mod gesture;
pub use gesture::{Desktop, GestureAction};
pub use overdesk_proto::Rect;
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

/// Pixels of Mac trackpad or Magic Mouse scrolling that become one injected wheel notch (1/120 units:
/// `WHEEL_DELTA`, an X11 wheel click); apps scroll about 3 lines (~60 px) per notch. Not
/// `overdesk_proto::PX_PER_NOTCH`, which goes the other way, from a notch to pixels.
pub const PX_PER_NOTCH: i32 = 60;

/// One wheel notch in the 1/120 units of [`ScrollUnit::Notch120`].
pub(crate) const UNITS_PER_NOTCH: i32 = 120;

/// A scroll delta in `unit`s as 1/120 wheel notches (what Windows and X11 wheels speak).
pub(crate) fn to_units(delta: i32, unit: ScrollUnit) -> i32 {
    match unit {
        ScrollUnit::Pixel => delta.saturating_mul(UNITS_PER_NOTCH) / PX_PER_NOTCH,
        ScrollUnit::Notch120 => delta,
    }
}

/// A peer's scroll delta limited to 64 notches either way, in the terms of `unit`: it is untrusted,
/// and an unbounded one would scroll a whole document at once. Every injector calls it first.
pub fn cap_scroll(dx: i32, dy: i32, unit: ScrollUnit) -> (i32, i32) {
    let max = 64
        * match unit {
            ScrollUnit::Pixel => PX_PER_NOTCH,
            ScrollUnit::Notch120 => UNITS_PER_NOTCH,
        };
    (dx.clamp(-max, max), dy.clamp(-max, max))
}

/// A Raw Input absolute coordinate (0..=65535 across the screen) as a pixel of the `extent`
/// pixels that start at `origin`.
#[cfg(any(windows, test))]
pub(crate) fn scale_abs(v: i32, origin: i32, extent: u32) -> i32 {
    origin + (i64::from(v.clamp(0, 65535)) * i64::from(extent) / 65535) as i32
}

/// The movement from the last absolute position to `now`, which becomes the new last one. None
/// on the first report, which only says where the device is (the movement is then zero).
#[cfg(any(windows, test))]
pub(crate) fn abs_delta(last: &mut Option<(i32, i32)>, now: (i32, i32)) -> (i32, i32) {
    let before = last.replace(now).unwrap_or(now);
    (now.0 - before.0, now.1 - before.1)
}

/// [`abs_delta`], except that a report that is only the echo of the app's own warp (`own`) moves
/// nothing: it becomes the new last position, so the jump the app made is never sent as input.
#[cfg(any(windows, test))]
pub(crate) fn abs_delta_unless_own(last: &mut Option<(i32, i32)>, now: (i32, i32), own: bool) -> (i32, i32) {
    if own {
        *last = Some(now);
        return (0, 0);
    }
    abs_delta(last, now)
}

/// Turns scroll deltas into whole wheel notches, keeping the fractional rest so slow
/// trackpad scrolling and high-resolution wheels still move the page. A remainder pointing
/// the other way than the new delta is dropped (the direction changed).
#[derive(Debug, Default)]
pub struct Notches {
    /// Horizontal remainder in 1/120 notch, `|x| < 120`.
    x: i32,
    /// Vertical remainder in 1/120 notch, `|y| < 120`.
    y: i32,
}

impl Notches {
    /// Adds one scroll event and returns the whole `(horizontal, vertical)` notches now due.
    pub fn feed(&mut self, dx: i32, dy: i32, unit: ScrollUnit) -> (i32, i32) {
        fn axis(rem: &mut i32, d: i32) -> i32 {
            if d != 0 && (*rem < 0) != (d < 0) {
                *rem = 0;
            }
            let total = rem.saturating_add(d);
            *rem = total % UNITS_PER_NOTCH;
            total / UNITS_PER_NOTCH
        }
        (
            axis(&mut self.x, to_units(dx, unit)),
            axis(&mut self.y, to_units(dy, unit)),
        )
    }
}

/// Carries fractional mouse deltas between events so slow, precise trackpad and
/// Magic Mouse motion is not rounded away. Windows reports whole pixels, the Desk's unit, so it has none.
#[cfg(any(target_os = "macos", free_unix, test))]
#[derive(Debug, Default)]
pub(crate) struct Subpixel {
    // Fixed point in 1/1024 px: float remainders drift (0.2 - 1.2 != -1.0).
    /// Horizontal remainder not yet emitted, in 1/1024 px; always `-1024 < rx < 1024`.
    rx: i64,
    /// Vertical remainder not yet emitted, in 1/1024 px; always `-1024 < ry < 1024`.
    ry: i64,
}

#[cfg(any(target_os = "macos", free_unix, test))]
impl Subpixel {
    /// Adds one event's fractional delta (points) and returns the whole points that are
    /// now due, keeping the fractional rest for the next call.
    pub fn feed(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        /// One whole point in the fixed-point scale.
        const ONE: i64 = 1024;
        // A delta comes from the OS or a compositor: infinite or huge must not overflow the sum
        // (`as` saturates and maps NaN to 0; the clamp keeps the remainder plus the delta in range).
        const LIMIT: i64 = i32::MAX as i64 * ONE;
        self.rx += ((dx * ONE as f64).round() as i64).clamp(-LIMIT, LIMIT);
        self.ry += ((dy * ONE as f64).round() as i64).clamp(-LIMIT, LIMIT);
        // Integer division and `%` both truncate towards zero, so the remainder keeps
        // the sign of the motion and negative moves round the same way as positive ones.
        let (ix, iy) = (self.rx / ONE, self.ry / ONE);
        self.rx %= ONE;
        self.ry %= ONE;
        (ix as i32, iy as i32)
    }
}

/// `rects` relative to the origin of their [`Rect::bounding`] box, the form the engine takes. That
/// box is a device's "screen" on the Desk: capture reports positions relative to its origin and
/// injection adds the origin back, so OS origins may be negative. The monitors need not fill it;
/// these rectangles give the engine the holes.
#[cfg(any(free_unix, test))]
pub(crate) fn box_relative(rects: &[Rect]) -> Vec<Rect> {
    let (ox, oy) = Rect::bounding(rects).map_or((0, 0), |b| (b.x, b.y));
    rects
        .iter()
        .map(|r| Rect {
            x: to_local(r.x, ox),
            y: to_local(r.y, oy),
            ..*r
        })
        .collect()
}

/// Global OS coordinates to box-relative ones (`origin` is the box's top-left).
#[cfg(any(free_unix, test))]
pub(crate) fn to_local(global: i32, origin: i32) -> i32 {
    global.saturating_sub(origin)
}

/// Smallest margin of [`edge_slack`], in pixels.
const MIN_MARGIN: i32 = 8;

/// Largest [`MoveFilter`] margin. One huge jump (a warp, a remote-desktop client) must not
/// make the filter forward every move for the rest of the session; a clamped OS cursor lands on
/// the edge itself, so a bigger margin buys nothing.
const MAX_MARGIN: i32 = 128;

/// Only a push off an edge can hand the cursor to a peer, and it is decided by where the move
/// ended, so a flick across an edge in one event still counts. A seam between two monitors counts
/// as an edge (more than needed, always safe). No monitors: everything matters.
///
/// How many pixels deeper than `margin` the point `(x, y)` sits inside its best-fitting monitor
/// (negative when it is within the margin of every edge, or no monitor holds it).
fn edge_slack(monitors: &[Rect], margin: i32, x: i32, y: i32) -> i64 {
    let (x, y) = (i64::from(x), i64::from(y));
    monitors
        .iter()
        .map(|m| {
            (x - i64::from(m.x))
                .min(m.right() - 1 - x)
                .min(y - i64::from(m.y))
                .min(m.bottom() - 1 - y)
        })
        .max()
        .map_or(-1, |depth| depth - i64::from(margin.max(0)))
}

/// Milliseconds since the first call, plus one so that 0 can mean "never".
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// How often one mid-screen move is still forwarded, so the engine sees local mouse use. A fast mouse
/// reports one unit per event and the engine counts three within 500 ms as use, so at least three moves
/// must get through in that time.
const MID_SCREEN_EVERY_MS: u64 = 125;

/// How long after an injected move the system may still report the cursor where it was before it:
/// posting is asynchronous.
#[cfg(any(windows, target_os = "macos", test))]
const POSTED_FOR: Duration = Duration::from_millis(100);

/// Where the cursor is at `now`: where the injector `posted` it, if that was only a moment ago, else what
/// the system says (`cursor`), because the user's own mouse moves it too.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn cursor_after<P>(posted: Option<(P, Instant)>, now: Instant, cursor: impl FnOnce() -> P) -> P {
    match posted {
        Some((at, when)) if now.saturating_duration_since(when) < POSTED_FOR => at,
        _ => cursor(),
    }
}

/// Whether the pixel at `p` is inside `z`.
#[cfg(any(free_unix, test))]
pub(crate) fn contains(z: &Rect, p: (f64, f64)) -> bool {
    p.0 >= f64::from(z.x) && p.0 < z.right() as f64 && p.1 >= f64::from(z.y) && p.1 < z.bottom() as f64
}

/// The nearest point inside `z`; its edge if it has no pixel, as that must not panic the injector thread.
#[cfg(any(free_unix, test))]
pub(crate) fn clamp(z: &Rect, p: (f64, f64)) -> (f64, f64) {
    let within = |v: f64, lo: i32, end: i64| v.clamp(lo.into(), (end - 1).max(lo.into()) as f64);
    (within(p.0, z.x, z.right()), within(p.1, z.y, z.bottom()))
}

/// The square of the distance from `p` to `q`, enough to compare two distances.
#[cfg(any(free_unix, test))]
pub(crate) fn distance(p: (f64, f64), q: (f64, f64)) -> f64 {
    (q.0 - p.0).powi(2) + (q.1 - p.1).powi(2)
}

/// Nearest point of any zone to `p`: `p` itself when inside one.
#[cfg(any(free_unix, test))]
pub(crate) fn clamp_to_zones(zones: &[Rect], p: (f64, f64)) -> (f64, f64) {
    if zones.iter().any(|z| contains(z, p)) {
        return p;
    }
    zones
        .iter()
        .map(|z| clamp(z, p))
        .min_by(|a, b| distance(p, *a).total_cmp(&distance(p, *b)))
        .unwrap_or(p)
}

/// Lets a capture backend skip plain moves the engine cannot use, which are almost all of them
/// while the cursor stays on this device: the daemon publishes the monitors while the engine is
/// in `Local` mode, and nothing otherwise (every move is forwarded). Backends ask
/// [`MoveFilter::wants`] for each move; one that does not can leave sending everything.
///
/// Shared by an `Arc` between the daemon (one writer, rarely) and the capture thread (one
/// reader, per event); the reader takes a read lock only while a set is published.
#[derive(Debug, Default)]
pub struct MoveFilter {
    /// Whether a set is published; false forwards every move without taking the lock.
    active: AtomicBool,
    /// Whether nobody listens: every plain move is dropped, whatever the published set says.
    idle: AtomicBool,
    /// The published monitors, valid while `active`.
    monitors: RwLock<Vec<Rect>>,
    /// The largest per-event delta seen since the set was published, which sizes the margin.
    seen: AtomicI32,
    /// Pixels the cursor may still travel from its last known mid-screen spot before it could be
    /// within the margin of an edge; lets [`MoveFilter::skips`] drop moves without a cursor query.
    slack: AtomicI64,
    /// When (see [`now_ms`]) a mid-screen move was last forwarded; 0 for never.
    passed: AtomicU64,
    /// Called when the idle flag changes, so a backend that listens to keys only while someone
    /// listens to it can bring its listeners in line without polling.
    on_idle_change: IdleWatch,
}

/// The callback of [`MoveFilter::watch_idle`].
#[derive(Default)]
struct IdleWatch(Mutex<Option<(u64, Wake)>>);

/// What an idle watch runs.
type Wake = Box<dyn Fn() + Send>;

impl std::fmt::Debug for IdleWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdleWatch")
    }
}

/// Removes the idle callback it was made for when dropped, so a closed capture does not keep what the
/// callback holds; a successor capture's callback stays.
#[cfg(any(windows, free_unix, target_os = "macos", test))]
pub(crate) struct IdleGuard(Arc<MoveFilter>, u64);

#[cfg(any(windows, free_unix, target_os = "macos", test))]
impl Drop for IdleGuard {
    fn drop(&mut self) {
        let mut held = self.0.on_idle_change.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held.as_ref().is_some_and(|(id, _)| *id == self.1) {
            *held = None;
        }
    }
}

impl MoveFilter {
    /// Publishes `monitors` (box-relative, as the engine has them), or `None` to forward every move.
    pub fn set(&self, monitors: Option<&[Rect]>) {
        let mut held = self.monitors.write().unwrap_or_else(PoisonError::into_inner);
        held.clear();
        held.extend_from_slice(monitors.unwrap_or_default());
        self.seen.store(0, Ordering::Relaxed);
        self.slack.store(0, Ordering::Relaxed);
        self.active
            .store(monitors.is_some_and(|m| !m.is_empty()), Ordering::Release);
    }

    /// Marks that no session listens (`true`: plain moves are dropped, keys and buttons are not
    /// affected) or that one does (`false`).
    pub fn set_idle(&self, idle: bool) {
        if self.idle.swap(idle, Ordering::AcqRel) != idle
            && let Some((_, wake)) = &*self.on_idle_change.0.lock().unwrap_or_else(PoisonError::into_inner)
        {
            wake();
        }
    }

    /// Whether nobody listens (see [`MoveFilter::set_idle`]).
    #[cfg(any(windows, free_unix, target_os = "macos", test))]
    pub(crate) fn is_idle(&self) -> bool {
        self.idle.load(Ordering::Acquire)
    }

    /// Sets the callback that runs, on the thread that changed it, whenever the idle flag changes,
    /// replacing any earlier one. It must not block or call back into the filter. The callback goes
    /// when the returned guard drops, unless a newer one has replaced it by then.
    #[cfg(any(windows, free_unix, target_os = "macos", test))]
    pub(crate) fn watch_idle(self: &Arc<Self>, wake: Wake) -> IdleGuard {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        *self.on_idle_change.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, wake));
        IdleGuard(self.clone(), id)
    }

    /// Whether the move by `(dx, dy)` can be dropped without even asking where the cursor is: it
    /// started mid-screen, is too short to reach the margin, and a mid-screen move went through
    /// lately. Cheap (atomics only); false means "query the cursor and call [`MoveFilter::wants`]".
    pub fn skips(&self, dx: i32, dy: i32, swallowing: bool) -> bool {
        self.skips_at(dx, dy, swallowing, now_ms())
    }

    /// [`MoveFilter::skips`] at time `now`.
    fn skips_at(&self, dx: i32, dy: i32, swallowing: bool, now: u64) -> bool {
        if swallowing {
            return false;
        }
        if self.idle.load(Ordering::Acquire) {
            return true;
        }
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let moved = dx.unsigned_abs().max(dy.unsigned_abs());
        let step = moved.min(MAX_MARGIN as u32) as i32;
        self.seen.fetch_max(step, Ordering::Relaxed);
        // The room shrinks by the whole move: only the margin is capped, a jump still uses up its distance.
        let left = self.slack.load(Ordering::Relaxed) - i64::from(moved);
        let lately = now.saturating_sub(self.passed.load(Ordering::Relaxed)) < MID_SCREEN_EVERY_MS;
        // Still `step` deeper than needed, so a bigger margin from this step cannot matter either.
        let skip = lately && left >= i64::from(step);
        if skip {
            self.slack.store(left, Ordering::Relaxed);
        }
        skip
    }

    /// Whether the move by `(dx, dy)` to `(x, y)` must be forwarded. Always while `swallowing`.
    /// Mid-screen moves are dropped except one per `MID_SCREEN_EVERY_MS`.
    pub fn wants(&self, dx: i32, dy: i32, x: i32, y: i32, swallowing: bool) -> bool {
        self.wants_at(dx, dy, x, y, swallowing, now_ms())
    }

    /// [`MoveFilter::wants`] at time `now`.
    fn wants_at(&self, dx: i32, dy: i32, x: i32, y: i32, swallowing: bool, now: u64) -> bool {
        if swallowing {
            return true;
        }
        if self.idle.load(Ordering::Acquire) {
            return false;
        }
        if !self.active.load(Ordering::Acquire) {
            return true;
        }
        let step = dx.unsigned_abs().max(dy.unsigned_abs()).min(MAX_MARGIN as u32) as i32;
        let margin = self.seen.fetch_max(step, Ordering::Relaxed).max(step).max(MIN_MARGIN);
        let monitors = self.monitors.read().unwrap_or_else(PoisonError::into_inner);
        let slack = edge_slack(&monitors, margin, x, y);
        self.slack.store(slack.max(0), Ordering::Relaxed);
        if slack < 0 {
            return true;
        }
        let last = self.passed.load(Ordering::Relaxed);
        let due = last == 0 || now.saturating_sub(last) >= MID_SCREEN_EVERY_MS;
        if due {
            self.passed.store(now, Ordering::Relaxed);
        }
        due
    }
}

/// Physical input seen on this device, in Overdesk terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Captured {
    /// Relative motion plus where the system cursor is now (relative to the capture origin, see `to_local`), so the
    /// engine never dead-reckons the local cursor. All in the Desk's pixels (see `Rect`): the adapter
    /// has already converted the OS's units (macOS points) by the display's scale.
    Moved {
        /// Horizontal motion since the previous event, in pixels, positive to
        /// the right. Taken from the hardware delta, not from the
        /// difference between cursor positions, so it keeps flowing at screen edges.
        dx: i32,
        /// Vertical motion since the previous event, in pixels, positive downwards.
        dy: i32,
        /// Current horizontal cursor position relative to the desktop's top-left corner.
        x: i32,
        /// Current vertical cursor position relative to the desktop's top-left corner.
        y: i32,
    },
    /// A mouse button was pressed or released.
    Button {
        /// Which physical button changed state.
        button: Button,
        /// `true` for a press, `false` for a release.
        pressed: bool,
    },
    /// A key was pressed, repeated or released.
    Key {
        /// The key as an Overdesk code: a USB HID keyboard-page usage, or a usage on
        /// another HID page (consumer, Apple top case) tagged with its page prefix.
        code: u32,
        /// `true` for a press (including auto-repeat), `false` for a release.
        pressed: bool,
    },
    /// A scroll wheel, trackpad or Magic Mouse scroll step.
    Scroll {
        /// Horizontal scroll amount in `unit`s, positive to the right.
        dx: i32,
        /// Vertical scroll amount in `unit`s, positive upwards (content moves down).
        dy: i32,
        /// Whether the deltas are continuous pixels or 1/120 wheel notches.
        unit: ScrollUnit,
        /// Gesture or momentum phase, so the receiver can reproduce inertial scrolling.
        phase: Phase,
    },
    /// A trackpad gesture (Mac only). The open daemon drops it; Pro forwards it.
    Gesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture.
        phase: Phase,
    },
    /// The user pressed the escape chord: local input is back, whatever the engine thinks.
    Escape,
}

/// A condition a backend copes with and the user may want to know about. Backends never print:
/// they report it through [`Warnings`] and whoever started them decides what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Windows refused per-monitor DPI awareness (a window may already exist), so coordinates
    /// may be DPI-virtualised.
    DpiAwarenessRefused,
    /// Another X11 client holds the pointer or keyboard grab, so input stays local.
    GrabRefused,
    /// A portal task ended on its own after it had started.
    PortalEnded {
        /// Which task: `capture` or `injection`.
        what: &'static str,
        /// Why it ended.
        error: String,
    },
    /// The Wayland portal's restore token could not be saved, so the consent dialog returns.
    RestoreTokenNotSaved(String),
    /// macOS Secure Event Input is on (a password field or Terminal's Secure Keyboard Entry),
    /// so keys cannot be captured and the handoff to the peer was refused or ended.
    SecureInputActive,
}

impl std::fmt::Display for Warning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DpiAwarenessRefused => {
                f.write_str("could not set per-monitor DPI awareness (a window may already exist)")
            }
            Self::GrabRefused => {
                f.write_str("X11: another client holds the pointer or keyboard grab; staying on local input")
            }
            Self::PortalEnded { what, error } => write!(f, "Wayland {what} ended: {error}"),
            Self::SecureInputActive => f.write_str(
                "macOS Secure Event Input is on (password field or Secure Keyboard Entry); input stays on this Mac",
            ),
            Self::RestoreTokenNotSaved(e) => write!(f, "Wayland: could not save the restore token: {e}"),
        }
    }
}

/// Where a backend reports a [`Warning`], from whatever thread it happens on. The default
/// drops them; the binary that starts the backend installs one that logs.
#[derive(Clone, Default)]
pub struct Warnings(Option<Arc<dyn Fn(Warning) + Send + Sync>>);

impl Warnings {
    /// Warnings that go to `report`.
    pub fn new(report: impl Fn(Warning) + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(report)))
    }

    /// Reports one warning.
    pub fn raise(&self, w: Warning) {
        if let Some(report) = &self.0 {
            report(w);
        }
    }
}

/// Which edges of this computer's monitors (left, right, top, bottom) have a neighbouring screen; `None` while
/// no session runs, which a backend treats as none of them.
pub type Neighbours = Option<[bool; 4]>;

/// Where a capture backend delivers events: called on the capture thread for every event, so
/// a consumer can hand each straight to its own queue (a tokio channel's sync `send` works
/// from any thread) with no bridging thread in between.
#[derive(Clone)]
pub struct Sink {
    /// Takes each event.
    deliver: Arc<dyn Fn(Captured) -> Result<(), Captured> + Send + Sync>,
    /// Where the backend reports what it copes with.
    warnings: Warnings,
    /// Which plain moves the consumer can do without.
    moves: Arc<MoveFilter>,
}

impl Sink {
    /// A sink that calls `deliver` for each event. It returns the event back as the error
    /// when nobody can take it any more; most backends then stop capturing.
    pub fn new(deliver: impl Fn(Captured) -> Result<(), Captured> + Send + Sync + 'static) -> Self {
        Self {
            deliver: Arc::new(deliver),
            warnings: Warnings::default(),
            moves: Arc::default(),
        }
    }

    /// This sink, with the consumer's [`MoveFilter`]: its backend skips the moves the filter does not want.
    #[must_use]
    pub fn with_move_filter(mut self, moves: Arc<MoveFilter>) -> Self {
        self.moves = moves;
        self
    }

    /// Whether a move can be dropped before the cursor is even read; see [`MoveFilter::skips`].
    pub fn skips_move(&self, dx: i32, dy: i32, swallowing: bool) -> bool {
        self.moves.skips(dx, dy, swallowing)
    }

    /// The consumer's [`MoveFilter`], for backends that follow its idle flag.
    #[cfg(any(windows, free_unix, target_os = "macos"))]
    pub(crate) fn filter(&self) -> &Arc<MoveFilter> {
        &self.moves
    }

    /// Whether a move must be sent; see [`MoveFilter::wants`]. Without a filter, always.
    pub fn wants_move(&self, dx: i32, dy: i32, x: i32, y: i32, swallowing: bool) -> bool {
        self.moves.wants(dx, dy, x, y, swallowing)
    }

    /// This sink, with the backend's warnings going to `warnings`.
    #[must_use]
    pub fn with_warnings(mut self, warnings: Warnings) -> Self {
        self.warnings = warnings;
        self
    }

    /// Where the backend reports its warnings.
    pub fn warnings(&self) -> &Warnings {
        &self.warnings
    }

    /// A sink feeding a standard channel, and the receiver of what it is given. The channel is
    /// unbounded on purpose (a capture callback must never block); only examples and tests use it.
    #[doc(hidden)]
    pub fn channel() -> (Self, Receiver<Captured>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self::new(move |c| tx.send(c).map_err(|e| e.0)), rx)
    }

    /// Delivers one event.
    ///
    /// # Errors
    ///
    /// Returns the event if the consumer is gone. The daemon's sink never does (a session ending
    /// must not stop capture), so there the guarantee that local input comes back is the callers'
    /// `swallow(false)` on every way a session ends, not this error.
    pub fn send(&self, c: Captured) -> Result<(), Captured> {
        (self.deliver)(c)
    }

    /// Hands control back to this PC when capture can no longer be trusted: stops swallowing and,
    /// only if it was on, tells the engine as if the escape chord ran. Returns whether it was on.
    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn hand_back(&self, swallow: &AtomicBool) -> bool {
        let was = swallow.swap(false, Ordering::Relaxed);
        if was {
            let _ = self.send(Captured::Escape);
        }
        was
    }

    /// Capture ended without being asked to (a failed loop, a panic): stops swallowing and always
    /// sends [`Captured::Escape`], since a driven machine's engine would otherwise never learn of it.
    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn capture_lost(&self, swallow: &AtomicBool) {
        swallow.store(false, Ordering::Relaxed);
        let _ = self.send(Captured::Escape);
    }

    /// Sends `c`; if nobody listens any more (engine gone) clears `swallow`, so local input is
    /// never kept from the user. Returns whether it cleared a flag that was set.
    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn send_or_unswallow(&self, swallow: &AtomicBool, c: Captured) -> bool {
        self.send(c).is_err() && swallow.swap(false, Ordering::Relaxed)
    }
}

/// The consumer-page twin of a keyboard-page media key a Mac sends (mute, volume up, volume down),
/// which PC keymaps hold on the consumer page. For injection only: capture reports the consumer page.
#[cfg(any(windows, free_unix, test))]
pub(crate) fn consumer_twin(code: u32) -> Option<u32> {
    Some(
        overdesk_proto::PAGE_CONSUMER
            | (match code {
                0x7F => 0xE2,
                0x80 => 0xE9,
                0x81 => 0xEA,
                _ => return None,
            }),
    )
}

/// Whether an event the adapter does not forward (an unmapped key or button, a fake modifier)
/// reaches local apps. Presses are consumed while swallowing; releases always pass, so a key
/// pressed before swallowing began cannot stay stuck down.
#[cfg(any(target_os = "macos", windows, test))]
pub(crate) fn passes_unforwarded(release: bool, swallowing: bool) -> bool {
    release || !swallowing
}

/// A value read from the OS that is trusted for a short time, so a hot path does not query
/// the OS for every event but a change it was never told about is still picked up.
#[derive(Debug, Clone, Copy)]
pub struct Stamped<T: Clone> {
    /// The value and when it was read; `None` before the first read.
    value: Option<(T, std::time::Instant)>,
}

impl<T: Clone> Stamped<T> {
    /// An empty cache.
    pub const fn new() -> Self {
        Self { value: None }
    }

    /// The value, if it was read less than `ttl` before `now`.
    fn get(&self, now: std::time::Instant, ttl: std::time::Duration) -> Option<T> {
        let (v, at) = self.value.as_ref()?;
        (now.saturating_duration_since(*at) < ttl).then(|| v.clone())
    }

    /// Remembers `v`, read at `now`.
    fn set(&mut self, v: T, now: std::time::Instant) {
        self.value = Some((v, now));
    }

    /// The value in `cache` if it is younger than `ttl`, else a fresh `read()`, remembered. A
    /// poisoned lock only costs the caching.
    pub fn cached(cache: &std::sync::Mutex<Self>, ttl: std::time::Duration, read: impl FnOnce() -> T) -> T {
        let now = std::time::Instant::now();
        if let Some(v) = cache.lock().ok().and_then(|c| c.get(now, ttl)) {
            return v;
        }
        let v = read();
        if let Ok(mut c) = cache.lock() {
            c.set(v.clone(), now);
        }
        v
    }
}

impl<T: Clone> Default for Stamped<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Overdesk code of the left Control key (HID usage), held while a pinch is replayed as a wheel.
pub(crate) const CTRL_KEY: u32 = 0xE0;

/// Overdesk code (HID usage) of Caps Lock.
pub const CAPS_CODE: u32 = 0x39;

/// Wheel units (1/120 notch) per thousandth of pinch scale, as a fraction: one notch per
/// 100 milli (10%), about one zoom step of a browser or editor per Ctrl+wheel notch.
const WHEEL_PER_MILLI: (i32, i32) = (120, 100);

/// Vertical wheel units that replay `gesture` as Ctrl+wheel on a PC: pinch out zooms in
/// (wheel up). `None` for gestures with no public PC equivalent (rotate, smart zoom).
pub fn pinch_wheel(gesture: Gesture) -> Option<i32> {
    match gesture {
        Gesture::Magnify { milli } => Some(
            cap_scroll(
                0,
                milli.saturating_mul(WHEEL_PER_MILLI.0) / WHEEL_PER_MILLI.1,
                ScrollUnit::Notch120,
            )
            .1,
        ),
        // The neutral gestures are not pinches: the receiver maps them to an action (see `GestureAction`).
        Gesture::Rotate { .. } | Gesture::SmartZoom | Gesture::TwoFingerDoubleTap | Gesture::TwoFingerSwipe { .. } => {
            None
        }
    }
}

/// The whole notches a pinch `gesture` is due as Ctrl+wheel steps, summed in `pinch`; `None` when
/// it is no pinch or no whole notch is due yet. Positive is wheel up.
#[cfg(any(free_unix, windows, test))]
pub(crate) fn pinch_notches(pinch: &mut Notches, gesture: Gesture) -> Option<i32> {
    let (_, n) = pinch.feed(0, pinch_wheel(gesture)?, ScrollUnit::Notch120);
    (n != 0).then_some(n)
}

/// The key events that type `chord` on top of what is already held: presses in order, skipping
/// keys the remote user holds (so their hold is not broken), then releases in reverse.
pub(crate) fn chord_events(chord: &[u32], held: impl Fn(u32) -> bool) -> Vec<(u32, bool)> {
    let ours: Vec<u32> = chord.iter().copied().filter(|c| !held(*c)).collect();
    ours.iter()
        .map(|c| (*c, true))
        .chain(ours.iter().rev().map(|c| (*c, false)))
        .collect()
}

/// Gives an injector the two methods every backend shares, over its `keys` and `buttons`
/// ([`Pressed`]) fields and its tracked `key` and `button` senders: `chord` and `release_all`.
/// `drop` also makes dropping it release everything; `pre = name` names a method of the injector
/// that `release_all` calls first (the Mac ends an open gesture there), and `post = name` one it calls
/// last: a hook that may wait goes there, so nothing stays held meanwhile.
macro_rules! tracked_injector {
    ($ty:ty, drop $(, $($rest:tt)*)?) => {
        $crate::input::tracked_injector!($ty $(, $($rest)*)?);

        impl Drop for $ty {
            /// Nothing stays held down once the injector goes away.
            fn drop(&mut self) {
                self.release_all();
            }
        }
    };
    ($ty:ty $(, pre = $pre:ident)? $(, post = $post:ident)?) => {
        impl $ty {
            /// Types `chord` (a shortcut such as Ctrl+Up) through the tracked key path, so
            /// `release_all` covers it: presses in order, releases in reverse, and a key the remote
            /// user already holds is left alone.
            pub fn chord(&mut self, chord: &[u32]) {
                for (code, pressed) in $crate::input::chord_events(chord, |c| self.keys.contains(&c)) {
                    self.key(code, pressed);
                }
            }

            /// Releases every key (newest first) and button this injector holds down: call when
            /// focus leaves this computer or the peer driving it disconnects.
            pub fn release_all(&mut self) {
                $(self.$pre();)?
                for code in self.keys.snapshot().into_iter().rev() {
                    self.key(code, false);
                }
                for button in self.buttons.snapshot() {
                    self.button(button, false);
                }
                $(self.$post();)?
            }
        }
    };
}
pub(crate) use tracked_injector;

/// Runs `body` on injector `s` with Ctrl held, as pinch zoom needs; Ctrl is pressed and released
/// around it only when `ctrl_held` (the remote user already holds it) is false.
pub fn with_ctrl<S>(s: &mut S, ctrl_held: bool, key: fn(&mut S, u32, bool) -> bool, body: impl FnOnce(&mut S)) {
    if !ctrl_held {
        key(s, CTRL_KEY, true);
    }
    body(s);
    if !ctrl_held {
        key(s, CTRL_KEY, false);
    }
}

/// Control+Option/Alt+Command/Win+Escape, left or right modifiers. Detected in the
/// capture layer itself so a hung engine or dead peer can never lock the user out.
#[derive(Debug, Default)]
pub(crate) struct EscapeChord {
    /// Overdesk codes of every key currently held down, as seen by this detector.
    held: Pressed<u32>,
    /// When the last edge arrived: a long silence means the machine slept or the session
    /// switched, and the releases that went unseen would leave `held` stale.
    last: Option<Instant>,
}

/// Silence after which [`EscapeChord`] forgets the keys it thinks are held.
const CHORD_STALE_AFTER: Duration = Duration::from_secs(300);

impl EscapeChord {
    /// Feeds one key edge; returns `true` on the press that completes the chord.
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        self.key_at(code, pressed, Instant::now())
    }

    /// [`EscapeChord::key`] with the time of the edge given.
    fn key_at(&mut self, code: u32, pressed: bool, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) > CHORD_STALE_AFTER)
        {
            self.held.clear();
        }
        self.last = Some(now);
        /// HID keyboard-page usage of the Escape key.
        const ESC: u32 = 0x29;
        if !pressed {
            self.held.set(code, false);
            return false;
        }
        // `set` says a key was already held, so auto-repeat of Escape never fires the chord twice.
        let fresh = !self.held.set(code, true);
        // HID usages: 0xE0/0xE4 Control, 0xE2/0xE6 Option/Alt, 0xE3/0xE7 Command/Win,
        // left and right respectively; either side satisfies each modifier.
        let either = |l: u32, r: u32| self.held.contains(&l) || self.held.contains(&r);
        fresh && code == ESC && either(CTRL_KEY, 0xE4) && either(0xE2, 0xE6) && either(0xE3, 0xE7)
    }
}

/// What an injector has pressed and not yet released, in press order, so it can release
/// everything on exit and know the modifiers still held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pressed<T>(
    /// The held items, oldest first, each at most once.
    Vec<T>,
);

impl<T> Default for Pressed<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Copy + PartialEq> Pressed<T> {
    /// Records a press or release of `item`; returns whether it was already held before
    /// (so a press that returns `true` is an auto-repeat).
    pub fn set(&mut self, item: T, down: bool) -> bool {
        let held = self.0.contains(&item);
        if down && !held {
            self.0.push(item);
        } else if !down {
            self.0.retain(|i| *i != item);
        }
        held
    }

    /// Forgets everything held.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether `item` is held.
    pub fn contains(&self, item: &T) -> bool {
        self.0.contains(item)
    }

    /// The held items, oldest first.
    pub fn as_slice(&self) -> &[T] {
        &self.0
    }

    /// A copy of the held items, oldest first: the order to release them in (reversed for
    /// keys) while the live set shrinks as each release is recorded.
    pub fn snapshot(&self) -> Vec<T> {
        self.0.clone()
    }
}

/// Something that can be held down locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Held {
    /// A keyboard key, identified by its Overdesk code.
    Key(u32),
    /// A mouse button.
    Button(Button),
}

/// Decides whether a captured press/release also reaches local apps. Releases of
/// anything pressed while local input was live always pass, so turning swallowing on
/// mid-press can never leave a key or drag stuck on this Mac.
#[derive(Debug, Default)]
pub struct LocalDowns(
    /// Keys and buttons whose press was delivered to local apps and whose release has
    /// not been seen yet.
    Pressed<Held>,
    /// The key whose press ended in the escape chord: it and its release never reach local apps.
    Option<Held>,
);

impl LocalDowns {
    /// Marks `held`, a press that just completed the escape chord, as swallowed: the press and
    /// its release must not reach local apps (the chord's Esc would otherwise close a dialog).
    pub fn swallow_until_release(&mut self, held: Held) {
        self.1 = Some(held);
    }

    /// Forgets the key marked by [`LocalDowns::swallow_until_release`]: its release may have come
    /// while capture was off, and the next ordinary press of it would be eaten.
    #[cfg(any(target_os = "macos", windows, test))]
    pub(crate) fn forget_swallowed(&mut self) {
        self.1 = None;
    }

    /// Records `held` as already delivered locally: a key down before the hook started, so its
    /// release passes even while swallowing instead of leaving it stuck down.
    pub fn seed(&mut self, held: Held) {
        self.0.set(held, true);
    }

    /// Records one press (`down`) or release edge and returns whether the event should
    /// reach local apps. `swallowing` is `true` while focus is on another peer.
    ///
    /// Presses pass only while not swallowing, and are remembered when they do. A
    /// release passes if its press was delivered locally, or if nothing is being
    /// swallowed, so local apps always see balanced press/release pairs.
    pub fn deliver_locally(&mut self, held: Held, down: bool, swallowing: bool) -> bool {
        if self.1 == Some(held) {
            // Its repeats and its release stay away from local apps too, as its press did.
            if !down {
                self.1 = None;
            }
            return false;
        }
        if down {
            if !swallowing {
                self.0.set(held, true);
            }
            !swallowing
        } else {
            self.0.set(held, false) || !swallowing
        }
    }
}

#[cfg(test)]
mod tests;
