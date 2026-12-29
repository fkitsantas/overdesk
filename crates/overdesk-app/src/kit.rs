// SPDX-License-Identifier: AGPL-3.0-only
//! The app's shared widgets and styles, public so another build's screens (loaded through
//! [`ProUi`](crate::ProUi)) look like the app's own. Generic over the message type where a widget
//! sends a [`Command`]: `M: From<Command>` (the app's own [`Msg`](crate::Msg) is one).
//!
//! The [`Arranger`] is the Desk map: it draws the blocks it is given and has no limit of its own, so a build that
//! shows more computers than this one's two passes more blocks.

use iced::widget::{self, Space, canvas, column, container, row, text, tooltip};
use iced::{Alignment, Element, Fill, Font, Padding, Theme, font};
use overdesk_proto::{Os, PeerId};
use overdeskd::controller::Command;

use crate::INTER;
use crate::motion::Fx;

pub use crate::arranger::{Arranger, Snap, Spot};
pub use crate::icons::{Icon, Logo};
pub use crate::keyed::keyed_column;
pub use crate::motion::{Fade, Fx as Motion};
pub use crate::style;
use crate::style::{PANEL, PILL};
/// The id Pro focuses: the always-present address toggle that takes focus when a row vanishes.
#[doc(hidden)]
pub use crate::view::ADDRESS_TOGGLE;
/// The id of a status page's main action, which takes the focus when the control that had it goes. A page Pro
/// draws in place of the host's gives its main action this id.
#[doc(hidden)]
pub use crate::view::STATUS_ACTION;

/// A button's look at rest, shared between the widget and the wash.
type Look<'a> = std::rc::Rc<dyn Fn(&Theme, widget::button::Status) -> widget::button::Style + 'a>;

/// A button that warms to the cursor and presses with an eased wash ([`Motion`]) instead of the
/// instant colour change of the plain widget. It has the plain button's builder, so screens use it the same way.
/// Unlike the plain widget it is reachable from the keyboard: Tab focuses it (with a ring), Enter and Space press it.
pub struct Button<'a, M> {
    /// The widget underneath.
    inner: widget::Button<'a, M>,
    /// What pressing it sends; `None` is a disabled button, which Tab skips.
    press: Option<M>,
    /// The look at rest, kept so the wash knows whether the label is light.
    look: Option<Look<'a>>,
    /// The id the keyboard focus can be sent to ([`Host::focus`](crate::Host::focus)).
    id: Option<widget::Id>,
    /// What its state means to a screen reader; `None` for a plain button.
    selected: Option<crate::a11y::State>,
    /// What a screen reader calls it, when the text shown is not the whole of it.
    named: Option<String>,
    /// Shown only while the keyboard has it ([`Fx::focus_only`]).
    focus_only: bool,
}

/// A button around `content`, not yet pressable.
pub fn button<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Button<'a, M> {
    Button {
        inner: widget::button(content),
        press: None,
        look: None,
        id: None,
        selected: None,
        named: None,
        focus_only: false,
    }
}

impl<'a, M: 'a> Button<'a, M> {
    /// The space between the button's edge and its content.
    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    /// Names the button, so the app can put the keyboard focus on it ([`Host::focus`](crate::Host::focus)).
    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// What a screen reader calls it (the visible text is unchanged): it names the device a button is for, and stays fixed while a toggle's text changes.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.named = Some(name.into());
        self
    }

    /// Marks it as one choice of several, the chosen one when `on`: a screen reader says so.
    pub fn selected(mut self, on: bool) -> Self {
        self.selected = Some(crate::a11y::State::Chosen(on));
        self
    }

    /// Marks it as a setting that is on or off: a screen reader reads it as a switch.
    pub fn switch(mut self, on: bool) -> Self {
        self.selected = Some(crate::a11y::State::On(on));
        self
    }

    /// Marks it as showing or hiding more of the page: a screen reader says expanded or collapsed.
    pub fn expanded(mut self, open: bool) -> Self {
        self.selected = Some(crate::a11y::State::Open(open));
        self
    }

    /// Hidden until Tab reaches it, when `on`: for a control the pointer has another way to do ([`Fx::focus_only`]).
    pub fn focus_only(mut self, on: bool) -> Self {
        self.focus_only = on;
        self
    }

    /// The look at rest; hover and press are the wash's.
    pub fn style(mut self, style: impl Fn(&Theme, widget::button::Status) -> widget::button::Style + 'a) -> Self {
        let look: Look<'a> = std::rc::Rc::new(style);
        let inner = look.clone();
        self.inner = self.inner.style(move |t, s| inner(t, s));
        self.look = Some(look);
        self
    }
}

impl<'a, M: Clone + 'a> Button<'a, M> {
    /// What pressing sends.
    pub fn on_press(self, message: M) -> Self {
        self.on_press_maybe(Some(message))
    }

    /// What pressing sends, or a disabled button for `None`.
    pub fn on_press_maybe(mut self, message: Option<M>) -> Self {
        self.inner = self.inner.on_press_maybe(message.clone());
        self.press = message;
        self
    }
}

impl<'a, M: Clone + 'a> From<Button<'a, M>> for Element<'a, M> {
    fn from(b: Button<'a, M>) -> Self {
        let mut fx = Fx::new(b.inner)
            .hover(PILL, b.press.is_some())
            .button(b.selected)
            .focus_only(b.focus_only);
        if let Some(id) = b.id {
            fx = fx.id(id);
        }
        if let Some(name) = b.named {
            fx = fx.named(name);
        }
        if let Some(look) = b.look {
            fx = fx.light_label(move |t| crate::style::is_light(look(t, widget::button::Status::Active).text_color));
        }
        match b.press {
            Some(message) => fx.activate(move || message.clone()),
            None => fx,
        }
        .into()
    }
}

/// A panel row (a nearby device) that warms to the cursor, fading as `fade` says.
pub fn row_fx<'a, M: 'a>(content: impl Into<Element<'a, M>>, fade: Option<Fade>) -> Element<'a, M> {
    Fx::new(content).hover(PANEL, true).hover_only().fade(fade).into()
}

/// A nearby device's card, one look for every build: a glyph with `initial`, the `name` over its `status` (and a
/// teal "Paired" when `paired`), then `forget` and `go`, each `None` for none. `go` is none while the row asks first, so it offers only
/// the answer to the question. Fades as `fade` says.
pub fn device_card<'a, M: 'a>(
    initial: char,
    name: Element<'a, M>,
    status: &'a str,
    paired: bool,
    forget: Option<Element<'a, M>>,
    go: Option<Element<'a, M>>,
    fade: Option<Fade>,
) -> Element<'a, M> {
    let mut info = row![text(status).style(muted)].spacing(8);
    if paired {
        info = info.push(text("Paired").style(style::teal));
    }
    let glyph = container(text(initial.to_string()).size(15).font(bold()))
        .center(38)
        .style(style::glyph);
    row_fx(
        container(
            row![
                Fx::new(glyph).decorative(),
                // Fills, so the buttons are measured first and a long name wraps in what they leave.
                column![name, info].spacing(2).width(Fill),
                forget.unwrap_or_else(|| Space::new().into()),
                go.unwrap_or_else(|| Space::new().into()),
            ]
            .spacing(14)
            .align_y(Alignment::Center),
        )
        .padding([12, 16])
        .width(Fill)
        .style(style::panel),
        fade,
    )
}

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
/// never the only carrier; with no OS known the mark's space stays, so names line up. `name` may be wrapped text (a heading).
pub fn named<'a, M: 'a>(os: Option<Os>, name: impl Into<Element<'a, M>>) -> Element<'a, M> {
    mark_row(Icon::of(os), os.map_or("", os_word), name, true)
}

/// [`named`] for a row that also writes the OS in words beside it: a screen reader reads those, not the mark.
pub fn named_quiet<'a, M: 'a>(os: Option<Os>, name: text::Text<'a>) -> Element<'a, M> {
    marked_quiet(Icon::of(os), os.map_or("", os_word), name)
}

/// [`marked`] for a row that also writes `what` in words beside it: a screen reader reads those, not the mark.
pub fn marked_quiet<'a, M: 'a>(icon: Option<Icon>, what: &'a str, name: text::Text<'a>) -> Element<'a, M> {
    mark_row(icon, what, name.wrapping(ANYWHERE), false)
}

/// A name with `icon` before it and `what` in the tooltip of the mark; with no icon the mark's space stays.
pub fn marked<'a, M: 'a>(icon: Option<Icon>, what: &'a str, name: text::Text<'a>) -> Element<'a, M> {
    mark_row(icon, what, name.wrapping(ANYWHERE), true)
}

/// How a computer's name wraps: one long word breaks too, or it would run under the buttons beside it.
const ANYWHERE: text::Wrapping = text::Wrapping::WordOrGlyph;

/// [`marked`], and whether a screen reader is told `what`.
fn mark_row<'a, M: 'a>(
    icon: Option<Icon>,
    what: &'a str,
    name: impl Into<Element<'a, M>>,
    says: bool,
) -> Element<'a, M> {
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
    // The tooltip is for the mouse; a screen reader is told the same words.
    let mark = if what.is_empty() || !says {
        mark
    } else {
        Fx::new(mark).says(what).into()
    };
    row![mark, name.into()].spacing(6).align_y(Alignment::Center).into()
}

/// What the connected page says about the cursor: the status line and the hint under it, for
/// the peer `peer` on the computer `me`, whose take-back chord is `escape`. Shared so every build words it alike.
pub fn status_lines(me: &str, peer: &str, mode: overdeskd::Mode, escape: &str) -> (String, String) {
    use overdeskd::Mode;
    match mode {
        Mode::Local => (
            format!("Cursor is on {me}"),
            format!("Move the cursor across the screen edge to use {peer}."),
        ),
        Mode::Driving => (
            format!("Cursor is on {peer}"),
            format!("Press {escape} to take back control at any time."),
        ),
        Mode::Driven => (
            format!("{peer} is using {me}"),
            "Move this computer's mouse to take control back.".into(),
        ),
    }
}

/// A screen title: large and semibold, and a heading for a screen reader.
pub fn title<'a, M: 'a>(s: impl text::IntoFragment<'a>) -> Element<'a, M> {
    Fx::new(text(s).size(29).font(bold()).align_x(Alignment::Center))
        .heading(1)
        .into()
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

/// A button for a side action, a row of options or a banner: small label, the style and action left to the caller.
pub fn small<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Button<'a, M> {
    button(text(label).size(13)).padding([6, 12])
}

/// The ids of the step buttons [`nudges`] shows, left, up, down and right: Tab may walk onto them without
/// putting the computer back.
pub(crate) const STEPS: [&str; 4] = ["step-left", "step-up", "step-down", "step-right"];

/// While the computer `name` is picked up, four buttons that step it left, up, down and right as the arrow keys do,
/// so a pointer that cannot drag moves it without a keyboard. Otherwise nothing, in the same slot, so the focus stays.
/// Tab reaches them from the Move button; a step hands the focus back to it, so Enter drops as the live line says.
pub fn nudges<'a>(name: &str, held: bool) -> Element<'a, crate::Msg> {
    if !held {
        return Space::new().into();
    }
    let step = |label: &'static str, side, id: &'static str| {
        small(label)
            .id(id)
            .named(format!("Move {name} {}", label.to_lowercase()))
            .style(style::secondary)
            .on_press(crate::Msg(crate::Message::Nudge(side, false)))
    };
    row![
        step("Left", overdeskd::Side::Left, STEPS[0]),
        step("Up", overdeskd::Side::Above, STEPS[1]),
        step("Down", overdeskd::Side::Below, STEPS[2]),
        step("Right", overdeskd::Side::Right, STEPS[3]),
    ]
    .spacing(6)
    .into()
}

/// Makes `b` the secondary button that ends the current attempt or session.
pub fn cancel<'a, M: From<Command> + Clone + 'a>(b: Button<'a, M>) -> Button<'a, M> {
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

/// A small muted line under a heading or beside a control.
pub fn aside<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).size(13).style(muted)
}

/// Where a Forget is: one device at a time is asked about, sent, or said as forgotten. Shared so the app and
/// Pro's panel keep the same rules: asking or sending replaces what was there, and only [`Forget::Said`] shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Forget {
    /// Nothing is being forgotten.
    #[default]
    Idle,
    /// The user was asked to confirm forgetting this device.
    Asking(PeerId),
    /// The Forget of this device (with its name) was sent: it is said once the controller no longer lists it.
    Sent(PeerId, String),
    /// The device with this name is gone: a quiet "Forgot {name}" line says so until the user moves on.
    Said(String),
}

impl Forget {
    /// The device whose Forget waits for the user's answer.
    pub fn asking(&self) -> Option<PeerId> {
        match self {
            Self::Asking(id) => Some(*id),
            _ => None,
        }
    }

    /// The name of the device just forgotten, for [`forgot_line`].
    pub fn said(&self) -> Option<&str> {
        match self {
            Self::Said(name) => Some(name),
            _ => None,
        }
    }

    /// Backs out of the question: the device it was about, if one was asked.
    pub fn cancel(&mut self) -> Option<PeerId> {
        let id = self.asking();
        if id.is_some() {
            *self = Self::Idle;
        }
        id
    }

    /// The user confirmed: the device asked about, now [`Sent`](Self::Sent) when its `name` is known (a device
    /// the state no longer lists has nothing to say afterwards).
    pub fn confirm(&mut self, name: Option<String>) -> Option<PeerId> {
        let id = self.cancel()?;
        if let Some(name) = name {
            *self = Self::Sent(id, name);
        }
        Some(id)
    }

    /// The user has seen the line, or looked away: a sent Forget or a said one ends (a question stays).
    pub fn dismiss(&mut self) {
        if matches!(self, Self::Sent(..) | Self::Said(_)) {
            *self = Self::Idle;
        }
    }

    /// The list changed: a said line ends, anything else stays.
    pub fn clear_said(&mut self) {
        if self.said().is_some() {
            *self = Self::Idle;
        }
    }

    /// Takes in the controller's list: a question about a device `listed` no longer has nothing left to
    /// confirm. A sent Forget is said once the device is gone, and ends unsaid when `failed` (a notice the user
    /// has not seen, with the device still listed: the write failed).
    pub fn settle(&mut self, listed: impl Fn(PeerId) -> bool, failed: bool) {
        *self = match std::mem::take(self) {
            Self::Asking(id) if !listed(id) => Self::Idle,
            Self::Sent(id, name) if !listed(id) => Self::Said(name),
            Self::Sent(id, name) if !failed => Self::Sent(id, name),
            Self::Sent(..) => Self::Idle,
            kept => kept,
        };
    }
}

/// `label`, with a check mark in front while `on`, so a selected choice is not told by colour alone.
pub fn ticked(label: &str, on: bool) -> String {
    if on {
        format!("\u{2713} {label}")
    } else {
        label.to_owned()
    }
}

/// The quiet line that says the device `name` was forgotten. Shared so every build words it alike.
pub fn forgot_line(name: &str) -> String {
    format!("Forgot {name}")
}

/// The question a Forget button asks about the device `name`. Shared so every build words it alike.
pub fn forget_prompt(name: &str) -> String {
    format!("Forget {name}? You'll need to pair again.")
}

/// The id of the Cancel button of a device's Forget question, where the focus lands when it opens (Forget itself would
/// let a quick double Enter confirm). Per device, because the app's list and Pro's Apple TV list each ask their own.
pub fn forget_cancel_id(id: &PeerId) -> String {
    format!("forget-confirm:{}", id.to_hex())
}

/// The id of a device's Forget button, where the focus returns when the question is cancelled.
pub fn forget_id(id: &PeerId) -> String {
    format!("forget:{}", id.to_hex())
}

/// A Forget button for the device `name` (`id`), or once `confirming` the question with its Forget and Cancel, carrying
/// [`forget_cancel_id`] and [`forget_id`] so the keyboard focus can follow the swap; `messages` are
/// what Forget asks, what the confirming Forget sends, and what Cancel sends. One flow for every build and list.
pub fn forget_row<'a, M: Clone + 'a>(
    name: &str,
    confirming: bool,
    id: PeerId,
    [ask, confirm, cancel]: [M; 3],
) -> Element<'a, M> {
    if confirming {
        // The question has its own line, capped in width so a long name wraps instead of overflowing.
        widget::column![
            live(text(forget_prompt(name)).size(13)),
            row![
                small("Forget")
                    .named(format!("Forget {name}"))
                    .style(style::primary)
                    .on_press(confirm),
                small("Cancel")
                    .named(format!("Cancel, keep {name}"))
                    .id(forget_cancel_id(&id))
                    .style(style::secondary)
                    .on_press(cancel),
            ]
            .spacing(8),
        ]
        .spacing(6)
        .max_width(280)
        .align_x(Alignment::End)
        .into()
    } else {
        small("Forget")
            .named(format!("Forget {name}"))
            .id(forget_id(&id))
            .style(style::secondary)
            .on_press(ask)
            .into()
    }
}

/// `content` as a status line: a screen reader says it when it changes (a notice, an error, a hint).
pub fn live<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    Fx::new(content).live().into()
}

/// The code `code`, shown as `text_` and said by a screen reader character by character, in the groups its spaces
/// or hyphens make ("123 456" as "1 2 3, 4 5 6"): a speech engine would read two numbers, and "012" without its zero.
pub fn digits<'a, M: 'a>(text_: text::Text<'a>, code: &str) -> Element<'a, M> {
    let said = code
        .split(|c: char| c.is_whitespace() || c == '-')
        .map(|group| group.chars().map(String::from).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(", ");
    Fx::new(Fx::new(text_).decorative()).says(said).into()
}

/// The teal dot before "Windows, connected": colour only decorates, the words say it, so a screen reader skips it.
pub fn dot<'a, M: 'a>() -> Element<'a, M> {
    Fx::new(text("●").size(11).style(style::teal)).decorative().into()
}

/// Who is connected: `head` (the computer's mark and name) over [`dot`] and `words`, such as "Windows, connected".
pub fn connected_who<'a, M: 'a>(head: impl Into<Element<'a, M>>, words: String) -> widget::Column<'a, M> {
    let said = row![dot::<M>(), text(words).style(muted)]
        .spacing(6)
        .align_y(Alignment::Center);
    column![head.into(), said].spacing(2)
}

/// The text field `input`, which holds `typed` and sends `on_input` as it changes, whether the user types or a
/// screen reader sets it. A reader reads an empty field as empty (its placeholder is a hint, not a value).
/// Make every field with it, and leave the input's own `on_input` to it.
pub fn field<'a, M: Clone + 'a>(
    input: widget::TextInput<'a, M>,
    typed: &str,
    on_input: impl Fn(String) -> M + Clone + 'a,
) -> Element<'a, M> {
    Fx::new(input.on_input(on_input.clone()))
        .field(typed.is_empty(), false, on_input)
        .into()
}

/// [`field`] for a `.secure(true)` input: a screen reader calls it a password field, not a plain one
/// (iced does not tell the walk the input is secure).
pub fn secret<'a, M: Clone + 'a>(
    input: widget::TextInput<'a, M>,
    typed: &str,
    on_input: impl Fn(String) -> M + Clone + 'a,
) -> Element<'a, M> {
    Fx::new(input.on_input(on_input.clone()))
        .field(typed.is_empty(), true, on_input)
        .into()
}

/// A dismissible notice strip above the current screen; `dismiss` is what pressing Dismiss sends.
pub fn banner<'a, M: Clone + 'a>(text_: &'a str, dismiss: M) -> Element<'a, M> {
    container(
        row![
            live(aside(text_).width(Fill)),
            small("Dismiss")
                .named(format!("Dismiss: {text_}")) // two notices can show at once: say which this closes
                .style(style::secondary)
                .on_press(dismiss),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding(10)
    .style(style::panel)
    .into()
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub use crate::a11y::{Item, Kind, State, reading};

#[cfg(test)]
mod tests;
