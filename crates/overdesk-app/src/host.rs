// SPDX-License-Identifier: AGPL-3.0-only
//! The app's place in the system: the tray icon, the "Open at login" item, closing the window
//! and what the build's [`Extension`](crate::Extension) asks of the app.

use iced::Task;
use overdeskd::controller::{Command, Phase};

use super::ext::{Opaque, Request};
use super::{
    App, EDITION, EditionReport, Message, SHUTDOWN_GRACE, Screen, background, diag, free_report, login, store_dir,
    tray, wayland,
};

/// The messages about the app's place in the system: the tray, the login item, closing the window and
/// the extension's requests.
#[derive(Debug, Clone)]
pub(super) enum HostMsg {
    /// Create the tray icon, given whether the desktop has a tray to show it in (see
    /// [`tray::probe`]). Queued from `boot` so it runs on the main thread inside the event
    /// loop, which macOS requires.
    CreateTray(bool),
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

/// Registers the app to open at login on the first packaged run, then reads whether it is on, off the UI thread.
pub(super) fn login_at_start() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| {
                login::apply_default(&store_dir());
                login::is_enabled()
            })
            .await
            .unwrap_or(false)
        },
        |on| Message::Host(HostMsg::LoginKnown(on)),
    )
}

impl App {
    /// Applies the messages about the app's place in the system: the tray, the login item,
    /// closing the window and the extension's requests.
    pub(super) fn apply_host(&mut self, message: HostMsg) -> Task<Message> {
        match message {
            HostMsg::CreateTray(host) => self.create_tray(host),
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
                    self.visible = false;
                    self.focused = false; // pairing only stays open while the window is in use
                    if wayland() {
                        iced::window::minimize(id, true)
                    } else {
                        iced::window::set_mode(id, iced::window::Mode::Hidden)
                    }
                } else {
                    iced::exit()
                }
            }
            HostMsg::Tray(tray::Action::Show) => {
                self.visible = true;
                iced::window::oldest().and_then(|id| {
                    Task::batch([
                        iced::window::set_mode(id, iced::window::Mode::Windowed),
                        iced::window::minimize(id, false),
                        iced::window::gain_focus(id),
                    ])
                })
            }
            HostMsg::Tray(tray::Action::Connect(key)) => {
                // The device's address is the one it announces now; a paired one is held to its pinned identity.
                if let Screen::Running { state, .. } = &self.screen
                    && let Some(d) = state.nearby.iter().find(|d| d.paired && tray::peer_key(&d.id) == key)
                {
                    self.send(Command::Connect {
                        address: d.address,
                        side: self.form.paired_side(),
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
            HostMsg::Tray(tray::Action::Report) => self.diagnose(true),
            HostMsg::Tray(tray::Action::SaveDiagnostics) => self.diagnose(false),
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
                if forward { Task::done(show()) } else { Task::none() }
            }
            HostMsg::ToggleLogin | HostMsg::Tray(tray::Action::ToggleLogin) => {
                self.toggle_login(matches!(message, HostMsg::Tray(_)))
            }
            HostMsg::LoginDone { from_tray, result } => {
                self.finish_login(result);
                // The error is in the window, which may be hidden in the tray.
                if from_tray && self.login_error.is_some() && !self.visible {
                    Task::done(show())
                } else {
                    Task::none()
                }
            }
            HostMsg::Tray(tray::Action::Disconnect) => {
                self.send(Command::Disconnect);
                Task::none()
            }
            HostMsg::Tray(tray::Action::Answer(matches)) => {
                // The code the menu showed: the controller ignores it if a newer pairing has replaced it.
                match self.tray.as_ref().and_then(tray::Tray::shown_code) {
                    Some(code) => Task::done(Message::Send(Command::Answer { code, matches })),
                    None => Task::none(),
                }
            }
            HostMsg::Tray(tray::Action::Quit) => {
                self.send(Command::Disconnect);
                // Give the controller a moment to release input before the process ends.
                Task::perform(tokio::time::sleep(SHUTDOWN_GRACE), |()| ())
                    .discard()
                    .chain(iced::exit())
            }
        }
    }

    /// Saves the diagnostics file off the UI thread, then opens the support page (`report`) or the
    /// file manager, and reports back as [`HostMsg::Diagnosed`].
    fn diagnose(&self, report: bool) -> Task<Message> {
        let (state, links) = match &self.screen {
            Screen::Running { state, .. } => (Some(state), usize::from(matches!(state.phase, Phase::Connected { .. }))),
            _ => (None, 0),
        };
        let edition = self.edition_report(links);
        let mut facts = diag::facts(state, edition);
        facts.lines.extend(self.app_lines());
        let store = store_dir();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || diag::run(facts, &store, report))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            },
            |r| Message::Host(HostMsg::Diagnosed(r)),
        )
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
        if cfg!(target_os = "macos") {
            let (input, access) = super::permissions();
            lines.push(format!(
                "permissions: input monitoring {}, accessibility {}",
                yes(input),
                yes(access)
            ));
        }
        lines
    }

    /// What the build says about its edition now, `links` computers being linked.
    fn edition_report(&self, links: usize) -> EditionReport {
        EDITION.get().map_or_else(|| free_report(links), |e| (e.report)(links))
    }

    /// Creates the tray icon, or copes without it.
    fn create_tray(&mut self, host: bool) -> Task<Message> {
        let state = match &self.screen {
            Screen::Running { state, .. } => Some(state),
            _ => None,
        };
        match tray::Tray::new(
            host,
            state,
            self.login,
            &self.ext.as_ref().map(|e| e.menu()).unwrap_or_default(),
        ) {
            Ok(tray) => self.tray = Some(tray),
            // Without a tray the window still works; closing it simply quits no more.
            Err(e) => {
                overdesk_proto::log::warn(format_args!("tray icon unavailable: {e}"));
                // Started hidden with no tray to bring it back: show it, or the app is invisible.
                if background() {
                    return Task::done(show());
                }
            }
        }
        Task::none()
    }

    /// Takes what the extension asked for.
    fn host_request(&mut self, request: Request) -> Task<Message> {
        match request {
            Request::Status(line) => self.status = line,
            Request::Notice(text) => self.notice = Some(text),
            Request::State(Opaque(state)) => self.ext_state = Some(state),
            Request::ShowWindow => return Task::done(show()),
            Request::Focus(id) => return crate::focus::to(id),
            Request::Restart => {
                self.send(Command::Disconnect);
                // Let the controller send its goodbye before the process is replaced.
                return Task::perform(tokio::time::sleep(SHUTDOWN_GRACE), |()| Message::Relaunch);
            }
        }
        Task::none()
    }

    /// Starts flipping "Open at login" on the blocking pool (it reads and writes the OS's login
    /// items); [`HostMsg::LoginDone`] says what really happened.
    fn toggle_login(&self, from_tray: bool) -> Task<Message> {
        let on = !self.login;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || login::set(on).map(|()| login::is_enabled()))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            },
            move |result| Message::Host(HostMsg::LoginDone { from_tray, result }),
        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::{Extension, Opaque, StatusLine};
    use overdeskd::controller::AppState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    /// An extension that records what the app tells it.
    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);

    impl Extension for Fake {
        fn on_menu(&self, id: &str) {
            self.0.lock().unwrap().push(format!("menu:{id}"));
        }
        fn on_button(&self) {
            self.0.lock().unwrap().push("button".into());
        }
        fn on_state(&self, _: &AppState) {
            self.0.lock().unwrap().push("state".into());
        }
    }

    /// An app wired to a fake extension.
    fn app() -> (App, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        let mut app = crate::App::new(crate::Screen::Starting, crate::ThemeMode::Light);
        app.ext = Some(fake.clone());
        (app, fake)
    }

    #[test]
    fn the_tray_answers_only_a_code_its_menu_showed() {
        let (mut app, _) = app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new("Me".into(), overdesk_proto::Os::MacOs);
        app.screen = Screen::Running { commands: tx, state };
        let answer = |app: &mut App| {
            app.apply(Message::Host(HostMsg::Tray(tray::Action::Answer(true))))
                .units()
        };
        assert_eq!(answer(&mut app), 0, "no code, no answer");
        if let Screen::Running { state, .. } = &mut app.screen {
            state.phase = Phase::Pairing {
                peer: "p".into(),
                code: 123_456,
            };
        }
        // A code the menu never showed (no tray here) is never answered from it.
        assert_eq!(answer(&mut app), 0);
    }

    #[test]
    fn a_menu_click_reaches_the_extension() {
        let (mut app, fake) = app();
        let _ = app.apply(Message::Host(HostMsg::Tray(tray::Action::Menu("x".into()))));
        assert_eq!(*fake.0.lock().unwrap(), ["menu:x"]);
    }

    #[test]
    fn the_status_line_follows_the_extension_and_its_button_reaches_it() {
        let (mut app, fake) = app();
        let line = StatusLine {
            text: "Ready".into(),
            button: Some(("Go".into(), true)),
        };
        let _ = app.apply(Message::Host(HostMsg::Request(Request::Status(Some(line.clone())))));
        assert_eq!(app.status, Some(line));
        let _ = app.apply(Message::Host(HostMsg::ExtensionButton));
        assert_eq!(*fake.0.lock().unwrap(), ["button"]);
        let _ = app.apply(Message::Host(HostMsg::Request(Request::Status(None))));
        assert_eq!(app.status, None);
    }

    #[test]
    fn a_notice_from_the_extension_is_shown() {
        let (mut app, _) = app();
        let _ = app.apply(Message::Host(HostMsg::Request(Request::Notice("Hello".into()))));
        assert_eq!(app.notice.as_deref(), Some("Hello"));
    }

    #[test]
    fn a_saved_file_is_announced_and_a_failure_hides_the_raw_error() {
        let (mut app, _) = app();
        let saved = diag::Saved {
            name: "d.txt".into(),
            path: "/Users/x/Downloads/d.txt".into(),
            in_downloads: true,
            opened: true,
            url: None,
        };
        let _ = app.apply(Message::Host(HostMsg::Diagnosed(Ok(saved))));
        assert_eq!(app.notice.as_deref(), Some("Saved d.txt to Downloads."));
        let _ = app.apply(Message::Host(HostMsg::Diagnosed(Err(
            "os error 13 at /secret/path".into()
        ))));
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("Couldn't save") && !n.contains("secret"))
        );
    }

    #[test]
    fn the_window_comes_forward_for_a_diagnostics_result_only_when_it_is_needed() {
        let saved = |opened| diag::Saved {
            name: "d.txt".into(),
            path: "/Users/x/Downloads/d.txt".into(),
            in_downloads: true,
            opened,
            url: None,
        };
        let (mut app, _) = app();
        let units = |app: &mut App, r| app.apply(Message::Host(HostMsg::Diagnosed(r))).units();
        assert_eq!(
            units(&mut app, Ok(saved(true))),
            0,
            "the browser already has the user's eyes"
        );
        assert_eq!(units(&mut app, Ok(saved(false))), 1);
        assert_eq!(units(&mut app, Err("x".into())), 1);
    }

    #[test]
    fn the_extension_sees_every_state() {
        let (mut app, fake) = app();
        let state = AppState::new("Me".into(), overdesk_proto::Os::MacOs);
        let _ = app.apply(Message::State(state));
        assert_eq!(*fake.0.lock().unwrap(), ["state"]);
    }

    /// Screens that record what the app asks of them.
    #[derive(Default)]
    struct Screens {
        /// What reached them, in order.
        seen: Mutex<Vec<String>>,
        /// Whether they read typed text.
        reads: bool,
    }

    /// A message of the screens' own.
    #[derive(Debug)]
    struct Ping(u8);
    impl crate::ExtMsg for Ping {}

    impl crate::ProUi for Screens {
        fn update(&self, msg: &dyn std::any::Any, _host: &crate::Host) {
            if let Some(Ping(n)) = msg.downcast_ref() {
                self.seen.lock().unwrap().push(format!("ping:{n}"));
            }
        }
        fn connect_text(&self, text: &str, _side: overdeskd::Side) -> bool {
            self.seen.lock().unwrap().push(format!("text:{text}"));
            self.reads
        }
    }

    /// An extension that has `Screens`.
    struct WithScreens(Arc<Screens>);
    impl Extension for WithScreens {
        fn ui(&self) -> Option<&dyn crate::ProUi> {
            Some(&*self.0)
        }
    }

    /// An app, running with a command channel, whose extension has `screens`.
    fn app_with(screens: &Arc<Screens>) -> (App, mpsc::UnboundedReceiver<Command>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut app = crate::App::new(crate::Screen::Starting, crate::ThemeMode::Light);
        app.ext = Some(Arc::new(WithScreens(screens.clone())));
        app.host = Some(crate::Host::channel().0);
        app.screen = Screen::Running {
            commands: tx,
            state: AppState::new("Me".into(), overdesk_proto::Os::MacOs),
        };
        (app, rx)
    }

    #[test]
    fn a_message_of_the_screens_comes_back_to_them() {
        let screens = Arc::new(Screens::default());
        let (mut app, _rx) = app_with(&screens);
        let _ = app.apply(Message::Ext(Arc::new(Ping(7))));
        assert_eq!(*screens.seen.lock().unwrap(), ["ping:7"]);
    }

    #[test]
    fn typed_text_the_app_cannot_read_goes_to_the_screens_only() {
        let screens = Arc::new(Screens::default());
        let (mut app, mut rx) = app_with(&screens);
        app.form.address = " [fe80::1] ".into();
        let _ = app.apply(Message::Connect);
        assert_eq!(*screens.seen.lock().unwrap(), ["text:[fe80::1]"]);
        assert!(rx.try_recv().is_err(), "the controller is never asked to read it");
        // An address the app reads is never offered to them.
        let screens = Arc::new(Screens::default());
        let (mut app, mut rx) = app_with(&screens);
        app.form.address = "192.168.1.5".into();
        let _ = app.apply(Message::Connect);
        assert!(screens.seen.lock().unwrap().is_empty());
        assert!(matches!(rx.try_recv(), Ok(Command::Connect { .. })));
    }

    #[test]
    fn the_extension_state_is_kept_for_its_views() {
        let (mut app, _) = app();
        assert!(app.ext_state.is_none());
        let _ = app.apply(Message::Host(HostMsg::Request(Request::State(Opaque(Arc::new(5_u8))))));
        let kept = app.ext_state.as_deref().and_then(|s| s.downcast_ref::<u8>());
        assert_eq!(kept, Some(&5));
    }
}
