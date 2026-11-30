// SPDX-License-Identifier: AGPL-3.0-only
//! The Desk engine: one I/O-free state machine per device. The daemon feeds it events
//! (local capture, peer messages, connection loss) and performs the actions it returns.
//!
//! ```text
//!  Local ──cursor crosses an edge──▶ Driving ──crosses back / Escape / peer lost / peer takes over──▶ Local
//!  Local ──Focus{me} from the peer──▶ Driven ──user touches this device / peer moves away / peer lost──▶ Local
//! ```
//! Exiting Driving always releases keys held on the peer and stops swallowing. Exiting Driven
//! always releases everything injected here. The engine knows this computer and one peer.

use std::collections::BTreeSet;

use overdesk_proto::{Button, Control, Desk, Gesture, Motion, Os, PeerId, Phase, ScrollUnit, SeqGate};

use crate::{LayoutError, Move, Rect, Switcher, desk_pair, exit_push, remap_key, snap_to_monitors};

/// After the source of input changes, it holds for this long, so two people bumping
/// two mice don't fight over the cursor.
pub(crate) const TAKEOVER_HOLD_MS: u64 = 300;
/// After a local key or button press, or a local takeover, a peer's `Focus` naming this device is
/// ignored for this long, so a peer cannot re-grab focus right after the user takes it back.
pub(crate) const REFOCUS_COOLDOWN_MS: u64 = 1000;
/// Ceiling of the refocus cooldown once the peer keeps re-grabbing focus inside it.
pub(crate) const REFOCUS_COOLDOWN_MAX_MS: u64 = 5000;
/// Local motion smaller than this (|dx| + |dy|) within [`TAKEOVER_WINDOW_MS`] while driven is
/// jitter, not a takeover.
pub(crate) const TAKEOVER_MIN_MOVE: u64 = 3;
/// Local motion is summed over windows this long, so sparse sensor noise never adds up.
pub(crate) const TAKEOVER_WINDOW_MS: u64 = 500;
/// A held local button with no button event for this long is taken as a lost release.
pub(crate) const BUTTON_STALE_MS: u64 = 5000;

/// Input the daemon feeds into [`Engine::handle_into`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Local motion; `x`, `y` are where the OS cursor is, local to this device's screen.
    LocalMove {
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
    LocalButton {
        /// Button that changed state.
        button: Button,
        /// `true` for press, `false` for release.
        pressed: bool,
    },
    /// A key on this device's own keyboard changed state.
    LocalKey {
        /// Usage page selector ORed with the HID usage id; see [`overdesk_proto::PAGE_KEYBOARD`].
        code: u32,
        /// `true` for key-down, `false` for key-up.
        pressed: bool,
    },
    /// Scroll input from this device's own hardware.
    LocalScroll {
        /// Horizontal delta in `unit`s.
        dx: i32,
        /// Vertical delta in `unit`s.
        dy: i32,
        /// Unit of `dx` and `dy`.
        unit: ScrollUnit,
        /// Position of this event within a continuous scroll.
        phase: Phase,
    },
    /// A trackpad gesture from this device's own hardware.
    LocalGesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture.
        phase: Phase,
    },
    /// The failsafe chord: input is already back locally; tidy up the rest.
    Escape,
    /// A control-lane message from the authenticated peer.
    Peer(Control),
    /// A motion-lane datagram from the authenticated peer.
    PeerMotion(Motion),
    /// The connection to the peer closed or timed out.
    PeerLost,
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
    /// Inject at `x`, `y` local to this device's screen.
    InjectMove {
        /// Target x in logical coordinates local to this device's screen.
        x: i32,
        /// Target y in logical coordinates local to this device's screen.
        y: i32,
    },
    /// Inject a button press or release at the current cursor position.
    InjectButton {
        /// Button to press or release.
        button: Button,
        /// `true` for press, `false` for release.
        pressed: bool,
    },
    /// Inject a key event, already remapped for this device's OS.
    InjectKey {
        /// Usage page selector ORed with the HID usage id.
        code: u32,
        /// `true` for key-down, `false` for key-up.
        pressed: bool,
    },
    /// Type `text`: the sender's own layout already produced it ([`Control::KeyText`]), for
    /// a receiver with no keyboard of its own. Desktop adapters ignore it.
    InjectText {
        /// Validated by [`overdesk_proto::key_text_is_valid`].
        text: String,
    },
    /// Inject a scroll event.
    InjectScroll {
        /// Horizontal delta in `unit`s.
        dx: i32,
        /// Vertical delta in `unit`s.
        dy: i32,
        /// Unit of `dx` and `dy`.
        unit: ScrollUnit,
        /// Position of this event within a continuous scroll.
        phase: Phase,
    },
    /// Inject a trackpad gesture.
    InjectGesture {
        /// The gesture and its delta.
        gesture: Gesture,
        /// Position of this event within the gesture.
        phase: Phase,
    },
    /// Release every key and button injected on this device.
    ReleaseAll,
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
    /// This device's real monitors, local to its screen; the screen itself until
    /// `monitors` given to [`Engine::new`] say it has holes.
    monitors: Vec<Rect>,
    /// Current handoff role.
    mode: Mode,
    /// Keys and buttons we pressed on the peer we drive.
    sent_keys: BTreeSet<u32>,
    /// Buttons we hold down on the peer we drive, in press order.
    sent_buttons: Vec<Button>,
    /// Buttons held on this device's own hardware.
    local_buttons: Vec<Button>,
    /// `now_ms` of the last local button event; a hold older than [`BUTTON_STALE_MS`] is a lost release.
    last_button_ms: u64,
    /// Sequence number of the next outgoing motion datagram; wraps freely.
    seq: u32,
    /// Filters incoming motion datagrams from the driving peer to the current focus period.
    gate: SeqGate,
    /// `now_ms` when this device last entered `Driving` or `Driven`; the takeover hold
    /// ([`TAKEOVER_HOLD_MS`]) counts from here.
    mode_since_ms: u64,
    /// When the user last pressed a key or button, or took focus back; `None` before any.
    last_local_ms: Option<u64>,
    /// How long after local activity a peer's `Focus` is refused now; starts at
    /// [`REFOCUS_COOLDOWN_MS`], doubles (up to [`REFOCUS_COOLDOWN_MAX_MS`]) each time the peer
    /// re-grabs inside it after the user took control back, and resets once a grab is accepted.
    refocus_cooldown_ms: u64,
    /// When this device's user last took control back from the peer, until a grab is accepted.
    retaken_ms: Option<u64>,
    /// Local motion (|dx| + |dy|, summed) in the current [`TAKEOVER_WINDOW_MS`] window while driven.
    moved: u64,
    /// `now_ms` when that window began.
    move_start_ms: u64,
}

impl Engine {
    /// An engine for `me` and its `peer`, each with its OS, on the Desk's two screens.
    /// `monitors` are this device's real monitors (rectangles local to its screen) when they
    /// do not fill it, so the cursor can leave from, and arrive on, a real monitor; see
    /// [`exit_push`]. Empty keeps the screen as one monitor.
    ///
    /// # Errors
    /// A [`LayoutError`] if `desk` is not exactly one screen for `me` and one for `peer`, or the
    /// screens are unusable (no size, out of range, overlapping).
    pub fn new(me: (PeerId, Os), peer: (PeerId, Os), desk: &Desk, monitors: Vec<Rect>) -> Result<Self, LayoutError> {
        let (mine, theirs) = desk_pair(desk, me.0, peer.0)?;
        Ok(Self {
            me: me.0,
            peer: peer.0,
            my_os: me.1,
            peer_os: peer.1,
            monitors: if monitors.is_empty() {
                vec![Rect::whole(mine.w, mine.h)]
            } else {
                monitors
            },
            switcher: Switcher::new(mine, theirs)?,
            mode: Mode::Local,
            sent_keys: BTreeSet::new(),
            sent_buttons: Vec::new(),
            local_buttons: Vec::new(),
            last_button_ms: 0,
            seq: 0,
            gate: SeqGate::default(),
            mode_since_ms: 0,
            last_local_ms: None,
            refocus_cooldown_ms: REFOCUS_COOLDOWN_MS,
            retaken_ms: None,
            moved: 0,
            move_start_ms: 0,
        })
    }

    /// This device's monitors as the engine uses them: rectangles local to its screen, the whole
    /// screen when [`Engine::new`] was given none.
    pub fn monitors(&self) -> &[Rect] {
        &self.monitors
    }

    /// Current handoff role.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Applies one event at monotonic time `now_ms` (milliseconds, any epoch) and
    /// returns the actions to perform, in order. Events that do not apply in the
    /// current mode are ignored and yield no actions. Allocates per call; the hub uses
    /// [`Engine::handle_into`].
    #[cfg(test)]
    pub fn handle(&mut self, event: Event, now_ms: u64) -> Vec<Action> {
        let mut out = Vec::new();
        self.handle_into(event, now_ms, &mut out);
        out
    }

    /// Like [`Engine::handle_into`], but appends the actions to `out` (not cleared first), so a
    /// caller can reuse one buffer for every event.
    pub fn handle_into(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        // Held local buttons are tracked in every mode (toggle is idempotent), so a button pressed
        // while driven, which takes over, still holds the drag guard until it is released.
        if let Event::LocalButton { button, pressed } = event {
            Self::toggle(&mut self.local_buttons, button, pressed);
            self.last_button_ms = now_ms;
        }
        // A drag in motion is a live hold, not a lost release.
        if matches!(event, Event::LocalMove { .. }) && !self.local_buttons.is_empty() {
            self.last_button_ms = now_ms;
        }
        // The failsafe chord is the way out of a stuck state, such as a release the hook lost.
        if event == Event::Escape {
            self.local_buttons.clear();
        }
        // Motion in Local mode counts too (driven jitter has its own rules; driving is the user
        // leaving), so a user at the mouse is never grabbed from within the cooldown.
        if matches!(
            event,
            Event::LocalKey { pressed: true, .. } | Event::LocalButton { pressed: true, .. }
        ) || matches!(event, Event::LocalMove { dx, dy, .. } if (dx, dy) != (0, 0) && self.mode == Mode::Local)
        {
            self.last_local_ms = Some(now_ms);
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
        for code in std::mem::take(&mut self.sent_keys) {
            out.push(Action::Send(Control::Key { code, pressed: false }));
        }
        let (x, y) = self.switcher.local();
        for button in std::mem::take(&mut self.sent_buttons) {
            out.push(Action::Send(Control::Button {
                button,
                pressed: false,
                x,
                y,
            }));
        }
    }

    /// Records a button change in `held`, in press order; a repeated press adds no duplicate.
    fn toggle(held: &mut Vec<Button>, button: Button, pressed: bool) {
        held.retain(|b| *b != button);
        if pressed {
            held.push(button);
        }
    }

    /// Becomes driven by the peer, starting a new focus period at motion sequence `seq`,
    /// and moves the local cursor to the entry point (`x`, `y`).
    fn enter_driven(&mut self, x: i32, y: i32, seq: u32, now_ms: u64, out: &mut Vec<Action>) {
        self.mode = Mode::Driven;
        self.mode_since_ms = now_ms;
        self.moved = 0;
        self.move_start_ms = now_ms;
        self.gate.start_at(seq);
        out.push(self.place(x, y));
    }

    /// Puts the local cursor at the monitor point nearest `(x, y)` and returns the injection.
    fn place(&mut self, x: i32, y: i32) -> Action {
        let (x, y) = self.snap_place(x, y);
        Action::InjectMove { x, y }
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
            Event::LocalMove { dx, dy, x, y } => {
                self.switcher.set_mine(x, y);
                // A local drag must not carry the cursor onto the peer.
                if !self.local_buttons.is_empty() {
                    return;
                }
                // The OS cursor stops at a monitor edge; only a push off an edge with no
                // monitor beyond it can carry the cursor onto the peer.
                let r = self.switcher.mine();
                let (push_x, push_y) = exit_push(&self.monitors, (r.w, r.h), (x, y), (dx, dy));
                if (push_x, push_y) == (0, 0) {
                    return;
                }
                if let Move::Switched { x, y } = self.switcher.move_by(push_x, push_y) {
                    self.mode = Mode::Driving;
                    self.mode_since_ms = now_ms;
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
        let cooldown = self.refocus_cooldown_ms;
        // Saturating: a clock that steps backwards must not underflow.
        let since = |t: u64| now_ms.saturating_sub(t);
        let button_held = !self.local_buttons.is_empty() && since(self.last_button_ms) < BUTTON_STALE_MS;
        if button_held || self.last_local_ms.is_some_and(|t| since(t) < cooldown) {
            // A peer that re-grabs inside the cooldown after the user retook control meets a longer one.
            if self.retaken_ms.is_some_and(|t| since(t) < cooldown) {
                self.refocus_cooldown_ms = cooldown.saturating_mul(2).min(REFOCUS_COOLDOWN_MAX_MS);
            }
            // Say so, or the sender stays Driving and swallows its user's input.
            let (x, y) = self.switcher.local();
            self.send_focus(self.me, x, y, out);
            return false;
        }
        self.refocus_cooldown_ms = REFOCUS_COOLDOWN_MS;
        self.retaken_ms = None;
        self.enter_driven(x, y, seq, now_ms, out);
        true
    }

    /// Becomes [`Mode::Local`] and has the platform release everything it injected.
    fn go_local(&mut self, out: &mut Vec<Action>) {
        self.mode = Mode::Local;
        out.push(Action::ReleaseAll);
    }

    /// Ends driving the peer: releases what we hold there and returns local input to local apps.
    /// The caller puts the cursor back on this screen: the dead-reckoned position may still be
    /// in the peer's coordinates, and the real cursor is where it was when driving began.
    fn leave_driving(&mut self, out: &mut Vec<Action>) {
        self.release_sent(out);
        out.push(Action::Swallow(false));
        self.mode = Mode::Local;
    }

    /// Handles `event` in [`Mode::Driving`]: forwards local input to the peer and takes focus
    /// back when the dead-reckoned cursor crosses onto this device's screen.
    fn driving(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        match event {
            Event::LocalMove { dx, dy, .. } => self.driving_move(dx, dy, out),
            Event::LocalKey { code, pressed } => self.driving_key(code, pressed, out),
            Event::LocalButton { button, pressed } => self.driving_button(button, pressed, out),
            Event::LocalScroll { dx, dy, unit, phase } => {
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
                    out.push(Action::InjectMove { x: cx, y: cy });
                }
            }
            _ => {}
        }
    }

    /// Local motion while driving the peer: dead-reckons the cursor on the peer's screen and
    /// either sends the motion, or takes focus back when it crosses onto this screen.
    fn driving_move(&mut self, dx: i32, dy: i32, out: &mut Vec<Action>) {
        // Local cursor is frozen while swallowed: dead-reckon on the peer's screen.
        let held = !self.sent_buttons.is_empty();
        let before = self.switcher;
        match self.switcher.move_by(dx, dy) {
            Move::Switched { .. } if held => {
                // No screen changes mid-drag: undo and stay on the edge.
                self.switcher = before;
            }
            Move::Switched { x, y } => {
                self.leave_driving(out);
                // Announce the point the cursor really lands on, snapped once.
                let (x, y) = self.snap_place(x, y);
                self.send_focus(self.me, x, y, out);
                out.push(Action::InjectMove { x, y });
            }
            Move::Within { x, y } => {
                out.push(Action::SendMotion(Motion { seq: self.seq, x, y }));
                self.seq = self.seq.wrapping_add(1);
            }
        }
    }

    /// A local key edge while driving the peer: remembered so it can be released, and sent.
    fn driving_key(&mut self, code: u32, pressed: bool, out: &mut Vec<Action>) {
        if pressed {
            self.sent_keys.insert(code);
        } else {
            self.sent_keys.remove(&code);
        }
        out.push(Action::Send(Control::Key { code, pressed }));
    }

    /// A local button edge while driving the peer: remembered so it can be released, and sent
    /// with the dead-reckoned position.
    fn driving_button(&mut self, button: Button, pressed: bool, out: &mut Vec<Action>) {
        Self::toggle(&mut self.sent_buttons, button, pressed);
        let (x, y) = self.switcher.local();
        out.push(Action::Send(Control::Button { button, pressed, x, y }));
    }

    /// The escape chord while driving the peer: input comes home.
    fn driving_escape(&mut self, out: &mut Vec<Action>) {
        // Mid-screen, not wherever the hidden cursor drifted: next to the edge a
        // small push would cross straight back.
        self.leave_driving(out);
        let (x, y) = self.center_snap();
        out.push(Action::InjectMove { x, y });
        self.send_focus(self.me, x, y, out);
    }

    /// The peer being driven is gone: nobody is left to send key-ups to, so just forget them.
    fn driving_peer_lost(&mut self, out: &mut Vec<Action>) {
        self.sent_keys.clear();
        self.sent_buttons.clear();
        self.leave_driving(out);
    }

    /// Handles `event` in [`Mode::Driven`]: injects the peer's input, and lets local input
    /// take focus back once the takeover hold has passed.
    fn driven(&mut self, event: Event, now_ms: u64, out: &mut Vec<Action>) {
        // Saturating: a clock that steps backwards must not underflow.
        let held = now_ms.saturating_sub(self.mode_since_ms) < TAKEOVER_HOLD_MS;
        // Local input wins: release everything injected and tell the peer focus is here.
        let takeover = |me: &mut Self, x: i32, y: i32, out: &mut Vec<Action>| {
            me.last_local_ms = Some(now_ms);
            me.retaken_ms = Some(now_ms);
            me.switcher.set_mine(x, y);
            me.go_local(out);
            me.send_focus(me.me, x, y, out);
        };
        match event {
            Event::Peer(msg) => match msg {
                Control::Focus { peer, x, y, seq } if peer == self.me => {
                    self.gate.start_at(seq);
                    out.push(self.place(x, y));
                }
                // The peer moved focus elsewhere; this device is no longer the target.
                Control::Focus { .. } => self.go_local(out),
                Control::Key { code, pressed } => {
                    // Only the receiver remaps, so a key is translated exactly once.
                    out.push(Action::InjectKey {
                        code: remap_key(code, self.peer_os, self.my_os),
                        pressed,
                    });
                }
                // The trust boundary: text goes straight into a focused field.
                Control::KeyText { text, .. } if overdesk_proto::key_text_is_valid(&text) => {
                    out.push(Action::InjectText { text });
                }
                Control::Button { button, pressed, x, y } => {
                    out.push(self.place(x, y));
                    out.push(Action::InjectButton { button, pressed });
                }
                Control::Scroll { dx, dy, unit, phase } => out.push(Action::InjectScroll { dx, dy, unit, phase }),
                _ => {}
            },
            Event::PeerMotion(motion) if self.gate.accept(motion.seq) => {
                out.push(self.place(motion.x, motion.y));
            }
            Event::PeerLost => self.go_local(out),
            Event::LocalMove { dx, dy, x, y } => {
                if now_ms.saturating_sub(self.move_start_ms) >= TAKEOVER_WINDOW_MS {
                    (self.moved, self.move_start_ms) = (0, now_ms);
                }
                self.moved = self
                    .moved
                    .saturating_add(u64::from(dx.unsigned_abs()) + u64::from(dy.unsigned_abs()));
                if !held && self.moved >= TAKEOVER_MIN_MOVE {
                    takeover(self, x, y, out);
                }
            }
            // Escape is the failsafe, so it takes over even inside the hold.
            Event::LocalKey { pressed: true, .. } | Event::LocalButton { pressed: true, .. } | Event::Escape
                if !held || event == Event::Escape =>
            {
                let (x, y) = self.switcher.local();
                takeover(self, x, y, out);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
