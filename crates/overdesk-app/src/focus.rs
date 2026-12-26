// SPDX-License-Identifier: AGPL-3.0-only
//! Keyboard focus: Tab and Shift+Tab walk the controls (kit buttons and the address field; iced's own
//! buttons, toggler and pick list cannot take focus), and the page scrolls to the one that has it.

use iced::advanced::widget::operation::{Focusable, Outcome};
use iced::advanced::widget::{Id, Operation, operate};
use iced::widget::operation::{focus, focus_next, focus_previous, scroll_by, scroll_to};
use iced::widget::scrollable::AbsoluteOffset;
use iced::{Rectangle, Task, Vector};

use crate::Message;

/// The id of the page's scrollable.
pub const PAGE: &str = "page";
/// Room kept between the focused control and the page's edge: the focus ring and a little air.
const MARGIN: f32 = 16.0;

/// How far PageUp, PageDown and Space scroll the page, in pixels.
pub const STEP: f32 = 240.0;
/// More than any page is long: Home and End scroll by it, and the scrollable stops at its ends.
pub const EDGE: f32 = 1.0e6;

/// Scrolls the page by `by` pixels (negative is up), from the keyboard.
pub fn page(by: f32) -> Task<Message> {
    scroll_by(Id::new(PAGE), AbsoluteOffset { x: 0.0, y: by })
}

/// Moves the focus to the next (or, `back`, the previous) control, then scrolls it into view.
pub fn step(back: bool) -> Task<Message> {
    let focus = if back { focus_previous() } else { focus_next() };
    crate::a11y::after(focus.chain(reveal()))
}

/// Scrolls the page so the focused control shows.
pub fn reveal() -> Task<Message> {
    operate(Reveal { page: None, to: None }).then(scroll)
}

/// Scrolls the page to `to`, if the focused control needs it.
fn scroll(to: Option<f32>) -> Task<Message> {
    match to {
        Some(y) => scroll_to(Id::new(PAGE), AbsoluteOffset { x: None, y: Some(y) }),
        None => Task::none(),
    }
}

/// Puts the keyboard focus on the control named `id` (see [`crate::kit::Button::id`]), for when a control
/// was swapped for another and the new one would otherwise start unfocused, sending Tab back to the top.
pub fn to(id: impl Into<Id>) -> Task<Message> {
    crate::a11y::after(focus(id.into()).chain(reveal()))
}

/// Puts the focus on the page's first control, for a page whose controls the app cannot name (the extension's).
pub fn first() -> Task<Message> {
    // No control has the empty id: this first takes the focus from whatever inherited it, or the step would pass it on.
    crate::a11y::after(focus(Id::new("")).chain(focus_next()).chain(reveal()))
}

/// [`to`] for the extension, whose strips sit above pages it does not draw: when no control named `id` is on
/// this page, `main`, the page's main action, takes the focus instead of none.
pub fn to_or(id: String, main: &'static str) -> Task<Message> {
    let fallback = operate(AnyFocused(false)).then(move |any| if any { Task::none() } else { focus(Id::new(main)) });
    crate::a11y::after(focus(Id::from(id)).chain(fallback).chain(reveal()))
}

/// [`to`], unless a control has the focus: for a change that comes on its own, while the user may be typing somewhere else.
pub fn to_if_lost(id: &'static str) -> Task<Message> {
    operate(AnyFocused(false)).then(move |any| if any { Task::none() } else { to(id) })
}

/// Finds whether any control has the focus; unlike iced's `find_focused`, it answers when none does.
struct AnyFocused(bool);

impl Operation<bool> for AnyFocused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<bool>)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        self.0 |= state.is_focused();
    }

    fn finish(&self) -> Outcome<bool> {
        Outcome::Some(self.0)
    }
}

/// Finds the focused control and works out where the page must scroll for it to show.
struct Reveal {
    /// The page's bounds and how far it is scrolled, once met (it encloses every control).
    page: Option<(Rectangle, f32)>,
    /// The offset to scroll to, when the focused control is not fully in view.
    to: Option<f32>,
}

impl Operation<Option<f32>> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<f32>>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _content: Rectangle,
        translation: Vector,
        _state: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if id == Some(&Id::new(PAGE)) {
            self.page = Some((bounds, translation.y));
        }
    }

    fn focusable(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused()
            && let Some((page, offset)) = self.page
        {
            self.to = offset_to_show(page, offset, bounds);
        }
    }

    fn finish(&self) -> Outcome<Option<f32>> {
        Outcome::Some(self.to)
    }
}

/// Where a page at `page`, scrolled by `offset`, must scroll so that `item` (laid out unscrolled) is
/// fully inside it with [`MARGIN`] to spare; `None` when it already is.
fn offset_to_show(page: Rectangle, offset: f32, item: Rectangle) -> Option<f32> {
    let (top, bottom) = (
        item.y - page.y - MARGIN,
        item.y + item.height - page.y - page.height + MARGIN,
    );
    if top < offset {
        Some(top.max(0.0))
    } else if bottom > offset {
        // A control taller than the page shows its top, which is where its label is.
        Some(bottom.min(top))
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
