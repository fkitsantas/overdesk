// SPDX-License-Identifier: AGPL-3.0-only
//! Wayland capture and injection through the desktop portals (design: `docs/WAYLAND.md`).
//!
//! Capture uses `InputCapture`: barriers on the outer edges of the union of all screens that have a
//! neighbouring screen, and while the compositor has capture active, input arrives over EIS (`reis`,
//! receiver side). Injection uses `RemoteDesktop` with the `Notify*` calls. One tokio thread owns
//! every portal session; the adapters talk to it over channels. All decisions live in `wayland_core`.
//!
//! shortcut: injection uses the portal's D-Bus `Notify*` methods, not `ConnectToEIS`: same
//! consent and codes, no sender-side EIS device handshake. Move to EIS if per-event D-Bus
//! latency shows up on hardware.

use std::future::Future;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ashpd::AppID;
use ashpd::desktop::PersistMode;
use ashpd::desktop::input_capture::{
    ActivatedBarrier, Barrier, Capabilities, CreateSessionOptions, InputCapture, ReleaseOptions,
};
use ashpd::desktop::remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use futures_util::StreamExt;
use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};
use reis::ei;
use reis::event::{DeviceCapability, EiEvent};
use tokio::sync::mpsc::{Receiver as MsgRx, Sender as MsgTx, UnboundedSender, channel as bounded, unbounded_channel};
use tokio::sync::watch;

mod portal;

use portal::{capture, inject};

use super::ffi::LinuxError;
use super::keymap::code_to_keycode;
use super::wayland_core::{
    HOME, Input, Machine, Out, Pointer, QUEUE, RESERVE, ScrollOut, all_fit, desk_bounds, drop_empty, evdev_from_button,
    plan_barriers, portal_unavailable, room_for_text, scroll_out, wishes,
};
use crate::input::{
    CTRL_KEY, Captured, Neighbours, Notches, Pressed, Rect, Sink, Warning, Warnings, box_relative, cap_scroll,
    pinch_notches, tracked_injector, with_ctrl,
};
use crate::typing::typed;

/// The id Overdesk registers with the portal as an unsandboxed app (basename of its
/// `.desktop` file); see `docs/WAYLAND.md`.
const APP_ID: &str = "org.overdesk.Overdesk";
/// File in the store directory that keeps the RemoteDesktop restore token.
const TOKEN_FILE: &str = "wayland-restore-token";
/// How long dropping an adapter waits for its portal task to finish releasing. Short: the drop
/// may run on an async worker, and the compositor frees held input when the session closes anyway.
const DROP_WAIT: Duration = Duration::from_millis(250);
/// How long one portal call may take. A stalled portal would stop the capture loop while the
/// compositor keeps redirecting local input, so a call past this ends the session instead. Text
/// waits no longer than this for room in the injection queue.
const PORTAL_CALL: Duration = Duration::from_secs(2);

/// Runs one portal call within [`PORTAL_CALL`]; `Err` says it timed out, otherwise the call's own result.
async fn within<T>(call: impl Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(PORTAL_CALL, call)
        .await
        .map_err(|_| "the portal did not answer in time".to_string())
}

/// Desk box (all zones) size as read from the portal zones; `None` before capture armed.
static PRIMARY: Mutex<Option<(u32, u32)>> = Mutex::new(None);
/// The portal zones relative to the desk box, as read when capture armed.
static MONITORS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());
/// Where the pointer is, shared so a capture tells the injector where its release will put it.
static POINTER: Mutex<Option<Pointer>> = Mutex::new(None);
/// Job queue of the portal thread, created on first use.
static RUNTIME: Mutex<Option<UnboundedSender<Job>>> = Mutex::new(None);

/// Runs `f` on the shared pointer tracker.
fn with_pointer<R>(f: impl FnOnce(&mut Pointer) -> R) -> R {
    let mut g = POINTER.lock().unwrap_or_else(PoisonError::into_inner);
    f(g.get_or_insert_with(Pointer::default))
}

/// Turns any error into the Wayland startup error, with the X11 fallback explanation.
fn unavailable(e: impl std::fmt::Display) -> LinuxError {
    LinuxError::Wayland(portal_unavailable(
        &e.to_string(),
        std::env::var("DISPLAY").ok().as_deref(),
    ))
}

/// A task to start on the portal thread.
type Job = Box<dyn FnOnce() + Send>;

/// Starts `make()`'s future on the single thread that runs every portal session, creating
/// the thread on first use. One thread for the process: the shared D-Bus connection must
/// outlive any one adapter, and the EIS streams are not `Send`, so tasks are local to it.
fn spawn_portal<F, Fut>(make: F) -> Result<(), LinuxError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let mut g = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner);
    let mut job: Job = Box::new(move || {
        tokio::task::spawn_local(make());
    });
    // Twice: a portal thread that died leaves a closed channel; the failed send hands the job
    // back, the dead sender is dropped and a fresh thread gets it.
    for _ in 0..2 {
        let jobs = match g.take() {
            Some(jobs) => jobs,
            None => {
                // Unbounded on purpose: a job starts an adapter's task and must never be dropped.
                let (jobs, mut rx) = unbounded_channel::<Job>();
                let (ok_tx, ok) = channel();
                std::thread::Builder::new()
                    .name("overdesk-portal".into())
                    .spawn(
                        move || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                            Ok(rt) => {
                                let _ = ok_tx.send(Ok(()));
                                let local = tokio::task::LocalSet::new();
                                rt.block_on(local.run_until(async move {
                                    while let Some(job) = rx.recv().await {
                                        job();
                                    }
                                }));
                            }
                            Err(e) => {
                                let _ = ok_tx.send(Err(e.to_string()));
                            }
                        },
                    )
                    .map_err(unavailable)?;
                ok.recv().map_err(unavailable)?.map_err(unavailable)?;
                jobs
            }
        };
        match jobs.send(job) {
            Ok(()) => {
                *g = Some(jobs);
                return Ok(());
            }
            // The dead sender is dropped here, so the next turn starts a fresh thread.
            Err(back) => job = back.0,
        }
    }
    Err(unavailable("portal thread stopped"))
}

/// What the engine asks of the capture task: swallowing on or off, and the edges with a neighbour.
type Cmds = (bool, Neighbours);

/// What a portal task reports through: `Ok` once it is armed, `Err` if it failed before that.
type Ready = Option<Sender<Result<(), String>>>;

/// Runs `task` on the portal thread, waits until it reports ready (or fails first), and
/// returns the receiver that fires when the task has finished. A failure after that is
/// reported to `warnings` as `what` ended.
fn start_portal_task<F>(what: &'static str, warnings: Warnings, task: F) -> Result<Receiver<()>, LinuxError>
where
    F: for<'a> FnOnce(&'a mut Ready) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>
        + Send
        + 'static,
{
    let (ready_tx, ready) = channel();
    let (done_tx, done) = channel();
    spawn_portal(move || async move {
        let mut ready_tx = Some(ready_tx);
        if let Err(e) = task(&mut ready_tx).await {
            match ready_tx.take() {
                Some(r) => {
                    let _ = r.send(Err(e));
                }
                None => warnings.raise(Warning::PortalEnded { what, error: e }),
            }
        }
        let _ = done_tx.send(());
    })?;
    ready
        .recv()
        .map_err(|_| unavailable("portal task stopped"))?
        .map_err(unavailable)?;
    Ok(done)
}

/// Desktop size in the compositor's units (bounding box of all zones); `(0, 0)` until capture has
/// read the zones.
///
/// The Desk's unit is native pixels, but nothing here converts: InputCapture zones are the
/// compositor's logical screen areas ("a logical representation of the physical screens",
/// `GetZones` in the portal spec), libei motion is "in logical pixels" and RemoteDesktop absolute
/// positions are in the stream's logical coordinate space. Nothing this adapter talks to says an
/// output's scale: the zones carry none, injection goes through RemoteDesktop's D-Bus `Notify*` calls
/// (no libei devices), and the only libei devices, InputCapture's, are relative pointers; libei's
/// region scale (`reis` `Region::scale`) comes only with absolute-pointer devices.
/// shortcut: on a scaled Wayland output the Desk shows logical sizes (1920 x 1080 at 150% reads
/// 1280 x 720) and motion moves in logical pixels; upgrade by injecting through RemoteDesktop's
/// `ConnectToEIS`, whose absolute-pointer device announces regions with their scale, matching them
/// to the zones by offset, building a `crate::scale::Map` from them and converting sizes, positions
/// and motion at this adapter's edge as macOS does (announcing the monitors again once known).
pub fn main_display_size() -> (u32, u32) {
    PRIMARY.lock().unwrap_or_else(PoisonError::into_inner).unwrap_or((0, 0))
}

/// The portal zones in the compositor's units (see [`main_display_size`]), relative to the desk box; empty until capture has read them.
pub fn monitors() -> Vec<Rect> {
    MONITORS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Path of the stored RemoteDesktop restore token in the store folder `dir`.
fn token_path(dir: &Path) -> PathBuf {
    dir.join(TOKEN_FILE)
}

/// The saved restore token, if any.
fn load_token(dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(token_path(dir)).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Saves the restore token with owner-only permissions. Tokens are single use, so this runs
/// after every start.
fn save_token(dir: &Path, token: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = token_path(dir);
    // The app and the daemon may save at once: a name of its own each, so neither renames the other's file.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    // No fsync: the token is single use and can be asked for again, so a lost write costs one dialog.
    let saved = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(token.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if saved.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    saved
}

/// Tells the engine to return to local input when the capture task ends for any reason but a
/// wanted one (error, disconnect, panic), so the user is never left without local input.
struct EscapeOnDrop {
    /// Where the escape goes.
    tx: Sink,
    /// Set when the adapter was dropped (or the engine is gone): the end is wanted.
    quitting: bool,
}

impl Drop for EscapeOnDrop {
    fn drop(&mut self) {
        if !self.quitting {
            let _ = self.tx.send(Captured::Escape);
        }
    }
}

/// A running capture. Dropping it ends the portal session, which releases any capture.
pub struct Capture {
    /// Whether the engine wants swallowing on, and which edges have a neighbour (only the latest
    /// values matter, so nothing queues); dropping it ends the task.
    cmds: Option<watch::Sender<Cmds>>,
    /// Signalled when the task has closed its session.
    done: Mutex<Receiver<()>>,
}

impl Capture {
    /// Creates the InputCapture session, sets barriers and enables capture, delivering every
    /// event to `tx` on the portal thread. Blocks until it is armed (the compositor may ask
    /// for consent first). Errors say the portal is unavailable and why X11 is not used instead.
    pub fn start_with(tx: Sink) -> Result<Self, LinuxError> {
        let (cmds, cmd_rx) = watch::channel((false, None));
        let warnings = tx.warnings().clone();
        let done = start_portal_task("capture", warnings, move |ready| {
            Box::pin(async move {
                let mut guard = EscapeOnDrop {
                    tx: tx.clone(),
                    quitting: false,
                };
                let result = capture(&tx, cmd_rx, ready).await;
                // `Ok` is only the adapter dropped or the engine gone; a capture that never armed
                // (`ready` untaken) had nothing to lose, so it must not end a drive.
                guard.quitting = result.is_ok() || ready.is_some();
                result
            })
        })?;
        Ok(Self {
            cmds: Some(cmds),
            done: Mutex::new(done),
        })
    }

    /// While on, the compositor keeps input from local apps (the activation is claimed); off
    /// releases it. Asynchronous.
    pub fn set_swallow(&self, on: bool) {
        if let Some(c) = &self.cmds {
            c.send_modify(|v| v.0 = on);
        }
    }

    /// Tells which edges of the desk (left, right, top, bottom) have a neighbouring screen, so
    /// the others get no pointer barrier and bumping them never freezes the pointer. `None`
    /// (no session, and the start) guards no edge. A change sets the barriers again.
    pub fn set_neighbours(&self, edges: Neighbours) {
        if let Some(c) = &self.cmds {
            c.send_modify(|v| v.1 = edges);
        }
    }

    /// False once the portal task has ended (a portal or EIS failure), after which the adapter
    /// does nothing and the caller should build a new one.
    pub fn is_alive(&self) -> bool {
        self.cmds.as_ref().is_some_and(|c| !c.is_closed())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Closing the channel ends the task, which closes the session.
        self.cmds = None;
        let _ = self
            .done
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_timeout(DROP_WAIT);
    }
}

/// One request to the injection task.
enum Msg {
    /// Relative pointer motion.
    Motion(f64, f64),
    /// Button edge, evdev code.
    Button(i32, bool),
    /// Key edge, evdev code.
    Key(i32, bool),
    /// Keysym edge: the compositor types the character itself, whatever the layout.
    Keysym(i32, bool),
    /// Smooth scroll, positive down and right.
    Smooth(f64, f64),
    /// Discrete wheel steps.
    Steps(bool, i32),
}

/// Folds `next` into `msg` when both are the same kind of motion (their deltas add up, which
/// is the same motion delivered once). Gives `next` back when it cannot be folded. A homing move
/// (see `HOME`) never folds: the compositor clamps it at a monitor's edge, so a sum with the move
/// after it would be clamped too and the tracked position would be off. The short steps of homing
/// need no mark of their own, because each stands between two such moves.
fn merge(msg: &mut Msg, next: Msg) -> Option<Msg> {
    let homing = |m: &Msg| matches!(m, Msg::Motion(x, y) if x.abs().max(y.abs()) >= HOME);
    if homing(msg) || homing(&next) {
        return Some(next);
    }
    match (msg, next) {
        (Msg::Motion(x, y), Msg::Motion(dx, dy)) | (Msg::Smooth(x, y), Msg::Smooth(dx, dy)) => {
            *x += dx;
            *y += dy;
            None
        }
        (_, other) => Some(other),
    }
}

/// Whether `msg` may be queued with `free` slots left: releases always, everything else only
/// while the reserve is untouched. A lost motion or press is harmless; a lost release is a
/// stuck key.
///
/// shortcut: a release is still lost if the reserve itself fills (more than `RESERVE` releases
/// in one stall); the key then stays down until the next release of it.
fn admit(msg: &Msg, free: usize) -> bool {
    matches!(msg, Msg::Key(_, false) | Msg::Keysym(_, false) | Msg::Button(_, false)) || free > RESERVE
}

/// Injects input through the RemoteDesktop portal.
pub struct Injector {
    /// Requests to the injection task; closing it ends the task and its session.
    tx: Option<MsgTx<Msg>>,
    /// Signalled when the task has finished.
    done: Receiver<()>,
    /// Keys pressed and not yet released (Overdesk codes).
    keys: Pressed<u32>,
    /// Buttons pressed and not yet released.
    buttons: Pressed<Button>,
    /// Carries the fraction of discrete wheel steps between events.
    scroll: Notches,
    /// Carries the fraction of a Ctrl+wheel step between pinch events.
    pinch: Notches,
    /// Scratch for the moves of one `pointer` call, reused so a move allocates nothing.
    moves: Vec<(f64, f64)>,
    /// Scratch for the portal scrolls of one `scroll` call.
    scrolls: Vec<ScrollOut>,
    /// Whether a dropped key or button was already logged.
    drop_logged: overdesk_proto::log::Latch,
}

impl Injector {
    /// Creates the RemoteDesktop session. The first run shows the compositor's consent
    /// dialog; the restore token, kept in the store folder `token_dir`, makes later runs
    /// silent. What goes wrong later is reported to `warnings`. Blocks until it is ready.
    pub fn new(token_dir: &Path, warnings: Warnings) -> Result<Self, LinuxError> {
        let (tx, rx) = bounded(QUEUE);
        let dir = token_dir.to_path_buf();
        let reported = warnings.clone();
        let done = start_portal_task("injection", warnings, move |ready| {
            Box::pin(async move { inject(rx, ready, &dir, &reported).await })
        })?;
        with_pointer(Pointer::forget);
        Ok(Self {
            tx: Some(tx),
            done,
            keys: Pressed::default(),
            buttons: Pressed::default(),
            scroll: Notches::default(),
            pinch: Notches::default(),
            moves: Vec::new(),
            scrolls: Vec::new(),
            drop_logged: overdesk_proto::log::Latch::new(),
        })
    }

    /// Forgets the dead-reckoned pointer position: a rebuilt session, or local use of the mouse,
    /// moves the pointer without this tracker knowing, so the next move homes first.
    fn forget_pointer(&mut self) {
        with_pointer(Pointer::forget);
    }

    /// False once the portal task has ended (a portal failure), after which the adapter does
    /// nothing and the caller should build a new one.
    pub fn is_alive(&self) -> bool {
        self.tx.as_ref().is_some_and(|t| !t.is_closed())
    }

    /// Queues `msg` for the portal task unless [`admit`] refuses it; `false` when it was dropped.
    fn post(tx: &Option<MsgTx<Msg>>, msg: Msg) -> bool {
        tx.as_ref()
            .is_some_and(|tx| admit(&msg, tx.capacity()) && tx.try_send(msg).is_ok())
    }

    /// Logs the first key, button or piece of text the queue dropped.
    fn dropped(&mut self) {
        self.drop_logged
            .warn_once("Wayland: the input queue is full; a key, button or piece of text was dropped");
    }

    /// Where the pointer is according to what this adapter has done; `(0, 0)` if unknown.
    pub fn cursor() -> (f64, f64) {
        with_pointer(|p| p.get()).unwrap_or((0.0, 0.0))
    }

    /// Moves the pointer to a position in the desk box (the compositor's units), as relative motion from where
    /// it was last known to be.
    pub fn pointer(&mut self, x: f64, y: f64) {
        with_pointer(|p| p.move_to(x, y, &mut self.moves));
        let fits = all_fit(self.moves.len(), self.tx.as_ref().map_or(0, MsgTx::capacity));
        for (dx, dy) in self.moves.drain(..) {
            // A dropped delta leaves the cursor offset; forget the position so the next move homes.
            if !fits || !Self::post(&self.tx, Msg::Motion(dx, dy)) {
                with_pointer(Pointer::forget);
            }
        }
    }

    /// Moves the pointer by a step in the compositor's units. Sent as it is and never based on the tracked
    /// position, which does not follow the user's own mouse; the compositor stops it at the monitors' edges.
    pub fn pointer_by(&mut self, dx: f64, dy: f64) {
        with_pointer(Pointer::stepped);
        Self::post(&self.tx, Msg::Motion(dx, dy));
    }

    /// Presses or releases `button`, tracking it for [`Injector::release_all`].
    pub fn button(&mut self, button: Button, pressed: bool) {
        let code = i32::try_from(evdev_from_button(button)).unwrap_or(0);
        // Tracked only once posted, so a dropped release stays held for `release_all`.
        if Self::post(&self.tx, Msg::Button(code, pressed)) {
            self.buttons.set(button, pressed);
            self.drop_logged.clear(); // re-armed: a later drop is logged again
        } else {
            self.dropped();
            if pressed {
                self.release_all(); // the press was lost: let go of everything rather than guess
            }
        }
    }

    /// Presses or releases a key; `false` for codes Linux has no key for.
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        let Some(keycode) = code_to_keycode(code) else {
            return false;
        };
        // The keymap holds X11 keycodes, which are evdev codes plus 8. Tracked only once posted,
        // so a dropped release stays held for `release_all`.
        if Self::post(&self.tx, Msg::Key(i32::from(keycode) - 8, pressed)) {
            self.keys.set(code, pressed);
            self.drop_logged.clear();
        } else {
            self.dropped();
            if pressed {
                self.release_all();
            }
        }
        true
    }

    /// Types `text` (see `typing::typed`): each character as a keysym the compositor maps itself.
    /// A compositor may type a keysym only when its active layout has it and drop others without an
    /// error, so an emoji or a character from another script may be lost unseen. Long text comes as many
    /// pieces at once, faster than the portal takes them, so this blocks until the queue has room; a
    /// piece that finds none in [`PORTAL_CALL`] is dropped whole. The text is never logged.
    pub fn text(&mut self, text: &str) {
        let text = typed(text);
        // Only this thread posts and the portal task only drains, so room seen here stays.
        let free = || self.tx.as_ref().filter(|tx| !tx.is_closed()).map(MsgTx::capacity);
        if !room_for_text(text.chars().count(), PORTAL_CALL, free) {
            self.dropped();
            return;
        }
        for c in text.chars() {
            let sym = i32::try_from(xkeysym::Keysym::from_char(c).raw()).unwrap_or(0);
            // A press the full queue refused has no release to send.
            if Self::post(&self.tx, Msg::Keysym(sym, true)) {
                Self::post(&self.tx, Msg::Keysym(sym, false));
            } else {
                self.dropped();
            }
        }
    }

    /// Scrolls: trackpad pixels smoothly, wheel notches as whole discrete steps. The portal
    /// has no scroll phases, so `_phase` is ignored.
    pub fn scroll(&mut self, dx: i32, dy: i32, unit: ScrollUnit, _phase: Phase) {
        let (dx, dy) = cap_scroll(dx, dy, unit);
        scroll_out(&mut self.scroll, dx, dy, unit, &mut self.scrolls);
        for out in self.scrolls.drain(..) {
            Self::post(
                &self.tx,
                match out {
                    ScrollOut::Smooth(x, y) => Msg::Smooth(x, y),
                    ScrollOut::Steps { horizontal, steps } => Msg::Steps(horizontal, steps),
                },
            );
        }
    }

    /// Replays a pinch as Ctrl+wheel steps (the zoom shortcut of browsers and editors);
    /// rotate and smart zoom have no public portal equivalent and are ignored.
    pub fn gesture(&mut self, gesture: Gesture, _phase: Phase) {
        let Some(steps) = pinch_notches(&mut self.pinch, gesture) else {
            return;
        };
        let held = self.keys.contains(&CTRL_KEY);
        // The portal's discrete axis is positive down; pinch-out (positive) is wheel up.
        with_ctrl(self, held, Self::key, |s| {
            Self::post(&s.tx, Msg::Steps(false, -steps));
        });
    }
}

tracked_injector!(Injector, pre = forget_pointer);

/// Stuck keys would outlive the session otherwise: release them and let the task flush.
impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all(); // a full queue drops the releases: the compositor frees held keys when the session closes
        self.tx = None;
        let _ = self.done.recv_timeout(DROP_WAIT);
    }
}

#[cfg(test)]
mod tests;
