// SPDX-License-Identifier: AGPL-3.0-only
//! X11 capture (XInput2 raw events) and injection (XTest). Same API as the macOS and
//! Windows adapters. Pure Rust (`x11rb`, no unsafe), per user, no evdev or uinput.
//!
//! Xorg and XWayland only; `ffi` picks this backend for X11 sessions and the portal backend
//! for Wayland ones.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};
use x11rb::connection::Connection;
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, GetPropertyReply, GrabMode,
    GrabStatus, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

use super::events::{mapped_button, merge_overlapping, unmapped_button, x_button};
use super::ffi::LinuxError;
use super::keymap::{set_xfree86_keycodes, x11_code_to_keycode as code_to_keycode};
use super::keysym::{Batch, KeyMap, batch, runs, spare_syms, spares, still_lent};
use super::x11_core::{
    Absolute, KeyReport, RawMotion, absolute_devices, button_event, capture_xtest, grab_events, is_repeat, key_report,
    move_report, raw_events, xtest_devices,
};
use crate::input::{
    CTRL_KEY, Captured, Notches, Pressed, Rect, Sink, Subpixel, Warning, cap_scroll, pinch_notches, tracked_injector,
    with_ctrl,
};
use crate::input::{EscapeChord, IdleGuard};
use crate::scale::{Map, xft_dpi};
use crate::typing::typed;
use x11rb::protocol::xkb::{self, ConnectionExt as _};

/// Command telling the capture thread to start grabbing local input.
const CMD_GRAB: u32 = 1;
/// Command telling the capture thread to release the grab.
const CMD_UNGRAB: u32 = 2;
/// Command telling the capture thread to exit.
const CMD_QUIT: u32 = 3;

/// The virtual core pointer and keyboard, which every real device feeds. The X server creates them
/// first, so they always have these ids, and never lets a client remove them.
const MASTERS: [xinput::DeviceId; 2] = [2, 3];

/// Wraps any X11 error as [`LinuxError::X11`].
fn x11(e: impl std::fmt::Display) -> LinuxError {
    LinuxError::X11(e.to_string())
}

/// Connects to the X server of this session and returns the connection with the root
/// window of its default screen. Refuses a missing `DISPLAY`.
pub(super) fn connect() -> Result<(RustConnection, xproto::Window), LinuxError> {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if var("DISPLAY").is_empty() {
        return Err(LinuxError::NoDisplay);
    }
    let (conn, screen) = RustConnection::connect(None).map_err(x11)?;
    let root = conn.setup().roots[screen].root;
    // Set once XKB has answered; a failed read leaves it for the next connect.
    static KEYCODES_READ: AtomicBool = AtomicBool::new(false);
    if !KEYCODES_READ.load(Ordering::Relaxed)
        && let Some(xfree86) = keycodes_are_xfree86(&conn)
    {
        set_xfree86_keycodes(xfree86);
        KEYCODES_READ.store(true, Ordering::Relaxed);
    }
    Ok((conn, root))
}

/// The core keyboard mapping; `None` if the server does not answer.
pub(super) fn key_map(conn: &RustConnection) -> Option<KeyMap> {
    let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
    let r = conn.get_keyboard_mapping(min, max - min + 1).ok()?.reply().ok()?;
    Some(KeyMap {
        min,
        per: usize::from(r.keysyms_per_keycode),
        syms: r.keysyms,
    })
}

/// Whether the server's XKB keycodes name starts with `xfree86` (the kbd and wskbd drivers
/// of FreeBSD and OpenBSD) rather than `evdev`. `Some(false)` when the server answered that it has
/// no XKB or no name; `None` when a request failed, so the caller asks again at the next connect.
fn keycodes_are_xfree86(conn: &RustConnection) -> Option<bool> {
    if !has_xkb(conn)? {
        return Some(false);
    }
    let names = conn
        .xkb_get_names(xkb::ID::USE_CORE_KBD.into(), xkb::NameDetail::KEYCODES)
        .ok()?
        .reply()
        .ok()?;
    let Some(atom) = names.value_list.keycodes_name else {
        return Some(false);
    };
    let reply = conn.get_atom_name(atom).ok()?.reply().ok()?;
    Some(reply.name.starts_with(b"xfree86"))
}

/// Whether the server has XKB 1.0; `None` if a request failed. A server without the extension is
/// `Some(false)`: x11rb reports it as an error before any XKB request is sent, not a lost connection.
pub(super) fn has_xkb(conn: &RustConnection) -> Option<bool> {
    match xkb::use_extension(conn, 1, 0) {
        Ok(cookie) => cookie.reply().ok().map(|r| r.supported),
        Err(ConnectionError::UnsupportedExtension) => Some(false),
        Err(_) => None,
    }
}

/// How long a [`layout`] reading is reused: callers ask from async workers, and each fresh
/// reading costs a connection to the server.
const LAYOUT_TTL: std::time::Duration = std::time::Duration::from_secs(1);

/// The desktop as the engine sees it, in logical units (see [`xft_dpi`] for the scale).
#[derive(Default)]
struct Layout {
    /// The root window, which spans every monitor: the desktop box, starting at 0,0.
    size: (u32, u32),
    /// The active RandR monitors, overlapping ones as one; empty without RandR, which leaves the
    /// root as one monitor.
    monitors: Vec<Rect>,
    /// Root-window pixels to logical units and back.
    map: Option<Map>,
    /// The dpi behind `map`, for scaling motion.
    dpi: u32,
}

/// Runs `f` on the one long-lived query connection (a polling caller does not reconnect each
/// time), connecting first if needed. The connection is dropped when `f` returns `None`, so the
/// next call reconnects. Callers take turns on that one connection (a query is one short round
/// trip), so a second caller never opens another.
fn with_query<R>(f: impl FnOnce(&RustConnection, xproto::Window) -> Option<R>) -> Option<R> {
    /// The kept connection and its root window.
    static QUERY: Mutex<Option<(RustConnection, xproto::Window)>> = Mutex::new(None);
    let mut slot = QUERY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = connect().ok();
    }
    let (conn, root) = slot.as_ref()?;
    // Nothing reads this connection's events, and every client gets each MappingNotify: drop them.
    while let Ok(Some(_)) = conn.poll_for_event() {}
    let r = f(conn, *root);
    if r.is_none() {
        *slot = None;
    }
    r
}

/// The desktop, read on one connection and reused for [`LAYOUT_TTL`].
fn layout() -> Arc<Layout> {
    layout_within(LAYOUT_TTL)
}

/// The last reading of the desktop, however old, read only when there is none yet: the input path
/// never waits on the X server for it. The display watcher's regular [`monitors`] read keeps it fresh.
fn layout_now() -> Arc<Layout> {
    layout_within(std::time::Duration::MAX)
}

/// The desktop, read again when the last reading is `ttl` old. Shared, so the pointer path takes a
/// reference count, not a copy of the monitor list.
fn layout_within(ttl: std::time::Duration) -> Arc<Layout> {
    /// The last reading.
    static LAST: Mutex<crate::input::Stamped<Arc<Layout>>> = Mutex::new(crate::input::Stamped::new());
    let mut failed = false;
    let layout = crate::input::Stamped::cached(&LAST, ttl, || {
        Arc::new(with_query(read_layout).unwrap_or_else(|| {
            failed = true;
            Layout::default()
        }))
    });
    // A failed read answers this caller with an empty desktop but is not kept, so the next one reads again.
    if failed && let Ok(mut last) = LAST.lock() {
        *last = crate::input::Stamped::new();
    }
    layout
}

/// One reading of the desktop on the query connection `conn` (root window `root`).
fn read_layout(conn: &RustConnection, root: xproto::Window) -> Option<Layout> {
    let g = conn.get_geometry(root).ok()?.reply().ok()?;
    let dpi = conn
        .get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| xft_dpi(&r.value))
        .unwrap_or(96);
    let map = Map::single(Rect::whole(g.width.into(), g.height.into()), dpi);
    let monitors = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| {
            let rects = r.monitors.iter().map(|m| {
                map.rect(Rect {
                    x: i32::from(m.x),
                    y: i32::from(m.y),
                    w: u32::from(m.width),
                    h: u32::from(m.height),
                })
            });
            merge_overlapping(rects.collect())
        })
        .unwrap_or_default();
    Some(Layout {
        size: map.size(),
        monitors,
        map: Some(map),
        dpi,
    })
}

/// Desktop size in logical units: the root window, which spans every monitor (RandR places them
/// inside it), so this is the bounding box and root coordinates are already box-relative
/// with the origin at 0,0. `(0, 0)` when no X server is reachable. Read at most once a second.
pub fn main_display_size() -> (u32, u32) {
    layout().size
}

/// The active RandR monitors in logical box coordinates, overlapping ones as one; empty without
/// RandR or a server, which leaves the root as one monitor. Read at most once a second.
pub fn monitors() -> Vec<Rect> {
    layout().monitors.clone()
}

/// The conversion between root pixels and logical units now (the identity without a server).
fn map() -> Map {
    layout().map.unwrap_or_else(Map::empty)
}

/// [`map`] from the last reading, however old (see [`layout_now`]), for the input path.
fn map_now() -> Map {
    layout_now().map.unwrap_or_else(Map::empty)
}

/// A running capture. Dropping it stops the capture thread and releases any grab.
pub struct Capture {
    /// The capture thread's connection, shared so [`Capture::set_swallow`] can send it commands.
    conn: Arc<RustConnection>,
    /// Hidden window owned by the capture thread; a client message sent to it only wakes the
    /// thread out of its blocking wait. Commands travel in `cmds`, never in the X event, so a
    /// forged message from another X client does nothing.
    wake: xproto::Window,
    /// Commands for the capture thread, read when it is woken.
    cmds: Sender<u32>,
    /// The capture thread; `None` only after it has been joined.
    thread: Option<JoinHandle<()>>,
    /// Keeps the idle wake only as long as this capture lives.
    _idle: IdleGuard,
}

impl Capture {
    /// Starts capture on its own thread, delivering every event to `tx` on it. Input reaches
    /// local apps unmodified until [`Capture::set_swallow`] is turned on. Waits until the
    /// raw-event selection is in place, so an error is reported here, not lost.
    ///
    /// Input injected through XTest (by [`Injector`] or `xdotool`) is ignored, so a peer
    /// that both injects and captures never loops; set `OVERDESK_X11_CAPTURE_XTEST=1` to
    /// capture it anyway (for tests; debug builds only, a release build always keeps the guard).
    pub fn start_with(tx: Sink) -> Result<Self, LinuxError> {
        let (conn, root) = connect()?;
        let conn = Arc::new(conn);
        // At least 2.1: a 2.0 client gets no raw events while another client grabs the device, and an
        // ordinary click in an app is such a grab, so its button release would never arrive.
        conn.xinput_xi_query_version(2, 2).map_err(x11)?.reply().map_err(x11)?;
        let keep_xtest = cfg!(any(test, debug_assertions))
            && capture_xtest(std::env::var_os("OVERDESK_X11_CAPTURE_XTEST").as_deref());
        let (ignore, absolute) = device_tables(&conn, keep_xtest)?;
        let screen = screen_size(&conn, root);
        let wake = conn.generate_id().map_err(x11)?;
        input_only_window(&conn, wake, root)?;
        // Input is listened to only while a session exists or input is swallowed; see `Thread::sync_raw`.
        let moves = tx.filter().clone();
        let listen = !moves.is_idle();
        select_raw(&conn, root, listen)?;
        // Best effort: without RandR the cached screen size merely stays as it was.
        let _ = conn.randr_select_input(root, randr::NotifyMask::SCREEN_CHANGE);
        // Best effort: without XFixes the cursor merely stays visible while swallowing.
        let _ = conn.xfixes_query_version(4, 0).map(|c| c.reply());
        // Unbounded on purpose: a grab, ungrab or quit must never be dropped or block the caller.
        let (cmds, inbox) = mpsc::channel();
        let mut state = Thread {
            conn: conn.clone(),
            inbox,
            root,
            tx,
            keep_xtest,
            ignore,
            raw: RawMotion::new(absolute, screen),
            chord: EscapeChord::default(),
            held: Pressed::default(),
            frozen: None,
            warned: false,
            // Cleared when `run` starts: a thread that never spawned had no capture to end.
            quitting: true,
            listen,
            button_map: pointer_map(&conn),
        };
        let thread = std::thread::Builder::new()
            .name("overdesk-x11-capture".into())
            .spawn(move || state.run())
            .map_err(x11)?;
        // An idle change wakes the thread (any client message does: it reads the flag itself). Weak, so
        // the filter never keeps a dropped capture's connection open.
        let (weak, window) = (Arc::downgrade(&conn), wake);
        let idle = moves.watch_idle(Box::new(move || {
            if let Some(conn) = weak.upgrade() {
                wake_thread(&conn, window, 0);
            }
        }));
        wake_thread(&conn, wake, 0); // a change before the watch was set
        Ok(Self {
            conn,
            wake,
            cmds,
            thread: Some(thread),
            _idle: idle,
        })
    }

    /// While on, local apps stop receiving input (active pointer and keyboard grabs, cursor
    /// hidden and held in place). Asynchronous: the capture thread applies it in order. If
    /// another client already holds a grab it sends [`Captured::Escape`] instead, so the
    /// engine returns to local control rather than driving a peer while input still reaches
    /// local apps.
    pub fn set_swallow(&self, on: bool) {
        self.command(if on { CMD_GRAB } else { CMD_UNGRAB });
    }

    /// False once the capture thread has ended (the X connection died or the engine hung up).
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Queues `cmd` for the capture thread and wakes it with a client message to its window.
    fn command(&self, cmd: u32) {
        // A failed send means the thread is gone, and with it the grabs.
        let _ = self.cmds.send(cmd);
        wake_thread(&self.conn, self.wake, cmd);
    }
}

/// The server's pointer map, for [`mapped_button`] and [`unmapped_button`]; empty if it does not answer.
/// Read once per connection, then again on each pointer MappingNotify: the server sends that to every
/// client before any later input, so a change still counts at once. A press and its release always
/// agree: the server refuses to change a button that is down, and no two buttons may mean the same.
///
/// shortcut: a map of one device only (`xinput set-button-map`) is not read. Read it by source
/// device if someone drives from a mouse set up that way.
fn pointer_map(conn: &RustConnection) -> Vec<u8> {
    conn.get_pointer_mapping()
        .ok()
        .and_then(|c| c.reply().ok())
        .map_or_else(Vec::new, |r| r.map)
}

/// Size of the screen whose root window is `root` in pixels, `(1, 1)` if the server lists none.
fn screen_size(conn: &RustConnection, root: xproto::Window) -> (f64, f64) {
    conn.setup()
        .roots
        .iter()
        .find(|s| s.root == root)
        .map_or((1.0, 1.0), |s| {
            (f64::from(s.width_in_pixels), f64::from(s.height_in_pixels))
        })
}

/// Wakes the capture thread out of its blocking wait with a client message to its window `wake`.
/// The thread reads its commands from the queue, never from `cmd`, so a forged message does nothing.
fn wake_thread(conn: &RustConnection, wake: xproto::Window, cmd: u32) {
    let msg = ClientMessageEvent::new(32, wake, AtomEnum::CARDINAL, [cmd, 0, 0, 0, 0]);
    let _ = conn.send_event(false, wake, EventMask::NO_EVENT, msg);
    let _ = conn.flush();
}

/// Selects the raw events on `root`: motion, buttons and keys when `listen`, none otherwise, so
/// with no session no input of the system reaches this program. They arrive whoever else grabs a
/// device; while we grab it ourselves they come through the grab instead (see [`grab_events`]).
/// Hierarchy changes (a tablet plugged in later) refresh the device tables.
fn select_raw(conn: &RustConnection, root: xproto::Window, listen: bool) -> Result<(), LinuxError> {
    let mask = if listen { raw_events() } else { XIEventMask::from(0u32) };
    let select = [
        xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![mask],
        },
        xinput::EventMask {
            deviceid: xinput::Device::ALL.into(),
            mask: vec![XIEventMask::HIERARCHY],
        },
    ];
    conn.xinput_xi_select_events(root, &select)
        .map_err(x11)?
        .check()
        .map_err(x11)
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.command(CMD_QUIT);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Queries every input device once and returns the XTest ids to ignore (none when `keep_xtest`)
/// and the absolute devices; see [`xtest_devices`] and [`absolute_devices`].
fn device_tables(conn: &RustConnection, keep_xtest: bool) -> Result<(HashSet<u16>, Absolute), LinuxError> {
    let infos = conn
        .xinput_xi_query_device(xinput::Device::ALL)
        .map_err(x11)?
        .reply()
        .map_err(x11)?
        .infos;
    let ignore = if keep_xtest {
        HashSet::new()
    } else {
        xtest_devices(&infos)
    };
    Ok((ignore, absolute_devices(&infos)))
}

/// The capture thread's state; it owns every grab so releasing them never crosses threads.
struct Thread {
    /// Shared with [`Capture`], which only sends it client messages.
    conn: Arc<RustConnection>,
    /// Commands from [`Capture`]; read on every wake-up, whoever sent the X event.
    inbox: Receiver<u32>,
    /// Root window of the default screen.
    root: xproto::Window,
    /// Where captured input goes; the receiving end belongs to the engine.
    tx: Sink,
    /// Whether XTest input is captured too (`OVERDESK_X11_CAPTURE_XTEST`), kept for refreshes.
    keep_xtest: bool,
    /// Source device ids whose events are ours (XTest) and must not be captured again.
    ignore: HashSet<u16>,
    /// Decodes raw motion into whole logical units (see [`RawMotion`]).
    raw: RawMotion,
    /// Failsafe detector for the escape chord.
    chord: EscapeChord,
    /// X keycodes of the real (not ignored) keys down now, whose auto-repeat is forwarded.
    held: Pressed<u32>,
    /// While swallowing: where the cursor is held. `None` while input is local.
    frozen: Option<(i16, i16)>,
    /// Whether a refused grab was already reported as a warning.
    warned: bool,
    /// Set once [`Capture`] asked the thread to quit, or until `run` starts, so its end sends no
    /// [`Captured::Escape`].
    quitting: bool,
    /// Whether raw input events are selected now: only while a session listens or input is swallowed.
    listen: bool,
    /// The server's pointer map (see [`pointer_map`]), reloaded when it changes.
    button_map: Vec<u8>,
}

impl Thread {
    /// Handles events until told to quit or the connection dies. Dropping `self` closes the
    /// last strong reference held here; the grabs end with the connection at the latest.
    fn run(&mut self) {
        self.quitting = false;
        // The event that ended a run of motions, handled before waiting for another.
        let mut carried = None;
        while let Some(event) = carried.take().or_else(|| self.conn.wait_for_event().ok()) {
            let proceed = match event {
                Event::ClientMessage(_) => self.drain() && self.sync_raw(),
                Event::XinputRawMotion(e) if !self.ignore.contains(&e.sourceid) => {
                    // A burst of motions costs one pointer query and one layout read, not one each.
                    let layout = layout_now();
                    let (mut dx, mut dy) = self.feed(&e, layout.dpi);
                    while let Ok(Some(next)) = self.conn.poll_for_event() {
                        match next {
                            Event::XinputRawMotion(e) if !self.ignore.contains(&e.sourceid) => {
                                let (mx, my) = self.feed(&e, layout.dpi);
                                (dx, dy) = (dx + mx, dy + my);
                            }
                            other => {
                                carried = Some(other);
                                break;
                            }
                        }
                    }
                    self.moved(dx, dy, &layout)
                }
                // A device came or went: rebuild the tables (a stale one sums a tablet as deltas).
                Event::XinputHierarchy(_) => {
                    if let Ok((ignore, absolute)) = device_tables(&self.conn, self.keep_xtest) {
                        self.ignore = ignore;
                        self.raw.set_devices(absolute);
                    }
                    true
                }
                // The root window was resized (monitor plugged in or rotated).
                Event::RandrScreenChangeNotify(_) => {
                    if let Some(g) = self.conn.get_geometry(self.root).ok().and_then(|c| c.reply().ok()) {
                        self.raw.set_screen((f64::from(g.width), f64::from(g.height)));
                    }
                    true
                }
                // Every client gets this, unasked, before any input that follows the change.
                Event::MappingNotify(e) if e.request == xproto::Mapping::POINTER => {
                    self.button_map = pointer_map(&self.conn);
                    true
                }
                Event::XinputRawButtonPress(e) if !self.ignore.contains(&e.sourceid) => self.button(e.detail, true),
                Event::XinputRawButtonRelease(e) if !self.ignore.contains(&e.sourceid) => self.button(e.detail, false),
                Event::XinputRawKeyPress(e) => self.key_from(e.sourceid, e.detail, true),
                Event::XinputRawKeyRelease(e) => self.key_from(e.sourceid, e.detail, false),
                // From the keyboard grab only: auto-repeat, which makes no raw event.
                Event::XinputKeyPress(e) if self.frozen.is_some() && is_repeat(&self.held, e.detail, e.flags) => {
                    self.key(e.detail, true, true)
                }
                _ => true,
            };
            // The engine is gone: stop swallowing, or local input would be lost for good.
            if !proceed {
                break;
            }
        }
        self.release();
    }

    /// Routes a key edge by source. Keys from ignored (XTest) devices are normally dropped,
    /// but while swallowing they still reach our grab (VNC and xdotool-style tools), so they
    /// feed the escape chord alone: otherwise the failsafe would be dead for those keys.
    fn key_from(&mut self, source: u16, keycode: u32, pressed: bool) -> bool {
        if !self.ignore.contains(&source) {
            self.held.set(keycode, pressed);
            self.key(keycode, pressed, true)
        } else if self.frozen.is_some() {
            self.key(keycode, pressed, false)
        } else {
            true
        }
    }

    /// Sends `c` to the engine; `false` when nobody listens any more.
    fn send(&self, c: Captured) -> bool {
        self.tx.send(c).is_ok()
    }

    /// Runs the queued commands in order; `false` ends the thread. A forged wake-up finds the
    /// queue empty and changes nothing.
    fn drain(&mut self) -> bool {
        while let Ok(cmd) = self.inbox.try_recv() {
            if !self.command(cmd) {
                return false;
            }
        }
        true
    }

    /// Selects or deselects the raw events to match who listens: a session (or a swallow) wants
    /// them, otherwise nothing the user does reaches this program. `false` only when the engine
    /// is gone: a wanted selection that is refused sends [`Captured::Escape`], like a refused
    /// grab, and the thread carries on.
    fn sync_raw(&mut self) -> bool {
        let want = self.frozen.is_some() || !self.tx.filter().is_idle();
        if want != self.listen {
            self.select(want);
        }
        want == self.listen || !want || self.send(Captured::Escape)
    }

    /// Selects (`listen`) or deselects the raw events; on success what the thread remembered of
    /// input it did not see (the held keys, tablet positions) is forgotten. False if refused.
    fn select(&mut self, listen: bool) -> bool {
        let ok = select_raw(&self.conn, self.root, listen).is_ok();
        if ok {
            self.listen = listen;
            self.chord = EscapeChord::default();
            self.held.clear();
            self.raw.forget_positions();
        }
        ok
    }

    /// Runs one command from [`Capture::set_swallow`] or drop; `false` ends the thread.
    fn command(&mut self, cmd: u32) -> bool {
        match cmd {
            CMD_GRAB => self.grab(),
            CMD_UNGRAB => {
                self.release();
                true
            }
            CMD_QUIT => {
                self.quitting = true;
                false
            }
            _ => true,
        }
    }

    /// Grabs pointer and keyboard on the root window so local apps stop receiving input,
    /// hides the cursor and remembers where to hold it. If either grab is refused, undoes
    /// the other and reports [`Captured::Escape`]: the engine treats that as "return to
    /// local", the only signal in the API that stops it believing it is driving a peer.
    fn grab(&mut self) -> bool {
        if self.frozen.is_some() {
            return true;
        }
        // The escape chord needs the keys before the grab, whoever listens.
        if !self.listen && !self.select(true) {
            return self.send(Captured::Escape);
        }
        if !MASTERS.iter().all(|&device| self.grab_device(device)) {
            self.ungrab();
            if !self.warned {
                self.warned = true;
                self.tx.warnings().raise(Warning::GrabRefused);
            }
            return self.send(Captured::Escape);
        }
        let _ = self.conn.xfixes_hide_cursor(self.root);
        let at = self.pointer();
        self.frozen = Some(at);
        let _ = self.conn.flush();
        true
    }

    /// Grabs one master device with [`grab_events`]; false if refused. An XInput2 grab, not a core one:
    /// a core grab cannot carry raw events. On the root, so the server does not also send each raw
    /// event through the selection there.
    fn grab_device(&self, device: xinput::DeviceId) -> bool {
        self.conn
            .xinput_xi_grab_device(
                self.root,
                CURRENT_TIME,
                NONE,
                device,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                xinput::GrabOwner::NO_OWNER,
                &[grab_events().into()],
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS)
    }

    /// Ends whichever grabs we hold; the server ignores the request for a device we do not.
    fn ungrab(&self) {
        for device in MASTERS {
            let _ = self.conn.xinput_xi_ungrab_device(CURRENT_TIME, device);
        }
        let _ = self.conn.flush();
    }

    /// Ends the grabs and shows the cursor again. Safe to call when nothing is grabbed.
    ///
    /// Known gap: an active grab broken from outside (the server ends it, or a client ungrabs
    /// with a later time) is not noticed; the thread keeps `frozen` and swallows nothing until the
    /// escape chord (its raw events then come through the selection on the root) or the engine ends it.
    fn release(&mut self) {
        if self.frozen.take().is_some() {
            let _ = self.conn.xfixes_show_cursor(self.root);
            self.ungrab();
        }
    }

    /// Where the cursor is now, root-relative.
    fn pointer(&self) -> (i16, i16) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |p| (p.root_x, p.root_y))
    }

    /// The whole logical units due after raw motion `e` at `dpi`, keeping the fractional rest.
    fn feed(&mut self, e: &xinput::RawMotionEvent, dpi: u32) -> (i32, i32) {
        self.raw.set_dpi(dpi);
        self.raw.feed(e.sourceid, &e.valuator_mask, &e.axisvalues)
    }

    /// Reports raw motion of `dx`, `dy` whole logical units. While swallowing the cursor is warped back to its held spot
    /// (a core warp makes no raw event), so it never reaches a screen edge and stalls; the
    /// raw deltas keep flowing regardless. `layout` is the desktop read for this burst.
    fn moved(&mut self, dx: i32, dy: i32, layout: &Layout) -> bool {
        let (conn, root) = (&self.conn, self.root);
        // Borrowed, not copied: most bursts are skipped before the map is read.
        let empty;
        let map = match &layout.map {
            Some(map) => map,
            None => {
                empty = Map::empty();
                &empty
            }
        };
        let report = move_report(
            &self.tx,
            self.frozen,
            (dx, dy),
            map,
            |x, y| {
                let _ = conn.warp_pointer(NONE, root, 0, 0, 0, 0, x, y);
                let _ = conn.flush();
            },
            || self.pointer(),
        );
        report.is_none_or(|c| self.send(c))
    }

    /// Reports what a raw edge of button `n` means (see [`mapped_button`] and [`button_event`]).
    fn button(&mut self, n: u32, pressed: bool) -> bool {
        let n = mapped_button(&self.button_map, n);
        button_event(n, pressed, self.frozen.is_some()).is_none_or(|c| self.send(c))
    }

    /// Reports a raw key edge, checking the escape chord first so it also fires while
    /// grabbed: it releases the grabs itself, then tells the engine.
    /// `forward` false feeds the chord only and sends no `Key` event.
    fn key(&mut self, keycode: u32, pressed: bool, forward: bool) -> bool {
        match key_report(&mut self.chord, keycode, pressed, forward) {
            KeyReport::Nothing => true,
            KeyReport::Event(c) => self.send(c),
            KeyReport::Escape => {
                self.release();
                // The Esc that completes the chord is not forwarded: the peer never sees it.
                self.send(Captured::Escape)
            }
        }
    }
}

/// A panic on the capture thread unwinds through here: without it the grabs and the hidden
/// cursor would outlive the thread (the connection stays open via `Capture`), leaving local
/// input dead and the escape chord gone. `release` is idempotent and only ignores errors. A thread
/// that ends on its own (connection error, panic) also tells the engine, like the other backends.
impl Drop for Thread {
    fn drop(&mut self) {
        self.release();
        if !self.quitting {
            let _ = self.send(Captured::Escape);
        }
    }
}

/// Injects input through XTest; apps cannot tell it from a real keyboard and mouse.
pub struct Injector {
    /// Connection used for every `FakeInput`.
    conn: RustConnection,
    /// Root window of the default screen.
    root: xproto::Window,
    /// Overdesk codes this injector has pressed and not yet released.
    keys: Pressed<u32>,
    /// Buttons this injector has pressed and not yet released.
    buttons: Pressed<Button>,
    /// Turns Mac trackpad pixels into wheel clicks.
    scroll: Notches,
    /// Carries the fraction of a Ctrl+wheel click between pinch events.
    pinch: Notches,
    /// Carries the fraction of a pixel between the steps of [`Injector::pointer_by`].
    steps: Subpixel,
    /// Set when a request or flush failed: the X connection is gone and injection is dead.
    dead: AtomicBool,
    /// Spare keycodes holding borrowed characters, each with the keysyms last written to it: put back
    /// by [`Injector::spares_back`] once their taps have settled, or sooner by a text that needs them.
    lent: Vec<(u8, Vec<u32>)>,
    /// When `text` last tapped keys.
    typed_at: Instant,
    /// The server's pointer map (see [`pointer_map`]), reloaded by [`Injector::drain`] when it changes.
    button_map: Vec<u8>,
    /// Whether the server has XKB, asked at the first text and kept for this connection.
    xkb: Option<bool>,
}

/// How long an app may take to handle a typed key: GDK and Qt read the keymap when they handle the
/// event, not when it was sent, so a spare keycode is not remapped until its taps are this old.
const SETTLE: Duration = Duration::from_millis(150);

/// Sleeps until `SETTLE` has passed since `at`.
fn settle(at: Instant) {
    std::thread::sleep(SETTLE.saturating_sub(at.elapsed()));
}

impl Injector {
    /// Creates an injector for the whole root window (all monitors); fails if the XTest extension is missing.
    pub fn new() -> Result<Self, LinuxError> {
        let (conn, root) = connect()?;
        conn.xtest_get_version(2, 2).map_err(x11)?.reply().map_err(x11)?;
        let button_map = pointer_map(&conn);
        Ok(Self {
            conn,
            root,
            keys: Pressed::default(),
            buttons: Pressed::default(),
            scroll: Notches::default(),
            pinch: Notches::default(),
            steps: Subpixel::default(),
            dead: AtomicBool::new(false),
            lent: Vec::new(),
            typed_at: Instant::now(),
            button_map,
            xkb: None,
        })
    }

    /// False once the X connection failed; the daemon then builds a new injector.
    pub fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::Relaxed)
    }

    /// Latches `dead` on an error, logging the first one.
    fn check<T, E>(&self, r: Result<T, E>) {
        if r.is_err() && !self.dead.swap(true, Ordering::Relaxed) {
            overdesk_proto::log::warn("X11: the injection connection was lost");
        }
    }

    /// Where the system cursor is now (logical units); `(0, 0)` if no X server is reachable.
    pub fn cursor() -> (f64, f64) {
        let at = with_query(|conn, root| conn.query_pointer(root).ok()?.reply().ok())
            .map_or((0, 0), |p| (p.root_x.into(), p.root_y.into()));
        let (x, y) = map().logical_point(at);
        (f64::from(x), f64::from(y))
    }

    /// Queues one `FakeInput` event without flushing, so several can share one flush.
    fn queue_fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        self.check(self.conn.xtest_fake_input(kind, detail, 0, self.root, x, y, 0));
    }

    /// Sends one `FakeInput` event and flushes, so it takes effect before the next call.
    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        self.queue_fake(kind, detail, x, y);
        self.check(self.conn.flush());
    }

    /// Moves the pointer to a logical position (converted to root-window pixels).
    pub fn pointer(&mut self, x: f64, y: f64) {
        let (x, y) = map_now().physical_point((x.round() as i32, y.round() as i32));
        let clamp = |v: i32| v.clamp(0, i32::from(i16::MAX)) as i16;
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, clamp(x), clamp(y));
    }

    /// Moves the pointer by a step in logical units. The server adds it to where the cursor is, without
    /// acceleration, and stops it at the monitors' edges as it does a mouse.
    pub fn pointer_by(&mut self, dx: f64, dy: f64) {
        /// `FakeInput`'s detail for a motion that is relative.
        const RELATIVE: u8 = 1;
        let scale = f64::from(layout_now().dpi.max(96)) / 96.0; // 0 is "not read"
        let (dx, dy) = self.steps.feed(dx * scale, dy * scale);
        let clamp = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        self.fake(xproto::MOTION_NOTIFY_EVENT, RELATIVE, clamp(dx), clamp(dy));
    }

    /// Presses or releases `button` at the current cursor position, tracking it so
    /// [`Injector::release_all`] can release it later.
    pub fn button(&mut self, button: Button, pressed: bool) {
        self.buttons.set(button, pressed);
        self.click(x_button(button), pressed);
    }

    /// One press or release of what apps see as X11 button `n`.
    fn click(&mut self, n: u8, pressed: bool) {
        self.drain();
        let n = unmapped_button(&self.button_map, n);
        let kind = if pressed {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        self.fake(kind, n, 0, 0);
    }

    /// `count` press-release pairs of what apps see as wheel button `n`, sent in one flush.
    fn wheel_clicks(&mut self, n: u8, count: i32) {
        if count == 0 {
            return; // most trackpad steps
        }
        self.drain();
        let n = unmapped_button(&self.button_map, n);
        for _ in 0..count.abs() {
            self.queue_fake(xproto::BUTTON_PRESS_EVENT, n, 0, 0);
            self.queue_fake(xproto::BUTTON_RELEASE_EVENT, n, 0, 0);
        }
        self.check(self.conn.flush());
    }

    /// Returns `false` for codes Linux has no key for (e.g. Fn/Globe).
    pub fn key(&mut self, code: u32, pressed: bool) -> bool {
        let Some(keycode) = code_to_keycode(code) else {
            return false;
        };
        self.keys.set(code, pressed);
        let kind = if pressed {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.fake(kind, keycode, 0, 0);
        true
    }

    /// Types `text` (see `typing::typed`). A character the keymap has is typed with its key and
    /// Shift or AltGr; any other borrows a spare keycode, and a text soon after finds it there. The
    /// daemon puts spares back with [`Injector::spares_back`] once typing pauses, so the keymap does
    /// not stay changed while nothing is typed. While Shift or AltGr is already in effect
    /// every character borrows a spare, which gives it at every level. Characters that cannot be
    /// typed are skipped, and counted in the log. The text is never logged.
    pub fn text(&mut self, text: &str) {
        let chars: Vec<char> = typed(text).chars().collect();
        if chars.is_empty() {
            return;
        }
        let Some((mut map, group, caps, shifted)) = self.typing_state() else {
            // No answer to a core request: the connection is gone, so let the daemon build a new injector.
            self.check(Err::<(), ()>(()));
            return;
        };
        // Right Alt is AltGr only when its key gives ISO_Level3_Shift; else it is a plain Alt.
        let alt_gr = code_to_keycode(0xE6)
            .and_then(|k| map.of(k))
            .is_some_and(|s| s.contains(&0xFE03));
        // Spares still lent count as taken, and a character already on one is typed with it. The last
        // text holds spares this one needs: take them back once its taps have settled (at most one
        // wait), rather than wait between many small batches or skip characters.
        if !self.lent.is_empty()
            && !batch(&map, group, &chars, caps, alt_gr, shifted, &spares(&map)).types_all(chars.len())
        {
            self.restore_spares();
            if let Some((fresh, ..)) = self.typing_state() {
                map = fresh;
            }
        }
        let spares = spares(&map);
        // shortcut: with no spare, a held Shift or AltGr still changes the level, and with Caps Lock
        // on a held Shift turns a borrowed capital to lowercase; upgrade to releasing the modifier
        // keys around each tap if hand tests show either.
        let spare_all = shifted && !spares.is_empty();
        let (mut rest, mut skipped, mut mapped_at) = (&chars[..], 0, None);
        while !rest.is_empty() {
            let b = batch(&map, group, rest, caps, alt_gr, spare_all, &spares);
            rest = &rest[b.used..];
            skipped += b.skipped;
            // A later batch (more distinct characters than spares) reuses them: let the earlier taps settle first.
            if !b.borrowed.is_empty()
                && let Some(at) = mapped_at
            {
                settle(at);
            }
            self.type_batch(&map, &b, &spares, caps);
            if !b.borrowed.is_empty() {
                mapped_at = Some(Instant::now());
            }
        }
        self.typed_at = Instant::now();
        self.drain();
        if skipped > 0 {
            overdesk_proto::log::warn(format!("X11: {skipped} characters could not be typed"));
        }
    }

    /// The keyboard mapping, active group, whether Caps Lock is on, and whether Shift or Level3 (AltGr,
    /// on Mod5) is in effect: held here, by a peer, latched or locked. `None` if the server does not answer.
    fn typing_state(&mut self) -> Option<(KeyMap, usize, bool, bool)> {
        let map = key_map(&self.conn)?;
        let xkb_on = match self.xkb {
            Some(on) => on,
            None => *self.xkb.insert(has_xkb(&self.conn)?),
        };
        let state = xkb_on
            .then(|| self.conn.xkb_get_state(xkb::ID::USE_CORE_KBD.into()).ok()?.reply().ok())
            .flatten();
        let (group, caps, shifted) = state.map_or((0, false, false), |s| {
            (
                usize::from(u8::from(s.group)),
                u16::from(s.locked_mods) & 0x02 != 0,
                u16::from(s.mods) & 0x81 != 0, // Shift or Mod5, in effect from any source
            )
        });
        Some((map, group, caps, shifted))
    }

    /// Presses and releases `keycode`, holding Shift and AltGr around it as asked.
    fn tap(&mut self, keycode: u8, shift: bool, alt_gr: bool) {
        // shortcut: a Shift or AltGr the remote user already holds is let go by this release.
        let held: Vec<u32> = [(shift, 0xE1), (alt_gr, 0xE6)]
            .into_iter()
            .filter_map(|(on, code)| on.then_some(code))
            .collect();
        for &code in &held {
            self.key(code, true);
        }
        self.fake(xproto::KEY_PRESS_EVENT, keycode, 0, 0);
        self.fake(xproto::KEY_RELEASE_EVENT, keycode, 0, 0);
        for &code in held.iter().rev() {
            self.key(code, false);
        }
    }

    /// Taps the keys of `b`. Its borrowed characters are first mapped on `spares` (the xdotool way),
    /// one request per run of neighbouring keycodes, and each run is lent until `restore_spares` puts
    /// it back. With `caps` (Caps Lock on) a letter is mapped so that it keeps its case (see `spare_syms`).
    fn type_batch(&mut self, map: &KeyMap, b: &Batch, spares: &[u8], caps: bool) {
        let mut chars = b.borrowed.iter();
        for (first, count) in runs(&spares[..b.borrowed.len()]) {
            let syms: Vec<u32> = chars
                .by_ref()
                .take(usize::from(count))
                .flat_map(|&c| spare_syms(c, map.per, caps).0)
                .collect();
            for (keycode, written) in (first..=u8::MAX).zip(syms.chunks(map.per.max(1))) {
                match self.lent.iter_mut().find(|(k, _)| *k == keycode) {
                    Some((_, last)) => written.clone_into(last),
                    None => self.lent.push((keycode, written.to_vec())),
                }
            }
            self.set_mapping(count, first, map.per as u8, &syms);
        }
        for &(keycode, shift, alt_gr) in &b.taps {
            self.tap(keycode, shift, alt_gr);
        }
    }

    /// Maps `count` keycodes from `first` to `syms`, `per` keysyms each.
    fn set_mapping(&self, count: u8, first: u8, per: u8, syms: &[u32]) {
        self.check(self.conn.change_keyboard_mapping(count, first, per, syms));
        // The round trip makes the server apply it before the key events that follow.
        self.check(self.conn.get_input_focus().map(|c| c.reply()));
    }

    /// Puts the lent spare keycodes back if their taps have settled; else how long until they will
    /// have. `None` once nothing is lent. Never waits, so input that follows is not held up.
    pub fn spares_back(&mut self) -> Option<Duration> {
        if self.lent.is_empty() {
            return None;
        }
        let left = SETTLE.saturating_sub(self.typed_at.elapsed());
        if !left.is_zero() {
            return Some(left);
        }
        self.restore_spares();
        None
    }

    /// Puts every lent spare keycode back to no keysym, once its last taps have settled. A keycode a
    /// keymap reload has since given other keysyms is left alone (see `still_lent`).
    fn restore_spares(&mut self) {
        if self.lent.is_empty() {
            return;
        }
        settle(self.typed_at);
        let lent = std::mem::take(&mut self.lent);
        let Some(map) = key_map(&self.conn) else {
            // The keymap is server state and outlives this connection: put the spares back over a
            // fresh one, else they keep the lent keysyms until the next layout change.
            if let Ok((conn, _)) = connect()
                && let Some(map) = key_map(&conn)
            {
                for (first, count) in runs(&still_lent(&map, &lent)) {
                    let syms = vec![0; usize::from(count) * map.per];
                    let _ = conn.change_keyboard_mapping(count, first, map.per as u8, &syms);
                }
                let _ = conn.flush();
            }
            return;
        };
        for (first, count) in runs(&still_lent(&map, &lent)) {
            self.set_mapping(count, first, map.per as u8, &vec![0; usize::from(count) * map.per]);
        }
        self.drain();
    }

    /// Reads the events this connection got, which are only the MappingNotify each mapping change
    /// sends every client, and reloads the pointer map if it changed. Without the read they would
    /// pile up for the connection's life. It does not wait, unlike asking the server for its map.
    fn drain(&mut self) {
        let mut stale = false;
        while let Ok(Some(e)) = self.conn.poll_for_event() {
            stale |= matches!(e, Event::MappingNotify(m) if m.request == xproto::Mapping::POINTER);
        }
        if stale {
            self.button_map = pointer_map(&self.conn);
        }
    }

    /// Scrolls by `dx`, `dy` in `unit`s as wheel clicks (buttons 4/5 vertical, 6/7
    /// horizontal); trackpad pixels accumulate until a whole click is due. X11 has no
    /// scroll phases, so `_phase` is ignored.
    pub fn scroll(&mut self, dx: i32, dy: i32, unit: ScrollUnit, _phase: Phase) {
        let (dx, dy) = cap_scroll(dx, dy, unit);
        let (cx, cy) = self.scroll.feed(dx, dy, unit);
        for (clicks, up, down) in [(cy, 4, 5), (cx, 7, 6)] {
            self.wheel_clicks(if clicks > 0 { up } else { down }, clicks);
        }
    }

    /// Replays a pinch as Ctrl+wheel clicks (the zoom shortcut of browsers and editors);
    /// rotate and smart zoom have no public X11 equivalent and are ignored.
    pub fn gesture(&mut self, gesture: Gesture, _phase: Phase) {
        let Some(clicks) = pinch_notches(&mut self.pinch, gesture) else {
            return;
        };
        // Ctrl stays held only for these clicks, unless the remote user already holds it.
        let held = self.keys.contains(&CTRL_KEY);
        with_ctrl(self, held, Self::key, |s| {
            s.wheel_clicks(if clicks > 0 { 4 } else { 5 }, clicks)
        });
    }
}

// Last, as it may sleep: the remote user's keys and buttons must not stay down meanwhile.
tracked_injector!(Injector, drop, post = restore_spares);

/// How long to wait for the selection owner to answer `TARGETS`. This runs on each copy
/// event, so it stays short.
const TARGETS_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

/// True when `targets` (the atoms the owner offers) contains the password-manager `hint`.
fn offers_hint(targets: &[u32], hint: u32) -> bool {
    hint != 0 && targets.contains(&hint)
}

/// What the privacy check keeps between copy events: one connection, one hidden window
/// to receive answers on, and the atoms it needs.
struct Probe {
    /// The check's own connection.
    conn: RustConnection,
    /// Root window of the default screen, the parent of `win`.
    root: xproto::Window,
    /// Window the `TARGETS` answer is requested into; replaced after a question without an answer.
    win: xproto::Window,
    /// The `CLIPBOARD` atom.
    clipboard: u32,
    /// The `TARGETS` atom.
    targets: u32,
    /// The `x-kde-passwordManagerHint` atom, created at connect so it has its id before any owner
    /// names it: an owner that creates it only while answering then still names this id.
    hint: u32,
}

impl Probe {
    /// Connects, creates the answer window and interns the atoms (three requests in flight).
    fn new() -> Result<Self, LinuxError> {
        let (conn, root) = connect()?;
        let clipboard = conn.intern_atom(false, b"CLIPBOARD").map_err(x11)?;
        let targets = conn.intern_atom(false, b"TARGETS").map_err(x11)?;
        let hint = conn.intern_atom(false, b"x-kde-passwordManagerHint").map_err(x11)?;
        let win = conn.generate_id().map_err(x11)?;
        input_only_window(&conn, win, root)?;
        let clipboard = clipboard.reply().map_err(x11)?.atom;
        let targets = targets.reply().map_err(x11)?.atom;
        let hint = hint.reply().map_err(x11)?.atom;
        Ok(Self {
            conn,
            root,
            win,
            clipboard,
            targets,
            hint,
        })
    }

    /// Replaces the answer window, so a late answer to the last question cannot pass for one to the
    /// next: the new window has another id ([`is_answer`] compares it). A new connection would not do,
    /// because the server may give it the old one's ids. Goes out with the next question, so an
    /// owner that is only slow still finds the old window.
    fn renew_window(&mut self) -> Result<(), LinuxError> {
        let win = self.conn.generate_id().map_err(x11)?;
        input_only_window(&self.conn, win, self.root)?;
        self.conn.destroy_window(self.win).map_err(x11)?;
        self.win = win;
        Ok(())
    }

    /// Asks the CLIPBOARD owner for its `TARGETS` and reports whether it offers
    /// `x-kde-passwordManagerHint`; `None` when the owner did not answer in time or refused.
    fn query(&mut self) -> Result<Option<bool>, ReplyError> {
        let (conn, win) = (&self.conn, self.win);
        let (clipboard, targets, hint) = (self.clipboard, self.targets, self.hint);
        if conn.get_selection_owner(clipboard)?.reply()?.owner == NONE {
            return Ok(Some(false));
        }
        conn.convert_selection(win, clipboard, targets, targets, CURRENT_TIME)?;
        conn.flush()?;
        let deadline = std::time::Instant::now() + TARGETS_TIMEOUT;
        while std::time::Instant::now() < deadline {
            if let Some(Event::SelectionNotify(n)) = conn.poll_for_event()?
                && is_answer(&n, win, clipboard, targets)
            {
                if n.property == NONE {
                    return Ok(None); // refused: cannot tell
                }
                let reply = conn
                    .get_property(true, win, n.property, AtomEnum::ATOM, 0, 4096)?
                    .reply()?;
                // Presence of the target is the convention (Klipper, KeePassXC, Bitwarden set it
                // with the value "secret"); a copy that offers the target at all is not shared.
                return Ok(Some(targets_private(&reply, hint)));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(None)
    }
}

/// Whether `n` answers our `TARGETS` request; a late reply to an earlier, timed-out one (or to
/// another selection) must not be read as this one.
fn is_answer(n: &xproto::SelectionNotifyEvent, win: xproto::Window, selection: u32, target: u32) -> bool {
    n.requestor == win && n.selection == selection && n.target == target
}

/// True when the clipboard is marked private by the app that set it (it offers the
/// `x-kde-passwordManagerHint` target), so the copy must not leave this computer.
///
/// Failure policy: when the owner exists but does not answer in time (or refuses `TARGETS`)
/// the copy cannot be proven harmless, so this returns `true` and the copy is skipped; the
/// next copy event tries again. When the X server itself is unreachable (no connection can be
/// made, even a fresh one) it returns `false`:
/// the input adapter is dead then too, and failing closed would silently disable sharing
/// forever. An X protocol error or a malformed reply is a live server's answer, so it counts as
/// private.
pub fn clipboard_is_private() -> bool {
    /// The connection the check keeps between copy events, dropped when it fails.
    static CONN: Mutex<Option<Probe>> = Mutex::new(None);
    let mut slot = CONN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Twice: a kept connection that died (the server restarted) is replaced and asked again.
    for _ in 0..2 {
        if slot.is_none() {
            match Probe::new() {
                Ok(p) => *slot = Some(p),
                Err(_) => return false, // no DISPLAY, or X unreachable
            }
        }
        let Some(probe) = slot.as_mut() else {
            return false;
        };
        // What came since the last question answers nothing now.
        while matches!(probe.conn.poll_for_event(), Ok(Some(_))) {}
        match probe.query() {
            Ok(Some(private)) => return private,
            Ok(None) => {
                if probe.renew_window().is_err() {
                    *slot = None;
                }
                return true;
            }
            Err(e) => {
                *slot = None;
                if !connection_dead(&e) {
                    return true;
                }
            }
        }
    }
    true // a fresh connection died as well: the copy cannot be proven harmless
}

/// Whether `e` means the X connection is gone. An X protocol error (`BadWindow`, `BadAtom`)
/// is an answer from a live server, so it must not read as "not private".
fn connection_dead(e: &ReplyError) -> bool {
    matches!(e, ReplyError::ConnectionError(_))
}

/// Whether a `TARGETS` reply marks the copy private: it offers the hint, or it is not the
/// list of atoms (format 32, type ATOM) a well-behaved owner sends, so it cannot be proven safe.
fn targets_private(reply: &GetPropertyReply, hint: u32) -> bool {
    match reply.value32() {
        Some(mut v) if reply.type_ == u32::from(AtomEnum::ATOM) => v.any(|a| offers_hint(&[a], hint)),
        _ => true,
    }
}

/// Creates the 1x1 input-only window `win` under `root`: it exists to receive events or own a
/// selection and is never mapped.
fn input_only_window(conn: &impl Connection, win: u32, root: u32) -> Result<(), LinuxError> {
    conn.create_window(
        0,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )
    .map_err(x11)?;
    Ok(())
}

/// Calls `on_change` from a watcher thread each time the CLIPBOARD selection changes owner
/// (XFixes), which accompanies every copy. `None` if XFixes or the connection is unavailable.
/// Dropping the returned guard stops the thread.
pub fn watch_clipboard(on_change: Box<dyn Fn() + Send>) -> Option<ClipboardGuard> {
    let (conn, root) = connect().ok()?;
    let conn = Arc::new(conn);
    conn.xfixes_query_version(4, 0).ok()?.reply().ok()?;
    let clipboard = conn.intern_atom(false, b"CLIPBOARD").ok()?.reply().ok()?.atom;
    let win = conn.generate_id().ok()?;
    input_only_window(&conn, win, root).ok()?;
    conn.xfixes_select_selection_input(win, clipboard, SelectionEventMask::SET_SELECTION_OWNER)
        .ok()?
        .check()
        .ok()?;
    conn.flush().ok()?;
    let reader = conn.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::Builder::new()
        .name("overdesk-x11-clipboard".into())
        .spawn(move || {
            while let Ok(event) = reader.wait_for_event() {
                match event {
                    Event::XfixesSelectionNotify(_) => {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&on_change)).is_err() {
                            overdesk_proto::log::warn("X11: the clipboard change callback panicked");
                        }
                    }
                    // Only our own flag stops us; any X client can send a client message.
                    Event::ClientMessage(_) if stopped.load(Ordering::Acquire) => return,
                    _ => {}
                }
            }
            overdesk_proto::log::warn("X11: the clipboard watcher lost its connection and ended");
        })
        .ok()?;
    Some(ClipboardGuard {
        stop,
        conn,
        win,
        thread: Some(thread),
    })
}

/// A running clipboard watcher; dropping it stops and joins the watcher thread.
pub struct ClipboardGuard {
    /// Tells the thread that the next client message is the stop request.
    stop: Arc<AtomicBool>,
    /// The watcher's connection, used to wake the thread.
    conn: Arc<RustConnection>,
    /// The watcher's window, the target of the wake-up message.
    win: u32,
    /// The watcher thread; taken on drop.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        self.stop.store(true, Ordering::Release);
        let msg = ClientMessageEvent::new(32, self.win, AtomEnum::CARDINAL, [0; 5]);
        let _ = self.conn.send_event(false, self.win, EventMask::NO_EVENT, msg);
        let _ = self.conn.flush();
        let _ = thread.join();
    }
}

#[cfg(test)]
mod private_tests {
    use super::{connection_dead, is_answer, offers_hint, targets_private};
    use x11rb::errors::{ConnectionError, ReplyError};
    use x11rb::protocol::xproto::{AtomEnum, GetPropertyReply};
    #[test]
    fn only_a_reply_to_our_own_request_is_an_answer() {
        let n = x11rb::protocol::xproto::SelectionNotifyEvent {
            response_type: 31,
            sequence: 0,
            time: 0,
            requestor: 5,
            selection: 6,
            target: 7,
            property: 8,
        };
        assert!(is_answer(&n, 5, 6, 7));
        assert!(!is_answer(&n, 4, 6, 7));
        assert!(!is_answer(&n, 5, 9, 7));
        assert!(!is_answer(&n, 5, 6, 9));
    }

    #[test]
    fn hint_is_found_only_when_interned_and_offered() {
        assert!(offers_hint(&[10, 42, 7], 42));
        assert!(!offers_hint(&[10, 7], 42));
        assert!(!offers_hint(&[0, 7], 0)); // atom 0 = never interned
    }

    fn reply(format: u8, type_: u32, atoms: &[u32]) -> GetPropertyReply {
        GetPropertyReply {
            format,
            sequence: 0,
            length: 0,
            type_,
            bytes_after: 0,
            value_len: atoms.len() as u32,
            value: atoms.iter().flat_map(|a| a.to_ne_bytes()).collect(),
        }
    }

    #[test]
    fn malformed_targets_replies_read_as_private() {
        let atom = u32::from(AtomEnum::ATOM);
        assert!(targets_private(&reply(32, atom, &[10, 42]), 42));
        assert!(!targets_private(&reply(32, atom, &[10, 7]), 42));
        assert!(targets_private(&reply(8, atom, &[]), 42)); // wrong format
        assert!(targets_private(&reply(32, u32::from(AtomEnum::STRING), &[10]), 42)); // wrong type
        assert!(targets_private(&reply(0, 0, &[]), 42)); // property missing
    }

    #[test]
    fn only_a_dead_connection_fails_open() {
        assert!(connection_dead(&ReplyError::ConnectionError(
            ConnectionError::UnknownError
        )));
    }
}
