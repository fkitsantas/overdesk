// SPDX-License-Identifier: AGPL-3.0-only
//! Wayland capture and injection through the desktop portals (design: `docs/WAYLAND.md`).
//!
//! Capture uses `InputCapture`: barriers on the outer edges of the union of all screens, and while the
//! compositor has capture active, input arrives over EIS (`reis`, receiver side). Injection
//! uses `RemoteDesktop` with the `Notify*` calls. One tokio thread owns every portal session;
//! the adapters talk to it over channels. All decisions live in `wayland_core`.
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

use super::ffi::LinuxError;
use super::keymap::code_to_keycode;
use super::wayland_core::{
    HOME, Input, Machine, Out, Pointer, ScrollOut, Zone, desk_bounds, evdev_from_button, home_corner, plan_barriers,
    portal_unavailable, scroll_out,
};
use crate::input::{
    CTRL_KEY, Captured, Neighbours, Notches, Pressed, Rect, Sink, Warning, Warnings, box_relative, cap_scroll,
    pinch_notches, tracked_injector, with_ctrl,
};

/// The id Overdesk registers with the portal as an unsandboxed app (basename of its
/// `.desktop` file); see `docs/WAYLAND.md`.
const APP_ID: &str = "org.overdesk.Overdesk";
/// File in the store directory that keeps the RemoteDesktop restore token.
const TOKEN_FILE: &str = "wayland-restore-token";
/// How long dropping an adapter waits for its portal task to finish releasing. Short: the drop
/// may run on an async worker, and the compositor frees held input when the session closes anyway.
const DROP_WAIT: Duration = Duration::from_millis(250);
/// How long one portal call of the capture task may take. A stalled portal would stop the loop while
/// the compositor keeps redirecting local input, so a call past this ends the session instead.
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
/// Where the pointer is, shared so a capture release tells the injector where it landed.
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
        if g.is_none() {
            // Unbounded on purpose: a job (a release, a teardown) must never be dropped; moves are merged downstream.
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
            *g = Some(jobs);
        }
        match g
            .as_ref()
            .ok_or_else(|| unavailable("portal thread missing"))?
            .send(job)
        {
            Ok(()) => return Ok(()),
            Err(back) => {
                job = back.0;
                *g = None;
            }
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

/// Desktop size in pixels (bounding box of all monitors); `(0, 0)` until capture has read the zones.
pub fn main_display_size() -> (u32, u32) {
    PRIMARY.lock().unwrap_or_else(PoisonError::into_inner).unwrap_or((0, 0))
}

/// The portal zones, relative to the desk box; empty until capture has read them.
pub fn monitors() -> Vec<Rect> {
    MONITORS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Registers this unsandboxed process with the portal under [`APP_ID`], so the portal can
/// key permissions and restore tokens to Overdesk. At most once per connection and only for
/// unsandboxed apps: a repeat or a refusal (older portals) is harmless and ignored.
async fn register() {
    if let Ok(id) = AppID::try_from(APP_ID) {
        let _ = ashpd::register_host_app(id).await;
    }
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
    let path = token_path(dir);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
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
    /// (the start) guards every edge. A change sets the barriers again.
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

/// Reads the portal zones, sets barriers on the union's outer edges and enables capture.
async fn arm(
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
    neighbours: Neighbours,
) -> Result<Vec<Zone>, String> {
    let zones = within(ic.zones(session, Default::default()))
        .await?
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    let list: Vec<Zone> = zones
        .regions()
        .iter()
        .map(|r| Zone {
            x: r.x_offset(),
            y: r.y_offset(),
            w: r.width(),
            h: r.height(),
        })
        .collect();
    let primary = desk_bounds(&list).ok_or("the compositor reported no screens")?;
    let barriers: Vec<Barrier> = plan_barriers(primary, &list, neighbours)
        .into_iter()
        .filter_map(|b| {
            let id = std::num::NonZeroU32::new(b.id)?;
            Some(Barrier::new(id, (b.x1, b.y1, b.x2, b.y2)))
        })
        .collect();
    let done = within(ic.set_pointer_barriers(session, &barriers, zones.zone_set(), Default::default()))
        .await?
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    if !barriers.is_empty() && done.failed_barriers().len() >= barriers.len() {
        return Err("the compositor denied every pointer barrier".into());
    }
    within(ic.enable(session, Default::default()))
        .await?
        .map_err(|e| e.to_string())?;
    *PRIMARY.lock().unwrap_or_else(PoisonError::into_inner) = Some((primary.w, primary.h));
    let rects: Vec<Rect> = list.iter().map(Rect::from).collect();
    *MONITORS.lock().unwrap_or_else(PoisonError::into_inner) = box_relative(&rects);
    with_pointer(|p| p.set_home(home_corner(&list)));
    Ok(list)
}

/// Maps one EIS event to a machine input, binding the seat's capabilities when it appears.
fn convert(event: EiEvent, context: &ei::Context) -> Option<Input> {
    Some(match event {
        EiEvent::SeatAdded(s) => {
            s.seat.bind_capabilities(
                DeviceCapability::Pointer
                    | DeviceCapability::Keyboard
                    | DeviceCapability::Scroll
                    | DeviceCapability::Button,
            );
            let _ = context.flush();
            return None;
        }
        EiEvent::PointerMotion(m) => Input::Motion(f64::from(m.dx), f64::from(m.dy)),
        EiEvent::Button(b) => Input::Button(b.button, b.state == ei::button::ButtonState::Press),
        EiEvent::KeyboardKey(k) => Input::Key(k.key, k.state == ei::keyboard::KeyState::Press),
        EiEvent::ScrollDelta(s) => Input::ScrollSmooth(f64::from(s.dx), f64::from(s.dy)),
        EiEvent::ScrollDiscrete(s) => Input::ScrollDiscrete(s.discrete_dx, s.discrete_dy),
        EiEvent::Disconnected(_) => Input::Failed,
        _ => return None,
    })
}

/// The capture task: owns the session and the EIS stream and drives the state machine.
/// Returns when the adapter is dropped, the engine is gone or the session fails.
async fn capture(tx: &Sink, mut cmds: watch::Receiver<Cmds>, ready: &mut Ready) -> Result<(), String> {
    register().await;
    let ic = InputCapture::new().await.map_err(|e| e.to_string())?;
    let (session, _caps) = ic
        .create_session(
            None,
            CreateSessionOptions::default().set_capabilities(Capabilities::KEYBOARD | Capabilities::POINTER),
        )
        .await
        .map_err(|e| e.to_string())?;
    let result = capture_session(tx, &mut cmds, ready, &ic, &session).await;
    let _ = within(session.close()).await;
    result
}

/// The body of [`capture`], split out so the session is always closed afterwards.
async fn capture_session(
    tx: &Sink,
    cmds: &mut watch::Receiver<Cmds>,
    ready: &mut Ready,
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
) -> Result<(), String> {
    let (context, events) = open_eis(ic, session).await?;
    let mut events = pin!(events);
    // Subscribe before enabling so no activation is missed.
    let mut activated = pin!(ic.receive_activated().await.map_err(|e| e.to_string())?);
    let mut deactivated = pin!(ic.receive_deactivated().await.map_err(|e| e.to_string())?);
    let mut disabled = pin!(ic.receive_disabled().await.map_err(|e| e.to_string())?);
    let mut zones_changed = pin!(ic.receive_zones_changed().await.map_err(|e| e.to_string())?);

    let mut machine = Machine::default();
    let mut neighbours = cmds.borrow().1;
    machine.step_into(0, Input::Armed(arm(ic, session, neighbours).await?), &mut Vec::new());
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }
    let start = Instant::now();
    let mut pending = Vec::new();
    loop {
        // Only an unclaimed activation times out; otherwise the loop sleeps until an event.
        let deadline = machine.next_deadline().map(|ms| start + Duration::from_millis(ms));
        // A swallow asked in the same breath as new barriers, applied after them.
        let mut then = None;
        let input = tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(ev)) => convert(ev, &context),
                _ => Some(Input::Failed),
            },
            Some(a) = activated.next() => a.activation_id().map(|id| Input::Activated {
                id,
                pos: a.cursor_position().unwrap_or((0.0, 0.0)),
                barrier: match a.barrier_id() {
                    Some(ActivatedBarrier::Barrier(b)) => Some(b.get()),
                    _ => None,
                },
            }),
            Some(d) = deactivated.next() => Some(Input::Deactivated(d.activation_id())),
            Some(_) = disabled.next() => Some(Input::Disabled),
            Some(_) = zones_changed.next() => {
                // GNOME needs the session disabled before barriers can change.
                let _ = within(ic.disable(session, Default::default())).await?;
                Some(Input::ZonesChanged)
            }
            changed = cmds.changed() => match changed {
                Ok(()) => {
                    let (on, edges) = *cmds.borrow_and_update();
                    if edges == neighbours {
                        Some(Input::Swallow(on))
                    } else {
                        // New barriers: set again like a zone change, then the swallow that came with them.
                        neighbours = edges;
                        let _ = within(ic.disable(session, Default::default())).await?;
                        then = Some(Input::Swallow(on));
                        Some(Input::ZonesChanged)
                    }
                }
                Err(_) => return Ok(()),
            },
            () = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => Some(Input::Tick),
        };
        for input in [input, then].into_iter().flatten() {
            let failed = input == Input::Failed;
            let now = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            machine.step_into(now, input, &mut pending);
            if !carry_out(&mut machine, &mut pending, tx, ic, session, neighbours, now).await? {
                return Ok(());
            }
            if failed {
                return Err("the portal session or EIS connection closed".into());
            }
        }
    }
}

/// Connects to the session's EIS socket and does the handshake; returns the context and its events.
async fn open_eis(
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
) -> Result<(ei::Context, reis::tokio::EiConvertEventStream), String> {
    let fd = ic
        .connect_to_eis(session, Default::default())
        .await
        .map_err(|e| e.to_string())?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    let context = ei::Context::new(stream).map_err(|e| e.to_string())?;
    let _ = context.flush();
    let (_connection, events) = context
        .handshake_tokio("overdesk", ei::handshake::ContextType::Receiver)
        .await
        .map_err(|e| e.to_string())?;
    Ok((context, events))
}

/// Does what the machine asked for after one input (`pending`, drained here). `Ok(false)` when the
/// engine is gone and the task should end quietly. A release that stays refused or a portal call
/// that times out is an `Err`: the guard then tells the engine to take input back.
async fn carry_out(
    machine: &mut Machine,
    pending: &mut Vec<Out>,
    tx: &Sink,
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
    neighbours: Neighbours,
    now: u64,
) -> Result<bool, String> {
    for out in pending.drain(..) {
        match out {
            Out::Emit(c) => {
                if tx.send(c).is_err() {
                    return Ok(false);
                }
            }
            Out::Release { id, at, local } => {
                with_pointer(|p| p.set(local));
                // The state machine is idle now, so a release that stays refused would leave the
                // compositor redirecting input with the escape chord dead: retry once, then end the session.
                let mut released = false;
                for _ in 0..2 {
                    let opts = ReleaseOptions::default().set_activation_id(id).set_cursor_position(at);
                    if within(ic.release(session, opts)).await?.is_ok() {
                        released = true;
                        break;
                    }
                }
                if !released {
                    return Err("the compositor refused to release the capture".into());
                }
            }
            Out::Rearm => {
                // Arming again produces no output, only the new zones.
                machine.step_into(now, Input::Armed(arm(ic, session, neighbours).await?), &mut Vec::new());
            }
        }
    }
    Ok(true)
}

/// One request to the injection task.
enum Msg {
    /// Relative pointer motion.
    Motion(f64, f64),
    /// Button edge, evdev code.
    Button(i32, bool),
    /// Key edge, evdev code.
    Key(i32, bool),
    /// Smooth scroll, positive down and right.
    Smooth(f64, f64),
    /// Discrete wheel steps.
    Steps(bool, i32),
}

/// Folds `next` into `msg` when both are the same kind of motion (their deltas add up, which
/// is the same motion delivered once). Gives `next` back when it cannot be folded. A homing move
/// (see `HOME`) never folds: the compositor clamps it at the corner, so a sum with the real move
/// after it would be clamped too and the tracked position would be off.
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

/// Requests the injection queue holds; past it input is dropped instead of piling up behind a
/// slow portal.
const QUEUE: usize = 256;
/// Queue slots only releases may use, so letting go of a key or button always finds room.
const RESERVE: usize = 64;

/// Whether `msg` may be queued with `free` slots left: releases always, everything else only
/// while the reserve is untouched. A lost motion or press is harmless; a lost release is a
/// stuck key.
///
/// shortcut: a release is still lost if the reserve itself fills (more than `RESERVE` releases
/// in one stall); the key then stays down until the next release of it.
fn admit(msg: &Msg, free: usize) -> bool {
    matches!(msg, Msg::Key(_, false) | Msg::Button(_, false)) || free > RESERVE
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

    /// Logs the first key or button the queue dropped.
    fn dropped(&mut self) {
        self.drop_logged
            .warn_once("Wayland: the input queue is full; a key or button was dropped");
    }

    /// Where the pointer is according to what this adapter has done; `(0, 0)` if unknown.
    pub fn cursor() -> (f64, f64) {
        with_pointer(|p| p.get()).unwrap_or((0.0, 0.0))
    }

    /// Moves the pointer to desk-box pixel coordinates, as relative motion from where
    /// it was last known to be.
    pub fn pointer(&mut self, x: f64, y: f64) {
        with_pointer(|p| p.move_to(x, y, &mut self.moves));
        for (dx, dy) in self.moves.drain(..) {
            // A dropped delta leaves the cursor offset; forget the position so the next move homes.
            if !Self::post(&self.tx, Msg::Motion(dx, dy)) {
                with_pointer(Pointer::forget);
            }
        }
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

/// The injection task: creates the RemoteDesktop session and replays requests until the
/// adapter is dropped or the session fails.
async fn inject(mut rx: MsgRx<Msg>, ready: &mut Ready, dir: &Path, warnings: &Warnings) -> Result<(), String> {
    register().await;
    let rd = RemoteDesktop::new().await.map_err(|e| e.to_string())?;
    let session = rd.create_session(Default::default()).await.map_err(|e| e.to_string())?;
    let result = inject_session(&mut rx, ready, dir, warnings, &rd, &session).await;
    let _ = within(session.close()).await;
    result
}

/// The body of [`inject`], split out so the session is closed on every path.
async fn inject_session(
    rx: &mut MsgRx<Msg>,
    ready: &mut Ready,
    dir: &Path,
    warnings: &Warnings,
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
) -> Result<(), String> {
    consent(dir, warnings, rd, session).await?;
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }
    // A message taken from the queue while folding that turned out not to fold.
    let mut carry = None;
    loop {
        let mut msg = match carry.take() {
            Some(m) => m,
            None => match rx.recv().await {
                Some(m) => m,
                None => return Ok(()),
            },
        };
        // If the portal falls behind, a run of motion or smooth-scroll messages is one
        // message with the summed delta: fewer round trips, the same distance.
        while let Ok(next) = rx.try_recv() {
            if let Some(other) = merge(&mut msg, next) {
                carry = Some(other);
                break;
            }
        }
        // A hung portal call ends the task (and `is_alive`), so the caller builds a new injector.
        within(notify(rd, session, msg)).await?.map_err(|e| e.to_string())?;
    }
}

/// Selects keyboard and pointer, starts the session (the first run shows the consent dialog; a
/// saved restore token makes later runs silent) and keeps the fresh token.
async fn consent(
    dir: &Path,
    warnings: &Warnings,
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
) -> Result<(), String> {
    let wanted = DeviceType::KEYBOARD | DeviceType::POINTER;
    let token = load_token(dir);
    rd.select_devices(
        session,
        SelectDevicesOptions::default()
            .set_devices(wanted)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref()),
    )
    .await
    .map_err(|e| e.to_string())?
    .response()
    .map_err(|e| e.to_string())?;
    let started = rd
        .start(session, None, Default::default())
        .await
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    // A partial grant must not be kept: it would restore silently and fail on every start.
    if !started.devices().contains(wanted) {
        let _ = std::fs::remove_file(token_path(dir));
        return Err("consent was given without keyboard and pointer control".into());
    }
    // Single use: the token just spent is dead, so keep the fresh one.
    if let Some(t) = started.restore_token()
        && let Err(e) = save_token(dir, t)
    {
        warnings.raise(Warning::RestoreTokenNotSaved(e.to_string()));
    }
    Ok(())
}

/// Sends one request to the RemoteDesktop portal.
async fn notify(
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
    msg: Msg,
) -> Result<(), ashpd::Error> {
    let state = |p: bool| if p { KeyState::Pressed } else { KeyState::Released };
    match msg {
        Msg::Motion(dx, dy) => rd.notify_pointer_motion(session, dx, dy, Default::default()).await,
        Msg::Button(b, p) => rd.notify_pointer_button(session, b, state(p), Default::default()).await,
        Msg::Key(k, p) => {
            rd.notify_keyboard_keycode(session, k, state(p), Default::default())
                .await
        }
        Msg::Smooth(dx, dy) => {
            rd.notify_pointer_axis(
                session,
                dx,
                dy,
                ashpd::desktop::remote_desktop::NotifyPointerAxisOptions::default(),
            )
            .await
        }
        Msg::Steps(horizontal, steps) => {
            let axis = if horizontal { Axis::Horizontal } else { Axis::Vertical };
            rd.notify_pointer_axis_discrete(session, axis, steps, Default::default())
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_of_motion_and_of_smooth_scroll_fold_but_nothing_else_does() {
        let mut m = Msg::Motion(1.0, 2.0);
        assert!(merge(&mut m, Msg::Motion(3.0, -1.0)).is_none());
        assert!(matches!(m, Msg::Motion(x, y) if x == 4.0 && y == 1.0));
        assert!(matches!(
            merge(&mut m, Msg::Button(0x110, true)),
            Some(Msg::Button(0x110, true))
        ));
        assert!(
            matches!(merge(&mut m, Msg::Smooth(1.0, 1.0)), Some(Msg::Smooth(..))),
            "different kinds stay apart"
        );
        let mut s = Msg::Smooth(0.5, 0.0);
        assert!(merge(&mut s, Msg::Smooth(0.5, 2.0)).is_none());
        assert!(matches!(s, Msg::Smooth(x, y) if x == 1.0 && y == 2.0));
    }

    #[test]
    fn a_homing_move_never_folds_with_the_move_after_it() {
        let mut m = Msg::Motion(-HOME, -HOME);
        assert!(matches!(
            merge(&mut m, Msg::Motion(5.0, 6.0)),
            Some(Msg::Motion(5.0, 6.0))
        ));
        assert!(matches!(m, Msg::Motion(x, y) if x == -HOME && y == -HOME));
        let mut real = Msg::Motion(5.0, 6.0);
        assert!(merge(&mut real, Msg::Motion(HOME, 0.0)).is_some());
    }

    #[test]
    fn a_full_queue_drops_everything_but_releases() {
        let full = 0;
        let reserve_only = RESERVE;
        for free in [full, reserve_only] {
            assert!(!admit(&Msg::Motion(1.0, 1.0), free));
            assert!(!admit(&Msg::Smooth(1.0, 1.0), free));
            assert!(!admit(&Msg::Steps(false, 1), free));
            assert!(!admit(&Msg::Key(30, true), free));
            assert!(!admit(&Msg::Button(0x110, true), free));
            assert!(admit(&Msg::Key(30, false), free));
            assert!(admit(&Msg::Button(0x110, false), free));
        }
        assert!(admit(&Msg::Key(30, true), RESERVE + 1));
        assert!(admit(&Msg::Motion(1.0, 1.0), QUEUE));
    }

    #[test]
    fn a_swallow_switch_keeps_only_the_latest_and_reports_a_dead_task() {
        let (tx, mut rx) = watch::channel(false);
        tx.send(true).unwrap();
        tx.send(false).unwrap();
        assert!(rx.has_changed().unwrap());
        assert!(!*rx.borrow_and_update());
        assert!(!tx.is_closed());
        drop(rx);
        assert!(tx.is_closed());
    }
}
