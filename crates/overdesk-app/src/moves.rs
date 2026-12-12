// SPDX-License-Identifier: AGPL-3.0-only
//! Moving a computer on the desk without a pointer (WCAG 2.5.7, 2.1.1): the Move button picks it up,
//! the arrow keys step it through valid placements only ([`Placement::step`]; Shift for fine steps), the
//! button again drops it, Escape puts it back. Everything said about it is kept here as one line, which
//! the page shows as a live region, so a screen reader hears each step.

use overdesk_proto::PeerId;
use overdeskd::controller::{BlockView, Command, DeskView};
use overdeskd::{Placement, Side};

use crate::arranger::{boxed, offset_words, place_words, placed_at, sits};

/// What [`Moves`] asks of a desk: this computer, the others that can be picked up, and where a placement puts one.
/// A [`DeskView`] answers against this computer; a build that places a computer against any other answers its own way,
/// so [`Moves`] holds no rule about how many computers there are or which one a placement is against.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub trait Seats {
    /// This computer.
    fn mine(&self) -> &BlockView;
    /// The other computers, which can be picked up.
    fn others(&self) -> &[BlockView];
    /// Where `peer` sits now; `None` when that cannot be worked out, which makes it unmovable.
    fn placement(&self, peer: PeerId) -> Option<Placement>;
    /// One keyboard step of `peer`, sitting at `at`, towards `dir` (a small one when `fine`): a valid placement, `at` itself when none is.
    fn step(&self, peer: PeerId, at: Placement, dir: Side, fine: bool) -> Option<Placement>;
    /// `peer` as it would sit at `at`; `None` if `at` does not fit.
    fn place(&self, peer: PeerId, at: Placement) -> Option<BlockView>;
    /// Where `at` puts `peer`, in words: "left of your monitor 1".
    fn words(&self, peer: PeerId, at: Placement) -> String;
    /// `other` in words for the live line: its name, and where it sits.
    fn sits(&self, other: &BlockView) -> String;
}

/// The desk of two computers: everything is against this computer.
impl Seats for DeskView {
    fn mine(&self) -> &BlockView {
        &self.me
    }

    fn others(&self) -> &[BlockView] {
        self.other.as_slice()
    }

    fn placement(&self, peer: PeerId) -> Option<Placement> {
        let other = self.other.as_ref().filter(|b| b.id == peer)?;
        other.placement.or_else(|| {
            let ((mine, mo), (theirs, to)) = (boxed(&self.me)?, boxed(other)?);
            Placement::of(&mine, &theirs, (to.0.checked_sub(mo.0)?, to.1.checked_sub(mo.1)?))
        })
    }

    fn step(&self, peer: PeerId, at: Placement, dir: Side, fine: bool) -> Option<Placement> {
        let other = self.other.as_ref().filter(|b| b.id == peer)?;
        let ((mine, _), (theirs, _)) = (boxed(&self.me)?, boxed(other)?);
        Some(at.step(&mine, &theirs, dir, fine))
    }

    fn place(&self, peer: PeerId, at: Placement) -> Option<BlockView> {
        placed_at(&self.me, self.other.as_ref().filter(|b| b.id == peer)?, at)
    }

    fn words(&self, _: PeerId, at: Placement) -> String {
        place_words(at, self.me.monitors.len())
    }

    fn sits(&self, other: &BlockView) -> String {
        sits(other, self.me.monitors.len())
    }
}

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
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Moves {
    /// The computer picked up, if any.
    held: Option<Held>,
    /// The live line: what the last change did, or empty for where the computer sits now.
    said: String,
    /// A move sent to the controller, until a state shows it done: not to be announced as made elsewhere.
    sent: Option<(PeerId, Placement)>,
}

impl Moves {
    /// The computer picked up, if any.
    pub fn held(&self) -> Option<PeerId> {
        self.held.map(|h| h.peer)
    }

    /// Where `other` sits against this computer of `desk`: as the controller says, else worked out from its monitors.
    pub(super) fn placement_of(desk: &DeskView, other: &BlockView) -> Option<Placement> {
        desk.placement(other.id)
    }

    /// The line to show: the last thing said, else where the first other computer sits.
    pub fn line(&self, desk: &(impl Seats + ?Sized)) -> String {
        if !self.said.is_empty() {
            return self.said.clone();
        }
        desk.others().first().map_or_else(String::new, |o| desk.sits(o))
    }

    /// The computers as the desk draws them: the one picked up where it would be dropped.
    pub fn blocks(&self, desk: &(impl Seats + ?Sized)) -> Vec<BlockView> {
        let moved = |o: &BlockView| match self.held {
            Some(h) if h.peer == o.id => desk.place(o.id, h.at).unwrap_or_else(|| o.clone()),
            _ => o.clone(),
        };
        std::iter::once(desk.mine().clone())
            .chain(desk.others().iter().map(moved))
            .collect()
    }

    /// The Move button was pressed: picks the computer up, or (when it is the one held) drops it where it is.
    /// The command to send, when it moved.
    pub fn press(&mut self, desk: &(impl Seats + ?Sized), peer: PeerId) -> Option<Command> {
        let other = desk.others().iter().find(|b| b.id == peer)?;
        if let Some(h) = self.held.take()
            && h.peer == peer
        {
            if h.at == h.from {
                self.said = format!("{} stays {}.", other.name, desk.words(peer, h.at));
                return None;
            }
            self.said = format!("{} is now {}.", other.name, desk.words(peer, h.at));
            self.sent = Some((peer, h.at));
            return Some(Command::Arrange { peer, placement: h.at });
        }
        let Some(from) = desk.placement(peer) else {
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
    pub fn nudge(&mut self, desk: &(impl Seats + ?Sized), dir: Side, fine: bool) {
        let Some(h) = self.held.as_mut() else { return };
        let Some(other) = desk.others().iter().find(|b| b.id == h.peer) else {
            self.held = None;
            return;
        };
        let Some(next) = desk.step(h.peer, h.at, dir, fine) else {
            return;
        };
        self.said = if next == h.at {
            let way = match dir {
                Side::Left => "left",
                Side::Right => "right",
                Side::Above => "up",
                Side::Below => "down",
            };
            blocked(&self.said, way)
        } else {
            h.at = next;
            let mut said = format!("{}, {}", other.name, desk.words(h.peer, next));
            if let Some(by) = offset_words(next) {
                said.push_str(&format!(", {by}"));
            }
            said
        };
    }

    /// Escape, or the window lost the focus: puts the computer back.
    pub fn cancel(&mut self) {
        if self.held.take().is_some() {
            self.said = "Move cancelled.".into();
        }
    }

    /// A drop by pointer: the command to send, and what is said.
    pub fn arranged(&mut self, desk: &(impl Seats + ?Sized), peer: PeerId, placement: Placement) -> Command {
        self.held = None;
        self.sent = Some((peer, placement));
        let name = desk
            .others()
            .iter()
            .find(|b| b.id == peer)
            .map_or("The computer", |o| o.name.as_str());
        self.said = format!("{name} is now {}.", desk.words(peer, placement));
        Command::Arrange { peer, placement }
    }

    /// The controller published a new desk. Other computers than before, or one whose placement changed by
    /// itself (the other computer moved it), end a pick-up; a move not made here is said.
    pub fn settle<S: Seats + ?Sized>(&mut self, old: Option<&S>, new: Option<&S>) {
        let (Some(old), Some(new)) = (old, new) else {
            *self = Self::default();
            return;
        };
        let ids = |s: &S| s.others().iter().map(|b| b.id).collect::<Vec<_>>();
        if ids(old).is_empty() || ids(old) != ids(new) {
            *self = Self::default();
            return;
        }
        for (before, after) in old.others().iter().zip(new.others()) {
            // The same placement over moved rectangles is our own monitors changing, not a move.
            // Without a placement from the controller, the one the desk works out is compared.
            let at = |s: &S, b: &BlockView| b.placement.or_else(|| s.placement(b.id));
            if before.monitors == after.monitors || at(old, before).is_some_and(|p| at(new, after) == Some(p)) {
                continue;
            }
            let ours = self
                .sent
                .and_then(|(peer, p)| new.place(peer, p).filter(|b| b.id == after.id))
                .is_some_and(|b| b.monitors == after.monitors);
            if ours {
                self.sent = None;
                return;
            }
            let held = self.held.take().is_some();
            let place = new
                .placement(after.id)
                .map_or_else(String::new, |p| format!(" It is now {}.", new.words(after.id, p)));
            self.said = format!(
                "{}{} was moved on the other computer.{place}",
                if held { "Move cancelled. " } else { "" },
                after.name
            );
            return;
        }
    }
}

/// "Nothing further {way}." for an arrow that goes nowhere: worded differently from the line before when that
/// was the same, because a reader says a live line again only when its text changes.
fn blocked(before: &str, way: &str) -> String {
    let plain = format!("Nothing further {way}.");
    if before == plain {
        format!("Still nothing further {way}.")
    } else {
        plain
    }
}

#[cfg(test)]
mod tests;
