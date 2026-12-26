// SPDX-License-Identifier: AGPL-3.0-only
//! What one device's own user is doing, as far as it decides whether a peer may take the cursor
//! (held buttons, a refocus cooldown) and whether local motion takes it back.

use overdesk_proto::{Button, Control};

use super::{
    Event, HELD_REFUSE_MS, Local, REFOCUS_COOLDOWN_MAX_MS, REFOCUS_COOLDOWN_MS, TAKEOVER_MIN_MOVE, TAKEOVER_WINDOW_MS,
};

/// Records a change of `item` in `held`, in press order; a repeated press adds no duplicate.
fn toggle<T: PartialEq>(held: &mut Vec<T>, item: T, pressed: bool) {
    held.retain(|i| *i != item);
    if pressed {
        held.push(item);
    }
}

/// Keys and buttons pressed on the device being driven, so they can be released when driving ends.
#[derive(Debug, Default)]
pub struct Held {
    /// Keys held, by usage code, in press order.
    pub(super) keys: Vec<u32>,
    /// Buttons held, in press order.
    pub(super) buttons: Vec<Button>,
}

impl Held {
    /// Whether any button is held down there (a drag: no screen change mid-drag).
    pub fn buttons_down(&self) -> bool {
        !self.buttons.is_empty()
    }

    /// A key edge: remembered while down.
    pub fn key(&mut self, code: u32, pressed: bool) {
        toggle(&mut self.keys, code, pressed);
    }

    /// A button edge: remembered while down.
    pub fn button(&mut self, button: Button, pressed: bool) {
        toggle(&mut self.buttons, button, pressed);
    }

    /// Hands `send` a release for everything held (the buttons at cursor `(x, y)`) and forgets it all.
    pub fn release(&mut self, (x, y): (i32, i32), mut send: impl FnMut(Control)) {
        for code in std::mem::take(&mut self.keys) {
            send(Control::Key { code, pressed: false });
        }
        for button in std::mem::take(&mut self.buttons) {
            send(Control::Button {
                button,
                pressed: false,
                x,
                y,
            });
        }
    }

    /// Forgets everything held, for a peer that is gone and cannot be told.
    pub fn forget(&mut self) {
        self.keys.clear();
        self.buttons.clear();
    }
}

/// The local-input guard of one device: shared by the open engine and by an engine that keeps
/// one per device. Time arrives as `now_ms`; nothing here reads a clock.
#[derive(Debug, Clone)]
pub struct LocalGuard {
    /// Buttons held on this device's own hardware, in press order.
    local_buttons: Vec<Button>,
    /// When the user last pressed a key or button, moved the mouse deliberately or took focus back;
    /// `None` before any.
    last_local_ms: Option<u64>,
    /// How long after local activity a peer's `Focus` is refused now; starts at
    /// [`REFOCUS_COOLDOWN_MS`], doubles (up to [`REFOCUS_COOLDOWN_MAX_MS`]) each time the peer
    /// re-grabs inside it after the user took control back, and resets once a grab is accepted
    /// or once that long has passed since the user last took control back.
    pub(super) refocus_cooldown_ms: u64,
    /// When this device's user last took control back from the peer, until a grab is accepted.
    retaken_ms: Option<u64>,
    /// Local motion (|dx| + |dy|, summed) in the current [`TAKEOVER_WINDOW_MS`] window; Local and
    /// Driven never overlap, and [`Self::start_driven`] starts it over.
    moved: u64,
    /// `now_ms` when that window began.
    move_start_ms: u64,
}

impl Default for LocalGuard {
    fn default() -> Self {
        Self {
            local_buttons: Vec::new(),
            last_local_ms: None,
            refocus_cooldown_ms: REFOCUS_COOLDOWN_MS,
            retaken_ms: None,
            moved: 0,
            move_start_ms: 0,
        }
    }
}

impl LocalGuard {
    /// Notes what an event says about the user at this device. `local` is whether the device is in
    /// its own user's hands (the engine's `Local` mode): motion then counts with the jitter rule of a
    /// takeover, so a user at the mouse is never grabbed from within the cooldown. Held buttons count
    /// in every mode, so a button pressed while driven still holds the drag guard until released.
    pub fn note(&mut self, event: &Event, local: bool, now_ms: u64) {
        match *event {
            Event::Local(ref input) => self.note_local(input, local, now_ms),
            // The failsafe chord is the way out of a stuck state, such as a release the hook lost.
            Event::Escape => self.escape(),
            _ => {}
        }
    }

    /// The part of [`note`](Self::note) about this device's own input, for a caller with its own event type.
    pub fn note_local(&mut self, input: &Local, local: bool, now_ms: u64) {
        match *input {
            Local::Button { button, pressed } => self.note_button(button, pressed, now_ms),
            Local::Move { dx, dy, .. } => self.note_move(now_ms, local.then_some((dx, dy))),
            Local::Key { pressed: true, .. } => self.note_key(now_ms),
            _ => {}
        }
    }

    /// A local button changed: held buttons are tracked in every mode (the toggle is idempotent),
    /// so a button pressed while driven, which takes over, still guards a drag until released.
    /// A press also counts as the user being at the device.
    pub fn note_button(&mut self, button: Button, pressed: bool, now_ms: u64) {
        toggle(&mut self.local_buttons, button, pressed);
        if pressed {
            self.last_local_ms = Some(now_ms);
        }
    }

    /// A local key went down: the user is at the device.
    pub fn note_key(&mut self, now_ms: u64) {
        self.last_local_ms = Some(now_ms);
    }

    /// The failsafe chord: forgets held buttons, in case a release was lost.
    pub fn escape(&mut self) {
        self.local_buttons.clear();
    }

    /// A local move arrived. `local_move` (the delta of a move while this device is `Local`)
    /// counts as the user being there once it adds up the way a takeover does, so sensor jitter
    /// cannot refuse every hand-off from the peer. A held button is never guessed away, however
    /// long it rests: a drag held still must not cross. A lost release is cleared by the next
    /// click of that button or by Escape; it stops refusing the peer's hand-offs after
    /// [`HELD_REFUSE_MS`].
    pub fn note_move(&mut self, now_ms: u64, local_move: Option<(i32, i32)>) {
        if local_move.is_some_and(|(dx, dy)| self.add_motion(now_ms, dx, dy)) {
            self.last_local_ms = Some(now_ms);
        }
    }

    /// Whether any local button is down (a drag must not carry the cursor onto the peer).
    pub fn buttons_down(&self) -> bool {
        !self.local_buttons.is_empty()
    }

    /// Whether a peer's grab of focus is refused now: a button is held and the user was active
    /// within [`HELD_REFUSE_MS`], or the user was active within the cooldown. A peer that
    /// re-grabs inside the cooldown after the user retook control meets a longer one.
    pub fn refocus_refused(&mut self, now_ms: u64) -> bool {
        // Saturating: a clock that steps backwards must not underflow.
        let since = |t: u64| now_ms.saturating_sub(t);
        // A fight that went quiet for its whole cooldown is over, so a later grab meets the normal one.
        if self.retaken_ms.is_none_or(|t| since(t) >= self.refocus_cooldown_ms) {
            self.refocus_cooldown_ms = REFOCUS_COOLDOWN_MS;
        }
        let cooldown = self.refocus_cooldown_ms;
        let fresh = |bound: u64| self.last_local_ms.is_some_and(|t| since(t) < bound);
        if !((self.buttons_down() && fresh(HELD_REFUSE_MS)) || fresh(cooldown)) {
            return false;
        }
        if self.retaken_ms.is_some_and(|t| since(t) < cooldown) {
            self.refocus_cooldown_ms = cooldown.saturating_mul(2).min(REFOCUS_COOLDOWN_MAX_MS);
        }
        true
    }

    /// A grab was accepted: the cooldown starts over.
    pub fn accepted(&mut self) {
        self.refocus_cooldown_ms = REFOCUS_COOLDOWN_MS;
        self.retaken_ms = None;
    }

    /// The user took control back from the peer.
    pub fn retaken(&mut self, now_ms: u64) {
        self.last_local_ms = Some(now_ms);
        self.retaken_ms = Some(now_ms);
    }

    /// This device became driven: local motion is counted from here.
    pub fn start_driven(&mut self, now_ms: u64) {
        self.moved = 0;
        self.move_start_ms = now_ms;
    }

    /// Adds a local move while driven; whether it is a takeover: enough motion inside the window,
    /// and not `held` (still inside the takeover hold, where motion is not counted at all).
    pub fn takeover_move(&mut self, now_ms: u64, dx: i32, dy: i32, held: bool) -> bool {
        if held {
            self.start_driven(now_ms);
            return false;
        }
        self.add_motion(now_ms, dx, dy)
    }

    /// Adds a local move to the current [`TAKEOVER_WINDOW_MS`] window; whether the window now
    /// holds deliberate motion (at least [`TAKEOVER_MIN_MOVE`]) rather than sensor noise.
    fn add_motion(&mut self, now_ms: u64, dx: i32, dy: i32) -> bool {
        if now_ms.saturating_sub(self.move_start_ms) >= TAKEOVER_WINDOW_MS {
            (self.moved, self.move_start_ms) = (0, now_ms);
        }
        self.moved = self
            .moved
            .saturating_add(u64::from(dx.unsigned_abs()) + u64::from(dy.unsigned_abs()));
        self.moved >= TAKEOVER_MIN_MOVE
    }
}
