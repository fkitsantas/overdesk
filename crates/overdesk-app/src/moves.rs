// SPDX-License-Identifier: AGPL-3.0-only
//! Moving a computer on the desk without a pointer (WCAG 2.5.7, 2.1.1): the Move button picks it up,
//! the arrow keys step it through valid placements only ([`Placement::step`]; Shift for fine steps), the
//! button again drops it, Escape puts it back. Everything said about it is kept here as one line, which
//! the page shows as a live region, so a screen reader hears each step.

use overdesk_proto::{PeerId, Rect};
use overdeskd::controller::{BlockView, Command, DeskView};
use overdeskd::{Placement, Side};

use crate::arranger::{boxed, offset_words, place_words, placed_at, sits};

/// A computer picked up from the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    /// The computer.
    peer: PeerId,
    /// Where it sat when picked up, for Escape.
    from: Placement,
    /// Where it would sit if dropped now.
    at: Placement,
}

/// What the desk keeps between events: the computer picked up, what was last said about it, and the
/// move this app asked for that the controller has not yet published.
#[derive(Debug, Default)]
pub(super) struct Moves {
    /// The computer picked up, if any.
    held: Option<Held>,
    /// The live line: what the last change did, or empty for where the computer sits now.
    said: String,
    /// A move sent to the controller, until a state shows it done: not to be announced as made elsewhere.
    sent: Option<(PeerId, Placement)>,
}

impl Moves {
    /// The computer picked up, if any.
    pub(super) fn held(&self) -> Option<PeerId> {
        self.held.map(|h| h.peer)
    }

    /// The other computer of `desk` if it is `peer`.
    fn other(desk: &DeskView, peer: PeerId) -> Option<&BlockView> {
        desk.other.as_ref().filter(|b| b.id == peer)
    }

    /// Where `other` sits against this computer: as the controller says, else worked out from its monitors.
    pub(super) fn placement_of(desk: &DeskView, other: &BlockView) -> Option<Placement> {
        other.placement.or_else(|| {
            let ((mine, mo), (theirs, to)) = (boxed(&desk.me)?, boxed(other)?);
            Placement::of(&mine, &theirs, (to.0 - mo.0, to.1 - mo.1))
        })
    }

    /// The line to show: the last thing said, else where the computer sits.
    pub(super) fn line(&self, desk: &DeskView) -> String {
        if !self.said.is_empty() {
            return self.said.clone();
        }
        desk.other
            .as_ref()
            .map_or_else(String::new, |o| sits(o, desk.me.monitors.len()))
    }

    /// The computers as the desk draws them: the other one where it would be dropped while it is picked up.
    pub(super) fn blocks(&self, desk: &DeskView) -> Vec<BlockView> {
        let other = desk.other.as_ref().map(|o| match self.held {
            Some(h) if h.peer == o.id => placed_at(&desk.me, o, h.at).unwrap_or_else(|| o.clone()),
            _ => o.clone(),
        });
        std::iter::once(desk.me.clone()).chain(other).collect()
    }

    /// The Move button was pressed: picks the computer up, or (when it is the one held) drops it where it is.
    /// The command to send, when it moved.
    pub(super) fn press(&mut self, desk: &DeskView, peer: PeerId) -> Option<Command> {
        let other = Self::other(desk, peer)?;
        let mine = desk.me.monitors.len();
        if let Some(h) = self.held.take()
            && h.peer == peer
        {
            if h.at == h.from {
                self.said = format!("{} stays {}.", other.name, place_words(h.at, mine));
                return None;
            }
            self.said = format!("{} is now {}.", other.name, place_words(h.at, mine));
            self.sent = Some((peer, h.at));
            return Some(Command::Arrange { peer, placement: h.at });
        }
        let Some(from) = Self::placement_of(desk, other) else {
            self.said = format!("{} can't be moved yet.", other.name);
            return None;
        };
        self.held = Some(Held { peer, from, at: from });
        self.said = format!(
            "{} picked up. Arrow keys move it, Enter drops it, Escape cancels.",
            other.name
        );
        None
    }

    /// An arrow key while a computer is picked up: one step towards `dir` (a small one when `fine`).
    pub(super) fn nudge(&mut self, desk: &DeskView, dir: Side, fine: bool) {
        self.nudge_with(desk, dir, fine, None);
    }

    /// [`Moves::nudge`] stepping by the caller's policy when given, else against this computer by [`Placement::step`].
    pub(super) fn nudge_with(
        &mut self,
        desk: &DeskView,
        dir: Side,
        fine: bool,
        step: Option<&crate::arranger::Step<'_>>,
    ) {
        let Some(h) = self.held.as_mut() else { return };
        let Some(other) = Self::other(desk, h.peer) else {
            self.held = None;
            return;
        };
        let next = if let Some(step) = step {
            step(h.peer, h.at, dir, fine)
        } else {
            let (Some((mine, _)), Some((theirs, _))) = (boxed(&desk.me), boxed(other)) else {
                return;
            };
            h.at.step(&mine, &theirs, dir, fine)
        };
        self.said = if next == h.at {
            let way = match dir {
                Side::Left => "left",
                Side::Right => "right",
                Side::Above => "up",
                Side::Below => "down",
            };
            format!("Nothing further {way}.")
        } else {
            h.at = next;
            let mut said = format!("{}, {}", other.name, place_words(next, desk.me.monitors.len()));
            if let Some(by) = offset_words(next) {
                said.push_str(&format!(", {by}"));
            }
            said
        };
    }

    /// Escape, or the window lost the focus: puts the computer back.
    pub(super) fn cancel(&mut self) {
        if self.held.take().is_some() {
            self.said = "Move cancelled.".into();
        }
    }

    /// A drop by pointer: the command to send, and what is said.
    pub(super) fn arranged(&mut self, desk: &DeskView, peer: PeerId, placement: Placement) -> Command {
        self.held = None;
        self.sent = Some((peer, placement));
        let name = Self::other(desk, peer).map_or("The computer", |o| o.name.as_str());
        self.said = format!("{name} is now {}.", place_words(placement, desk.me.monitors.len()));
        Command::Arrange { peer, placement }
    }

    /// The controller published a new desk. Another computer, or one that moved by itself (the other
    /// computer moved it), ends a pick-up; a move not made here is said.
    pub(super) fn settle(&mut self, old: Option<&DeskView>, new: Option<&DeskView>) {
        let (before, after) = (old.and_then(|d| d.other.as_ref()), new.and_then(|d| d.other.as_ref()));
        let (Some(before), Some(after), Some(desk)) = (before, after, new) else {
            *self = Self::default();
            return;
        };
        if before.id != after.id {
            *self = Self::default();
            return;
        }
        let ours = |monitors: &[Rect]| {
            self.sent
                .and_then(|(peer, p)| placed_at(&desk.me, after, p).filter(|b| b.id == peer))
                .is_some_and(|b| b.monitors == monitors)
        };
        if before.monitors == after.monitors {
            return;
        }
        if ours(&after.monitors) {
            self.sent = None;
            return;
        }
        let held = self.held.take().is_some();
        let place = Self::placement_of(desk, after).map_or_else(String::new, |p| {
            format!(" It is now {}.", place_words(p, desk.me.monitors.len()))
        });
        self.said = format!(
            "{}{} was moved on the other computer.{place}",
            if held { "Move cancelled. " } else { "" },
            after.name
        );
    }
}

#[cfg(test)]
mod tests;
