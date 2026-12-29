// SPDX-License-Identifier: AGPL-3.0-only
//! The real OS adapter. macOS, Windows and Linux expose the same `Capture` / `Injector` API.

use std::path::Path;
#[cfg(feature = "pro-clipboard")]
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use overdesk_core::Rect;
use overdesk_core::engine::Inject;
#[cfg(free_unix)]
use overdesk_platform::input::Neighbours;
use overdesk_platform::input::{Captured, MoveFilter, Sink, Warnings};
#[cfg(free_unix)]
pub use overdesk_platform::linux::ffi::{Capture, Injector, main_display_size, monitors};
#[cfg(target_os = "macos")]
pub use overdesk_platform::mac::ffi::{
    Capture, Injector, main_display_size, monitors, permissions, request_permissions,
};
#[cfg(feature = "pro-typing")]
use overdesk_platform::text::{KeyChar, Typist};
#[cfg(windows)]
pub use overdesk_platform::win::ffi::{Capture, Injector, main_display_size, monitors};
use overdesk_proto::sync::Relock;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{Clipboard, Platform};

/// The OS keyboard-layout lookup behind [`Platform::key_text`].
#[cfg(all(feature = "pro-typing", target_os = "macos"))]
type NativeLayout = overdesk_platform::mac::layout::MacLayout;
/// The OS keyboard-layout lookup behind [`Platform::key_text`].
#[cfg(all(feature = "pro-typing", windows))]
type NativeLayout = overdesk_platform::win::layout::WinLayout;
/// The OS keyboard-layout lookup behind [`Platform::key_text`].
#[cfg(all(feature = "pro-typing", free_unix))]
type NativeLayout = overdesk_platform::linux::layout::X11Layout;

/// The `FEATURE_*` bits this computer announces for gestures: a Mac says which Apple pointing
/// devices it has. Every build announces the gesture bit, but only the Pro edition acts on a
/// Mac's gestures (see `gestures`); the free engine drops them.
pub fn input_features() -> u64 {
    #[cfg(target_os = "macos")]
    return overdesk_platform::mac::ffi::pointing_features() | overdesk_proto::FEATURE_GESTURES;
    #[cfg(not(target_os = "macos"))]
    return overdesk_proto::FEATURE_GESTURES;
}

/// Why [`NativePlatform::start`] failed. The platform's own error is carried as its `Display` text.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The operating system has not allowed this app to see and control the keyboard and mouse.
    #[error("not allowed to see and control the keyboard and mouse")]
    PermissionDenied,
    /// Input capture could not start for another reason.
    #[error("input capture: {0}")]
    Capture(String),
    /// Input injection could not start for another reason.
    #[error("input injection: {0}")]
    Inject(String),
    /// The injector thread could not be spawned, or died before it was ready.
    #[error("injector thread: {0}")]
    Thread(String),
}

/// Whether a platform start error means a missing permission (only macOS asks for any).
#[cfg(target_os = "macos")]
fn denied(e: &overdesk_platform::mac::ffi::MacError) -> bool {
    use overdesk_platform::mac::ffi::MacError;
    matches!(e, MacError::NoListenPermission | MacError::NoPostPermission)
}

/// Whether a platform start error means a missing permission (only macOS asks for any).
#[cfg(not(target_os = "macos"))]
fn denied<E>(_: &E) -> bool {
    false
}

/// What the platform backends report: logged, and the ones the user must know about published on
/// [`notices`].
fn warnings() -> Warnings {
    Warnings::new(|w| {
        if let Some(text) = user_text(&w) {
            NOTICES.send_replace(Some(text));
        }
        overdesk_proto::log::warn(w);
    })
}

/// The sentence a warning shows in the window, for the warnings that explain why input did not move.
fn user_text(w: &overdesk_platform::input::Warning) -> Option<&'static str> {
    use overdesk_platform::input::Warning;
    match w {
        Warning::SecureInputActive => Some(
            "Your keyboard stays on this Mac while a password field or Secure Keyboard Entry is active. Finish or close it, \
             then move to the other computer again.",
        ),
        Warning::GrabRefused => Some("Another app is holding the keyboard or mouse, so they stay on this computer."),
        _ => None,
    }
}

/// The latest platform notice, process-wide: every controller forwards it to its window.
static NOTICES: std::sync::LazyLock<tokio::sync::watch::Sender<Option<&'static str>>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(None).0);

/// Platform notices the user should see (the sentences of `user_text`), as they are raised.
pub fn notices() -> tokio::sync::watch::Receiver<Option<&'static str>> {
    NOTICES.subscribe()
}

/// Captured input goes to whichever session asked for it last.
type Slot = Arc<Mutex<Option<UnboundedSender<Captured>>>>;

/// The [`Platform`] for macOS, Windows and Linux: real input capture and injection.
/// Cloning is cheap; every clone shares the same capture tap and injector thread.
#[derive(Clone)]
pub struct NativePlatform {
    /// The OS capture tap, shared so swallowing can be switched from any clone. Rebuilt from
    /// `sink` when a Wayland portal failure ended it (see [`Capture::is_alive`]).
    capture: Arc<Mutex<Capture>>,
    /// Where captured input goes, kept to build the capture again.
    sink: Sink,
    /// Bookkeeping for building the capture again off the caller's thread.
    rebuild: Arc<Rebuild>,
    /// Sends actions to the injector thread.
    inject: InjectQueue,
    /// The session that currently receives captured input.
    slot: Slot,
    /// Which plain moves the capture thread may skip; see [`Platform::set_move_filter`].
    moves: Arc<MoveFilter>,
    /// Modifier and dead-key state of the character lookup, shared by every clone.
    #[cfg(feature = "pro-typing")]
    typist: Arc<Mutex<Typist<NativeLayout>>>,
    /// The one clipboard handle, built on first use and again after an error: on X11 the text
    /// this computer set is served by the handle, so dropping it would lose the text at once.
    #[cfg(free_unix)]
    board: Arc<Mutex<Option<arboard::Clipboard>>>,
}

/// How many droppable actions ([`droppable`]) may wait for the injector thread; more are dropped.
const INJECT_QUEUE: usize = 1024;

/// How many pressed keys and buttons [`Held`] tracks; a press past it is dropped.
const HELD_MAX: usize = 256;

/// What the queue has let through and not yet seen ended: the keys and buttons pressed, and whether
/// a scroll or a gesture is open. Only an end that matches an entry is queued, so a peer sending
/// releases and ends of nothing cannot grow the backlog, and what is held is always let go.
#[derive(Default)]
struct Held {
    /// Key codes pressed.
    keys: std::collections::HashSet<u32>,
    /// Buttons pressed.
    buttons: std::collections::HashSet<overdesk_proto::Button>,
    /// Which scrolls and gestures have begun and not ended, as the `TOUCH`.. bits. Kept apart: a
    /// pinch and a twist overlap, and a late momentum end must not close a new scroll.
    open: u8,
}

/// A scroll's touch phases are open.
const TOUCH: u8 = 1;
/// A scroll's momentum phases are open.
const MOMENTUM: u8 = 2;
/// A pinch is open.
const MAGNIFY: u8 = 4;
/// A rotation is open.
const ROTATE: u8 = 8;
/// Any other gesture with phases is open.
const OTHER: u8 = 16;

/// Notes `v` pressed in `set`; false when `set` is full and `v` is new.
fn press<T: std::hash::Hash + Eq>(set: &mut std::collections::HashSet<T>, v: T) -> bool {
    set.contains(&v) || (set.len() < HELD_MAX && set.insert(v))
}

impl Held {
    /// Whether `action` is queued, noting what it presses or ends. A release or end of what is not
    /// held is dropped (a no-op on the OS), and so is a press once [`HELD_MAX`] are held. A step
    /// (changed, momentum) of a scroll or gesture that has not begun is dropped as well.
    fn admit(&mut self, action: &Inject) -> bool {
        use overdesk_proto::Phase;
        match action {
            Inject::Key { code, pressed: true } => press(&mut self.keys, *code),
            Inject::Key { code, pressed: false } => self.keys.remove(code),
            Inject::Button { button, pressed: true } => press(&mut self.buttons, *button),
            Inject::Button { button, pressed: false } => self.buttons.remove(button),
            Inject::Scroll { phase, .. } => self.step(
                *phase,
                if matches!(phase, Phase::MomentumBegan | Phase::Momentum | Phase::MomentumEnded) {
                    MOMENTUM
                } else {
                    TOUCH
                },
            ),
            Inject::Gesture { gesture, phase } => self.step(
                *phase,
                match gesture {
                    overdesk_proto::Gesture::Magnify { .. } => MAGNIFY,
                    overdesk_proto::Gesture::Rotate { .. } => ROTATE,
                    _ => OTHER,
                },
            ),
            Inject::ReleaseAll => {
                *self = Self::default();
                true
            }
            _ => true,
        }
    }

    /// Whether a scroll or gesture event of kind `bit` is queued: a begin opens it, an end is
    /// queued only if it was open, and a step only while it is. A step of a begin that was dropped
    /// is dropped too, or its end would find nothing held.
    fn step(&mut self, phase: overdesk_proto::Phase, bit: u8) -> bool {
        use overdesk_proto::Phase;
        match phase {
            Phase::Began | Phase::MayBegin | Phase::MomentumBegan => {
                self.open |= bit;
                true
            }
            Phase::Ended | Phase::Cancelled | Phase::MomentumEnded => {
                let was_open = self.open & bit != 0;
                self.open &= !bit;
                was_open
            }
            Phase::Changed | Phase::Momentum => self.open & bit != 0,
            Phase::None => true,
        }
    }
}

/// The injector thread's queue. Never blocks the caller (the session loop, which must stay free to
/// hand control back). What [`droppable`] names is capped: a peer can send it faster than the OS takes
/// it, and past a thousand waiting actions none is wanted (a takeover's release would wait behind
/// them). A release or end is queued only for what is [`Held`], so it is never dropped when it
/// matters and never grows the backlog when it does not; `ReleaseAll` is never dropped.
#[derive(Clone)]
struct InjectQueue {
    /// The channel to the injector thread.
    tx: Sender<Inject>,
    /// Droppable actions sent and not yet taken by the injector thread.
    moves: Arc<AtomicUsize>,
    /// What has been pressed or begun; locked across the send, so the order matches the channel's.
    held: Arc<Mutex<Held>>,
}

impl InjectQueue {
    /// A queue and its receiving end.
    fn new() -> (Self, Receiver<Inject>) {
        let (tx, rx) = channel();
        (
            Self {
                tx,
                moves: Arc::default(),
                held: Arc::default(),
            },
            rx,
        )
    }
}

/// Whether `action` counts against [`INJECT_QUEUE`] and may be dropped past it: a move, a press,
/// typed text, or a scroll or gesture step or begin. Releases and ends are not counted: [`Held`]
/// bounds them, and a release of a dropped press is a no-op.
fn droppable(action: &Inject) -> bool {
    use overdesk_proto::Phase;
    match action {
        Inject::Move { .. } | Inject::MoveBy { .. } | Inject::Text { .. } => true,
        Inject::Key { pressed, .. } | Inject::Button { pressed, .. } => *pressed,
        Inject::Scroll { phase, .. } | Inject::Gesture { phase, .. } => {
            !matches!(phase, Phase::Ended | Phase::Cancelled | Phase::MomentumEnded)
        }
        _ => false,
    }
}

/// Queues `action` for the injector thread; false when that thread has ended.
fn queue_inject(q: &InjectQueue, action: Inject) -> bool {
    let counted = droppable(&action);
    if counted && q.moves.fetch_add(1, Ordering::AcqRel) >= INJECT_QUEUE {
        q.moves.fetch_sub(1, Ordering::AcqRel);
        return true;
    }
    // A move changes nothing `Held` tracks, so it needs no lock.
    if matches!(action, Inject::Move { .. } | Inject::MoveBy { .. }) {
        return q.tx.send(action).is_ok();
    }
    let mut held = q.held.relock();
    if !held.admit(&action) {
        if counted {
            q.moves.fetch_sub(1, Ordering::AcqRel);
        }
        return true;
    }
    q.tx.send(action).is_ok()
}

/// Empties `batch`, yielding its actions in order except that a run of consecutive
/// `Move`s collapses to the last one (positions are absolute; any other action in
/// between, a `MoveBy` too, keeps the moves on either side apart, so order against clicks is never
/// changed). Every `MoveBy` counts, so none is left out.
fn coalesce_moves(batch: &mut Vec<Inject>) -> impl Iterator<Item = Inject> + '_ {
    let mut next = batch.drain(..).peekable();
    std::iter::from_fn(move || {
        let mut a = next.next()?;
        while matches!(a, Inject::Move { .. }) && matches!(next.peek(), Some(Inject::Move { .. })) {
            a = next.next()?;
        }
        Some(a)
    })
}

/// Least time between two attempts to build a dead injector or capture again.
const REBUILD_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// The gate of reviving something dead (the capture or the injector): one rebuild at a time, and
/// at most one every [`REBUILD_EVERY`], so a refusing portal is not asked in a loop.
#[derive(Default)]
struct Revival {
    /// When a rebuild was last started.
    last: Option<std::time::Instant>,
    /// A rebuild is running.
    building: bool,
}

impl Revival {
    /// Whether a rebuild may start now; if so, [`Revival::finish`] must end it.
    fn due(&mut self) -> bool {
        if self.building || self.last.is_some_and(|t| t.elapsed() < REBUILD_EVERY) {
            return false;
        }
        (self.last, self.building) = (Some(std::time::Instant::now()), true);
        true
    }

    /// The rebuild has ended, built or not.
    fn finish(&mut self) {
        self.building = false;
    }
}

/// State of rebuilding a dead capture on its own thread, shared by every clone.
#[derive(Default)]
struct Rebuild {
    /// The newest swallow state asked for, applied to the capture once built.
    wanted: std::sync::atomic::AtomicBool,
    /// Whether a rebuild may start.
    gate: Mutex<Revival>,
    /// The edges with a neighbour last told to the capture, applied again to a rebuilt one.
    #[cfg(free_unix)]
    neighbours: Mutex<Neighbours>,
}

/// Ends the [`Revival`] when dropped, so a panic while a rebuilt capture is put in place cannot leave it stuck.
struct EndRebuild(Arc<Rebuild>);

impl Drop for EndRebuild {
    fn drop(&mut self) {
        self.0.gate.relock().finish();
    }
}

/// Runs `build` on a thread named `name` (a Wayland portal may wait on a consent dialog), logs a
/// failure or panic as "could not rebuild the `what`", then hands the result (`None` on failure) to
/// `done`, which therefore always runs and can end the [`Revival`]. False if the thread could not start.
fn rebuild_on_thread<T, E: std::fmt::Display>(
    name: &str,
    what: &'static str,
    build: impl FnOnce() -> Result<T, E> + Send + 'static,
    done: impl FnOnce(Option<T>) + Send + 'static,
) -> bool {
    let run = move || {
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build))
            .map_err(|_| overdesk_proto::log::warn(format_args!("the {what} rebuild panicked")))
            .and_then(|r| r.map_err(|e| overdesk_proto::log::warn(format_args!("could not rebuild the {what}: {e}"))));
        done(built.ok());
    };
    std::thread::Builder::new().name(name.into()).spawn(run).is_ok()
}

/// The injector thread: builds the injector, reports it ready on `ready_tx`, then performs `actions`
/// until every sender is gone. `dir` is the store folder, where a Linux injector keeps its state.
#[cfg_attr(not(free_unix), allow(unused_variables))]
fn injector_loop(
    actions: &Receiver<Inject>,
    moves: &AtomicUsize,
    ready_tx: &Sender<Result<(), StartError>>,
    dir: &Path,
) {
    #[cfg(free_unix)]
    let made = Injector::new(dir, warnings());
    #[cfg(not(free_unix))]
    let made = Injector::new();
    let mut injector = match made {
        Ok(i) => {
            let _ = ready_tx.send(Ok(()));
            i
        }
        Err(e) => {
            let _ = ready_tx.send(Err(if denied(&e) {
                StartError::PermissionDenied
            } else {
                StartError::Inject(e.to_string())
            }));
            return;
        }
    };
    let mut batch = Vec::new();
    // The first rebuild waits a full interval; see [`Revival`].
    #[cfg(free_unix)]
    let mut revival = Revival {
        last: Some(std::time::Instant::now()),
        ..Revival::default()
    };
    // A replacement injector being built on a helper thread: the Wayland portal may
    // wait on a consent dialog, and this loop must keep draining its queue meanwhile.
    #[cfg(free_unix)]
    let mut building: Option<std::sync::mpsc::Receiver<Injector>> = None;
    loop {
        // Keys typing lent from the X11 keymap go back once typing pauses, without making input wait.
        #[cfg(free_unix)]
        let next = match injector.spares_back() {
            Some(wait) => match actions.recv_timeout(wait) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                got => got.map_err(drop),
            },
            None => actions.recv().map_err(drop),
        };
        #[cfg(not(free_unix))]
        let next = actions.recv();
        let Ok(first) = next else { break };
        // A Wayland portal failure ended the injector for good: build a new one.
        #[cfg(free_unix)]
        if let Some(rx) = &building {
            match rx.try_recv() {
                Ok(fresh) => {
                    injector = fresh;
                    building = None;
                    revival.finish();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    building = None;
                    revival.finish();
                }
            }
        } else if !injector.is_alive() && revival.due() {
            let (done, rx) = channel();
            let dir = dir.to_owned();
            let spawned = rebuild_on_thread(
                "overdesk-inject-build",
                "input injector",
                move || Injector::new(&dir, warnings()),
                move |fresh| {
                    if let Some(f) = fresh {
                        let _ = done.send(f);
                    }
                },
            );
            building = spawned.then_some(rx);
            if building.is_none() {
                revival.finish();
            }
        }
        // Take everything queued: if the injector fell behind, only the newest
        // of a run of absolute moves matters.
        batch.push(first);
        batch.extend(actions.try_iter());
        moves.fetch_sub(batch.iter().filter(|a| droppable(a)).count(), Ordering::AcqRel);
        for a in coalesce_moves(&mut batch) {
            match a {
                Inject::Move { x, y } => injector.pointer(x as f64, y as f64),
                Inject::MoveBy { dx, dy } => injector.pointer_by(dx.into(), dy.into()),
                Inject::Button { button, pressed } => injector.button(button, pressed),
                Inject::Key { code, pressed } => {
                    injector.key(code, pressed);
                }
                Inject::Scroll { dx, dy, unit, phase } => {
                    injector.scroll(dx, dy, unit, phase);
                }
                Inject::Gesture { gesture, phase } => {
                    // Types the shortcut chosen for the gesture (a Mac's own); a pinch is replayed natively.
                    if let Some(chord) = crate::gestures::chord_for(gesture) {
                        injector.chord(chord);
                        continue;
                    }
                    injector.gesture(gesture, phase);
                }
                Inject::ReleaseAll => injector.release_all(),
                Inject::Text { text } => injector.text(&text),
            }
        }
    }
}

impl NativePlatform {
    /// Builds the capture anew when it ended on its own (a Wayland portal failure, a lost Windows
    /// hook thread, a dead macOS tap), on its own thread (the portal may wait on a dialog) and at most
    /// every [`REBUILD_EVERY`].
    fn revive_capture(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let r = &self.rebuild;
        if self.capture.relock().is_alive() {
            return;
        }
        if !r.gate.relock().due() {
            return;
        }
        let (sink, capture, r) = (self.sink.clone(), self.capture.clone(), r.clone());
        let spawned = rebuild_on_thread("overdesk-capture", "input capture", || Capture::start_with(sink), {
            let r = r.clone();
            move |fresh| {
                let _end = EndRebuild(r.clone());
                if let Some(fresh) = fresh {
                    let old = {
                        let mut c = capture.relock();
                        let old = std::mem::replace(&mut *c, fresh);
                        c.set_swallow(r.wanted.load(SeqCst));
                        #[cfg(free_unix)]
                        c.set_neighbours(*r.neighbours.relock());
                        old
                    };
                    drop(old); // its Drop may wait; never under the lock
                }
            }
        });
        if !spawned {
            r.gate.relock().finish();
        }
    }

    /// Starts capture and the injector thread, keeping what it saves in the store folder `dir`.
    /// Fails if the OS refuses either, for example when a permission is missing.
    pub fn start(dir: &Path) -> Result<Self, StartError> {
        // The gesture choices saved by the app window; read once, then kept live by it.
        crate::gestures::set_live(crate::gestures::Settings::load(dir).unwrap_or_default().map);
        let slot: Slot = Arc::default();
        let current = slot.clone();
        // The capture thread hands each event straight to the current session's queue (a
        // tokio sender's `send` is sync and works from any thread): no bridge thread. With no
        // session, input is dropped. Always `Ok`: a session ending must not stop capture.
        let moves = Arc::new(MoveFilter::default());
        moves.set_idle(true);
        let idle = moves.clone();
        let sink = Sink::new(move |c| {
            let mut slot = current.relock();
            // A dropped receiver means no session: forget it and let the filter drop moves early.
            if slot.as_ref().is_some_and(|tx| tx.send(c).is_err()) {
                *slot = None;
                idle.set_idle(true);
            }
            Ok(())
        })
        .with_warnings(warnings())
        .with_move_filter(moves.clone());
        let capture = Capture::start_with(sink.clone()).map_err(|e| {
            if denied(&e) {
                StartError::PermissionDenied
            } else {
                StartError::Capture(e.to_string())
            }
        })?;
        let (inject, actions) = InjectQueue::new();
        let pending = inject.moves.clone();
        let (ready_tx, ready) = channel::<Result<(), StartError>>();
        let dir = dir.to_owned();
        // The injector (a Quartz event source on macOS) stays on one thread.
        std::thread::Builder::new()
            .name("overdesk-inject".into())
            .spawn(move || injector_loop(&actions, &pending, &ready_tx, &dir))
            .map_err(|e| StartError::Thread(e.to_string()))?;
        // Wait for the injector: start() fails rather than inject into nothing.
        ready.recv().map_err(|e| StartError::Thread(e.to_string()))??;
        Ok(Self {
            capture: Arc::new(Mutex::new(capture)),
            sink,
            rebuild: Arc::default(),
            inject,
            slot,
            moves,
            #[cfg(feature = "pro-typing")]
            typist: Arc::new(Mutex::new(Typist::new(NativeLayout::default()))),
            #[cfg(free_unix)]
            board: Arc::default(),
        })
    }
}

impl NativePlatform {
    /// Runs `f` on the clipboard. macOS and Windows build a handle per call (arboard's macOS handle
    /// is just NSPasteboard and its Windows handle opens the clipboard only for the call, so a
    /// clipboard another app is holding fails one call, not the session); on Linux and BSD one
    /// handle is kept and dropped after an error, so a lost display connection is made again.
    fn board<T>(
        &self,
        f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    ) -> Result<T, arboard::Error> {
        #[cfg(free_unix)]
        {
            let mut slot = self.board.relock();
            let c = match &mut *slot {
                Some(c) => c,
                empty => empty.insert(arboard::Clipboard::new()?),
            };
            let r = f(c);
            // An empty or other-format clipboard, or text that is not UTF-8, says nothing about the connection.
            if matches!(&r, Err(e) if !matches!(e, arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure))
            {
                *slot = None;
            }
            r
        }
        #[cfg(not(free_unix))]
        {
            let _one = overdesk_platform::clipboard_lock();
            // arboard does not pool its macOS writes, and the writers' threads never drain a pool of their own.
            overdesk_platform::autoreleased(|| f(&mut arboard::Clipboard::new()?))
        }
    }
}

/// Puts `text` on the pasteboard under [`overdesk_platform::clipboard_lock`], for the app's own copies: macOS's
/// pasteboard is not thread-safe, and the toolkit's write takes no lock.
///
/// # Errors
///
/// When the pasteboard cannot be opened or written.
#[cfg(target_os = "macos")]
pub fn copy_text(text: &str) -> Result<(), arboard::Error> {
    let _one = overdesk_platform::clipboard_lock();
    overdesk_platform::autoreleased(|| arboard::Clipboard::new()?.set_text(text))
}

/// What a text read came to. Only "nothing there" is an empty clipboard, and text that is not UTF-8
/// is too (it can never be converted, so reading it again would only wait): a clipboard held by
/// another app is a failure (`None`). A read that timed out may look like "nothing there" on X11 and
/// Windows, since arboard gives both the same error; the session's first look is made twice for that.
fn text_reading(r: Result<String, arboard::Error>) -> Option<Option<String>> {
    match r {
        Ok(t) => Some(Some(t)),
        Err(arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure) => Some(None),
        Err(_) => None,
    }
}

impl NativePlatform {
    /// Runs the clipboard write `f`, and logs a failure: the peer's copy is then lost, and the
    /// session carries on.
    fn put(&self, f: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>) {
        if let Err(e) = self.board(f) {
            overdesk_proto::log::warn(format_args!("could not set the clipboard: {e}"));
        }
    }
}

/// Hashes the PNG the Wayland clipboard offers (what arboard would decode), streamed off the pipe, so nothing
/// the size of the image is kept. `None` outside Wayland, with no PNG on offer, or on a failed read.
#[cfg(all(feature = "pro-clipboard", free_unix))]
fn wayland_png_key() -> Option<u64> {
    use std::hash::Hasher;
    use std::io::Read;
    use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents};
    std::env::var_os("WAYLAND_DISPLAY")?;
    let (mut pipe, _) = get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        MimeType::Specific("image/png"),
    )
    .ok()?;
    // Byte writes hash the same however the reads split the stream.
    let mut key = std::hash::DefaultHasher::new();
    let mut buf = [0; 64 * 1024];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => return Some(key.finish()),
            Ok(n) => key.write(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Whether a clipboard image of this size may be copied out.
#[cfg(feature = "pro-clipboard")]
fn image_within_cap(width: usize, height: usize) -> bool {
    (width as u64).saturating_mul(height as u64).saturating_mul(4) <= crate::MAX_IMAGE_BYTES
}

/// What `clipboard_image` returns for `img`: over the cap, the size alone (saturated to `u32`).
#[cfg(feature = "pro-clipboard")]
fn image_reading(img: arboard::ImageData<'_>) -> (u32, u32, Vec<u8>) {
    let side = |n| u32::try_from(n).unwrap_or(u32::MAX);
    // The decode has happened, but a huge image is not copied on top of it.
    let rgba = if image_within_cap(img.width, img.height) {
        img.bytes.into_owned()
    } else {
        Vec::new()
    };
    (side(img.width), side(img.height), rgba)
}

impl Clipboard for NativePlatform {
    // The loop in `run` checks privacy around this read, so it does not repeat it here.
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        text_reading(self.board(|c| c.get_text()))
    }

    fn clipboard_is_private(&self) -> bool {
        overdesk_platform::clipboard_is_private()
    }

    fn set_clipboard_text(&self, text: &str) {
        self.put(|c| c.set_text(text));
    }

    // Callers bracket privacy (`read_checked_unless`), and the writer's readback only records a hash.
    #[cfg(feature = "pro-clipboard")]
    fn clipboard_image(&self) -> Option<(u32, u32, Vec<u8>)> {
        static FAILED: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();
        let img = match self.board(|c| c.get_image()) {
            Ok(img) => {
                FAILED.clear();
                img
            }
            // Empty, or holding something other than an image.
            Err(arboard::Error::ContentNotAvailable) => return None,
            Err(e) => {
                FAILED.warn_once(format_args!("could not read the image on the clipboard: {e}"));
                return None;
            }
        };
        Some(image_reading(img))
    }

    #[cfg(all(feature = "pro-clipboard", free_unix))]
    fn clipboard_image_key(&self) -> Option<u64> {
        wayland_png_key()
    }

    #[cfg(feature = "pro-clipboard")]
    fn set_clipboard_image(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.put(|c| {
            c.set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: rgba.into(),
            })
        });
    }

    // Privacy is bracketed by the caller, as for the image.
    #[cfg(feature = "pro-clipboard")]
    fn clipboard_files(&self) -> Option<Vec<PathBuf>> {
        static FAILED: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();
        match self.board(|c| c.get().file_list()) {
            Ok(files) => {
                FAILED.clear();
                Some(files)
            }
            // Empty, or holding something other than files.
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(e) => {
                FAILED.warn_once(format_args!("could not read the files on the clipboard: {e}"));
                None
            }
        }
    }

    #[cfg(feature = "pro-clipboard")]
    fn set_clipboard_files(&self, files: &[PathBuf]) {
        self.put(|c| {
            // arboard's Windows file list adds CF_HDROP to whatever is there (its text and image empty the clipboard
            // first), so the previous owner's formats stayed beside ours and a paste could still use them.
            #[cfg(windows)]
            c.clear()?;
            c.set().file_list(files)
        });
    }

    fn watch_clipboard(&self, on_change: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        overdesk_platform::watch_clipboard(on_change).map(|w| Box::new(w) as Box<dyn Send>)
    }

    fn clipboard_change_count(&self) -> Option<i64> {
        overdesk_platform::clipboard_change_count()
    }
}

/// How the embedding app reads this computer's name; see [`set_name_reader`].
static NAME_READER: std::sync::OnceLock<fn() -> String> = std::sync::OnceLock::new();

/// Tells the platform how to read this computer's name (it may block), so each session announces
/// the name it has now. Set once, before the first session; later calls are ignored.
pub fn set_name_reader(read: fn() -> String) {
    let _ = NAME_READER.set(read);
}

impl Platform for NativePlatform {
    fn device_name(&self) -> Option<String> {
        NAME_READER.get().map(|read| read())
    }

    fn swallow(&self, on: bool) {
        self.rebuild.wanted.store(on, Ordering::SeqCst);
        self.capture.relock().set_swallow(on);
        // A dead capture can never deliver the edge push that turns swallowing on, so leaving
        // (`on` false) and the next session (`capture`) try to revive it as well.
        self.revive_capture();
    }

    #[cfg(free_unix)]
    fn set_neighbours(&self, edges: Neighbours) {
        *self.rebuild.neighbours.relock() = edges;
        self.capture.relock().set_neighbours(edges);
    }

    fn inject(&self, action: Inject) {
        static WARNED: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();
        if !queue_inject(&self.inject, action) {
            WARNED.warn_once("the input injector thread has ended; input is dropped");
        }
    }

    fn display_size(&self) -> Option<(u32, u32)> {
        Some(main_display_size())
    }

    fn monitors(&self) -> Vec<Rect> {
        monitors()
    }

    fn set_move_filter(&self, monitors: Option<&[Rect]>) {
        self.moves.set(monitors);
    }

    fn capture(&self) -> UnboundedReceiver<Captured> {
        // Unbounded on purpose: a captured release must never be dropped; moves are merged downstream.
        let (tx, rx) = unbounded_channel();
        let mut slot = self.slot.relock();
        *slot = Some(tx);
        self.moves.set_idle(false); // under the lock, so a dead send cannot undo it
        drop(slot);
        self.revive_capture();
        rx
    }

    #[cfg(feature = "pro-typing")]
    fn key_text(&self, code: u32, pressed: bool, translate: bool) -> Option<KeyChar> {
        self.typist.relock().key(code, pressed, translate)
    }

    #[cfg(feature = "pro-typing")]
    fn sync_key_state(&self) {
        self.typist.relock().sync();
    }
}

#[cfg(test)]
mod tests;
