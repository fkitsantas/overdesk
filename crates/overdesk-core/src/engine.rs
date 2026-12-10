// SPDX-License-Identifier: AGPL-3.0-only
//! The Desk engine: one I/O-free state machine per device. The daemon feeds it events
//! (local capture, peer messages, connection loss) and performs the actions it returns.
//!
//! ```text
//!  Local ──cursor crosses an edge──▶ Driving ──crosses back / Escape / peer lost / peer takes over──▶ Local
//!  Local ──Focus{me} from the peer──▶ Driven ──user touches this device / peer moves away / peer lost──▶ Local
//! ```
//! Exiting Driving releases keys held on the peer and stops swallowing; when the peer is lost nothing
//! is sent, since there is no one to send to. Exiting Driven always releases everything injected
//! here. The engine knows this computer and one peer.

use overdesk_proto::{Button, Control, Desk, Gesture, Motion, Os, PeerId, Phase, ScrollUnit, SeqGate};

mod guard;
#[doc(hidden)]
pub use guard::{Held, LocalGuard};

use crate::{LayoutError, Move, Rect, Switcher, desk_sides, exit_push, remap_key, snap_to_monitors};

/// After the source of input changes, it holds for this long, so two people bumping
/// two mice don't fight over the cursor.
pub const TAKEOVER_HOLD_MS: u64 = 300;
/// After a local key or button press, deliberate local motion or a local takeover, a peer's `Focus`
/// naming this device is refused (and the peer told) for this long, so a peer cannot re-grab focus
/// right after the user takes it back.
pub(crate) const REFOCUS_COOLDOWN_MS: u64 = 1000;
/// A held local button refuses a peer's `Focus` only while the user did something here within
/// this long, so a release the capture hook lost cannot refuse every hand-off until someone
/// clicks on this device. A drag in motion keeps it fresh.
pub(crate) const HELD_REFUSE_MS: u64 = 10_000;
/// Ceiling of the refocus cooldown once the peer keeps re-grabbing focus inside it.
pub(crate) const REFOCUS_COOLDOWN_MAX_MS: u64 = 5000;
/// Local motion smaller than this (|dx| + |dy|) within [`TAKEOVER_WINDOW_MS`] is jitter: not a
/// takeover while driven, and not the user at the mouse while local.
pub(crate) const TAKEOVER_MIN_MOVE: u64 = 3;
/// Local motion is summed over windows this long, so sparse sensor noise never adds up.
pub(crate) const TAKEOVER_WINDOW_MS: u64 = 500;

/// Input from this device's own hardware, as the daemon captured it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Local {
    /// Motion; `x`, `y` are where the OS cursor is, local to this device's screen.
    Move {
        /// Relative horizontal motion in logical pixels, not limited by the screen edge.
        dx: i32,
        /// Relative vertical motion in logical pixels, not limited by the screen edge.
        dy: i32,
        /// OS cursor x after the move, local to this device's screen.
        x: i32,
        /// OS cursor y after the move, local to this device's screen.
        y: i32,
    },
    /// A button on this device's own pointing hardware changed state.
    Button {
        /// Button that changed state.
        button: Button,
        /// `true` for press, `false` for release.
        pressed: bool,
    },
    /// A key on this device's own keyboard changed state.
    Key {
        /// Usage page selector ORed with the HID usage id; see [`overdesk_proto::PAGE_KEYBOARD`].
        code: u32,
        /// `true` for key-down, `false` for key-up.
        pressed: bool,
    },
    /// Scroll input from this device's own hardware.
    Scroll {
        /// Horizontal delta in `unit`s.
        dx: i32,
        /// Vertical delta in `unit`s.
        dy: i32,
        /// Unit of `dx` and `dy`.
        unit: ScrollUnit,
        /// Position of this event within a continuous scroll.
        phase: Phase,
    },
    /// A trackpad gesture from this device's own hardware. This engine drops gestures; only Overdesk Pro uses them.
    Gesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture.
        phase: Phase,
    },
}

/// Input the daemon feeds into [`Engine::handle_into`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Input from this device's own hardware.
    Local(Local),
    /// The failsafe chord: input is already back locally; tidy up the rest.
    Escape,
    /// A control-lane message from the authenticated peer.
    Peer(Control),
    /// A motion-lane datagram from the authenticated peer.
    PeerMotion(Motion),
    /// The connection to the peer closed or timed out.
    PeerLost,
}

/// What the platform must do to this device's input; the part of an [`Action`] that is
/// performed here rather than sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inject {
    /// Move the cursor to `x`, `y` local to this device's screen.
    Move {
        /// Target x in logical coordinates local to this device's screen.
        x: i32,
        /// Target y in logical coordinates local to this device's screen.
        y: i32,
    },
    /// Move the cursor by `dx`, `dy` from where it is when this is performed, stopping at the
    /// monitors' edges. For a sender that does not know where the cursor is; the engine always
    /// does, and uses [`Inject::Move`].
    MoveBy {
        /// Horizontal step in logical units, positive to the right.
        dx: i32,
        /// Vertical step in logical units, positive downwards.
        dy: i32,
    },
    /// Press or release a button at the current cursor position.
    Button {
        /// Button to press or release.
        button: Button,
        /// `true` for press, `false` for release.
        pressed: bool,
    },
    /// A key event, already remapped for this device's OS.
    Key {
        /// Usage page selector ORed with the HID usage id.
        code: u32,
        /// `true` for key-down, `false` for key-up.
        pressed: bool,
    },
    /// Type `text`: the sender's own layout already produced it ([`Control::KeyText`]), for
    /// a receiver with no keyboard of its own. Desktop adapters type it.
    Text {
        /// Each character passes [`overdesk_proto::key_text_is_valid`]; the whole may be longer than a
        /// `KeyText` (the desktop adapters type up to 64 characters).
        text: String,
    },
    /// A scroll event.
    Scroll {
        /// Horizontal delta in `unit`s.
        dx: i32,
        /// Vertical delta in `unit`s.
        dy: i32,
        /// Unit of `dx` and `dy`.
        unit: ScrollUnit,
        /// Position of this event within a continuous scroll.
        phase: Phase,
    },
    /// A trackpad gesture.
    Gesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture.
        phase: Phase,
    },
    /// Release every key and button injected on this device.
    ReleaseAll,
}

/// Side effect the daemon must perform, in order, after [`Engine::handle_into`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Send a message to the peer on the control lane.
    Send(Control),
    /// Send a datagram to the peer on the motion lane.
    SendMotion(Motion),
    /// Consume local input instead of delivering it to local apps.
    Swallow(bool),
    /// Have the platform inject input on this device.
    Inject(Inject),
}

/// Role of this device in the Desk's cursor handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// This device holds focus and its input goes to its own apps.
    Local,
    /// Local input is swallowed and forwarded to the peer, which holds focus.
    Driving,
    /// The peer is the source: this device holds focus and injects that peer's input.
    Driven,
}

/// The cursor handoff state machine between this device and its one peer. Pure and
/// I/O-free: time arrives as `now_ms` and side effects leave as [`Action`]s. It exists for
/// the length of one session, so the peer is always known.
pub struct Engine {
    /// This device's identity.
    me: PeerId,
    /// The peer's identity.
    peer: PeerId,
    /// Operating system of this device.
    my_os: Os,
    /// Operating system of the peer.
    peer_os: Os,
    /// Cursor position across this device's screen and the peer's.
    switcher: Switcher,
    /// This device's real monitors, local to its screen, read from the Desk.
    monitors: Vec<Rect>,
    /// Current handoff role.
    mode: Mode,
    /// Keys and buttons we pressed on the peer we drive.
    sent: Held,
    /// What this device's own user is doing, which guards against a peer grabbing the cursor.
    guard: LocalGuard,
    /// Sequence number of the next outgoing motion datagram; wraps freely.
    seq: u32,
    /// Filters incoming motion datagrams from the driving peer to the current focus period.
    gate: SeqGate,
    /// `now_ms` when this device last became `Driven`; the takeover hold
    /// ([`TAKEOVER_HOLD_MS`]) counts from here.
    mode_since_ms: u64,
    /// A newer Desk, already built, held while the cursor is not on this computer.
    pending: Option<Switcher>,
    /// How many times a Desk has been put in place since the engine was made (not counting the first).
    laid: u32,
}

/// The injection a peer's input message asks of the receiving device, or `None` for a message
/// that is not plain input (or text that fails [`overdesk_proto::key_text_is_valid`]). Only the
/// receiver remaps keys (`from_os` to `to_os`), so a key is translated exactly once. A button
/// is only the click: the caller places the cursor first.
pub fn inject_for(msg: Control, from_os: Os, to_os: Os) -> Option<Inject> {
    match msg {
        Control::Key { code, pressed } => Some(Inject::Key {
            code: remap_key(code, from_os, to_os),
            pressed,
        }),
        // The trust boundary: text goes straight into a focused field.
        Control::KeyText { text, .. } if overdesk_proto::key_text_is_valid(&text) => Some(Inject::Text { text }),
        Control::Button { button, pressed, .. } => Some(Inject::Button { button, pressed }),
        Control::Scroll { dx, dy, unit, phase } => Some(Inject::Scroll { dx, dy, unit, phase }),
        _ => None,
    }
}

impl Engine {
    /// An engine for `me` and its `peer`, each with its OS, on the Desk's screens: this device's monitors
    /// (the real ones, so the cursor leaves from, and arrives on, a real monitor; see [`exit_push`]) are
    /// its screens in the Desk, which is the only place they come from.
    ///
    /// # Errors
    /// A [`LayoutError`] if `desk` holds anything but screens of `me` and of `peer`, or the
    /// screens are unusable (no size, out of range, the two computers overlapping).
    pub fn new(me: (PeerId, Os), peer: (PeerId, Os), desk: &Desk) -> Result<Self, LayoutError> {
        let (mine, theirs) = desk_sides(desk, me.0, peer.0)?;
        let switcher = Switcher::new(mine, theirs)?;
        // The monitors are local to this computer's box, whose top-left is the origin of its screen.
        let monitors = switcher
            .mine
            .iter()
            .map(|r| Rect {
                x: r.x.saturating_sub(switcher.mine_box.x),
                y: r.y.saturating_sub(switcher.mine_box.y),
                ..*r
            })
            .collect();
        Ok(Self {
            me: me.0,
            peer: peer.0,
            my_os: me.1,
            peer_os: peer.1,
            monitors,
            switcher,
            mode: Mode::Local,
            sent: Held::default(),
            guard: LocalGuard::default(),
            seq: 0,
            gate: SeqGate::default(),
            mode_since_ms: 0,
            pending: None,
            laid: 0,
        })
    }

    /// Changes the Desk the engine crosses on. While the cursor is on this computer it takes effect at
    /// once, with the cursor where it was on this screen; while it is on the peer (`Driving`) or
    /// the peer drives it (`Driven`) the newest Desk is held, and takes effect at the end of the
    /// first event after which the engine is `Local` again, so the cursor and held keys never
    /// move under a rectangle. This computer's monitors must be the ones it was made with, only
    /// placed elsewhere (the daemon checks that before it asks).
    ///
    /// # Errors
    /// A [`LayoutError`] as for [`Engine::new`]; the Desk in force is kept.
    pub fn set_desk(&mut self, desk: &Desk) -> Result<(), LayoutError> {
        let (mine, theirs) = desk_sides(desk, self.me, self.peer)?;
        self.pending = Some(Switcher::new(mine, theirs)?);
        self.lay_pending();
        Ok(())
    }

    /// Puts a held Desk in place if the cursor is on this computer.
    fn lay_pending(&mut self) {
        if self.mode != Mode::Local {
            return;
        }
        let Some(mut switcher) = self.pending.take() else {
            return;
        };
        let here = (!self.switcher.on_peer).then(|| self.switcher.local());
        if let Some((x, y)) = here {
            switcher.set_mine(x, y);
        }
        self.switcher = switcher;
        self.laid = self.laid.wrapping_add(1);
    }

    /// How many times a Desk has replaced the first one; changes whenever [`Engine::neighbours`] may have.
    pub fn laid(&self) -> u32 {
        self.laid
    }

    /// The edges of this computer's screen (left, right, top, bottom) that have a monitor of the
    /// peer across them; an edge without one needs no guard.
    pub fn neighbours(&self) -> [bool; 4] {
        self.switcher.neighbours()
    }

    /// This device's monitors as the engine uses them: rectangles local to its screen, as the Desk has them.
    pub fn monitors(&self) -> &[Rect] {
        &self.monitors
    }

    /// Current handoff role.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Applies one event at monotonic time `now_ms` (milliseconds, any epoch) and
    /// returns the actions to perform, in order. Events that do not apply in the
    /// current mode are ignored and yield no actions. Allocates per call; the daemon uses
    /// [`Engine::handle_into`].
    #[cfg(test)]
    pub fn handle(&mut self, event: Event, now_ms: u64) -> Vec<Action> {
        let mut out = Vec::new();
        self.handle_into(event, now_ms, &mut out);
        out
    }

    /// Applies one event like `Engine::handle` (test builds only), but appends the actions to
    /// `out` (not cleared first), so a caller can reuse one buffer for every event.
    pub fn handle_into(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        self.dispatch(event, now_ms, out);
        // After the event: the cursor has been put back by then, so a held Desk never meets a stale spot.
        if self.pending.is_some() {
            self.lay_pending();
        }
    }

    /// [`Engine::handle_into`] without the held Desk.
    fn dispatch(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        // Held local buttons are tracked in every mode (toggle is idempotent), so a button pressed
        // while driven, which takes over, still holds the drag guard until it is released.
        match event {
            Event::Local(Local::Button { button, pressed }) => self.guard.note_button(button, pressed, now_ms),
            // Motion in Local mode counts too, with the same jitter rule as a takeover (driving is
            // the user leaving), so a user at the mouse is never grabbed from within the cooldown.
            Event::Local(Local::Move { dx, dy, .. }) => self
                .guard
                .note_move(now_ms, (self.mode == Mode::Local).then_some((dx, dy))),
            Event::Local(Local::Key { pressed: true, .. }) => self.guard.note_key(now_ms),
            // The failsafe chord is the way out of a stuck state, such as a release the hook lost.
            Event::Escape => self.guard.escape(),
            _ => {}
        }
        match self.mode {
            Mode::Local => self.local(event, now_ms, out),
            Mode::Driving => self.driving(event, now_ms, out),
            Mode::Driven => self.driven(event, now_ms, out),
        }
    }

    /// Tells the peer where the cursor is now, and who holds focus (`focus`: this device or,
    /// when handing it over, the peer). Motion of this focus period starts at the current seq.
    fn send_focus(&self, focus: PeerId, x: i32, y: i32, out: &mut Vec<Action>) {
        out.push(Action::Send(Control::Focus {
            peer: focus,
            x,
            y,
            seq: self.seq,
        }));
    }

    /// Releases everything we hold down on the peer.
    fn release_sent(&mut self, out: &mut Vec<Action>) {
        let at = self.switcher.local();
        self.sent.release(at, |c| out.push(Action::Send(c)));
    }

    /// Becomes driven by the peer, starting a new focus period at motion sequence `seq`,
    /// and moves the local cursor to the entry point (`x`, `y`). Nothing is held yet, so the
    /// `ReleaseAll` only makes the platform forget where it last put the cursor: on Wayland the
    /// user's own mouse moves it unseen, and injection there is relative to that place.
    fn enter_driven(&mut self, x: i32, y: i32, seq: u32, now_ms: u64, out: &mut Vec<Action>) {
        self.mode = Mode::Driven;
        self.mode_since_ms = now_ms;
        self.guard.start_driven(now_ms);
        self.gate.start_at(seq);
        out.push(Action::Inject(Inject::ReleaseAll));
        out.push(self.place(x, y));
    }

    /// Puts the local cursor at the monitor point nearest `(x, y)` and returns the injection.
    fn place(&mut self, x: i32, y: i32) -> Action {
        let (x, y) = self.snap_place(x, y);
        Action::Inject(Inject::Move { x, y })
    }

    /// Like [`Engine::place`], returning the snapped point, so a caller can announce
    /// exactly where the cursor landed.
    fn snap_place(&mut self, x: i32, y: i32) -> (i32, i32) {
        let (x, y) = snap_to_monitors(&self.monitors, x, y);
        self.switcher.set_mine(x, y);
        (x, y)
    }

    /// Puts the local cursor mid-screen, snapped onto a monitor, and returns that point.
    fn center_snap(&mut self) -> (i32, i32) {
        let r = self.switcher.mine();
        self.snap_place((r.w / 2) as i32, (r.h / 2) as i32)
    }

    /// Handles `event` in [`Mode::Local`]: watches for the cursor leaving this screen and
    /// for the peer handing focus to this device.
    fn local(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        match event {
            Event::Local(Local::Move { dx, dy, x, y }) => {
                self.switcher.set_mine(x, y);
                // A local drag must not carry the cursor onto the peer.
                if self.guard.buttons_down() {
                    return;
                }
                // The OS cursor stops at a monitor edge; only a push off an edge with no
                // monitor of ours directly across it can carry the cursor onto the peer. The position
                // is the snapped one: the OS may report a point just off every monitor (rounded by
                // the display scale), from which any move would look like an exit.
                let (push_x, push_y) = exit_push(&self.monitors, self.switcher.local(), (dx, dy));
                if (push_x, push_y) == (0, 0) {
                    return;
                }
                if let Move::Switched { x, y } = self.switcher.move_by(push_x, push_y) {
                    self.mode = Mode::Driving;
                    self.send_focus(self.peer, x, y, out);
                    out.push(Action::Swallow(true));
                }
            }
            Event::Peer(Control::Focus { peer, x, y, seq }) if peer == self.me => {
                self.accept_focus(x, y, seq, now_ms, out);
            }
            _ => {}
        }
    }

    /// The peer hands focus to this device: taken (true), unless the user is at the mouse or
    /// pressed something just now (false, and the peer is told).
    fn accept_focus(&mut self, x: i32, y: i32, seq: u32, now_ms: u64, out: &mut Vec<Action>) -> bool {
        if self.guard.refocus_refused(now_ms) {
            // Say so, or the sender stays Driving and swallows its user's input.
            let (x, y) = self.switcher.local();
            self.send_focus(self.me, x, y, out);
            return false;
        }
        self.guard.accepted();
        self.enter_driven(x, y, seq, now_ms, out);
        true
    }

    /// Becomes [`Mode::Local`] and has the platform release everything it injected.
    fn go_local(&mut self, out: &mut Vec<Action>) {
        self.mode = Mode::Local;
        out.push(Action::Inject(Inject::ReleaseAll));
    }

    /// Ends driving the peer: returns local input to local apps and releases what we hold there.
    /// Input comes first, because a send can wait for a peer that stopped reading.
    /// The caller puts the cursor back on this screen: the dead-reckoned position may still be
    /// in the peer's coordinates, and the real cursor is where it was when driving began.
    fn leave_driving(&mut self, out: &mut Vec<Action>) {
        out.push(Action::Swallow(false));
        self.release_sent(out);
        self.mode = Mode::Local;
    }

    /// Handles `event` in [`Mode::Driving`]: forwards local input to the peer and takes focus
    /// back when the dead-reckoned cursor crosses onto this device's screen.
    fn driving(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        match event {
            Event::Local(Local::Move { dx, dy, .. }) => self.driving_move(dx, dy, out),
            Event::Local(Local::Key { code, pressed }) => self.driving_key(code, pressed, out),
            Event::Local(Local::Button { button, pressed }) => self.driving_button(button, pressed, out),
            Event::Local(Local::Scroll { dx, dy, unit, phase }) => {
                out.push(Action::Send(Control::Scroll { dx, dy, unit, phase }));
            }
            Event::Escape => self.driving_escape(out),
            Event::PeerLost => self.driving_peer_lost(out),
            // The peer became the source: our hand left the mouse.
            Event::Peer(Control::Focus { peer: focus, x, y, seq }) => {
                self.leave_driving(out);
                // Mid-screen: the real cursor is still on the exit edge, where pushing on would
                // cross again. An accepted focus places it at the entry point instead.
                let (cx, cy) = self.center_snap();
                if focus != self.me || !self.accept_focus(x, y, seq, now_ms, out) {
                    out.push(Action::Inject(Inject::Move { x: cx, y: cy }));
                }
            }
            _ => {}
        }
    }

    /// Local motion while driving the peer: dead-reckons the cursor on the peer's screen and
    /// either sends the motion, or takes focus back when it crosses onto this screen.
    fn driving_move(&mut self, dx: i32, dy: i32, out: &mut Vec<Action>) {
        if (dx, dy) == (0, 0) {
            return; // nothing moved: no datagram, no sequence number
        }
        // Local cursor is frozen while swallowed: dead-reckon on the peer's screen.
        // Only what the peer was sent counts: a drag held still must not cross home and drop at
        // the peer's edge. Escape undoes a lost release.
        if self.sent.buttons_down() {
            let (x, y) = self.switcher.drag_by(dx, dy);
            self.send_motion(x, y, out);
            return;
        }
        match self.switcher.move_by(dx, dy) {
            Move::Switched { x, y } => {
                self.leave_driving(out);
                // Announce the point the cursor really lands on, snapped once.
                let (x, y) = self.snap_place(x, y);
                self.send_focus(self.me, x, y, out);
                out.push(Action::Inject(Inject::Move { x, y }));
            }
            Move::Within { x, y } => self.send_motion(x, y, out),
        }
    }

    /// Sends the dead-reckoned position `x`, `y` on the motion lane.
    fn send_motion(&mut self, x: i32, y: i32, out: &mut Vec<Action>) {
        out.push(Action::SendMotion(Motion { seq: self.seq, x, y }));
        self.seq = self.seq.wrapping_add(1);
    }

    /// A local key edge while driving the peer: remembered so it can be released, and sent.
    fn driving_key(&mut self, code: u32, pressed: bool, out: &mut Vec<Action>) {
        self.sent.key(code, pressed);
        out.push(Action::Send(Control::Key { code, pressed }));
    }

    /// A local button edge while driving the peer: remembered so it can be released, and sent
    /// with the dead-reckoned position.
    fn driving_button(&mut self, button: Button, pressed: bool, out: &mut Vec<Action>) {
        self.sent.button(button, pressed);
        let (x, y) = self.switcher.local();
        out.push(Action::Send(Control::Button { button, pressed, x, y }));
    }

    /// The escape chord while driving the peer: input comes home.
    fn driving_escape(&mut self, out: &mut Vec<Action>) {
        // Mid-screen, not wherever the hidden cursor drifted: next to the edge a
        // small push would cross straight back.
        self.leave_driving(out);
        let (x, y) = self.center_snap();
        out.push(Action::Inject(Inject::Move { x, y }));
        self.send_focus(self.me, x, y, out);
    }

    /// The peer being driven is gone: nobody is left to send key-ups to, so just forget them.
    fn driving_peer_lost(&mut self, out: &mut Vec<Action>) {
        self.sent.forget();
        self.leave_driving(out);
    }

    /// Local input wins: releases everything injected and tells the peer focus is here, at
    /// (`x`, `y`) local to this screen.
    fn takeover(&mut self, x: i32, y: i32, now_ms: u64, out: &mut Vec<Action>) {
        self.guard.retaken(now_ms);
        self.switcher.set_mine(x, y);
        self.go_local(out);
        self.send_focus(self.me, x, y, out);
    }

    /// Handles `event` in [`Mode::Driven`]: injects the peer's input, and lets local input
    /// take focus back once the takeover hold has passed.
    fn driven(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        // Saturating: a clock that steps backwards must not underflow.
        let held = now_ms.saturating_sub(self.mode_since_ms) < TAKEOVER_HOLD_MS;
        match event {
            Event::Peer(msg) => match msg {
                Control::Focus { peer, x, y, seq } if peer == self.me => {
                    self.gate.start_at(seq);
                    out.push(self.place(x, y));
                }
                // The peer moved focus elsewhere; this device is no longer the target.
                Control::Focus { .. } => self.go_local(out),
                msg @ (Control::Key { .. }
                | Control::KeyText { .. }
                | Control::Button { .. }
                | Control::Scroll { .. }) => {
                    if let Control::Button { x, y, .. } = msg {
                        out.push(self.place(x, y));
                    }
                    out.extend(inject_for(msg, self.peer_os, self.my_os).map(Action::Inject));
                }
                _ => {}
            },
            Event::PeerMotion(motion) if self.gate.accept(motion.seq) => {
                out.push(self.place(motion.x, motion.y));
            }
            Event::PeerLost => self.go_local(out),
            Event::Local(Local::Move { dx, dy, x, y }) => {
                if self.guard.takeover_move(now_ms, dx, dy, held) {
                    self.takeover(x, y, now_ms, out);
                }
            }
            // Escape is the failsafe, so it takes over even inside the hold.
            Event::Escape => {
                let (x, y) = self.switcher.local();
                self.takeover(x, y, now_ms, out);
            }
            Event::Local(Local::Key { pressed: true, .. } | Local::Button { pressed: true, .. }) if !held => {
                let (x, y) = self.switcher.local();
                self.takeover(x, y, now_ms, out);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
