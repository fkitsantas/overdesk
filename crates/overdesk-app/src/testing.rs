//! What the tests share: running a task, a window and a tray that answer, and apps whose files go to a scratch folder.

use super::*;
use iced::advanced::widget::operation::Outcome;
use iced::futures::StreamExt;
use iced_test::runtime::{Action, task::into_stream};

/// What a task did when it ran to its end.
#[derive(Debug, Default)]
pub(crate) struct Ran {
    /// The messages it produced, in order.
    pub(crate) messages: Vec<Message>,
    /// Whether it asked the runtime to exit.
    pub(crate) exited: bool,
    /// What it asked of the window, in order, when a window answered (see [`run_in_window`]).
    pub(crate) window: Vec<String>,
    /// Which of the ids [`probed`] a focus task focused, in order (a task cannot be asked for its target, so each is offered to it).
    pub(crate) focused: Vec<String>,
}

/// The tasks a re-read of the reduce-motion setting adds for the colour scheme, read with it on FreeBSD and OpenBSD.
pub(crate) const THEME_READS: usize = cfg!(any(target_os = "freebsd", target_os = "openbsd")) as usize;

/// The ids a focus task is offered: the fixed ones (the Move button, the address toggle and Try again too), the Forget Cancel of the test devices `[n; 16]`, and one decoy.
fn probed() -> Vec<String> {
    let cancels = (0..10).map(|n| kit::forget_cancel_id(&PeerId([n; 16])));
    [
        view::STATUS_ACTION,
        view::LICENCE_BUTTON,
        view::MOVE_BUTTON,
        view::ADDRESS_TOGGLE,
        view::RETRY_BUTTON,
        "decoy",
    ]
    .map(String::from)
    .into_iter()
    .chain(cancels)
    .collect()
}

/// A control that only notes it was focused.
struct Probe(bool);

impl iced::advanced::widget::operation::Focusable for Probe {
    fn is_focused(&self) -> bool {
        self.0
    }
    fn focus(&mut self) {
        self.0 = true;
    }
    fn unfocus(&mut self) {
        self.0 = false;
    }
}

/// Runs `task` to its end on a page where no control has the focus. Window actions are dropped unanswered: a window
/// query then simply ends without a message.
pub(crate) fn run(task: Task<Message>) -> Ran {
    run_with(|| task)
}

/// [`run`] for a task whose making needs the runtime (a timer): `make` is called inside it.
pub(crate) fn run_with(make: impl FnOnce() -> Task<Message>) -> Ran {
    drive(make, None, false, false)
}

/// [`run`] while the user types in a field of the page.
pub(crate) fn run_typing(task: Task<Message>) -> Ran {
    drive(|| task, None, true, false)
}

/// [`run`] on a page where a control with no name inherited the focus from the page before, and keeps it until an
/// operation takes it away.
pub(crate) fn run_carried(task: Task<Message>) -> Ran {
    drive(|| task, None, false, true)
}

/// [`run`] with a window open: it answers the oldest-window query, says `minimized` when asked
/// whether it is minimised, is 507x480 points when asked its size, on a monitor 1000 points wide, and `Ran::window` lists what the task asked of it.
pub(crate) fn run_in_window(task: Task<Message>, minimized: Option<bool>) -> Ran {
    drive(|| task, Some(minimized), false, false)
}

/// Runs the task `make` returns; with `window` set, answers window queries as [`run_in_window`] says. With `typing` a
/// field of the page has the focus; with `carried`, see [`run_carried`].
fn drive(make: impl FnOnce() -> Task<Message>, window: Option<Option<bool>>, typing: bool, carried: bool) -> Ran {
    use iced_test::runtime::window::Action as W;
    let id = iced::window::Id::unique();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut ran = Ran::default();
        let mut inherited = Probe(true);
        let mut stream = into_stream(make()).unwrap_or_else(|| Box::pin(iced::futures::stream::empty()));
        while let Some(action) = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("the task finished")
        {
            match action {
                Action::Output(m) => ran.messages.push(m),
                Action::Exit => ran.exited = true,
                Action::Widget(op) => {
                    // As the runtime does, run what an operation chains: a focus step counts the controls first.
                    let mut next = Some(op);
                    while let Some(mut op) = next.take() {
                        for id in probed() {
                            let mut probe = Probe(false);
                            op.focusable(Some(&id.clone().into()), iced::Rectangle::default(), &mut probe);
                            if probe.0 {
                                ran.focused.push(id);
                            }
                        }
                        let mut field = Probe(typing);
                        let unnamed = if carried { &mut inherited } else { &mut field };
                        op.focusable(None, iced::Rectangle::default(), unnamed);
                        // Finishing also sends what it found to the task that asked.
                        if let Outcome::Chain(then) = op.finish() {
                            next = Some(then);
                        }
                    }
                }
                Action::Window(w) if window.is_some() => match w {
                    W::GetOldest(reply) => drop(reply.send(Some(id))),
                    W::GetMinimized(_, reply) => drop(reply.send(window.flatten())),
                    W::Open(id, _, reply) => {
                        ran.window.push("open".into());
                        let _ = reply.send(id);
                    }
                    W::Close(_) => ran.window.push("close".into()),
                    W::Run(..) => ran.window.push("run".into()), // the screen reader's attach, which needs a real window
                    W::Minimize(_, on) => ran.window.push(format!("minimize {on}")),
                    W::GainFocus(_) => ran.window.push("focus".into()),
                    W::GetSize(_, reply) => drop(reply.send(iced::Size::new(507.0, 480.0))),
                    W::GetMonitorSize(_, reply) => drop(reply.send(Some(iced::Size::new(1000.0, 600.0)))),
                    W::Maximize(_, on) => ran.window.push(format!("maximize {on}")),
                    W::SetMinSize(_, Some(s)) => ran.window.push(format!("min {}x{}", s.width, s.height)),
                    W::Resize(_, s) => ran.window.push(format!("resize {}x{}", s.width, s.height)),
                    _ => {}
                },
                _ => {}
            }
        }
        ran
    })
}

/// A tray icon that records what the app asks of it, in order, instead of drawing a menu.
pub(crate) struct FakeTray {
    /// The calls so far: `sync <name>` (the controller state's computer name) and `login <on>`.
    pub(crate) calls: Arc<Mutex<Vec<String>>>,
}

impl FakeTray {
    /// A tray, and the list of what it is asked.
    pub(crate) fn boxed() -> (Box<dyn tray::TrayMenu>, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (Box::new(Self { calls: calls.clone() }), calls)
    }
}

impl tray::TrayMenu for FakeTray {
    fn sync(&self, state: &AppState) {
        self.calls.lock().unwrap().push(format!("sync {}", state.name));
    }
    fn set_login(&self, on: bool) {
        self.calls.lock().unwrap().push(format!("login {on}"));
    }
}

/// A licensing extension whose browser page is not https, so starting it opens nothing.
#[derive(Clone)]
pub(crate) struct Edition {
    /// The licence email, if licensed.
    pub(crate) licensed_to: Option<String>,
    /// What [`Extension::pro`] says: whether Pro is on right now.
    pub(crate) pro: bool,
}

impl Extension for Edition {
    fn licensing(&self) -> bool {
        true
    }
    fn licensed_to(&self) -> Option<&str> {
        self.licensed_to.as_deref()
    }
    fn activate(&self) -> Option<ActivationStart> {
        Some(ActivationStart {
            url: "http://activate.invalid/x".into(),
            done: Box::pin(std::future::pending()),
        })
    }
    fn pro(&self) -> bool {
        self.pro
    }
}

/// An unlicensed [`Edition`].
pub(crate) fn edition() -> Edition {
    Edition {
        licensed_to: None,
        pro: true,
    }
}

/// What the app's boot is given, with a controller that never starts.
pub(crate) fn launch() -> Launch {
    Launch {
        spawn: Arc::new(|_, _| Box::pin(std::future::pending())),
        ext: None,
        host: None,
        inbox: None,
    }
}

/// An app on the starting screen with no saved choices, writing into a scratch folder named `name`.
pub(crate) fn app(name: &str) -> App {
    let mut app = App::new(Screen::Starting, ThemeMode::Light);
    app.store = crate::scratch(name);
    app.gestures = overdeskd::gestures::Settings::default();
    app.drawn = 0;
    app
}

/// An app on its main screen, idle, and the commands it sends the controller.
pub(crate) fn running(name: &str) -> (App, mpsc::UnboundedReceiver<Command>) {
    let (commands, rx) = mpsc::unbounded_channel();
    let mut app = app(name);
    app.screen = Screen::Running {
        commands,
        state: AppState::new("Me".into(), overdesk_proto::Os::MacOs),
    };
    app.key = app.screen_key();
    (app, rx)
}

/// Everything waiting in `rx`.
pub(crate) fn sent(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

/// The state of `app`'s main screen.
#[rustfmt::skip]
pub(crate) fn state_of(app: &App) -> &AppState {
    let Screen::Running { state, .. } = &app.screen else { unreachable!("the test app is not running") };
    state
}
