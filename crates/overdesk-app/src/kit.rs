// SPDX-License-Identifier: AGPL-3.0-only
//! The app's shared widgets and styles, public so another build's screens (loaded through
//! [`ProUi`](crate::ProUi)) look like the app's own. Generic over the message type where a widget
//! sends a [`Command`]: `M: From<Command>` (the app's own [`Msg`](crate::Msg) is one).
//!
//! The open Desk map is exactly two screens and is not exported: a build that draws more brings its own.

use iced::widget::{Button, Space, button, canvas, container, row, text, tooltip};
use iced::{Alignment, Element, Fill, Font, Theme, font};
use overdesk_proto::Os;
use overdeskd::controller::Command;

use crate::INTER;

/// A label shortened with an ellipsis to fit a width, remembered: the Desk map's own helper, public for the Pro Desk map.
#[doc(hidden)]
pub use crate::desk::fit;
/// The Desk map's screen chrome and layout, public so the Pro Desk map can reuse them instead of copying.
#[doc(hidden)]
pub use crate::desk::{Ribbon, draw_labels, draw_light, draw_ribbon, fit_rects, ribbon_between, screen_chrome};
pub use crate::icons::{Icon, Logo};
pub use crate::style;

/// The side of an OS mark: about the cap height of the text beside it.
const MARK: f32 = 13.0;

/// An operating system, named for people. A secondary detail: devices are named by their
/// own computer name, never by a guessed role.
pub fn os_word(os: Os) -> &'static str {
    match os {
        Os::MacOs => "macOS",
        Os::Windows => "Windows",
        Os::Linux => "Linux",
        Os::Android => "Android TV",
    }
}

/// A device's name with its OS mark before it. The OS is also named in a tooltip, so the mark is
/// never the only carrier; with no OS known the mark's space stays, so names line up.
pub fn named<'a, M: 'a>(os: Option<Os>, name: text::Text<'a>) -> Element<'a, M> {
    marked(Icon::of(os), os.map_or("", os_word), name)
}

/// A name with `icon` before it and `what` in the tooltip of the mark; with no icon the mark's space stays.
pub fn marked<'a, M: 'a>(icon: Option<Icon>, what: &'a str, name: text::Text<'a>) -> Element<'a, M> {
    let mark: Element<'a, M> = match icon {
        Some(icon) => tooltip(
            canvas(Logo(icon)).width(MARK).height(MARK),
            container(text(what).size(12))
                .padding([3, 8])
                .style(container::rounded_box),
            tooltip::Position::Bottom,
        )
        .into(),
        None => Space::new().width(MARK).height(MARK).into(),
    };
    row![mark, name].spacing(6).align_y(Alignment::Center).into()
}

/// A screen title: large and semibold.
pub fn title<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).size(29).font(bold()).align_x(Alignment::Center)
}

/// Muted supporting text under a title, centred.
pub fn subtitle<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).style(muted).align_x(Alignment::Center)
}

/// A button with its label at the page's main size; the caller adds style and action.
pub fn big<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Button<'a, M> {
    button(text(label)).padding([10, 22])
}

/// [`big`] with the wider padding the pairing screens use.
pub fn wide<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Button<'a, M> {
    button(text(label)).padding([11, 26])
}

/// A button for a side action: small label, the style and action left to the caller.
pub fn small<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Button<'a, M> {
    button(text(label).size(13)).padding([6, 12])
}

/// The smallest button, for rows of options and banners.
pub fn tiny<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Button<'a, M> {
    button(text(label).size(13)).padding([4, 10])
}

/// Makes `b` the secondary button that ends the current attempt or session.
pub fn cancel<'a, M: From<Command> + 'a>(b: Button<'a, M>) -> Button<'a, M> {
    b.style(style::secondary).on_press(Command::Disconnect.into())
}

/// Inter Semibold, for titles and emphasis.
pub fn bold() -> Font {
    Font {
        weight: font::Weight::Semibold,
        ..INTER
    }
}

/// Secondary text in the theme's muted ink.
pub fn muted(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(style::muted(theme)),
    }
}

/// A dismissible notice strip above the current screen; `dismiss` is what pressing Dismiss sends.
pub fn banner<'a, M: Clone + 'a>(text_: &'a str, dismiss: M) -> Element<'a, M> {
    container(
        row![
            text(text_).size(13).style(muted).width(Fill),
            tiny("Dismiss").style(style::secondary).on_press(dismiss),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding(10)
    .style(style::panel)
    .into()
}
