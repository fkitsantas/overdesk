// SPDX-License-Identifier: AGPL-3.0-only
//! The rules for a Desk that changes while a session runs: either computer may rearrange, and the
//! latest edit wins on both. Pure and I/O-free, so the rules are tested without a link.
//!
//! One [`DeskSync`] owns the Desk last accepted; the engine's Desk may lag behind it while the
//! cursor is away, but every comparison is against this one. Only a local edit
//! ([`DeskSync::local`]) returns a Desk to send. A Desk that came from the peer is never sent back,
//! so two computers cannot keep re-adopting each other's copy.

use overdesk_core::arrange::{Block, PlaceError, Placement, desk_for};
use overdesk_proto::{Desk, PeerId};

use crate::session::{DaemonError, Seen, adopt_desk};

/// The most a peer's Desk may jump ahead of ours in version: a counter near the limit would make
/// every edit of ours lose. The same as the Pro hub's.
pub(crate) const MAX_VERSION_JUMP: u64 = 1 << 20;

/// The least time between two Desks taken from the peer, in milliseconds (at most 10 a second). One
/// that comes sooner is held, the newest replacing any held one, and taken when the gap has passed,
/// so a drag that ends on its last Desk still lands, while a flood costs one adoption per gap.
pub(crate) const DESK_GAP_MS: u64 = 100;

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
        Ok(Heard::Adopted(self.adopt(desk, now_ms)?))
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
        let Some(desk) = self.held.take().filter(|d| d.outranks(&self.desk)) else {
            return Ok(None);
        };
        self.adopt(desk, now_ms).map(Some)
    }

    /// Checks `desk` ([`adopt_desk`]) and makes it the one in force, taken from the peer at `now_ms`.
    fn adopt(&mut self, desk: Desk, now_ms: u64) -> Result<Desk, DaemonError> {
        let desk = adopt_desk(desk, (self.me.0, &self.me.1), (self.peer.0, &self.peer.1))?;
        self.taken_ms = Some(now_ms);
        self.desk = desk.clone();
        Ok(desk)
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
