// SPDX-License-Identifier: AGPL-3.0-only
//! The rules for a Desk that changes while a session runs: either computer may rearrange, and the
//! latest edit wins on both. Pure and I/O-free, so the rules are tested without a link.
//!
//! One [`DeskSync`] owns the Desk last accepted; the engine's Desk may lag behind it while the
//! cursor is away, but every comparison is against this one. Only a local edit
//! ([`DeskSync::local`]) returns a Desk to send. A Desk that came from the peer is never sent back,
//! so two computers cannot keep re-adopting each other's copy.

use overdesk_core::arrange::{Block, PlaceError, Placement, Side, desk_for};
use overdesk_proto::{Desk, PeerId};

use crate::session::{Arrangement, DaemonError, Seen, adopt_desk};

/// The most a peer's Desk may jump ahead of ours in version: a counter near the limit would make
/// every edit of ours lose. The same as the Pro hub's.
pub(crate) const MAX_VERSION_JUMP: u64 = 1 << 20;

/// The least time between two Desks taken from the peer, in milliseconds (at most 10 a second). One
/// that comes sooner is held, the newest replacing any held one, and taken when the gap has passed,
/// so a drag that ends on its last Desk still lands, while a flood costs one adoption per gap.
pub(crate) const DESK_GAP_MS: u64 = 100;

/// How long, in milliseconds, a peer has to answer our new monitors with a Desk around them. A peer
/// that never does (an older build) cannot take the change up live, so the session ends and agrees afresh.
pub(crate) const ANSWER_MS: u64 = 5000;

/// What became of a Desk from the peer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// It replaces ours: apply it, show it, save it. Never send it back.
    Adopted(Desk),
    /// It is newer but came too soon after the last one; it waits for [`DeskSync::take_due`].
    Held,
    /// It does not outrank ours (an old edit, or the loser of a simultaneous one): dropped silently.
    Stale,
}

/// The Desk of one session as it is edited.
pub(crate) struct DeskSync {
    /// This computer and its monitors.
    me: (PeerId, Block),
    /// The peer and its monitors.
    peer: (PeerId, Block),
    /// The Desk last accepted, whoever wrote it.
    desk: Desk,
    /// When a Desk from the peer was last taken.
    taken_ms: Option<u64>,
    /// The newest Desk that came too soon (not yet checked: [`DeskSync::take_due`] does that).
    held: Option<Desk>,
    /// When we announced new monitors that the peer has not yet written a Desk around. Until then a Desk the peer wrote
    /// for our older ones is stale, not an error.
    awaiting_ms: Option<u64>,
    /// When a monitor list from the peer was last taken.
    monitors_ms: Option<u64>,
    /// The newest monitor list that came too soon (see [`DeskSync::take_due_monitors`]).
    held_monitors: Option<Block>,
}

impl DeskSync {
    /// Starts from the agreed `desk`; `None` unless it is `me` and `peer` with usable monitors.
    pub(crate) fn new(desk: &Desk, me: PeerId, peer: PeerId) -> Option<Self> {
        let seen = Seen::of(desk, me, peer)?;
        Some(Self {
            me: (me, seen.mine),
            peer: (peer, seen.theirs),
            desk: desk.clone(),
            taken_ms: None,
            held: None,
            awaiting_ms: None,
            monitors_ms: None,
            held_monitors: None,
        })
    }

    /// Judges a Desk from the peer at `now_ms`, cheapest rule first, so a flood of old ones costs
    /// almost nothing: it must outrank ours (else [`Heard::Stale`], silently), not jump
    /// [`MAX_VERSION_JUMP`] ahead, and, unless it comes too soon (then it is only held), pass
    /// everything the first Desk had to ([`adopt_desk`]).
    ///
    /// # Errors
    /// The [`DaemonError`] of the first rule it breaks.
    pub(crate) fn incoming(&mut self, desk: Desk, now_ms: u64) -> Result<Heard, DaemonError> {
        if !desk.outranks(&self.desk) {
            self.answered_by(&desk);
            return Ok(Heard::Stale);
        }
        if desk.version - self.desk.version > MAX_VERSION_JUMP {
            return Err(DaemonError::DeskJump);
        }
        if self.taken_ms.is_some_and(|t| now_ms < t.saturating_add(DESK_GAP_MS)) {
            if self.held.as_ref().is_none_or(|h| desk.outranks(h)) {
                self.held = Some(desk);
            }
            return Ok(Heard::Held);
        }
        match self.adopt(desk, now_ms) {
            Err(DaemonError::DeskMismatch) if self.awaiting_ms.is_some() => Ok(Heard::Stale),
            adopted => Ok(Heard::Adopted(adopted?)),
        }
    }

    /// When the peer's answer to our new monitors is overdue, in the clock of `now_ms`; `None` while none is awaited.
    pub(crate) fn answer_due(&self) -> Option<u64> {
        self.awaiting_ms.map(|t| t.saturating_add(ANSWER_MS))
    }

    /// Whether the peer has let [`ANSWER_MS`] pass without a Desk around our new monitors.
    pub(crate) fn unanswered(&self, now_ms: u64) -> bool {
        self.answer_due().is_some_and(|due| due <= now_ms)
    }

    /// When a held Desk may be taken, in the clock of `now_ms`; `None` while nothing is held.
    pub(crate) fn due(&self) -> Option<u64> {
        self.held.as_ref()?;
        Some(self.taken_ms.map_or(0, |t| t.saturating_add(DESK_GAP_MS)))
    }

    /// The held Desk, once its time has come and it still outranks ours (a local edit since may
    /// have passed it), checked now as [`incoming`](Self::incoming) would have.
    ///
    /// # Errors
    /// The [`DaemonError`] of the first rule the held Desk breaks.
    pub(crate) fn take_due(&mut self, now_ms: u64) -> Result<Option<Desk>, DaemonError> {
        if self.due().is_none_or(|due| due > now_ms) {
            return Ok(None);
        }
        let Some(desk) = self.held.take() else {
            return Ok(None);
        };
        if !desk.outranks(&self.desk) {
            self.answered_by(&desk);
            return Ok(None);
        }
        match self.adopt(desk, now_ms) {
            Err(DaemonError::DeskMismatch) if self.awaiting_ms.is_some() => Ok(None),
            adopted => adopted.map(Some),
        }
    }

    /// A Desk from the peer that lost to ours still ends the wait for its answer when it was written around
    /// our new monitors, as happens when both computers change theirs at once.
    fn answered_by(&mut self, desk: &Desk) {
        if Seen::of(desk, self.me.0, self.peer.0).is_some_and(|s| s.mine == self.me.1) {
            self.awaiting_ms = None;
        }
    }

    /// Checks `desk` ([`adopt_desk`]) and makes it the one in force, taken from the peer at `now_ms`.
    fn adopt(&mut self, desk: Desk, now_ms: u64) -> Result<Desk, DaemonError> {
        let desk = adopt_desk(desk, (self.me.0, &self.me.1), (self.peer.0, &self.peer.1))?;
        self.taken_ms = Some(now_ms);
        self.awaiting_ms = None;
        self.desk = desk.clone();
        Ok(desk)
    }

    /// This computer's monitors are now `mine`, at `now_ms`. `false` when they are the ones already agreed. Nothing is
    /// authored here: the peer writes the Desk around them once it hears of them, and a Desk it wrote
    /// before that (or a held one) no longer fits, so it is dropped.
    pub(crate) fn mine_changed(&mut self, mine: Block, now_ms: u64) -> bool {
        if self.me.1 == mine {
            return false;
        }
        self.me.1 = mine;
        self.held = None;
        self.awaiting_ms = Some(now_ms);
        true
    }

    /// The peer's monitors are now `theirs`: the Desk around them, one version past the newest known (a held
    /// one included, else the peer's copy of it would outrank or tie ours) and authored by this computer,
    /// which becomes the one in force. The other computer keeps its place when that Desk's placement still
    /// fits, else it goes to the right. `None` when they are the monitors already agreed.
    ///
    /// # Errors
    /// [`PlaceError`] when no placement of the two computers can be written (the caller ends the session).
    pub(crate) fn peer_changed(&mut self, theirs: Block) -> Result<Option<Desk>, PlaceError> {
        if self.peer.1 == theirs {
            return Ok(None);
        }
        let prev = self
            .held
            .as_ref()
            .filter(|h| h.outranks(&self.desk))
            .unwrap_or(&self.desk);
        let before = Seen::of(prev, self.me.0, self.peer.0).and_then(|s| s.placement());
        let arrangement = before.map_or(Arrangement::Side(Side::Right), Arrangement::Saved);
        let placement = arrangement.resolve(&self.me.1, &theirs);
        let desk = desk_for(self.me.0, self.peer.0, &self.me.1, &theirs, placement, Some(prev))?;
        self.peer.1 = theirs;
        self.held = None;
        self.desk = desk.clone();
        Ok(Some(desk))
    }

    /// Takes a monitor list from the peer at `now_ms` ([`peer_changed`](Self::peer_changed)), at most one per
    /// [`DESK_GAP_MS`]. One that comes sooner is held, the newest replacing any held one, and `None` is returned.
    ///
    /// # Errors
    /// As [`peer_changed`](Self::peer_changed).
    pub(crate) fn incoming_monitors(&mut self, theirs: Block, now_ms: u64) -> Result<Option<Desk>, PlaceError> {
        if self.monitors_ms.is_some_and(|t| now_ms < t.saturating_add(DESK_GAP_MS)) {
            self.held_monitors = Some(theirs);
            return Ok(None);
        }
        // An older held list must not land after this one.
        self.held_monitors = None;
        self.monitors_ms = Some(now_ms);
        self.peer_changed(theirs)
    }

    /// When a held monitor list may be taken; `None` while nothing is held.
    pub(crate) fn monitors_due(&self) -> Option<u64> {
        self.held_monitors.as_ref()?;
        Some(self.monitors_ms.map_or(0, |t| t.saturating_add(DESK_GAP_MS)))
    }

    /// The held monitor list, once its time has come, for [`incoming_monitors`](Self::incoming_monitors).
    pub(crate) fn take_due_monitors(&mut self, now_ms: u64) -> Option<Block> {
        if self.monitors_due().is_none_or(|due| due > now_ms) {
            return None;
        }
        self.held_monitors.take()
    }

    /// The Desk for the user's arrangement `placement`, one version past ours and authored by this
    /// computer, which becomes the one in force. `None` when it changes nothing.
    ///
    /// # Errors
    /// [`PlaceError`] when the placement does not fit the two computers' monitors.
    pub(crate) fn local(&mut self, placement: Placement) -> Result<Option<Desk>, PlaceError> {
        let at = placement.origin(&self.me.1, &self.peer.1)?;
        if Seen::of(&self.desk, self.me.0, self.peer.0).is_some_and(|s| s.at == at) {
            return Ok(None);
        }
        let desk = desk_for(
            self.me.0,
            self.peer.0,
            &self.me.1,
            &self.peer.1,
            placement,
            Some(&self.desk),
        )?;
        // At the top of the counter an edit cannot win, so it is not made (a peer cannot get us there:
        // see MAX_VERSION_JUMP).
        if !desk.outranks(&self.desk) {
            return Ok(None);
        }
        self.desk = desk.clone();
        Ok(Some(desk))
    }
}

#[cfg(test)]
mod tests;
