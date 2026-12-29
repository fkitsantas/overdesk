// SPDX-License-Identifier: AGPL-3.0-only
//! The app's place in the system: the tray icon, the "Open at login" item, closing the window
//! and what the build's [`Extension`](crate::Extension) asks of the app.

use std::time::{Duration, Instant};

use iced::Task;
use overdeskd::controller::{Command, Phase};

use super::ext::{Opaque, Request};
use super::{App, EditionReport, Message, SHUTDOWN_GRACE, Screen, a11y, diag, free_report, login, store_dir, tray};

/// The messages about the app's place in the system: the tray, the login item, closing the window and
/// the extension's requests.
#[derive(Debug, Clone)]
pub(super) enum HostMsg {
    /// Create the tray icon, given whether the desktop has a tray to show it in (see
    /// [`tray::probe`]). Queued from `boot` so it runs on the main thread inside the event
    /// loop, which macOS requires.
    CreateTray(bool),
    /// A [`TRAY_RETRY_GAP`] has passed since the first refused tray: ask once more (the user may never refocus).
    TrayRetry,
    /// "Open at login" as read at start, on the blocking pool.
    LoginKnown(bool),
    /// The extension asked for something.
    Request(Request),
    /// The user pressed the button of the extension's status line.
    ExtensionButton,
    /// "Open at login" was flipped in the window (the tray's own item is a [`tray::Action`]).
    ToggleLogin,
    /// "Open at login" was changed, on the blocking pool: whether it is on now, or why not.
    LoginDone {
        /// Whether the tray menu asked, so a failure can bring the window forward.
        from_tray: bool,
        /// The login item's state after the change, or why it failed.
        result: Result<bool, String>,
    },
    /// A diagnostics file was saved (or could not be) for a bug report or on request.
    Diagnosed(Result<diag::Saved, String>),
    /// The user picked an item from the tray menu.
    Tray(tray::Action),
    /// The user closed the window: hide it instead of quitting.
    CloseRequested(iced::window::Id),
}

/// The message that brings the window forward.
pub(super) fn show() -> Message {
    Message::Host(HostMsg::Tray(tray::Action::Show))
}

/// Runs `f` on the blocking pool; if that thread panicked or was cancelled, `failed` makes the result from the reason.
pub(super) async fn off_thread<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    failed: impl FnOnce(String) -> T,
) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| failed(e.to_string()))
}

/// The message that brings the window forward, when `wanted`: nothing otherwise.
fn show_if(wanted: bool) -> Task<Message> {
    if wanted { Task::done(show()) } else { Task::none() }
}

/// Registers the app to open at login on the first packaged run, then reads whether it is on, off the UI thread.
pub(super) fn login_at_start() -> Task<Message> {
    Task::perform(
        off_thread(
            || {
                login::apply_default(&store_dir());
                login::is_enabled()
            },
            |_| false,
        ),
        |on| Message::Host(HostMsg::LoginKnown(on)),
    )
}

/// How long after one tray probe a focus gain may start the next: it bounds the probes to one per gap, and a panel
/// that starts late is still found within a gap of the user's next focus.
const TRAY_RETRY_GAP: Duration = Duration::from_secs(30);

/// Brings the open window `id` back from minimised, and focuses it.
fn bring_forward(id: iced::window::Id) -> Task<Message> {
    Task::batch([iced::window::minimize(id, false), iced::window::gain_focus(id)])
}

impl App {
    /// Applies the messages about the app's place in the system: the tray, the login item,
    /// closing the window and the extension's requests.
    pub(super) fn apply_host(&mut self, message: HostMsg) -> Task<Message> {
        match message {
            HostMsg::CreateTray(host) => self.create_tray(host, tray::open),
            HostMsg::TrayRetry => self.retry_tray(Instant::now()),
            HostMsg::LoginKnown(on) => {
                self.login = on;
                if let Some(tray) = &self.tray {
                    tray.set_login(on);
                }
                Task::none()
            }
            HostMsg::CloseRequested(id) => {
                // With no tray there would be no way back, so closing must quit then.
                if self.tray.is_some() {
                    self.hide(id)
                } else {
                    self.quit()
                }
            }
            HostMsg::Tray(tray::Action::Show) => {
                self.visible = true;
                if let Some(id) = self.window {
                    return bring_forward(id);
                }
                let open = self.open_window();
                match self.pending_focus.take() {
                    Some(id) => open.chain(crate::focus::to_or(id, self.main_action())),
                    None => open,
                }
            }
            HostMsg::Tray(tray::Action::Connect(key)) => {
                // The device's address is the one it announces now; a paired one is held to its pinned identity.
                if let Screen::Running { state, .. } = &self.screen
                    && let Some(d) = state.nearby.iter().find(|d| d.paired && d.id.to_hex() == key)
                {
                    self.send(Command::Connect {
                        address: d.address,
                        side: None,
                        expect: Some(d.id),
                    });
                }
                Task::none()
            }
            HostMsg::Tray(tray::Action::Menu(id)) => {
                if let Some(ext) = &self.ext {
                    ext.on_menu(&id);
                }
                Task::none()
            }
            HostMsg::ExtensionButton => {
                if let Some(ext) = &self.ext {
                    ext.on_button();
                }
                Task::none()
            }
            HostMsg::Request(request) => self.host_request(request),
            HostMsg::Tray(tray::Action::Report) => self.diagnose(true, diag::run),
            HostMsg::Tray(tray::Action::SaveDiagnostics) => self.diagnose(false, diag::run),
            HostMsg::Diagnosed(result) => {
                // What opened (the browser, the file manager) has the user's eyes; the window
                // comes forward only when something needs saying that they have not seen.
                let forward = !matches!(&result, Ok(saved) if saved.opened);
                self.notice = Some(match result {
                    Ok(saved) => saved.notice(),
                    Err(e) => {
                        overdesk_proto::log::warn(format_args!("diagnostics not saved: {e}"));
                        "Couldn't save the diagnostics file. Check that your Downloads folder is writable.".into()
                    }
                });
                // The notice is in the window, which may be hidden in the tray.
                show_if(forward)
            }
            HostMsg::ToggleLogin | HostMsg::Tray(tray::Action::ToggleLogin) => {
                self.toggle_login(matches!(message, HostMsg::Tray(_)), login::change)
            }
            HostMsg::LoginDone { from_tray, result } => {
                self.finish_login(result);
                // The error is in the window, which may be hidden in the tray.
                show_if(from_tray && self.login_error.is_some() && !self.visible)
            }
            HostMsg::Tray(tray::Action::Disconnect) => {
                self.send(Command::Disconnect);
                Task::none()
            }
            // The controller ignores a code that a newer pairing has replaced.
            HostMsg::Tray(tray::Action::Answer { code, matches }) => {
                Task::done(Message::Send(Command::Answer { code, matches }))
            }
            HostMsg::Tray(tray::Action::Quit) => self.quit(),
        }
    }

    /// [`say_goodbye`](super::say_goodbye) to the running controller, if there is one.
    fn leave(&self) {
        if let Screen::Running { commands, .. } = &self.screen {
            super::say_goodbye(commands);
        }
    }

    /// Ends the session, then the app: the controller gets a moment to say goodbye and release input before the process ends.
    fn quit(&self) -> Task<Message> {
        self.leave();
        Task::perform(tokio::time::sleep(SHUTDOWN_GRACE), |()| ())
            .discard()
            .chain(iced::exit())
    }

    /// Opens the window, focused, and attaches the screen reader to it. The state it shows is the app's, so a window
    /// reopened after [`hide`](Self::hide) comes back as that left it; only the widgets' own focus and scroll start fresh.
    pub(super) fn open_window(&mut self) -> Task<Message> {
        // This window may open on another monitor: the saved zoom first, whatever the last one had room for.
        self.drawn = self.gestures.zoom;
        let scale = super::scale(self.drawn);
        a11y::set_zoom(scale);
        let (id, opened) = iced::window::open(super::window_settings(scale));
        self.window = Some(id);
        // At its normal size the window fits any monitor, so there is nothing to ask.
        let room = if self.drawn > 0 {
            super::ask_room(id, scale, false)
        } else {
            Task::none()
        };
        let show = if super::SHOW_AFTER_ATTACH {
            iced::window::set_mode(id, iced::window::Mode::Windowed)
        } else {
            Task::none()
        };
        opened
            .then(|_| a11y::attach())
            .chain(show)
            .chain(iced::window::gain_focus(id))
            .chain(room)
    }

    /// Closes the window `id`, which frees its buffers (the tray brings a new one); pairing only stays open while the window is in use.
    /// The id is dropped now, not when the close lands, so a Show right after opens one new window and never reuses this one.
    fn hide(&mut self, id: iced::window::Id) -> Task<Message> {
        self.visible = false;
        self.focused = false;
        self.window = None;
        // A closed window is never told it lost the focus, so what that ends is ended here.
        self.cancel_moves();
        self.forget.dismiss();
        a11y::detach(id).chain(iced::window::close(id))
    }

    /// Saves the diagnostics file off the UI thread through `save` ([`diag::run`]: it also opens the
    /// support page when `report`, else the file manager), and reports back as [`HostMsg::Diagnosed`].
    fn diagnose(
        &mut self,
        report: bool,
        save: fn(diag::Facts, &std::path::Path, bool) -> Result<diag::Saved, String>,
    ) -> Task<Message> {
        self.notice = None; // the same failure again is said again only if it was gone meanwhile
        let (state, links) = match &self.screen {
            Screen::Running { state, .. } => (Some(state), usize::from(matches!(state.phase, Phase::Connected { .. }))),
            _ => (None, 0),
        };
        let edition = self.edition_report(links);
        let mut facts = diag::facts(state, edition);
        facts.lines.extend(self.app_lines());
        let store = self.store.clone();
        Task::perform(off_thread(move || save(facts, &store, report), Err), |r| {
            Message::Host(HostMsg::Diagnosed(r))
        })
    }

    /// Header lines about the app itself: the screen, the tray, Open at login and, on a Mac, the permissions.
    fn app_lines(&self) -> Vec<String> {
        let screen = match &self.screen {
            Screen::Permissions { .. } => "permissions".to_owned(),
            Screen::Starting => "starting".into(),
            Screen::Failed(e) => format!("failed: {e}"),
            Screen::Running { .. } => "running".into(),
        };
        let yes = |b: bool| if b { "yes" } else { "no" };
        let mut lines = vec![
            format!("app screen: {screen}"),
            format!("tray: {}, open at login: {}", yes(self.tray.is_some()), yes(self.login)),
        ];
        lines.extend(cfg!(target_os = "macos").then(|| permissions_line(super::permissions())));
        lines
    }

    /// What the build says about its edition now, `links` computers being linked.
    fn edition_report(&self, links: usize) -> EditionReport {
        self.ext.as_ref().map_or_else(free_report, |e| e.report(links))
    }

    /// Asks again whether a tray can be had, where the panel that hosts it may start after this app
    /// does (at login, on Linux, or the Windows taskbar): the window just got the focus, so the user is there and a first tray is welcome.
    /// At most one probe runs, and none within [`TRAY_RETRY_GAP`] of the last one (`now` is passed in so tests need
    /// no clock): each probe costs a D-Bus connection.
    pub(super) fn retry_tray(&mut self, now: Instant) -> Task<Message> {
        let too_soon = self
            .last_probe
            .is_some_and(|at| now.saturating_duration_since(at) < TRAY_RETRY_GAP);
        if self.tray.is_some() || self.probing || too_soon {
            return Task::none();
        }
        self.probing = true;
        self.last_probe = Some(now);
        Task::perform(tray::probe(), HostMsg::CreateTray).map(Message::Host)
    }

    /// Creates the tray icon through `open` ([`tray::open`]), or copes without it.
    fn create_tray(&mut self, host: bool, open: tray::Opener) -> Task<Message> {
        self.probing = false;
        if self.tray.is_some() {
            return Task::none(); // a second answer must not build a second icon
        }
        let state = match &self.screen {
            Screen::Running { state, .. } => Some(state),
            _ => None,
        };
        match open(
            host,
            state,
            self.login,
            &self.ext.as_ref().map(|e| e.menu()).unwrap_or_default(),
        ) {
            Ok(tray) => self.tray = Some(tray),
            // Without a tray the window still works; closing it then quits the app.
            Err(e) => {
                let first = !std::mem::replace(&mut self.tray_refused, true);
                if first {
                    overdesk_proto::log::warn(format_args!("tray icon unavailable: {e}"));
                }
                // Started hidden with no tray to bring it back: show it, or the app is invisible.
                let shown = show_if(!self.visible);
                // A panel that starts late is found without a focus change: one timed retry, after the first refusal only.
                let later = if first {
                    tray_timer(TRAY_RETRY_GAP)
                } else {
                    Task::none()
                };
                return Task::batch([shown, later]);
            }
        }
        Task::none()
    }

    /// The page's main action, which takes a focus the page has no control for.
    fn main_action(&self) -> &'static str {
        // The page for a failed start has its own.
        match self.screen {
            Screen::Failed(_) => crate::view::RETRY_BUTTON,
            _ => crate::view::STATUS_ACTION,
        }
    }

    /// Takes what the extension asked for.
    fn host_request(&mut self, request: Request) -> Task<Message> {
        match request {
            Request::Status(line) => self.status = line,
            Request::Notice(text) => self.notice = Some(text),
            Request::State(Opaque(state)) => self.ext_state = Some(state),
            Request::ShowWindow => return Task::done(show()),
            Request::Focus(id) => {
                // With no window there are no controls yet: the one that opens next takes the focus.
                if self.window.is_none() {
                    self.pending_focus = Some(id.clone());
                }
                return crate::focus::to_or(id, self.main_action());
            }
            Request::Disconnect => self.leave(),
            Request::Exit => self.exit_now(),
            Request::Refresh => {} // handling any message redraws the window
            Request::Restart => {
                self.leave();
                // Let the controller send its goodbye before the process is replaced.
                return Task::perform(tokio::time::sleep(SHUTDOWN_GRACE), |()| Message::Relaunch);
            }
        }
        Task::none()
    }

    /// Starts flipping "Open at login" on the blocking pool through `change` ([`login::change`]: it reads and
    /// writes the OS's login items); [`HostMsg::LoginDone`] says what really happened.
    fn toggle_login(&mut self, from_tray: bool, change: fn(bool) -> Result<bool, String>) -> Task<Message> {
        self.login_error = None; // the same failure again is said again only if it was gone meanwhile
        let on = !self.login;
        Task::perform(off_thread(move || change(on), Err), move |result| {
            Message::Host(HostMsg::LoginDone { from_tray, result })
        })
    }

    /// Shows what the change to "Open at login" really did.
    fn finish_login(&mut self, result: Result<bool, String>) {
        match result {
            Ok(on) => {
                self.login = on;
                self.login_error = None;
            }
            Err(e) => {
                overdesk_proto::log::warn(format_args!("open at login not changed: {e}"));
                self.login_error =
                    Some("Couldn't change Open at login. Try again, or change it in your system settings.".into());
            }
        }
        // The menu flips its own tick on click; make it match what really happened.
        if let Some(tray) = &self.tray {
            tray.set_login(self.login);
        }
    }
}

/// A task that says [`HostMsg::TrayRetry`] after `gap`.
fn tray_timer(gap: Duration) -> Task<Message> {
    Task::perform(async move { tokio::time::sleep(gap).await }, |()| {
        Message::Host(HostMsg::TrayRetry)
    })
}

/// The diagnostics line for the two permissions a Mac asks for: `(input monitoring, accessibility)`.
fn permissions_line((input, access): (bool, bool)) -> String {
    let yes = |b: bool| if b { "yes" } else { "no" };
    format!(
        "permissions: input monitoring {}, accessibility {}",
        yes(input),
        yes(access)
    )
}

#[cfg(test)]
mod tests;
