// SPDX-License-Identifier: AGPL-3.0-only
//! Pure Wayland logic: session detection, barrier planning, the capture state machine
//! (enabled, activated, released) and pointer/scroll translation. No D-Bus or libei here, so
//! everything is tested on every OS; `wayland` does the I/O.

use std::time::{Duration, Instant};

use overdesk_proto::{Button, Phase, ScrollUnit};

use super::keymap::keycode_to_code;
use crate::input::{Captured, EscapeChord, Neighbours, Notches, Rect, Subpixel};

/// How long an activation may stay unclaimed. The engine answers an edge crossing with
/// `set_swallow(true)` at once; no answer means it ignored the crossing (no neighbour on that
/// stretch of the edge, or a local button is held), so capture is handed back.
pub(crate) const ARBITRATION_MS: u64 = 400;
/// Relative motion that surely reaches the homing corner (see `home_corner`), used to find the pointer when its
/// position is unknown.
pub const HOME: f64 = 32768.0;
/// Requests the injection queue holds; past it input is dropped instead of piling up behind a
/// slow portal. Only text waits for room (see [`room_for_text`]).
pub const QUEUE: usize = 256;
/// Queue slots only releases may use, so letting go of a key or button always finds room.
pub const RESERVE: usize = 64;
/// Barrier ids are fixed per edge (index + 1) so an activation maps back to its edge.
const EDGES: [Edge; 4] = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];

/// The display server family of this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// A native Wayland session: use the portals.
    Wayland,
    /// Xorg: use XInput2 and XTest.
    X11,
}

/// Chooses the backend from `WAYLAND_DISPLAY` and `XDG_SESSION_TYPE`.
pub fn session_kind(wayland_display: Option<&str>, session_type: Option<&str>) -> SessionKind {
    if wayland_display.is_some_and(|v| !v.is_empty()) || session_type == Some("wayland") {
        SessionKind::Wayland
    } else {
        SessionKind::X11
    }
}

/// Whether Wayland input works on the OS named by `std::env::consts::OS`: OpenBSD has no
/// xdg-desktop-portal with InputCapture or RemoteDesktop, so it is X11 only.
pub fn wayland_supported_on(os: &str) -> bool {
    os != "openbsd"
}

/// The error text when the portals fail on Wayland: names the cause and says why X11 is not
/// used instead (it only reaches XWayland windows).
pub fn portal_unavailable(reason: &str, display: Option<&str>) -> String {
    let x = if display.is_some_and(|d| !d.is_empty()) {
        "XWayland (DISPLAY) exists, but X11 input only reaches XWayland windows, so Overdesk does not fall back to it"
    } else {
        "there is no XWayland (DISPLAY) to fall back to"
    };
    format!(
        "Wayland input portals unavailable ({reason}); {x}. Needs xdg-desktop-portal with InputCapture and RemoteDesktop (GNOME 46+, Plasma 6.1+)"
    )
}

/// Drops the zones with no pixel; left in, they would shift every edge, box and corner worked out
/// from the list, and clamping to one has nothing to land on.
pub fn drop_empty(zones: &mut Vec<Rect>) {
    zones.retain(|z| z.w > 0 && z.h > 0);
}

/// Whether the pixel at `p` is inside `z`.
fn contains(z: &Rect, p: (f64, f64)) -> bool {
    p.0 >= f64::from(z.x) && p.0 < z.right() as f64 && p.1 >= f64::from(z.y) && p.1 < z.bottom() as f64
}

/// The nearest point inside `z`.
fn clamp(z: &Rect, p: (f64, f64)) -> (f64, f64) {
    (
        p.0.clamp(f64::from(z.x), (z.right() - 1) as f64),
        p.1.clamp(f64::from(z.y), (z.bottom() - 1) as f64),
    )
}

/// The engine's screen: the bounding box of every zone, as a [`Rect`]. `None` without zones.
/// The zones need not fill it; see [`crate::input::box_relative`] and the engine's monitors.
pub(crate) fn desk_bounds(zones: &[Rect]) -> Option<Rect> {
    Rect::bounding(zones)
}

/// A box corner pixel that lies on a zone (an L-shaped layout may have none at its top-left),
/// relative to the box; top-left if the zones touch none (a plus shape). Pointer homing runs into
/// this corner, and compositors count injected motion against our own barriers, so the corner with
/// the fewest guarded edges (see [`plan_barriers`]) wins; of equals the first of top-left,
/// top-right, bottom-left, bottom-right.
///
/// shortcut: with neighbours on two opposite edges every corner has a guarded edge, so homing can
/// still start a capture, which ends after [`ARBITRATION_MS`].
fn home_corner(zones: &[Rect], neighbours: Neighbours) -> (f64, f64) {
    let Some(b) = desk_bounds(zones) else { return (0.0, 0.0) };
    let (r, d) = (f64::from(b.w) - 1.0, f64::from(b.h) - 1.0);
    let [left, right, top, bottom] = neighbours.unwrap_or_default();
    [
        (0.0, 0.0, [left, top]),
        (r, 0.0, [right, top]),
        (0.0, d, [left, bottom]),
        (r, d, [right, bottom]),
    ]
    .into_iter()
    .filter(|&(x, y, _)| {
        let p = (x + f64::from(b.x), y + f64::from(b.y));
        zones.iter().any(|z| contains(z, p))
    })
    .min_by_key(|(.., guarded)| guarded.iter().filter(|g| **g).count())
    .map_or((0.0, 0.0), |(x, y, _)| (x, y))
}

/// Nearest point of any zone to `p`: `p` itself when inside one.
pub(crate) fn clamp_to_zones(zones: &[Rect], p: (f64, f64)) -> (f64, f64) {
    if zones.iter().any(|z| contains(z, p)) {
        return p;
    }
    let dist = |q: &(f64, f64)| (q.0 - p.0).powi(2) + (q.1 - p.1).powi(2);
    zones
        .iter()
        .map(|z| clamp(z, p))
        .min_by(|a, b| dist(a).total_cmp(&dist(b)))
        .unwrap_or(p)
}

/// A screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// Left edge.
    Left,
    /// Right edge.
    Right,
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
}

impl Edge {
    /// The base barrier id of this edge (1..=4, never zero as the portal requires). An edge
    /// split over several zone runs adds multiples of 4 for the extra barriers.
    pub fn barrier_id(self) -> u32 {
        EDGES.iter().position(|e| *e == self).map_or(1, |i| i as u32 + 1)
    }

    /// The edge a barrier id belongs to, whichever run of that edge it guards.
    pub fn from_barrier_id(id: u32) -> Option<Self> {
        EDGES.get((usize::try_from(id).ok()?.checked_sub(1)?) % 4).copied()
    }

    /// Outward unit motion across this edge.
    fn outward(self) -> (i32, i32) {
        match self {
            Edge::Left => (-1, 0),
            Edge::Right => (1, 0),
            Edge::Top => (0, -1),
            Edge::Bottom => (0, 1),
        }
    }
}

/// One pointer barrier request: a line on a zone edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    /// Edge it guards.
    pub edge: Edge,
    /// Portal barrier id: [`Edge::barrier_id`] plus 4 per further zone on the same edge.
    pub id: u32,
    /// Start x, inclusive.
    pub x1: i32,
    /// Start y, inclusive.
    pub y1: i32,
    /// End x, inclusive.
    pub x2: i32,
    /// End y, inclusive.
    pub y2: i32,
}

/// Barriers on the outer edges of the bounding box `desk`, only where a zone's own edge lies
/// on it (the portal denies barriers elsewhere). Each zone there gets a barrier of its own along its
/// whole edge: the portal denies one that spans two zones. Edges between neighbouring zones are never on the box edge.
/// `neighbours` says which box edges (left, right, top, bottom) have a neighbouring screen: a
/// barrier on any other would only freeze the pointer while the engine ignores the crossing.
/// `None` (no session) guards none.
pub fn plan_barriers(desk: Rect, zones: &[Rect], neighbours: Neighbours) -> Vec<Barrier> {
    let (x, y) = (i64::from(desk.x), i64::from(desk.y));
    let (r, b) = (desk.right(), desk.bottom());
    let mut out = Vec::new();
    for (edge, wanted) in EDGES.into_iter().zip(neighbours.unwrap_or_default()) {
        if !wanted {
            continue;
        }
        // (start, end) of each zone's span along this edge, for zones lying on it.
        let mut spans: Vec<(i64, i64)> = zones
            .iter()
            .filter_map(|z| match edge {
                Edge::Left => (i64::from(z.x) == x).then_some((i64::from(z.y), z.bottom())),
                Edge::Right => (z.right() == r).then_some((i64::from(z.y), z.bottom())),
                Edge::Top => (i64::from(z.y) == y).then_some((i64::from(z.x), z.right())),
                Edge::Bottom => (z.bottom() == b).then_some((i64::from(z.x), z.right())),
            })
            .collect();
        spans.sort_unstable();
        for (i, (s0, s1)) in spans.into_iter().enumerate() {
            let (s0, s1) = (s0 as i32, (s1 - 1) as i32);
            // Right and bottom barriers sit on the line just past the box, as the portal docs show.
            let (x1, y1, x2, y2) = match edge {
                Edge::Left => (desk.x, s0, desk.x, s1),
                Edge::Right => (r as i32, s0, r as i32, s1),
                Edge::Top => (s0, desk.y, s1, desk.y),
                Edge::Bottom => (s0, b as i32, s1, b as i32),
            };
            out.push(Barrier {
                edge,
                id: edge.barrier_id() + 4 * i as u32,
                x1,
                y1,
                x2,
                y2,
            });
        }
    }
    out
}

/// The desk box's edge nearest `p`; the fallback when the compositor cannot say which
/// barrier fired.
fn nearest_edge(z: Rect, p: (f64, f64)) -> Edge {
    let d = [
        p.0 - f64::from(z.x),
        z.right() as f64 - p.0,
        p.1 - f64::from(z.y),
        z.bottom() as f64 - p.1,
    ];
    let i = (0..4).min_by(|a, b| d[*a].total_cmp(&d[*b])).unwrap_or(0);
    EDGES[i]
}

/// Pointer buttons and their evdev codes (BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA).
const EVDEV_BUTTONS: [(Button, u32); 5] = [
    (Button::Left, 0x110),
    (Button::Right, 0x111),
    (Button::Middle, 0x112),
    (Button::Back, 0x113),
    (Button::Forward, 0x114),
];

/// Evdev code of a pointer button to the Overdesk button, `None` for others.
pub(crate) fn button_from_evdev(code: u32) -> Option<Button> {
    EVDEV_BUTTONS.iter().find(|e| e.1 == code).map(|e| e.0)
}

/// The evdev code for an Overdesk button.
pub fn evdev_from_button(button: Button) -> u32 {
    EVDEV_BUTTONS.iter().find(|e| e.0 == button).map_or(0x110, |e| e.1)
}

/// An input to the capture machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Barriers are set and capture is enabled; these are the zones now.
    Armed(Vec<Rect>),
    /// The compositor started capture.
    Activated {
        /// Activation id to release with.
        id: u32,
        /// Cursor position at activation, compositor coordinates.
        pos: (f32, f32),
        /// The barrier that fired, if known.
        barrier: Option<u32>,
    },
    /// The compositor ended capture.
    Deactivated(Option<u32>),
    /// The compositor disabled the session: barriers must be set again.
    Disabled,
    /// The zones or the edges to guard changed: barriers must be set again.
    ZonesChanged,
    /// The engine turned swallowing on or off.
    Swallow(bool),
    /// Periodic clock tick.
    Tick,
    /// Relative motion from EIS.
    Motion(f64, f64),
    /// A button edge from EIS (evdev code).
    Button(u32, bool),
    /// A key edge from EIS (evdev code). GNOME and KDE send auto-repeat as further presses of the held
    /// key, so no repeat timer is needed here.
    Key(u32, bool),
    /// Smooth scroll from EIS, positive down and right.
    ScrollSmooth(f64, f64),
    /// Discrete scroll from EIS in 1/120 notches, positive down and right.
    ScrollDiscrete(i32, i32),
    /// The portal session or EIS connection died.
    Failed,
}

/// What the I/O layer must do for the machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// Send this to the engine.
    Emit(Captured),
    /// Tell the injector where the cursor will be when the activation is released (relative to
    /// the desk box): it only moves the pointer relatively.
    Landing((f64, f64)),
    /// Release the activation with a cursor hint.
    Release {
        /// Activation to end.
        id: u32,
        /// Hint in compositor coordinates.
        at: (f64, f64),
    },
    /// Disable capture, set barriers and enable it again, then report [`Input::Armed`].
    Rearm,
}

/// A running activation.
#[derive(Debug)]
struct Active {
    /// Activation id.
    id: u32,
    /// Where to put the cursor on release, compositor coordinates.
    release_at: (f64, f64),
    /// Dead-reckoned cursor, compositor coordinates.
    pos: (f64, f64),
    /// Whether the engine claimed the activation.
    swallowing: bool,
    /// Clock reading at activation.
    since_ms: u64,
    /// Keys and buttons that came before the engine's claim, sent when it claims (presses at most
    /// [`PENDING_MAX`]); dropped with the activation if it never does.
    pending: Vec<Captured>,
}

/// How many keys and buttons wait for the engine's claim.
const PENDING_MAX: usize = 32;

impl Active {
    /// Sends `c` on (`forward`, the engine has claimed), or keeps it for the claim.
    fn forward_or_hold(&mut self, forward: bool, c: Captured, out: &mut Vec<Out>) {
        if forward {
            out.push(Out::Emit(c));
        } else if self.pending.len() < PENDING_MAX
            // A release is always kept: dropping one whose press is held would stick the key.
            || matches!(c, Captured::Key { pressed: false, .. } | Captured::Button { pressed: false, .. })
        {
            self.pending.push(c);
        }
    }
}

/// What the machine is given when the engine's wishes change: swallowing is now `on`, and the edges
/// to guard did or did not change (`edges_changed`). New barriers end any capture, so it is released
/// first, which puts the cursor back inside the edge; only then can the machine answer an `on` that
/// nothing captures any more.
pub fn wishes(on: bool, edges_changed: bool) -> impl Iterator<Item = Input> {
    let all = if edges_changed {
        [
            Some(Input::Swallow(false)),
            Some(Input::ZonesChanged),
            on.then_some(Input::Swallow(true)),
        ]
    } else {
        [Some(Input::Swallow(on)), None, None]
    };
    all.into_iter().flatten()
}

/// Where the capture is in its life.
#[derive(Debug, Default)]
enum State {
    /// Barriers are not set; waiting for [`Input::Armed`].
    #[default]
    Disarmed,
    /// Armed and waiting for a barrier crossing.
    Idle,
    /// Capturing.
    Active(Active),
}

/// The capture state machine. Feed it [`Input`], perform the returned [`Out`].
#[derive(Debug, Default)]
pub struct Machine {
    /// Current state.
    state: State,
    /// Zones from the last arming.
    zones: Vec<Rect>,
    /// Bounding box of all zones: the engine's screen.
    primary: Option<Rect>,
    /// Escape chord detector; tracks keys even while idle, so a chord held across the crossing
    /// counts. Cleared when the capture is disarmed or fails.
    chord: EscapeChord,
    /// Rounds motion to whole pixels.
    motion: Subpixel,
    /// Rounds smooth scroll to whole pixels.
    scroll: Subpixel,
}

impl Machine {
    /// Whether a capture is running.
    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Active(_))
    }

    /// Ends the activation (if any) and returns the release request.
    fn release(&mut self) -> Option<Out> {
        // Checked before leaving Active, so an unknown desk box never drops the activation unreleased.
        self.primary?;
        if !self.is_active() {
            return None;
        }
        let State::Active(a) = std::mem::replace(&mut self.state, State::Idle) else {
            return None;
        };
        // Releases after capture ends are never seen, so a held set kept across sessions
        // would make the next Esc stale instead of fresh.
        self.chord = EscapeChord::default();
        Some(Out::Release {
            id: a.id,
            at: a.release_at,
        })
    }

    /// Where the cursor will be when the running activation is released.
    fn landing(&self) -> Option<Out> {
        let (Some(z), State::Active(a)) = (self.primary, &self.state) else {
            return None;
        };
        Some(Out::Landing((
            a.release_at.0 - f64::from(z.x),
            a.release_at.1 - f64::from(z.y),
        )))
    }

    /// Position relative to the desk box, as the engine wants it.
    fn local(&self, p: (f64, f64)) -> (i32, i32) {
        let z = self.primary.unwrap_or(Rect::whole(0, 0));
        (
            (p.0 - f64::from(z.x)).round() as i32,
            (p.1 - f64::from(z.y)).round() as i32,
        )
    }

    /// Clock time the machine next needs an [`Input::Tick`], or `None` when it needs none:
    /// only an unclaimed activation times out, so an idle capture sleeps until an event.
    pub fn next_deadline(&self) -> Option<u64> {
        match &self.state {
            State::Active(a) if !a.swallowing => Some(a.since_ms.saturating_add(ARBITRATION_MS)),
            _ => None,
        }
    }

    /// Handles one input at clock time `now_ms`, appending what to do to `out`.
    pub fn step_into(&mut self, now_ms: u64, input: Input, out: &mut Vec<Out>) {
        match input {
            Input::Armed(mut zones) => {
                drop_empty(&mut zones);
                self.primary = desk_bounds(&zones);
                self.zones = zones;
                if !self.is_active() {
                    self.state = State::Idle;
                }
            }
            Input::Activated { id, pos, barrier } => self.activate(now_ms, id, pos, barrier, out),
            Input::Deactivated(id) => {
                if let State::Active(a) = &self.state
                    && id.is_none_or(|i| i == a.id)
                {
                    // The compositor ended it, not us: the engine must come back local.
                    let swallowing = a.swallowing;
                    self.state = State::Idle;
                    self.chord = EscapeChord::default();
                    if swallowing {
                        out.push(Out::Emit(Captured::Escape));
                    }
                }
            }
            Input::Disabled | Input::ZonesChanged => {
                if self.is_active() {
                    out.push(Out::Emit(Captured::Escape));
                }
                self.state = State::Disarmed;
                self.chord = EscapeChord::default();
                out.push(Out::Rearm);
            }
            Input::Swallow(true) => match &mut self.state {
                State::Active(a) => {
                    a.swallowing = true;
                    out.extend(a.pending.drain(..).map(Out::Emit));
                }
                // Nothing is captured, so the engine cannot drive a peer: send it back.
                _ => out.push(Out::Emit(Captured::Escape)),
            },
            Input::Swallow(false) => out.extend(self.release()),
            Input::Tick => {
                if let State::Active(a) = &self.state
                    && !a.swallowing
                    && now_ms.saturating_sub(a.since_ms) >= ARBITRATION_MS
                {
                    // Again: a peer driving this computer went on moving the tracked position, but the
                    // compositor kept the cursor still.
                    out.extend(self.landing());
                    out.extend(self.release());
                }
            }
            Input::Failed => {
                self.state = State::Disarmed;
                self.chord = EscapeChord::default();
                out.push(Out::Emit(Captured::Escape));
            }
            captured => self.captured(captured, out),
        }
    }

    /// Starts an activation: reports the crossing to the engine as an outward push at the
    /// edge, which is what a local cursor stopping at that edge looks like to it.
    fn activate(&mut self, now_ms: u64, id: u32, pos: (f32, f32), barrier: Option<u32>, out: &mut Vec<Out>) {
        let (Some(z), State::Idle | State::Active(_)) = (self.primary, &self.state) else {
            return;
        };
        // A new activation over a swallowing one would otherwise drop it silently, leaving
        // the engine driving a peer that nothing captures.
        if matches!(&self.state, State::Active(a) if a.swallowing) {
            out.push(Out::Emit(Captured::Escape));
        }
        let p = (f64::from(pos.0), f64::from(pos.1));
        let edge = barrier
            .and_then(Edge::from_barrier_id)
            .unwrap_or_else(|| nearest_edge(z, p));
        let (ox, oy) = edge.outward();
        // Pin to the box edge, then to the nearest zone point: on a non-rectangular layout the
        // crossing row may fall outside every zone.
        let pinned = match edge {
            Edge::Left => (f64::from(z.x), p.1),
            Edge::Right => ((z.right() - 1) as f64, p.1),
            Edge::Top => (p.0, f64::from(z.y)),
            Edge::Bottom => (p.0, (z.bottom() - 1) as f64),
        };
        let entry = clamp_to_zones(&self.zones, pinned);
        // Release one pixel inside the edge so the cursor does not re-trigger the barrier.
        let release_at = (entry.0 - f64::from(ox), entry.1 - f64::from(oy));
        self.motion = Subpixel::default();
        self.scroll = Subpixel::default();
        let (x, y) = self.local(entry);
        self.state = State::Active(Active {
            id,
            release_at,
            pos: entry,
            swallowing: false,
            since_ms: now_ms,
            pending: Vec::new(),
        });
        // Before the engine hears of the crossing: its move home goes to the injector thread, and may
        // overtake the release.
        out.extend(self.landing());
        out.push(Out::Emit(Captured::Moved { dx: ox, dy: oy, x, y }));
    }

    /// Handles EIS input events; only meaningful while active.
    fn captured(&mut self, input: Input, out: &mut Vec<Out>) {
        let State::Active(a) = &mut self.state else {
            // Keep the held set current so keys already down at the crossing count.
            if let Input::Key(evdev, pressed) = input
                && let Some(code) = evdev.checked_add(8).and_then(keycode_to_code)
            {
                self.chord.key(code, pressed);
            }
            return;
        };
        let forward = a.swallowing;
        match input {
            Input::Motion(dx, dy) => {
                let (ix, iy) = self.motion.feed(dx, dy);
                a.pos = clamp_to_zones(&self.zones, (a.pos.0 + dx, a.pos.1 + dy));
                let pos = a.pos;
                if forward && (ix, iy) != (0, 0) {
                    let (x, y) = self.local(pos);
                    out.push(Out::Emit(Captured::Moved { dx: ix, dy: iy, x, y }));
                }
            }
            Input::Button(code, pressed) => {
                if let Some(button) = button_from_evdev(code) {
                    a.forward_or_hold(forward, Captured::Button { button, pressed }, out);
                }
            }
            Input::Key(evdev, pressed) => {
                // X11 keycodes are evdev + 8, which the shared table is keyed by.
                let Some(code) = evdev.checked_add(8).and_then(keycode_to_code) else {
                    return;
                };
                if self.chord.key(code, pressed) {
                    out.extend(self.release());
                    out.push(Out::Emit(Captured::Escape));
                } else {
                    a.forward_or_hold(forward, Captured::Key { code, pressed }, out);
                }
            }
            Input::ScrollSmooth(dx, dy) => {
                let (sx, sy) = self.scroll.feed(dx, -dy);
                if forward && (sx, sy) != (0, 0) {
                    out.push(Out::Emit(Captured::Scroll {
                        dx: sx,
                        dy: sy,
                        unit: ScrollUnit::Pixel,
                        phase: Phase::None,
                    }));
                }
            }
            Input::ScrollDiscrete(dx, dy) if forward => {
                out.push(Out::Emit(Captured::Scroll {
                    dx,
                    dy: dy.saturating_neg(),
                    unit: ScrollUnit::Notch120,
                    phase: Phase::None,
                }));
            }
            _ => {}
        }
    }
}

/// Tracks where the injected pointer is. The RemoteDesktop path only moves it relatively, so
/// absolute targets from the engine become deltas from the last known position.
#[derive(Debug, Default)]
pub struct Pointer {
    /// Last known position relative to the desk box, `None` until learned.
    pos: Option<(f64, f64)>,
    /// Box corner the pointer is driven into when its position is unknown; see `home_corner`.
    home: (f64, f64),
    /// The smallest position moved to: 1 across a guarded left or top edge, else 0. Those barriers lie
    /// on the first pixel itself, and GNOME starts a capture for a move that only ends on one.
    min: (f64, f64),
}

impl Pointer {
    /// Takes the zones and guarded edges the barriers are planned from (see [`plan_barriers`]), so
    /// that injected motion keeps off the barriers.
    pub fn set_desk(&mut self, zones: &[Rect], neighbours: Neighbours) {
        self.home = home_corner(zones, neighbours);
        let [left, _, top, _] = neighbours.unwrap_or_default();
        self.min = (f64::from(u8::from(left)), f64::from(u8::from(top)));
    }

    /// Records a position learned elsewhere (see [`Out::Landing`]).
    pub fn set(&mut self, p: (f64, f64)) {
        self.pos = Some(p);
    }

    /// Forgets the position (a move was lost), so the next move homes again.
    pub fn forget(&mut self) {
        self.pos = None;
    }

    /// The last known position.
    pub fn get(&self) -> Option<(f64, f64)> {
        self.pos
    }

    /// Appends to `moves` the relative moves that bring the pointer to `(x, y)`. With no known position it first
    /// homes to the corner found by [`Pointer::set_desk`] (see `home_corner`; the compositor
    /// clamps there), then moves from there.
    pub fn move_to(&mut self, x: f64, y: f64, moves: &mut Vec<(f64, f64)>) {
        let (x, y) = (x.max(self.min.0), y.max(self.min.1));
        let from = self.pos.unwrap_or_else(|| {
            let toward = |c: f64| if c > 0.0 { HOME } else { -HOME };
            moves.push((toward(self.home.0), toward(self.home.1)));
            self.home
        });
        if (x - from.0, y - from.1) != (0.0, 0.0) {
            moves.push((x - from.0, y - from.1));
        }
        self.pos = Some((x, y));
    }
}

/// Whether a piece of `chars` characters (a press and a release each) fits with `free` slots left
/// without touching the reserve. It is queued whole or not at all, so a word is never typed with
/// holes in it.
fn text_fits(chars: usize, free: usize) -> bool {
    chars == 0 || free >= RESERVE + 2 * chars
}

/// Blocks until a piece of `chars` characters fits in the queue, at most `bound`; false when it
/// never did. `free` gives the slots left, or `None` once the portal task has ended, which no wait
/// can mend.
pub fn room_for_text(chars: usize, bound: Duration, free: impl Fn() -> Option<usize>) -> bool {
    /// About one portal call, after which there may be room.
    const POLL: Duration = Duration::from_millis(2);
    let start = Instant::now();
    loop {
        match free() {
            n if text_fits(chars, n.unwrap_or(0)) => return true,
            Some(_) if start.elapsed() < bound => std::thread::sleep(POLL),
            _ => return false,
        }
    }
}

/// One scroll request for the RemoteDesktop portal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollOut {
    /// Smooth scroll in pixels, positive down and right.
    Smooth(f64, f64),
    /// Wheel steps on one axis, positive down or right.
    Steps {
        /// `true` for the horizontal axis.
        horizontal: bool,
        /// Whole notches.
        steps: i32,
    },
}

/// Translates an Overdesk scroll (positive up and right) into portal requests appended to `out`: pixels stay
/// smooth, notches become whole discrete steps with the remainder carried in `notches`.
pub fn scroll_out(notches: &mut Notches, dx: i32, dy: i32, unit: ScrollUnit, out: &mut Vec<ScrollOut>) {
    match unit {
        ScrollUnit::Pixel => out.push(ScrollOut::Smooth(f64::from(dx), -f64::from(dy))),
        ScrollUnit::Notch120 => {
            let (cx, cy) = notches.feed(dx, dy, unit);
            out.extend(
                [(true, cx), (false, -cy)]
                    .into_iter()
                    .filter(|(_, s)| *s != 0)
                    .map(|(horizontal, s)| ScrollOut::Steps { horizontal, steps: s }),
            );
        }
    }
}

/// MIME type a password manager adds to its copy (the KDE convention, same as the X11 target).
pub const PRIVATE_HINT: &str = "x-kde-passwordManagerHint";

/// True when the offered MIME types include the private-copy hint.
pub fn offers_private_hint<S: AsRef<str>>(mimes: &[S]) -> bool {
    mimes.iter().any(|m| m.as_ref() == PRIVATE_HINT)
}

#[cfg(test)]
mod tests;
