// SPDX-License-Identifier: AGPL-3.0-only
//! Platform-neutral captured input, shared by every OS adapter and the engine.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

pub use overdesk_proto::Rect;
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};

/// One wheel notch (1/120 units: `WHEEL_DELTA`, an X11 wheel click) per this many pixels of
/// Mac trackpad or Magic Mouse scrolling. Apps scroll about 3 lines (~60 px) per notch.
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
/// Magic Mouse motion is not rounded away.
#[derive(Debug, Default)]
pub(crate) struct Subpixel {
    // Fixed point in 1/1024 px: float remainders drift (0.2 - 1.2 != -1.0).
    /// Horizontal remainder not yet emitted, in 1/1024 px; always `-1024 < rx < 1024`.
    rx: i64,
    /// Vertical remainder not yet emitted, in 1/1024 px; always `-1024 < ry < 1024`.
    ry: i64,
}

impl Subpixel {
    /// Adds one event's fractional delta (points) and returns the whole points that are
    /// now due, keeping the fractional rest for the next call.
    pub fn feed(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        /// One whole point in the fixed-point scale.
        const ONE: i64 = 1024;
        self.rx += (dx * ONE as f64).round() as i64;
        self.ry += (dy * ONE as f64).round() as i64;
        // Integer division and `%` both truncate towards zero, so the remainder keeps
        // the sign of the motion and negative moves round the same way as positive ones.
        let (ix, iy) = (self.rx / ONE, self.ry / ONE);
        self.rx %= ONE;
        self.ry %= ONE;
        (ix as i32, iy as i32)
    }
}

/// The bounding box of `rects`, or `None` when there are none. This is a device's
/// "screen" on the Desk: capture reports positions relative to its origin and injection
/// adds the origin back, so OS origins may be negative. The monitors need not fill it;
/// the engine gets their rectangles from [`box_relative`] for the holes.
pub(crate) fn bounding_box(rects: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    rects.into_iter().fold(None, |acc, rect| {
        let Some(acc) = acc else {
            return Some(rect);
        };
        let (nx, ny) = (acc.x.min(rect.x), acc.y.min(rect.y));
        let (nr, nb) = (acc.right().max(rect.right()), acc.bottom().max(rect.bottom()));
        Some(Rect {
            x: nx,
            y: ny,
            w: (nr - i64::from(nx)) as u32,
            h: (nb - i64::from(ny)) as u32,
        })
    })
}

/// `rects` relative to their own [`bounding_box`] origin, the form the engine takes.
pub(crate) fn box_relative(rects: &[Rect]) -> Vec<Rect> {
    let (ox, oy) = bounding_box(rects.iter().copied()).map_or((0, 0), |b| (b.x, b.y));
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
pub(crate) fn to_local(global: i32, origin: i32) -> i32 {
    global.saturating_sub(origin)
}

/// Smallest margin of [`edge_slack`], in pixels.
const MIN_MARGIN: i32 = 8;

/// Largest [`MoveFilter`] margin. One huge jump (a warp, a remote-desktop client) must not
/// make the filter forward every move for the rest of the session; a clamped OS cursor lands on
/// the edge itself, so a bigger margin buys nothing.
const MAX_MARGIN: i32 = 128;

/// Whether a plain local move that left the cursor at `(x, y)` (box-relative, like `monitors`)
/// can matter to the engine while no peer is driven: when it is within `margin` pixels of an edge
/// of every monitor, or outside them, [`edge_slack`] is negative. Only a push off an edge can hand
/// the cursor to a peer; it is decided by where the move ended, so a flick across an edge in one
/// event still counts. A seam between two monitors counts as an edge (more than needed, always
/// safe). No monitors: everything matters.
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

/// How often one mid-screen move is still forwarded, so the engine sees local mouse use.
const MID_SCREEN_EVERY_MS: u64 = 250;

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
        self.idle.store(idle, Ordering::Release);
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
        let step = dx.unsigned_abs().max(dy.unsigned_abs()).min(MAX_MARGIN as u32) as i32;
        self.seen.fetch_max(step, Ordering::Relaxed);
        let left = self.slack.load(Ordering::Relaxed) - i64::from(step);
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
    /// engine never dead-reckons the local cursor.
    Moved {
        /// Horizontal motion since the previous event, in device units (pixels or
        /// points), positive to the right. Taken from the hardware delta, not from the
        /// difference between cursor positions, so it keeps flowing at screen edges.
        dx: i32,
        /// Vertical motion since the previous event, in device units, positive downwards.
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

/// Which edges of the desk (left, right, top, bottom) have a neighbouring screen; `None` when not
/// known, which a backend treats as all of them.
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

    /// A sink feeding a standard channel, and the receiver of what it is given.
    pub fn channel() -> (Self, Receiver<Captured>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self::new(move |c| tx.send(c).map_err(|e| e.0)), rx)
    }

    /// Delivers one event.
    ///
    /// # Errors
    ///
    /// Returns the event if the consumer is gone.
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

    /// Sends `c`; if nobody listens any more (engine gone) clears `swallow`, so local input is
    /// never kept from the user. Returns whether it cleared a flag that was set.
    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn send_or_unswallow(&self, swallow: &AtomicBool, c: Captured) -> bool {
        self.send(c).is_err() && swallow.swap(false, Ordering::Relaxed)
    }
}

/// The consumer-page twin of a keyboard-page media key a Mac sends (mute, volume up, volume down),
/// which PC keymaps hold on the consumer page. For injection only: capture reports the consumer page.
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
#[cfg(any(free_unix, test))]
pub(crate) fn pinch_notches(pinch: &mut Notches, gesture: Gesture) -> Option<i32> {
    let (_, n) = pinch.feed(0, pinch_wheel(gesture)?, ScrollUnit::Notch120);
    (n != 0).then_some(n)
}

/// Which kind of computer acts on a Mac's gestures: each has its own shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    /// Windows.
    Windows,
    /// macOS (another Mac driven by this one's mouse): no picker, the gestures map to its own system shortcuts.
    Mac,
    /// GNOME Shell on Linux or BSD.
    Gnome,
    /// KDE Plasma (KWin) on Linux or BSD.
    Kde,
    /// Any other desktop: only the shortcuts every desktop shares.
    Other,
}

impl Desktop {
    /// The Linux/BSD desktop named by `XDG_CURRENT_DESKTOP` (a colon-separated list such as
    /// `ubuntu:GNOME`).
    pub fn from_desktop(xdg_current_desktop: &str) -> Self {
        let has = |name: &str| xdg_current_desktop.split(':').any(|d| d.eq_ignore_ascii_case(name));
        if has("GNOME") {
            Self::Gnome
        } else if has("KDE") {
            Self::Kde
        } else {
            Self::Other
        }
    }

    /// The actions its picker lists, grouped and in order; each has a chord here.
    pub fn actions(self) -> Vec<GestureAction> {
        GestureAction::ALL
            .into_iter()
            .filter(|a| a.chord(self).is_some())
            .collect()
    }
}

/// What a computer does when a Mac reports a gesture; the user picks one per gesture. One list
/// for every receiver: [`GestureAction::chord`] says which exist where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureAction {
    /// Nothing.
    Nothing,
    /// The window overview: Task View, Mission Control, GNOME Activities, KDE Overview.
    Overview,
    /// Switch apps (Alt+Tab).
    SwitchApps,
    /// The previous virtual desktop, workspace or Space.
    PreviousDesktop,
    /// The next virtual desktop, workspace or Space.
    NextDesktop,
    /// Show the desktop (Windows, KDE).
    ShowDesktop,
    /// The Start menu (Windows).
    StartMenu,
    /// Quick settings (Windows).
    QuickSettings,
    /// The notification centre (Windows).
    Notifications,
    /// GNOME's Show Apps view.
    ShowApps,
    /// KDE's Present Windows.
    PresentWindows,
    /// Mac's App Exposé.
    AppExpose,
    /// Back in a browser or file manager.
    Back,
    /// Forward in a browser or file manager.
    Forward,
    /// Close the browser tab.
    CloseTab,
    /// Snap the window to the left half (Windows).
    SnapLeft,
    /// Snap the window to the right half (Windows).
    SnapRight,
    /// Maximize the window (Windows).
    Maximize,
    /// Minimize the window (Windows).
    Minimize,
}

/// Overdesk code (HID usage) of Control.
const K_CTRL: u32 = CTRL_KEY;
/// Left Alt (Option).
const K_ALT: u32 = 0xE2;
/// Left Windows / Super / Meta / Command key.
const K_GUI: u32 = 0xE3;
/// `A`.
const K_A: u32 = 0x04;
/// `D`.
const K_D: u32 = 0x07;
/// `N`.
const K_N: u32 = 0x11;
/// `W`.
const K_W: u32 = 0x1A;
/// Tab.
const K_TAB: u32 = 0x2B;
/// `[`.
const K_LBRACKET: u32 = 0x2F;
/// `]`.
const K_RBRACKET: u32 = 0x30;
/// F9.
const K_F9: u32 = 0x42;
/// Page Up.
const K_PGUP: u32 = 0x4B;
/// Page Down.
const K_PGDN: u32 = 0x4E;
/// Right arrow.
const K_RIGHT: u32 = 0x4F;
/// Left arrow.
const K_LEFT: u32 = 0x50;
/// Down arrow.
const K_DOWN: u32 = 0x51;
/// Up arrow.
const K_UP: u32 = 0x52;

impl GestureAction {
    /// Every action, grouped as a picker lists them: overview and apps, desktops, browser, window.
    pub const ALL: [Self; 19] = [
        Self::Overview,
        Self::SwitchApps,
        Self::ShowDesktop,
        Self::StartMenu,
        Self::QuickSettings,
        Self::Notifications,
        Self::ShowApps,
        Self::PresentWindows,
        Self::AppExpose,
        Self::PreviousDesktop,
        Self::NextDesktop,
        Self::Back,
        Self::Forward,
        Self::CloseTab,
        Self::SnapLeft,
        Self::SnapRight,
        Self::Maximize,
        Self::Minimize,
        Self::Nothing,
    ];

    /// The word saved in the settings file.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Overview => "overview",
            Self::SwitchApps => "switch-apps",
            Self::PreviousDesktop => "previous-desktop",
            Self::NextDesktop => "next-desktop",
            Self::ShowDesktop => "show-desktop",
            Self::StartMenu => "start-menu",
            Self::QuickSettings => "quick-settings",
            Self::Notifications => "notifications",
            Self::ShowApps => "show-apps",
            Self::PresentWindows => "present-windows",
            Self::AppExpose => "app-expose",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::CloseTab => "close-tab",
            Self::SnapLeft => "snap-left",
            Self::SnapRight => "snap-right",
            Self::Maximize => "maximize",
            Self::Minimize => "minimize",
        }
    }

    /// The action saved as `id`; `None` for a word this version does not know.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// What a picker shows on `r`, with the shortcut it types.
    pub const fn label(self, r: Desktop) -> &'static str {
        use Desktop::{Gnome, Kde, Mac, Windows};
        match (self, r) {
            (Self::Nothing, _) => "Do nothing",
            (Self::Overview, Windows) => "Task View (Win+Tab)",
            (Self::Overview, Mac) => "Mission Control (Ctrl+Up)",
            (Self::Overview, Gnome) => "Activities overview (Super)",
            (Self::Overview, Kde) => "Overview (Meta+W)",
            (Self::Overview, _) => "Overview",
            (Self::SwitchApps, _) => "Switch apps (Alt+Tab)",
            (Self::PreviousDesktop, Windows) => "Previous desktop (Ctrl+Win+Left)",
            (Self::NextDesktop, Windows) => "Next desktop (Ctrl+Win+Right)",
            (Self::PreviousDesktop, Mac) => "Previous Space (Ctrl+Left)",
            (Self::NextDesktop, Mac) => "Next Space (Ctrl+Right)",
            (Self::PreviousDesktop, Gnome) => "Previous workspace (Super+Page Up)",
            (Self::NextDesktop, Gnome) => "Next workspace (Super+Page Down)",
            (Self::PreviousDesktop, _) => "Previous desktop (Ctrl+Meta+Left)",
            (Self::NextDesktop, _) => "Next desktop (Ctrl+Meta+Right)",
            (Self::ShowDesktop, Windows) => "Show desktop (Win+D)",
            (Self::ShowDesktop, _) => "Show desktop (Meta+D)",
            (Self::StartMenu, _) => "Start menu (Win)",
            (Self::QuickSettings, _) => "Quick settings (Win+A)",
            (Self::Notifications, _) => "Notifications (Win+N)",
            (Self::ShowApps, _) => "Show apps (Super+A)",
            (Self::PresentWindows, _) => "Present windows (Ctrl+F9)",
            (Self::AppExpose, _) => "App Expos\u{e9} (Ctrl+Down)",
            (Self::Back, Mac) => "Back (Cmd+[)",
            (Self::Forward, Mac) => "Forward (Cmd+])",
            (Self::Back, _) => "Back (Alt+Left)",
            (Self::Forward, _) => "Forward (Alt+Right)",
            (Self::CloseTab, Mac) => "Close tab (Cmd+W)",
            (Self::CloseTab, _) => "Close tab (Ctrl+W)",
            (Self::SnapLeft, _) => "Snap window left (Win+Left)",
            (Self::SnapRight, _) => "Snap window right (Win+Right)",
            (Self::Maximize, _) => "Maximize window (Win+Up)",
            (Self::Minimize, _) => "Minimize window (Win+Down)",
        }
    }

    /// The keys that perform it on `r`, modifiers first; `None` if `r` has no such shortcut.
    /// Defaults checked: GNOME `gsettings-desktop-schemas` (`switch-to-workspace-left/right` =
    /// `<Super>Page_Up/Down`, `switch-applications` = `<Alt>Tab`, `toggle-application-view` =
    /// `<Super>a`, the overview is the bare Super key) and KDE `kwin` (`overvieweffect.cpp`
    /// Meta+W, `windowvieweffect.cpp` Ctrl+F9, `virtualdesktops.cpp` Ctrl+Meta+Left/Right,
    /// `useractions.cpp` Meta+D); Windows and macOS are the documented system shortcuts.
    pub const fn chord(self, r: Desktop) -> Option<&'static [u32]> {
        use Desktop::{Gnome, Kde, Mac, Windows};
        let c: &'static [u32] = match (self, r) {
            (Self::Nothing, _) => &[],
            (Self::Overview, Windows) => &[K_GUI, K_TAB],
            (Self::Overview, Mac) => &[K_CTRL, K_UP],
            (Self::Overview, Gnome) => &[K_GUI],
            (Self::Overview, Kde) => &[K_GUI, K_W],
            (Self::SwitchApps, Mac) => return None,
            (Self::SwitchApps, _) => &[K_ALT, K_TAB],
            (Self::PreviousDesktop, Windows) => &[K_CTRL, K_GUI, K_LEFT],
            (Self::NextDesktop, Windows) => &[K_CTRL, K_GUI, K_RIGHT],
            (Self::PreviousDesktop, Mac) => &[K_CTRL, K_LEFT],
            (Self::NextDesktop, Mac) => &[K_CTRL, K_RIGHT],
            (Self::PreviousDesktop, Gnome) => &[K_GUI, K_PGUP],
            (Self::NextDesktop, Gnome) => &[K_GUI, K_PGDN],
            (Self::PreviousDesktop, Kde) => &[K_CTRL, K_GUI, K_LEFT],
            (Self::NextDesktop, Kde) => &[K_CTRL, K_GUI, K_RIGHT],
            (Self::ShowDesktop, Windows | Kde) => &[K_GUI, K_D],
            (Self::StartMenu, Windows) => &[K_GUI],
            (Self::QuickSettings, Windows) => &[K_GUI, K_A],
            (Self::Notifications, Windows) => &[K_GUI, K_N],
            (Self::ShowApps, Gnome) => &[K_GUI, K_A],
            (Self::PresentWindows, Kde) => &[K_CTRL, K_F9],
            (Self::AppExpose, Mac) => &[K_CTRL, K_DOWN],
            (Self::Back, Mac) => &[K_GUI, K_LBRACKET],
            (Self::Forward, Mac) => &[K_GUI, K_RBRACKET],
            (Self::Back, _) => &[K_ALT, K_LEFT],
            (Self::Forward, _) => &[K_ALT, K_RIGHT],
            (Self::CloseTab, Mac) => &[K_GUI, K_W],
            (Self::CloseTab, _) => &[K_CTRL, K_W],
            (Self::SnapLeft, Windows) => &[K_GUI, K_LEFT],
            (Self::SnapRight, Windows) => &[K_GUI, K_RIGHT],
            (Self::Maximize, Windows) => &[K_GUI, K_UP],
            (Self::Minimize, Windows) => &[K_GUI, K_DOWN],
            _ => return None,
        };
        Some(c)
    }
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
/// that `release_all` calls first (the Mac ends an open gesture there).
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
    ($ty:ty $(, pre = $pre:ident)?) => {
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
);

impl LocalDowns {
    /// Records one press (`down`) or release edge and returns whether the event should
    /// reach local apps. `swallowing` is `true` while focus is on another peer.
    ///
    /// Presses pass only while not swallowing, and are remembered when they do. A
    /// release passes if its press was delivered locally, or if nothing is being
    /// swallowed, so local apps always see balanced press/release pairs.
    pub fn deliver_locally(&mut self, held: Held, down: bool, swallowing: bool) -> bool {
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
mod tests {
    use super::*;

    use Desktop::{Gnome, Kde, Mac, Other, Windows};

    #[test]
    fn a_peers_scroll_delta_is_limited_to_64_notches() {
        assert_eq!(cap_scroll(i32::MAX, i32::MIN, ScrollUnit::Notch120), (7680, -7680));
        assert_eq!(cap_scroll(i32::MAX, i32::MIN, ScrollUnit::Pixel), (3840, -3840));
        assert_eq!(cap_scroll(-120, 17, ScrollUnit::Notch120), (-120, 17));
        assert_eq!(cap_scroll(-3, 3840, ScrollUnit::Pixel), (-3, 3840));
        assert_eq!(pinch_wheel(Gesture::Magnify { milli: i32::MAX }), Some(7680));
    }

    #[test]
    fn absolute_reports_scale_to_the_screen_and_only_differences_move() {
        assert_eq!(scale_abs(0, 0, 1920), 0);
        assert_eq!(scale_abs(65535, 0, 1920), 1920);
        assert_eq!(scale_abs(32768, -1000, 2000), 0);
        assert_eq!(scale_abs(-5, 10, 100), 10, "out of range is clamped");
        assert_eq!(scale_abs(70000, 0, 100), 100);
        let mut last = None;
        assert_eq!(
            abs_delta(&mut last, (100, 50)),
            (0, 0),
            "the first report only says where"
        );
        assert_eq!(abs_delta(&mut last, (130, 40)), (30, -10));
        assert_eq!(abs_delta(&mut last, (130, 40)), (0, 0));
        assert_eq!(
            abs_delta_unless_own(&mut last, (500, 400), true),
            (0, 0),
            "the app's own warp"
        );
        assert_eq!(
            abs_delta_unless_own(&mut last, (510, 400), false),
            (10, 0),
            "re-based on it"
        );
    }

    #[test]
    fn a_chord_presses_in_order_and_releases_in_reverse() {
        let chord = |a: GestureAction, r| a.chord(r).unwrap();
        let ev = chord_events(chord(GestureAction::PreviousDesktop, Windows), |_| false);
        assert_eq!(
            ev,
            [
                (0xE0, true),
                (0xE3, true),
                (0x50, true),
                (0x50, false),
                (0xE3, false),
                (0xE0, false)
            ]
        );
        assert_eq!(
            chord_events(chord(GestureAction::Overview, Windows), |_| false).len(),
            4
        );
        // A modifier the remote user already holds is neither pressed nor released.
        let ev = chord_events(chord(GestureAction::PreviousDesktop, Windows), |c| c == 0xE0);
        assert_eq!(ev, [(0xE3, true), (0x50, true), (0x50, false), (0xE3, false)]);
        assert!(chord_events(chord(GestureAction::Nothing, Other), |_| false).is_empty());
    }

    /// A stand-in injector that logs every key and button edge.
    #[derive(Default)]
    struct Fake {
        keys: Pressed<u32>,
        buttons: Pressed<Button>,
        log: Vec<String>,
    }

    impl Fake {
        fn key(&mut self, code: u32, down: bool) -> bool {
            self.keys.set(code, down);
            self.log.push(format!("k{code}{}", if down { "+" } else { "-" }));
            true
        }
        fn button(&mut self, b: Button, down: bool) {
            self.buttons.set(b, down);
            self.log.push(format!("{b:?}{}", if down { "+" } else { "-" }));
        }
    }

    tracked_injector!(Fake);

    #[test]
    fn release_all_frees_keys_newest_first_then_buttons() {
        let mut f = Fake::default();
        f.key(1, true);
        f.key(2, true);
        f.button(Button::Left, true);
        f.log.clear();
        f.release_all();
        assert_eq!(f.log, ["k2-", "k1-", "Left-"]);
        assert!(f.keys.as_slice().is_empty() && f.buttons.as_slice().is_empty());
    }

    #[test]
    fn with_ctrl_leaves_a_held_ctrl_alone() {
        let mut f = Fake::default();
        with_ctrl(&mut f, false, Fake::key, |s| s.log.push("body".into()));
        assert_eq!(f.log, [format!("k{CTRL_KEY}+"), "body".into(), format!("k{CTRL_KEY}-")]);
        f.log.clear();
        with_ctrl(&mut f, true, Fake::key, |s| s.log.push("body".into()));
        assert_eq!(f.log, ["body"]);
    }

    #[test]
    fn type_chord_skips_keys_already_held() {
        let mut f = Fake::default();
        f.key(7, true);
        f.log.clear();
        f.chord(&[7, 8]);
        assert_eq!(f.log, ["k8+", "k8-"]);
    }

    #[test]
    fn each_receiver_lists_only_shortcuts_it_has() {
        let has = |r: Desktop, a| r.actions().contains(&a);
        assert!(has(Windows, GestureAction::Minimize) && !has(Gnome, GestureAction::Minimize));
        assert!(has(Gnome, GestureAction::ShowApps) && !has(Kde, GestureAction::ShowApps));
        assert!(has(Kde, GestureAction::PresentWindows) && has(Kde, GestureAction::ShowDesktop));
        assert!(!has(Gnome, GestureAction::ShowDesktop));
        // Any other desktop: only what every desktop shares.
        assert_eq!(
            Other.actions(),
            [
                GestureAction::SwitchApps,
                GestureAction::Back,
                GestureAction::Forward,
                GestureAction::CloseTab,
                GestureAction::Nothing
            ]
        );
        assert_eq!(GestureAction::Overview.chord(Gnome), Some(&[0xE3][..]), "bare Super");
        assert_eq!(GestureAction::NextDesktop.chord(Gnome), Some(&[0xE3, 0x4E][..]));
        assert_eq!(GestureAction::NextDesktop.chord(Kde), Some(&[0xE0, 0xE3, 0x4F][..]));
        assert_eq!(GestureAction::Overview.chord(Mac), Some(&[0xE0, 0x52][..]));
        assert_eq!(GestureAction::Back.chord(Mac), Some(&[0xE3, 0x2F][..]));
    }

    #[test]
    fn the_desktop_is_read_from_xdg_current_desktop() {
        assert_eq!(Desktop::from_desktop("ubuntu:GNOME"), Gnome);
        assert_eq!(Desktop::from_desktop("KDE"), Kde);
        assert_eq!(Desktop::from_desktop("gnome"), Gnome);
        assert_eq!(Desktop::from_desktop("XFCE"), Other);
        assert_eq!(Desktop::from_desktop(""), Other);
        assert_eq!(Desktop::from_desktop("X-GNOMEISH"), Other);
    }

    #[test]
    fn every_action_has_a_unique_id_a_label_and_ends_in_a_non_modifier() {
        let ids: std::collections::BTreeSet<_> = GestureAction::ALL.iter().map(|a| a.id()).collect();
        assert_eq!(ids.len(), GestureAction::ALL.len());
        for a in GestureAction::ALL {
            assert_eq!(GestureAction::from_id(a.id()), Some(a));
            for r in [Windows, Mac, Gnome, Kde, Other] {
                assert!(!a.label(r).is_empty());
                // Bare Windows key / Super: the Start menu and the GNOME overview are modifier-only.
                let bare = matches!((a, r), (GestureAction::StartMenu | GestureAction::Overview, _))
                    && a.chord(r).is_some_and(|c| c == [0xE3]);
                if let Some(last) = a.chord(r).and_then(|c| c.last()).filter(|_| !bare) {
                    assert!(!(0xE0..=0xE7).contains(last), "{a:?} on {r:?} must end on a real key");
                }
            }
        }
        assert_eq!(GestureAction::from_id("launch-missiles"), None);
        assert_eq!(GestureAction::StartMenu.chord(Windows), Some(&[0xE3][..]));
        assert_eq!(GestureAction::SnapRight.chord(Windows), Some(&[0xE3, 0x4F][..]));
        assert_eq!(GestureAction::CloseTab.chord(Windows), Some(&[0xE0, 0x1A][..]));
        assert_eq!(GestureAction::Maximize.chord(Gnome), None);
    }

    const L_CTRL: u32 = 0xE0;
    const L_ALT: u32 = 0xE2;
    const L_GUI: u32 = 0xE3;
    const R_GUI: u32 = 0xE7;
    const ESC: u32 = 0x29;

    fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Whether a plain local move ending at `(x, y)` can matter to the engine: false only when the
    /// point is at least `margin` pixels inside some monitor on every side (no monitors: it matters).
    fn move_matters(monitors: &[Rect], margin: i32, x: i32, y: i32) -> bool {
        edge_slack(monitors, margin, x, y) < 0
    }

    #[test]
    fn a_move_deep_inside_a_monitor_does_not_matter_but_edges_and_beyond_do() {
        let one = [rect(0, 0, 1000, 800)];
        assert!(!move_matters(&one, 8, 500, 400));
        assert!(!move_matters(&one, 8, 8, 8), "exactly the margin in is still inside");
        assert!(!move_matters(&one, 8, 991, 791));
        assert!(move_matters(&one, 8, 7, 400), "within the margin of the left edge");
        assert!(move_matters(&one, 8, 500, 792), "within the margin of the bottom edge");
        assert!(move_matters(&one, 8, 999, 400), "on the right edge");
        // A flick from the middle across the edge in one event ends at or past it.
        assert!(move_matters(&one, 8, 1200, 400));
        assert!(move_matters(&one, 8, -300, 400));
        assert!(move_matters(&[], 8, 500, 400), "no monitors: everything matters");
    }

    #[test]
    fn a_seam_between_monitors_and_a_hole_edge_count_as_edges() {
        // Two side by side, and a third lower down that leaves a hole under the first.
        let m = [
            rect(0, 0, 1000, 800),
            rect(1000, 0, 1000, 800),
            rect(1000, 800, 1000, 400),
        ];
        assert!(move_matters(&m, 8, 997, 400), "the seam, left side");
        assert!(move_matters(&m, 8, 1003, 400), "the seam, right side");
        assert!(move_matters(&m, 8, 500, 795), "above the hole");
        assert!(!move_matters(&m, 8, 1500, 1000), "inside the third");
        assert!(move_matters(&m, 8, 500, 1000), "inside the hole itself");
    }

    /// A filter's `wants_at` at time 1 (the first mid-screen move of a test is due).
    fn at(f: &MoveFilter, dx: i32, x: i32, y: i32, swallowing: bool, t: u64) -> bool {
        f.wants_at(dx, 0, x, y, swallowing, t)
    }

    #[test]
    fn the_filter_forwards_everything_until_a_set_is_published_and_while_swallowing() {
        let f = MoveFilter::default();
        assert!(at(&f, 1, 500, 400, false, 1), "nothing published");
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(at(&f, 1, 500, 400, false, 1), "the first mid-screen move is due");
        assert!(!at(&f, 1, 500, 400, false, 2));
        assert!(at(&f, 1, 500, 400, true, 2), "swallowing forwards all");
        assert!(at(&f, 1, 3, 400, false, 2));
        f.set(None);
        assert!(at(&f, 1, 500, 400, false, 2), "withdrawn");
        f.set(Some(&[]));
        assert!(at(&f, 1, 500, 400, false, 2), "an empty set is no set");
    }

    #[test]
    fn one_mid_screen_move_per_interval_is_let_through() {
        let f = MoveFilter::default();
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(at(&f, 1, 500, 400, false, 10));
        assert!(!at(&f, 1, 500, 400, false, 10 + MID_SCREEN_EVERY_MS - 1));
        assert!(at(&f, 1, 500, 400, false, 10 + MID_SCREEN_EVERY_MS));
    }

    #[test]
    fn an_idle_filter_drops_plain_moves_but_never_swallowed_ones() {
        let f = MoveFilter::default();
        f.set_idle(true);
        assert!(f.skips_at(1, 0, false, 5));
        assert!(!f.wants_at(1, 0, 500, 400, false, 5));
        assert!(!f.skips_at(1, 0, true, 5) && f.wants_at(1, 0, 500, 400, true, 5));
        f.set_idle(false);
        assert!(f.wants_at(1, 0, 500, 400, false, 5), "no set: forward everything");
    }

    #[test]
    fn short_moves_are_skipped_without_a_cursor_query_only_while_safe() {
        let f = MoveFilter::default();
        assert!(!f.skips_at(1, 0, false, 5), "no set: query");
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(!f.skips_at(1, 0, false, 5), "nothing known yet: query");
        assert!(at(&f, 1, 500, 400, false, 5), "known mid-screen, forwarded once");
        assert!(
            f.skips_at(1, 0, false, 6),
            "deep inside and a mid-screen move was lately"
        );
        assert!(!f.skips_at(1, 0, true, 6), "swallowing: query");
        assert!(
            !f.skips_at(1, 0, false, 5 + MID_SCREEN_EVERY_MS),
            "another is due: query"
        );
        // Walk toward the left edge with 1 px steps: it must ask again before the margin.
        let f = MoveFilter::default();
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(at(&f, 1, 30, 400, false, 5));
        let skipped = (0..40).take_while(|_| f.skips_at(1, 0, false, 6)).count();
        assert!(
            skipped < 22,
            "30 px in, margin 8: at most 22 px of travel unseen, got {skipped}"
        );
        assert!(skipped > 0);
    }

    #[test]
    fn the_margin_grows_with_the_largest_step_seen_and_is_capped() {
        let f = MoveFilter::default();
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(at(&f, 1, 20, 400, false, 1), "the first mid-screen move is due");
        assert!(!at(&f, 1, 20, 400, false, 2), "20 px in, margin 8");
        assert!(!at(&f, 30, 500, 400, false, 3));
        assert!(at(&f, 1, 20, 400, false, 3), "a 30 px step was seen: margin 30");
        at(&f, 100_000, 500, 400, false, 3);
        assert!(at(&f, 1, 127, 400, false, 3), "capped at 128, not 100000");
        assert!(!at(&f, 1, 129, 400, false, 4));
        f.set(Some(&[rect(0, 0, 1000, 800)]));
        assert!(!at(&f, 1, 20, 400, false, 5), "republishing forgets the steps");
    }

    #[test]
    fn a_pinch_is_due_as_whole_notches_only() {
        let mut pinch = Notches::default();
        assert_eq!(
            pinch_notches(&mut pinch, Gesture::Magnify { milli: 50 }),
            None,
            "half a notch waits"
        );
        assert_eq!(pinch_notches(&mut pinch, Gesture::Magnify { milli: 50 }), Some(1));
        assert_eq!(pinch_notches(&mut pinch, Gesture::Rotate { millideg: 9 }), None);
        assert_eq!(
            pinch_notches(&mut pinch, Gesture::Magnify { milli: i32::MAX }),
            Some(64)
        );
    }

    #[test]
    fn mac_media_keys_have_a_consumer_twin() {
        assert_eq!(consumer_twin(0x80), Some(overdesk_proto::PAGE_CONSUMER | 0xE9));
        assert_eq!(consumer_twin(0x04), None);
    }

    #[test]
    fn unforwarded_releases_always_pass() {
        assert!(passes_unforwarded(true, true));
        assert!(passes_unforwarded(false, false));
        assert!(!passes_unforwarded(false, true));
    }

    #[test]
    fn a_stamped_value_expires() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let ttl = Duration::from_secs(1);
        let mut s = Stamped::new();
        assert_eq!(s.get(t0, ttl), None);
        s.set(5, t0);
        assert_eq!(s.get(t0 + ttl / 2, ttl), Some(5));
        assert_eq!(s.get(t0 + ttl, ttl), None);
    }

    #[test]
    fn mac_pixels_become_smooth_wheel_units() {
        assert_eq!(to_units(-30, ScrollUnit::Pixel), -60, "half a notch down");
        assert_eq!(to_units(PX_PER_NOTCH, ScrollUnit::Pixel), 120, "one notch");
        assert_eq!(to_units(-120, ScrollUnit::Notch120), -120, "notches pass through");
    }

    #[test]
    fn notches_collect_and_a_direction_change_drops_the_rest() {
        let mut n = Notches::default();
        let px = ScrollUnit::Pixel;
        assert_eq!(n.feed(0, -20, px), (0, 0));
        assert_eq!(n.feed(0, -20, px), (0, 0));
        assert_eq!(n.feed(0, -20, px), (0, -1), "60 px is one notch down");
        assert_eq!(n.feed(90, 0, px), (1, 0));
        assert_eq!(n.feed(30, 0, px), (1, 0), "the half notch carried over");
        let mut n = Notches::default();
        let w = ScrollUnit::Notch120;
        assert_eq!(n.feed(0, 150, w), (0, 1)); // 30 left
        assert_eq!(n.feed(0, -40, w), (0, 0)); // direction change drops the 30
        assert_eq!(n.feed(0, -80, w), (0, -1));
        assert_eq!(n.feed(240, 0, w), (2, 0));
    }

    #[test]
    fn subpixel_accumulates_fractions_and_passes_whole_deltas() {
        let mut s = Subpixel::default();
        // Exactly representable fractions, so the expectation is exact.
        assert_eq!(s.feed(0.375, 0.0), (0, 0));
        assert_eq!(s.feed(0.375, 0.0), (0, 0));
        assert_eq!(s.feed(0.375, 0.0), (1, 0));
        assert_eq!(s.feed(-0.625, -0.625), (0, 0));
        assert_eq!(s.feed(-0.625, -0.625), (-1, -1));
        assert_eq!(Subpixel::default().feed(-42.0, 9.0), (-42, 9));
    }

    #[test]
    fn a_channel_sink_delivers_in_order_and_reports_a_gone_consumer() {
        let (sink, rx) = Sink::channel();
        assert!(sink.send(Captured::Escape).is_ok());
        assert!(sink.send(Captured::Key { code: 4, pressed: true }).is_ok());
        assert_eq!(rx.recv().unwrap(), Captured::Escape);
        assert_eq!(rx.recv().unwrap(), Captured::Key { code: 4, pressed: true });
        drop(rx);
        assert_eq!(sink.send(Captured::Escape), Err(Captured::Escape));
    }

    #[test]
    fn chord_fires_once_on_escape_with_all_three_modifiers() {
        let mut c = EscapeChord::default();
        assert!(!c.key(L_CTRL, true));
        assert!(!c.key(L_ALT, true));
        assert!(!c.key(R_GUI, true));
        assert!(c.key(ESC, true));
        assert!(!c.key(ESC, true), "key repeat must not re-fire");
        assert!(!c.key(ESC, false));
        assert!(c.key(ESC, true), "a fresh press fires again");
    }

    #[test]
    fn keys_held_across_a_long_silence_are_forgotten() {
        let (mut c, t0) = (EscapeChord::default(), Instant::now());
        for k in [L_CTRL, L_ALT, R_GUI] {
            c.key_at(k, true, t0);
        }
        let later = t0 + CHORD_STALE_AFTER + Duration::from_secs(1);
        assert!(
            !c.key_at(ESC, true, later),
            "the releases may have been missed in sleep"
        );
        c.key_at(ESC, false, later);
        for k in [L_CTRL, L_ALT, R_GUI] {
            c.key_at(k, true, later);
        }
        assert!(c.key_at(ESC, true, later));
    }

    #[test]
    fn partial_chords_do_nothing() {
        let mut c = EscapeChord::default();
        c.key(L_ALT, true);
        c.key(L_GUI, true);
        assert!(!c.key(ESC, true), "Cmd+Opt+Esc is Force Quit, not ours");
        c.key(L_CTRL, true);
        c.key(L_GUI, false);
        c.key(ESC, false);
        assert!(!c.key(ESC, true), "Command was released");
    }

    #[test]
    fn box_relative_moves_the_origin_to_the_box_corner() {
        assert_eq!(box_relative(&[]), vec![]);
        let two = [rect(-1280, -200, 1280, 1024), rect(0, 0, 1920, 1080)];
        assert_eq!(
            box_relative(&two),
            vec![rect(0, 0, 1280, 1024), rect(1280, 200, 1920, 1080)]
        );
    }

    #[test]
    fn bounding_box_spans_monitors_with_negative_origins() {
        assert_eq!(bounding_box([]), None);
        assert_eq!(bounding_box([rect(0, 0, 1920, 1080)]), Some(rect(0, 0, 1920, 1080)));
        // A second monitor to the left and above the main one.
        let two = [rect(0, 0, 1920, 1080), rect(-1280, -200, 1280, 1024)];
        assert_eq!(bounding_box(two), Some(rect(-1280, -200, 3200, 1280)));
        assert_eq!(to_local(-1280, -1280), 0);
    }

    #[test]
    fn pinch_maps_to_wheel_and_other_gestures_do_not() {
        assert_eq!(pinch_wheel(Gesture::Magnify { milli: 100 }), Some(120));
        assert_eq!(pinch_wheel(Gesture::Magnify { milli: -50 }), Some(-60));
        assert_eq!(pinch_wheel(Gesture::Rotate { millideg: 5000 }), None);
        assert_eq!(pinch_wheel(Gesture::SmartZoom), None);
    }
}
