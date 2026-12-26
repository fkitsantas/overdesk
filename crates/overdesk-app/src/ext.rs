// SPDX-License-Identifier: AGPL-3.0-only
//! The one extension point of the app: a build hands [`run_with`](crate::run_with) an [`Extension`],
//! and through it adds tray menu items, a status line, its own screens in the window ([`ProUi`], placed
//! at the [`Slot`]s), and what the licence row and a bug report say about the edition. It asks the app
//! for things through a [`Host`] (a notice, focus, a redraw, a restart, a disconnect, its state for its screens). The
//! app renders and forwards the clicks; it knows nothing about what any of it does, and with no
//! extension it is the Free app.

use std::any::Any;
use std::cell::Cell;
use std::fmt::Debug;
use std::sync::Arc;

use iced::Element;
use iced::widget::Space;
use overdeskd::controller::{AppState, Command};
use tokio::sync::mpsc;

use crate::{ActivationStart, EditionReport, Message, free_report};

/// An extra item of the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItemSpec {
    /// Handed back to [`Extension::on_menu`] when the item is chosen; must differ from the app's own ids.
    pub id: String,
    /// The text of the item.
    pub label: String,
}

/// A quiet line at the bottom of the main page, with an optional button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLine {
    /// The line's text.
    pub text: String,
    /// The button beside it: its label and whether it can be pressed. Pressing calls [`Extension::on_button`].
    pub button: Option<(String, bool)>,
}

/// What an [`Extension`] asks of the app, from any thread.
#[derive(Debug, Clone)]
pub(crate) enum Request {
    /// Show or clear the status line.
    Status(Option<StatusLine>),
    /// Show this notice until the user dismisses it.
    Notice(String),
    /// Bring the window forward.
    ShowWindow,
    /// End the session cleanly and start the app again.
    Restart,
    /// End the session cleanly and stay open.
    Disconnect,
    /// Leave the process now, after the tray icon is gone and the extension knows it was a quit.
    Exit,
    /// Put the keyboard focus on the button with this id.
    Focus(String),
    /// The extension's own state, lent to its views as [`Ctx::ext`].
    State(Opaque),
    /// Draw the window again: something the views read changed off the UI thread.
    Refresh,
}

/// What an extension keeps in the app: opaque to the app, which only hands it back to the extension's views.
#[derive(Clone)]
pub(crate) struct Opaque(pub(crate) Arc<dyn Any + Send + Sync>);

impl Debug for Opaque {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opaque")
    }
}

/// The extension's way to the app; cheap to clone, usable from any thread.
#[derive(Debug, Clone)]
pub struct Host(mpsc::UnboundedSender<Request>);

impl Host {
    /// A handle and the receiver the app drains.
    pub(crate) fn channel() -> (Self, mpsc::UnboundedReceiver<Request>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self(tx), rx)
    }

    /// A handle with no app behind it, for testing an extension: what it is asked goes nowhere.
    pub fn detached() -> Self {
        Self::channel().0
    }

    /// Shows `line` as the status line, or clears it with `None`.
    pub fn set_status(&self, line: Option<StatusLine>) {
        let _ = self.0.send(Request::Status(line));
    }

    /// Shows `text` as a notice until the user dismisses it.
    pub fn notice(&self, text: impl Into<String>) {
        let _ = self.0.send(Request::Notice(text.into()));
    }

    /// Brings the window forward.
    pub fn show_window(&self) {
        let _ = self.0.send(Request::ShowWindow);
    }

    /// Hands the app the extension's state for its views: [`Ctx::ext`] lends it back, replacing the last one.
    pub fn set_state(&self, state: Arc<dyn Any + Send + Sync>) {
        let _ = self.0.send(Request::State(Opaque(state)));
    }

    /// Puts the keyboard focus on the [`kit`](crate::kit) button given this `id` (`Button::id`). Call it when a
    /// control is swapped for another (a Forget button for its confirmation), or Tab restarts from the page's top.
    /// When this page has no such button, the page's main action takes the focus.
    pub fn focus(&self, id: impl Into<String>) {
        let _ = self.0.send(Request::Focus(id.into()));
    }

    /// Draws the window again. Call it when state the extension's views read changed on another thread
    /// (a save finished), so the window shows it without waiting for the next unrelated message.
    pub fn refresh(&self) {
        let _ = self.0.send(Request::Refresh);
    }

    /// Ends any session and starts the app again, so a replaced binary runs.
    pub fn restart(&self) {
        let _ = self.0.send(Request::Restart);
    }

    /// Ends the process from the window's thread, so the tray icon is dropped first (Windows keeps a ghost icon
    /// otherwise). For an installer that replaces the app: it must be running already, and nothing runs after this.
    #[doc(hidden)] // Extension API used by Overdesk Pro.
    pub fn exit(&self) {
        let _ = self.0.send(Request::Exit);
    }

    /// Ends any session with a goodbye to the other computer. Returns at once: when something else is about to
    /// end the process (an installer), give the goodbye a few hundred milliseconds to leave first.
    pub fn disconnect(&self) {
        let _ = self.0.send(Request::Disconnect);
    }
}

/// What a build adds to the app. Every method has an empty default; none may block, since the
/// app calls them on its UI thread. Slow work belongs on a thread of the extension's own.
pub trait Extension: Send + Sync {
    /// Runs first thing in [`run`](crate::run), before the window. `host` reaches the app later.
    fn startup(&self, _host: Host) {}
    /// The extra items of the tray menu.
    fn menu(&self) -> Vec<MenuItemSpec> {
        Vec::new()
    }
    /// The item with this id was chosen.
    fn on_menu(&self, _id: &str) {}
    /// The status line's button was pressed.
    fn on_button(&self) {}
    /// The controller published `state`, or the app has just received its first one.
    fn on_state(&self, _state: &AppState) {}
    /// The app ends and [`run_with`](crate::run_with) will not return: Cmd+Q, the Dock's Quit or a logout on a
    /// Mac, the end of a Windows session, or a relaunch on any system. The process ends right after, so what must be
    /// done is done before this returns.
    fn on_system_quit(&self) {}
    /// The window could not run. The user is about to read why, in a message that may stay open for a long time,
    /// and then the process ends with status 1: nothing may take this run for a healthy start.
    fn on_start_failed(&self) {}
    /// The screens this build adds to the window, if any (see [`ProUi`]).
    fn ui(&self) -> Option<&dyn ProUi> {
        None
    }
    /// Whether the main page has the licence row (whether Pro is active, or "Activate Pro"). The open app has none.
    fn licensing(&self) -> bool {
        false
    }
    /// The licence email while a valid key is active, else `None` (Free).
    fn licensed_to(&self) -> Option<&str> {
        None
    }
    /// Starts "Activate Pro": the page to open in the browser and the wait for the licence. `None` when this
    /// build cannot activate.
    fn activate(&self) -> Option<ActivationStart> {
        None
    }
    /// The user chose Cancel while [`activate`](Self::activate) was waiting. `false` refuses it: the licence is
    /// already being saved, which cannot be taken back, so the wait goes on to report the outcome.
    fn cancel_activation(&self) -> bool {
        true
    }
    /// Whether Pro features are on right now: cheap, asked on every state the controller publishes.
    fn pro(&self) -> bool {
        false
    }
    /// Describes the edition for diagnostics, given how many computers are linked now.
    fn report(&self, _links: usize) -> EditionReport {
        free_report()
    }

    /// Design review only: the fixed window state and extension state to render for the preview
    /// named `which`, or `None` to leave it to the app's own previews.
    #[cfg(feature = "preview")]
    fn preview(&self, _which: &str) -> Option<(AppState, Arc<dyn Any + Send + Sync>)> {
        None
    }
}

/// A message of an extension's own screens: it travels through the app untouched and comes back to
/// [`ProUi::update`], where the extension downcasts it.
pub trait ExtMsg: Any + Debug + Send + Sync {}

/// What an extension's views send: the app's own message, which stays private. Make one from a
/// [`Command`] (the app forwards it to the controller) or from the extension's own [`ExtMsg`].
#[derive(Debug, Clone)]
pub struct Msg(pub(crate) Message);

impl Msg {
    /// A message for the extension's own [`ProUi::update`].
    pub fn ext(m: impl ExtMsg) -> Self {
        Self(Message::Ext(Arc::new(m)))
    }
}

impl From<Command> for Msg {
    fn from(c: Command) -> Self {
        Self(Message::Send(c))
    }
}

/// The places in the window where [`ProUi::view`] may add or replace a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The whole page of whatever the app is doing (idle, connecting, pairing, connected, lost, failed);
    /// when it is `Some` it replaces the app's own.
    Page,
    /// A strip above the running page, under the app's own notices.
    Banner,
    /// Rows added to the list of nearby devices, after the app's own.
    Nearby,
    /// Below the address field, when it is open. Typed text the app cannot read as an address goes
    /// to [`ProUi::connect_text`].
    Address,
    /// Rows under the app's own settings ("Open at login").
    Settings,
    /// Under the computer-pairing parts of the idle page (nearby, paired, the address), above the licence row: the way to
    /// the build's phones.
    Phones,
    /// The desk of the idle page, in place of the app's own of two computers; `None` keeps it.
    Desk,
}

/// What the app lends a view of the extension: its own state and the few facts of the window the
/// extension's screens need.
pub struct Ctx<'a> {
    /// What the controller published.
    pub open: &'a AppState,
    /// The state the extension gave [`Host::set_state`], if any.
    pub ext: Option<&'a (dyn Any + Send + Sync)>,
    /// The ribbon animation's position, 0.0..1.0.
    pub phase: f32,
    /// Whether the gesture choices show on the page, which the Desk map leaves room for.
    has_gestures: bool,
    /// The gesture choices, taken by the first [`Ctx::gestures`].
    gestures: Cell<Option<Element<'a, Msg>>>,
}

impl<'a> Ctx<'a> {
    /// A context with no gesture choices.
    pub fn new(open: &'a AppState, ext: Option<&'a (dyn Any + Send + Sync)>, phase: f32) -> Self {
        Self {
            open,
            ext,
            phase,
            has_gestures: false,
            gestures: Cell::new(None),
        }
    }

    /// The same context with the page's gesture choices to place.
    pub(crate) fn with_gestures(mut self, gestures: Element<'a, Msg>) -> Self {
        self.has_gestures = true;
        self.gestures = Cell::new(Some(gestures));
        self
    }

    /// Whether the page has gesture choices, so the Desk map leaves them room.
    pub fn has_gestures(&self) -> bool {
        self.has_gestures
    }

    /// The gesture choices of the page, to place where they belong; nothing when there are none
    /// or they were taken already.
    pub fn gestures(&self) -> Element<'a, Msg> {
        self.gestures.take().unwrap_or_else(|| Space::new().into())
    }
}

/// The screens an extension adds to the window. Every method has an empty default; none may block.
pub trait ProUi: Send + Sync {
    /// What to show in `slot`, or `None` to leave it to the app.
    fn view<'a>(&'a self, _slot: Slot, _cx: &Ctx<'a>) -> Option<Element<'a, Msg>> {
        None
    }
    /// A message made with [`Msg::ext`] came back from a view.
    fn update(&self, _msg: &dyn Any, _host: &Host) {}
    /// While a computer is picked up on the extension's own desk, the id of its Move button (`Button::id`): the app
    /// passes the extension the arrow keys, and puts the focus back on that button after a step or Escape.
    fn holding(&self) -> Option<String> {
        None
    }
    /// An arrow key or a step button while [`ProUi::holding`]: a step towards `side`, a small one when `fine`.
    fn nudge(&self, _side: overdeskd::Side, _fine: bool) {}
    /// Escape, Tab past the step buttons or the window losing the focus: the extension puts back what it holds.
    fn cancel_move(&self) {}
    /// The user asked to connect to `text`, which the app could not read as an address. `true` if the
    /// extension reads it and dials it; otherwise nothing happens.
    fn connect_text(&self, _text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
