// SPDX-License-Identifier: AGPL-3.0-only
//! Keyboard focus: Tab and Shift+Tab walk the controls (kit buttons and the address field; iced's own
//! buttons, toggler and pick list cannot take focus), and the page scrolls to the one that has it.

use iced::advanced::widget::operation::{Focusable, Outcome};
use iced::advanced::widget::{Id, Operation, operate};
use iced::widget::operation::{focus, focus_next, focus_previous, scroll_to};
use iced::widget::scrollable::AbsoluteOffset;
use iced::{Rectangle, Task, Vector};

use crate::Message;

/// The id of the page's scrollable.
pub const PAGE: &str = "page";
/// Room kept between the focused control and the page's edge: the focus ring and a little air.
const MARGIN: f32 = 16.0;

/// Moves the focus to the next (or, `back`, the previous) control, then scrolls it into view.
pub fn step(back: bool) -> Task<Message> {
    let focus = if back { focus_previous() } else { focus_next() };
    focus.chain(operate(Reveal { page: None, to: None }).then(|to| match to {
        Some(y) => scroll_to(Id::new(PAGE), AbsoluteOffset { x: None, y: Some(y) }),
        None => Task::none(),
    }))
}

/// Puts the keyboard focus on the control named `id` (see [`crate::kit::Button::id`]), for when a control
/// was swapped for another and the new one would otherwise start unfocused, sending Tab back to the top.
pub fn to(id: impl Into<Id>) -> Task<Message> {
    focus(id.into())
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
mod tests {
    use super::*;

    #[test]
    fn the_page_scrolls_only_as_far_as_the_focused_control_needs() {
        let page = Rectangle::new(iced::Point::new(0.0, 100.0), iced::Size::new(600.0, 400.0));
        let at = |y: f32| Rectangle::new(iced::Point::new(0.0, y), iced::Size::new(100.0, 40.0));
        assert_eq!(offset_to_show(page, 0.0, at(300.0)), None, "already in view");
        assert_eq!(
            offset_to_show(page, 0.0, at(560.0)),
            Some(116.0),
            "below: its bottom plus the margin"
        );
        assert_eq!(
            offset_to_show(page, 500.0, at(300.0)),
            Some(184.0),
            "above: its top minus the margin"
        );
        assert_eq!(offset_to_show(page, 50.0, at(100.0)), Some(0.0), "never before the top");
    }
}
