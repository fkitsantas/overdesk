// SPDX-License-Identifier: AGPL-3.0-only
//! The Overdesk app: one quiet window around the controller. It renders the state the
//! controller publishes and sends it commands; capture, the engine and every failsafe
//! live in Rust below it, so the UI can never lock anyone out.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
mod backdrop;
mod desk;
mod diag;
mod ext;
mod focus;
mod form;
mod host;
mod icons;
pub mod kit;
mod login;
mod motion;
#[cfg(feature = "preview")]
mod preview;
mod rows;
pub mod style;
mod sys;
mod tray;
mod view;

use ext::Request;
use form::{Activation, AddressForm};
use host::HostMsg;
use sys::{exit_after_relaunch, open_settings, permissions, relaunch, start};

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use iced::futures::SinkExt;
use iced::theme::Mode as ThemeMode;
use iced::{Font, Subscription, Task, Theme};
use overdesk_proto::PeerId;
use overdeskd::controller::{self, AppState, Command, PairedDevice, Phase, StartError};
use overdeskd::gestures::Trigger;
use overdeskd::native::NativePlatform;
use overdeskd::{Mode, Side};
use tokio::sync::{mpsc, watch};

/// The port the controller listens on, and the one assumed when an address has none.
const PORT: u16 = 24801;
// Inter (SIL OFL 1.1, assets/fonts/Inter-LICENSE.txt): the grotesk of the wordmark,
// identical on macOS and Windows, with a real semibold.
/// The app's typeface, bundled so every platform renders the same.
const INTER: Font = Font::with_name("Inter");

/// How long the controller gets to say goodbye and release input before the process ends.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(300);
/// How often the ribbon animation redraws (15 frames a second; the phase follows elapsed time, so the speed does not depend on this).
const FRAME_EVERY: Duration = Duration::from_millis(66);
/// Full turns of the ribbon animation's phase per second.
const PHASE_PER_SEC: f64 = 2.4;

/// The controller's live state, handed to the subscription (which takes no captures): set by each
/// start, taken once by the stream that follows it.
static STATE: Mutex<Option<watch::Receiver<AppState>>> = Mutex::new(None);

/// The newest gesture save that has been written; older ones that arrive late are skipped.
static LAST_SAVED: Mutex<u64> = Mutex::new(0);

/// What starts the controller: the contract of [`controller::spawn`], with the future boxed so
/// that any async function (or a non-capturing closure around one) fits a plain `fn` pointer.
pub type Spawn = fn(controller::Config, NativePlatform) -> SpawnFuture;

/// The future a [`Spawn`] returns: the controller's command sender and live state.
pub type SpawnFuture = Pin<
    Box<dyn Future<Output = Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), StartError>> + Send>,
>;

/// The controller starter chosen by the caller of [`run`], read when the app boots.
static SPAWN: OnceLock<Spawn> = OnceLock::new();

/// What the build knows about the user's licence. The open app has no licence UI; the
/// private build supplies the checking, so no key logic lives here.
#[derive(Debug, Clone)]
pub struct Edition {
    /// "Overdesk Pro" when a valid key is active, else `None` (Free): the licence email.
    pub licensed_to: Option<String>,
    /// Starts "Activate Pro": the page to open in the browser, the code it shows, and the wait
    /// for the licence (`Ok(email)` once it is stored, `Err` with a sentence for the user).
    pub activate: fn() -> ActivationStart,
    /// Whether Pro features are on right now: cheap, asked on every state the controller publishes.
    pub pro: fn() -> bool,
    /// Describes the edition for diagnostics, given how many computers are linked now.
    pub report: fn(usize) -> EditionReport,
}

/// An "Activate Pro" that has started: the browser page where the user signs in and approves
/// this computer, the short code both screens show, and the wait for the licence to arrive.
pub struct ActivationStart {
    /// The overdesk.org page to open.
    pub url: String,
    /// The code the page also shows ("AB12-CD34"), so the user can tell it is this request.
    pub code: String,
    /// Resolves with the licensed email once the licence is stored, or why it was not.
    pub done: Pin<Box<dyn Future<Output = Result<String, String>> + Send>>,
}

impl std::fmt::Debug for ActivationStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivationStart")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

/// What a build says about itself in a bug report: asked when the report is made, so a licence that
/// changed since start-up is reported as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionReport {
    /// Whether Pro features are on right now.
    pub pro: bool,
    /// The version of the app the user runs (a build that wraps this one reports its own).
    pub version: &'static str,
    /// Extra lines for the diagnostics header, without the leading `# `. Never keys, tokens or emails.
    pub lines: Vec<String>,
}

/// The open app's [`Edition::report`]: Free, at this crate's version, with no extra lines.
pub fn free_report(_links: usize) -> EditionReport {
    EditionReport {
        pro: false,
        version: env!("CARGO_PKG_VERSION"),
        lines: Vec::new(),
    }
}

/// The edition chosen by the caller of [`run_with`]; absent for Free.
static EDITION: OnceLock<Edition> = OnceLock::new();

/// The extension chosen by the caller of [`run_with`]; absent in the open app.
static EXTENSION: OnceLock<Arc<dyn Extension>> = OnceLock::new();

/// What the extension asked for, drained by the app's subscription once.
static REQUESTS: Mutex<Option<mpsc::UnboundedReceiver<Request>>> = Mutex::new(None);

/// The extension's way back to the app, kept for the messages of its own screens.
static HOST: OnceLock<Host> = OnceLock::new();

/// Takes this user's single-instance lock, `false` when another copy of Overdesk holds it. Taken
/// once per process, so calling it again (as [`run_with`] does) returns the first answer. An
/// edition that does work before `run_with` (renewing a lease) calls it first and exits on `false`.
pub fn claim_single_instance() -> bool {
    static CLAIM: OnceLock<bool> = OnceLock::new();
    *CLAIM.get_or_init(sys::single_instance)
}

/// Opens the window as [`run`] does, with a licence row for `edition` and, when given, the
/// `extension`, if any. The controller is chosen at start-up, so a newly activated key
/// applies after a restart.
pub fn run_with(spawn: Spawn, edition: Edition, extension: Option<Arc<dyn Extension>>) -> iced::Result {
    let _ = EDITION.set(edition);
    if let Some(extension) = extension {
        let _ = EXTENSION.set(extension);
    }
    run(spawn)
}

/// Makes a panic on any thread leave its place and message in the log (and so in the diagnostics
/// file), then lets the previous hook print as before. Once only.
fn log_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let what = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message");
            let at = info
                .location()
                .map_or_else(|| "unknown place".into(), ToString::to_string);
            overdesk_proto::log::warn(format_args!("panic at {at}: {what}"));
            overdesk_proto::log::flush();
            previous(info);
        }));
    });
}

/// The async runtime for the app: two workers instead of one per core, since the app only
/// waits on a few sockets and timers. The runtime is only ever `None` while dropping.
struct Executor(Option<tokio::runtime::Runtime>);

impl Executor {
    /// The runtime, which lives until the executor is dropped.
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.0
            .as_ref()
            .expect("the runtime lives until the executor is dropped")
    }
}

impl Drop for Executor {
    /// Dropping a runtime waits for its blocking tasks, and the tray's menu reader never ends:
    /// leave them behind instead, so quitting cannot hang.
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

impl iced::Executor for Executor {
    fn new() -> Result<Self, std::io::Error> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map(|runtime| Self(Some(runtime)))
    }

    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        drop(self.runtime().spawn(future));
    }

    fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        self.runtime().block_on(future)
    }

    fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.runtime().enter();
        f()
    }
}

/// Opens the window: Inter as the default font, the brand theme, and the controller's
/// state as a subscription. `spawn` starts the controller, so another build can bring its own.
pub fn run(spawn: Spawn) -> iced::Result {
    log_panics();
    let report = EDITION.get().map_or_else(|| free_report(0), |e| (e.report)(0));
    overdesk_proto::log::info(format_args!(
        "Overdesk {} ({}) on {}, {}",
        report.version,
        if report.pro { "Pro" } else { "Free" },
        overdeskd::os_version(),
        std::env::consts::ARCH
    ));
    // One copy per user: a second would install its own capture hook and tray icon before failing on the port.
    #[cfg(not(feature = "preview"))]
    if !claim_single_instance() {
        overdesk_proto::log::warn("another copy of Overdesk is already running; exiting");
        return Ok(());
    }
    let _ = SPAWN.set(spawn);
    if let Some(extension) = EXTENSION.get() {
        let (host, requests) = Host::channel();
        *REQUESTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(requests);
        let _ = HOST.set(host.clone());
        extension.startup(host); // may end the process
    }
    iced::application(App::boot, App::update, App::view)
        .executor::<Executor>()
        .title("Overdesk")
        .subscription(App::subscription)
        .exit_on_close_request(false) // closing hides the window; the tray menu quits
        .theme(App::theme)
        .window(window_settings())
        .font(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .default_font(INTER)
        .run()
}

/// The window: 760x720 (never below 640x480), with a transparent title bar merged into the
/// content on macOS so the backdrop runs to the top edge.
fn window_settings() -> iced::window::Settings {
    iced::window::Settings {
        // Opened at login (`--background`): stay in the tray until the user asks for the window.
        visible: !background(),
        size: iced::Size::new(760.0, 720.0),
        min_size: Some(iced::Size::new(640.0, 480.0)),
        #[cfg(target_os = "macos")]
        platform_specific: iced::window::settings::PlatformSpecific {
            title_hidden: true,
            titlebar_transparent: true,
            fullsize_content_view: true,
        },
        ..iced::window::Settings::default()
    }
}

/// The argument the login item passes: start hidden in the tray instead of opening the window.
pub(crate) const BACKGROUND_ARG: &str = "--background";

/// Whether the session is Wayland, where winit ignores hiding a window: it is minimised instead.
fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Whether this run was started at login, to sit in the tray.
fn background() -> bool {
    std::env::args().skip(1).any(|a| a == BACKGROUND_ARG)
}

/// A macOS privacy permission that Overdesk needs before it can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    /// Lets Overdesk capture the keyboard and mouse.
    InputMonitoring,
    /// Lets Overdesk inject input on this Mac.
    Accessibility,
}

/// Which top-level screen the window shows.
#[allow(clippy::large_enum_variant)] // one value for the app's whole life: boxing it would only add indirection
enum Screen {
    /// macOS needs Input Monitoring and Accessibility before anything else.
    Permissions {
        /// Whether Input Monitoring is granted.
        input_monitoring: bool,
        /// Whether Accessibility is granted.
        accessibility: bool,
    },
    /// The controller is starting.
    Starting,
    /// The controller could not start; the message says why.
    Failed(String),
    /// The controller is running; the UI renders its state.
    Running {
        /// Where UI commands go.
        commands: mpsc::UnboundedSender<Command>,
        /// The latest state the controller published.
        state: AppState,
    },
}

impl From<Command> for Message {
    fn from(c: Command) -> Self {
        Self::Send(c)
    }
}

/// The iced application. It renders controller state, plus the little the form and
/// the animation need, and holds no connection state of its own.
struct App {
    /// The top-level screen being shown.
    screen: Screen,
    /// Light or dark, following the system.
    theme: ThemeMode,
    /// The address fallback and the choice of side.
    form: AddressForm,
    /// The ribbon animation's position, 0.0..1.0, a function of time (see [`Message::Frame`]).
    phase: f32,
    /// When the app started: the animation's clock runs from here.
    epoch: Instant,
    /// Whether the window is on screen. A hidden window animates nothing.
    visible: bool,
    /// The pairing code the user has answered, while waiting for the peer; a new code is unanswered.
    /// Reset whenever the phase leaves [`Phase::Pairing`].
    answered: Option<u32>,
    /// Whether the "Paired devices" section is expanded.
    show_paired: bool,
    /// The controller was started by the permissions poll and failed: macOS often wants a relaunch
    /// before an event tap works, so the permissions screen then asks for one instead of retrying.
    late_start: bool,
    /// The paired device whose Forget is waiting for the user's confirmation.
    confirm_forget: Option<PeerId>,
    /// Whether the window has focus. Pairing opens only while it does: pairing needs
    /// both people looking at both screens anyway, and an unattended machine must
    /// never let a LAN device pop a code prompt. Starts `false`, so it fails closed.
    focused: bool,
    /// The menu-bar / system-tray icon, once created (never in a preview).
    tray: Option<tray::Tray>,
    /// The build's extension, if any.
    ext: Option<Arc<dyn Extension>>,
    /// The status line the extension published.
    status: Option<StatusLine>,
    /// The extension's way back to the app, for the messages of its own screens.
    host: Option<Host>,
    /// The state the extension gave [`Host::set_state`], lent to its views.
    ext_state: Option<Arc<dyn Any + Send + Sync>>,
    /// Whether Overdesk is set to open at login.
    login: bool,
    /// Whether Pro features are on, read when a state or an activation arrives, not on every frame.
    pro: bool,
    /// Why the last change to "Open at login" failed, until the next attempt.
    login_error: Option<String>,
    /// The licence key row.
    licence: Activation,
    /// A notice from the app itself (not the controller), shown until dismissed.
    notice: Option<String>,
    /// What each gesture a Mac reports does on this computer, and the Mac that made the choices appear.
    gestures: overdeskd::gestures::Settings,
    /// Counts the gesture saves, so the newest one wins when they finish out of order.
    save_seq: u64,
    /// The nearby devices on screen, those fading out included.
    shown: Vec<rows::Listed>,
    /// Which screen is showing (see [`App::screen_key`]), to notice a change.
    key: u8,
    /// When the screen last changed, for its fade; `None` before the first change.
    changed: Option<Instant>,
    /// The gesture whose choices are listed open, if any.
    picking: Option<Trigger>,
    /// How far the page is scrolled, for the fade of the rows in it.
    scroll: f32,
}

/// Everything that can change the app: controller events, system events and user input.
#[derive(Debug, Clone)]
enum Message {
    /// The user chose what a gesture does.
    Gesture(Trigger, overdeskd::gestures::GestureAction),
    /// The user opened (or closed, with `None`) the list of choices for a gesture.
    PickGesture(Option<Trigger>),
    /// Tab (or, `true`, Shift+Tab) was pressed: move the keyboard focus.
    Tab(bool),
    /// The page was scrolled to this offset.
    Scrolled(f32),
    /// The controller started, or failed to.
    Started(Result<(mpsc::UnboundedSender<Command>, AppState), String>),
    /// The controller published a new state.
    State(AppState),
    /// The system switched between light and dark.
    Theme(ThemeMode),
    /// The OS's "reduce motion" setting, as just read.
    ReduceMotion(bool),
    /// A device that left the list has finished fading out.
    Sweep,
    /// An animation tick, at the given time, while the cursor is on another device.
    Frame(Instant),
    /// Show or hide the address fallback.
    ToggleAddress,
    /// Show or hide the "Paired devices" section.
    TogglePaired,
    /// The user pressed Forget on a paired device: ask before doing it.
    AskForget(PeerId),
    /// The user backed out of forgetting.
    CancelForget,
    /// The user confirmed: forget the device being asked about.
    ConfirmForget,
    /// Re-open the pairing window while it is still wanted (see [`App::pairing_wanted`]).
    KeepPairingOpen,
    /// The tray, the login item, closing the window and the extension's requests (host.rs).
    Host(HostMsg),
    /// A message of the extension's own screens, for [`ProUi::update`].
    Ext(Arc<dyn ExtMsg>),
    /// The user dismissed the app's own notice.
    DismissNotice,
    /// The gesture choices were saved on the blocking pool: whether that worked.
    GesturesSaved(bool),
    /// The window gained (`true`) or lost (`false`) focus.
    Focus(bool),
    /// Whether the window is minimised, asked when it loses the focus.
    Minimized(bool),
    /// The address field changed.
    Address(String),
    /// The user picked which side the other device is on.
    Side(Side),
    /// The user asked to connect to the typed address.
    Connect,
    /// Forward a command to the controller as is.
    Send(Command),
    /// Open System Settings at the pane for a permission.
    OpenSettings(Permission),
    /// Re-check the macOS permissions while the permissions screen is shown.
    PollPermissions,
    /// The user chose Activate Pro: open the browser and wait for the licence.
    Activate,
    /// The user stopped waiting for the browser.
    CancelActivate,
    /// The wait for the licence ended: the licensed email, or why not.
    Activated(Result<String, String>),
    /// Restart the app so newly granted permissions take effect.
    Relaunch,
    /// Try starting the controller again after it failed.
    Retry,
    /// Leave the app (from the failed screen, where there is no tray menu to use).
    Quit,
    /// The preview screenshot is ready to save.
    #[cfg(feature = "preview")]
    Shot(iced::window::Screenshot),
    /// The preview film moves on to its step with this index (past the end: exit).
    #[cfg(feature = "preview")]
    Film(usize),
}

impl App {
    /// An app showing `screen` in `theme`, with nothing typed, expanded or pending.
    fn new(screen: Screen, theme: ThemeMode) -> Self {
        Self {
            screen,
            theme,
            form: AddressForm::new(),
            phase: 0.0,
            epoch: Instant::now(),
            visible: !background(),
            answered: None,
            show_paired: false,
            late_start: false,
            confirm_forget: None,
            focused: false,
            tray: None,
            ext: EXTENSION.get().cloned(),
            status: None,
            host: HOST.get().cloned(),
            ext_state: None,
            login: false,
            pro: EDITION.get().is_some_and(|e| (e.pro)()),
            login_error: None,
            licence: Activation::default(),
            notice: None,
            gestures: overdeskd::gestures::Settings::load(&store_dir()),
            save_seq: 0,
            shown: Vec::new(),
            key: 0,
            changed: None,
            picking: None,
            scroll: 0.0,
        }
        .settled()
    }

    /// Takes the screen as it is, with nothing fading: the start, and a preview.
    fn settled(mut self) -> Self {
        self.key = self.screen_key();
        let _ = self.sync_nearby(false); // nothing animates, so there is nothing to sweep
        self
    }

    /// Which screen shows, as a number: it changes when the screen does, not when what it says does.
    fn screen_key(&self) -> u8 {
        match &self.screen {
            Screen::Permissions { .. } => 0,
            Screen::Starting => 1,
            Screen::Failed(_) => 2,
            Screen::Running { state, .. } => match state.phase {
                Phase::Idle => 3,
                Phase::Connecting { .. } => 4,
                Phase::Pairing { .. } => 5,
                Phase::Connected { .. } => 6,
                Phase::Lost { .. } => 7,
                Phase::Error(_) => 8,
            },
        }
    }

    /// Lines the nearby list on screen up with the controller's. Whoever is leaving is swept
    /// off the list once the fade is over.
    fn sync_nearby(&mut self, animate: bool) -> Task<Message> {
        let Screen::Running { state, .. } = &self.screen else {
            return Task::none();
        };
        if rows::reconcile(&mut self.shown, &state.nearby, Instant::now(), animate) {
            return Task::future(tokio::time::sleep(rows::STAY)).map(|()| Message::Sweep);
        }
        Task::none()
    }

    /// Builds the first screen: the permissions check on macOS, otherwise starting the
    /// controller. With `OVERDESK_PREVIEW` set, renders a fixed preview state instead.
    fn boot() -> (Self, Task<Message>) {
        #[cfg(feature = "preview")]
        let film = preview::film();
        #[cfg(feature = "preview")]
        if let Some(which) = film
            .as_ref()
            .and_then(|f| f.first().map(|(w, _)| w.clone()))
            .or_else(|| std::env::var("OVERDESK_PREVIEW").ok())
        {
            let (state, perms, ext_state) = preview_state(&which);
            if let Some(edition) = preview::edition(&which) {
                let _ = EDITION.set(edition);
            }
            let screen = match perms {
                Some((input_monitoring, accessibility)) => Screen::Permissions {
                    input_monitoring,
                    accessibility,
                },
                None => Screen::Running {
                    commands: mpsc::unbounded_channel().0,
                    state,
                },
            };
            // A screenshot is of the settled screen; a film is of the motion.
            motion::set_reduced(film.is_none());
            let app = Self {
                phase: 0.3,
                ext_state,
                licence: if which == "licence-error" {
                    Activation::Failed("There is no active Pro licence on that account.".into())
                } else {
                    Activation::default()
                },
                ..Self::new(screen, preview::theme())
            };
            return match film {
                Some(film) => (app, preview::next(&film, 0)),
                None => (app, preview::shoot()),
            };
        }
        let (granted_listen, granted_post) = permissions();
        let screen = if granted_listen && granted_post {
            Screen::Starting
        } else {
            Screen::Permissions {
                input_monitoring: granted_listen,
                accessibility: granted_post,
            }
        };
        let starting = matches!(screen, Screen::Starting);
        let app = Self {
            ..Self::new(screen, ThemeMode::Light)
        };
        let theme = iced::system::theme().map(Message::Theme);
        let mut theme = Task::batch([
            theme,
            Task::perform(tray::probe(), |b| Message::Host(HostMsg::CreateTray(b))),
            Task::perform(read_reduce_motion(), Message::ReduceMotion),
            host::login_at_start(),
        ]);
        if background() && wayland() {
            // `visible: false` is ignored there, so the window is minimised as it opens.
            theme = Task::batch([
                theme,
                iced::window::oldest().and_then(|id| iced::window::minimize(id, true)),
            ]);
        }
        (
            app,
            if starting {
                Task::batch([theme, Task::perform(start(), Message::Started)])
            } else {
                theme
            },
        )
    }

    /// Whether pairing should be open: only while the window is focused and the
    /// controller is idle. Pairing needs both people looking at both screens anyway.
    fn pairing_wanted(&self) -> bool {
        self.focused && matches!(&self.screen, Screen::Running { state, .. } if state.phase == Phase::Idle)
    }

    /// Applies a message, then opens or closes pairing if [`Self::pairing_wanted`] changed.
    /// Connection changes happen only by sending controller commands.
    fn update(&mut self, message: Message) -> Task<Message> {
        let before = self.pairing_wanted();
        let task = self.apply(message);
        if self.screen_key() != self.key {
            (self.key, self.changed) = (self.screen_key(), Some(Instant::now()));
            self.sync_tray(); // a failed or restarting controller must not leave "Connected" in the menu
        }
        let after = self.pairing_wanted();
        if before != after {
            self.send(Command::AllowPairing(after));
        }
        task
    }

    /// Applies a message to the app's state.
    fn apply(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Started(Ok((commands, state))) => {
                if let Some(ext) = &self.ext {
                    ext.on_state(&state);
                }
                self.screen = Screen::Running { commands, state };
                // A later failure is a plain failure, not a permissions one.
                self.late_start = false;
                let _ = self.sync_nearby(false);
            }
            Message::Started(Err(e)) if self.late_start => {
                // Permissions were just granted and the start failed: reopening is the way out.
                overdesk_proto::log::warn(format_args!("start after granting permissions failed: {e}"));
                self.screen = Screen::Permissions {
                    input_monitoring: true,
                    accessibility: true,
                };
            }
            Message::Started(Err(e)) => self.screen = Screen::Failed(e),
            Message::Retry => {
                self.screen = Screen::Starting;
                return Task::perform(start(), Message::Started);
            }
            Message::Quit => return iced::exit(),
            Message::State(new) => return self.on_state(new),
            Message::PollPermissions => return self.poll_permissions(),
            Message::Theme(mode) => self.theme = mode,
            Message::ReduceMotion(on) => motion::set_reduced(on),
            Message::Sweep => return self.sync_nearby(true),
            Message::Frame(at) => {
                // f64: an f32 clock loses the fraction of a turn after a few hours of uptime.
                self.phase = ((at.saturating_duration_since(self.epoch).as_secs_f64() * PHASE_PER_SEC) % 1.0) as f32;
            }
            Message::ToggleAddress => self.form.toggle(),
            Message::TogglePaired => self.show_paired = !self.show_paired,
            Message::AskForget(id) => {
                self.confirm_forget = Some(id);
                return focus::to(view::CONFIRM_FORGET); // the Forget button is gone: keep Tab where the user is
            }
            Message::CancelForget => {
                if let Some(id) = self.confirm_forget.take() {
                    return focus::to(view::forget_id(&id));
                }
            }
            Message::ConfirmForget => {
                if let Some(id) = self.confirm_forget.take() {
                    self.send(Command::Forget(id));
                }
            }
            Message::Focus(f) => {
                self.focused = f;
                // A focused window is on screen, whatever hid it (the tray cannot always say).
                self.visible |= f;
                // Minimising sends no event of its own but takes the focus: ask whether that is why.
                if !f {
                    return iced::window::oldest()
                        .and_then(iced::window::is_minimized)
                        .map(|m| Message::Minimized(m.unwrap_or(false)));
                }
                // The setting is cheap to read on a Mac or Windows; on Linux it is a D-Bus call, read once at start.
                if cfg!(not(free_unix)) {
                    return Task::perform(read_reduce_motion(), Message::ReduceMotion);
                }
            }
            Message::Minimized(m) => {
                self.visible &= !m; // a hidden window stays hidden
                self.focused &= !m;
            }
            Message::DismissNotice => self.notice = None,
            Message::PickGesture(t) => {
                // Opening or closing a list shifts the controls after it: the toggle keeps the focus by id.
                let toggle = t.or(self.picking);
                self.picking = t;
                return toggle.map_or_else(Task::none, |t| focus::to(view::gesture_id(t)));
            }
            Message::Tab(back) => return focus::step(back),
            Message::Scrolled(y) => self.scroll = y,
            Message::Gesture(trigger, action) => {
                self.picking = None;
                self.gestures.map.set(trigger, action);
                overdeskd::gestures::set_live(self.gestures.map);
                return Task::batch([self.save_gestures(), focus::to(view::gesture_id(trigger))]);
            }
            Message::GesturesSaved(saved) => {
                if !saved {
                    self.notice = Some("Couldn't save that choice. It applies until you quit.".into());
                }
            }
            // The subscription only exists while wanted, but a queued tick may outlive it.
            Message::KeepPairingOpen => {
                if self.pairing_wanted() {
                    self.send(Command::AllowPairing(true));
                }
            }
            Message::Address(a) => self.form.address = a,
            Message::Side(s) => (self.form.side, self.form.picked) = (s, true),
            Message::Connect => {
                let side = self.form.side;
                if let Some(address) = self.form.target() {
                    self.send(Command::Connect {
                        address,
                        side: Some(side),
                        expect: None, // a typed address has no earlier identity to hold it to
                    });
                } else if !self.form.address.trim().is_empty() {
                    // Not an address this app reads: only an extension may.
                    let text = self.form.address.trim().to_owned();
                    if let Some(ui) = self.ext_ui() {
                        ui.connect_text(&text, side);
                    }
                }
            }
            Message::Ext(m) => {
                if let (Some(ui), Some(host)) = (self.ext_ui(), &self.host) {
                    let any: &dyn Any = &*m;
                    ui.update(any, host);
                }
            }
            Message::Send(c) => {
                // A "no" ends the prompt: only a match waits for the other side.
                if let Command::Answer { code, matches: true } = &c {
                    self.answered = Some(*code);
                }
                self.send(c);
            }
            Message::Activate => {
                if let Some(edition) = EDITION.get() {
                    return self.licence.start(edition);
                }
            }
            Message::CancelActivate => self.licence.cancel(),
            Message::Activated(result) => {
                self.licence.finish(result);
                self.refresh_pro();
            }
            Message::OpenSettings(p) => open_settings(p),
            Message::Relaunch => {
                match relaunch() {
                    // The new copy is up: exit without unwinding, so drop the icon now or Windows keeps a ghost.
                    Ok(()) => {
                        self.tray = None;
                        exit_after_relaunch()
                    }
                    Err(e) => {
                        overdesk_proto::log::warn(format_args!("could not start a new copy: {e}"));
                        self.notice = Some("Couldn't restart Overdesk. Quit and open it again.".into());
                        // The notice is in the window, which may be hidden in the tray.
                        return Task::done(host::show());
                    }
                }
            }
            #[cfg(feature = "preview")]
            Message::Shot(shot) => preview::save(shot),
            #[cfg(feature = "preview")]
            Message::Film(i) => {
                let film = preview::film().unwrap_or_default();
                let Some((which, _)) = film.get(i) else {
                    return iced::exit();
                };
                let (state, _, ext_state) = preview_state(which);
                self.ext_state = ext_state;
                return Task::batch([self.on_state(state), preview::next(&film, i)]);
            }
            Message::Host(m) => return self.apply_host(m),
        }
        Task::none()
    }

    /// The screens the build's extension adds, if it has any.
    fn ext_ui(&self) -> Option<&dyn ProUi> {
        self.ext.as_ref()?.ui()
    }

    /// Asks the edition whether Pro is on now (the licence can change while running).
    fn refresh_pro(&mut self) {
        self.pro = EDITION.get().is_some_and(|e| (e.pro)());
    }

    /// Takes a state the controller published.
    fn on_state(&mut self, new: AppState) -> Task<Message> {
        self.refresh_pro();
        self.drop_stale(&new.phase, &new.paired);
        if let Some(ext) = &self.ext {
            ext.on_state(&new);
        }
        // A side picked by hand is for the attempt it was picked for, not every later device.
        if !matches!(new.phase, Phase::Idle) {
            self.form.picked = false;
        }
        let saving = self.remember_gesture_mac(&new.phase);
        if let Screen::Running { state, .. } = &mut self.screen {
            *state = new;
        }
        self.sync_tray();
        Task::batch([saving, self.sync_nearby(true)])
    }

    /// Shows the controller's state in the tray menu: idle while it is not running.
    fn sync_tray(&self) {
        let Some(tray) = &self.tray else { return };
        match &self.screen {
            Screen::Running { state, .. } => tray.sync(state),
            _ => tray.sync(&AppState::new(String::new(), overdeskd::this_os())),
        }
    }

    /// Remembers a connected Mac that reports a pointing device, so its gesture choices stay
    /// listed after it leaves.
    fn remember_gesture_mac(&mut self, phase: &Phase) -> Task<Message> {
        let Phase::Connected { peer, .. } = phase else {
            return Task::none();
        };
        let mac = Some(peer).filter(|p| overdeskd::gestures::reports_pointing(p.os, p.features));
        if let Some(mac) = mac.filter(|m| self.gestures.seen.as_deref() != Some(m.name.as_str())) {
            self.gestures.seen = Some(mac.name.clone());
            return self.save_gestures();
        }
        Task::none()
    }

    /// Saves the gesture choices on the blocking pool (the write is synced to disk); they already
    /// apply, and a failure only costs them at the next start. [`Message::GesturesSaved`] says how it went.
    fn save_gestures(&mut self) -> Task<Message> {
        let settings = self.gestures.clone();
        self.save_seq += 1;
        let seq = self.save_seq;
        Task::perform(
            async move {
                let saved = tokio::task::spawn_blocking(move || {
                    // One write at a time, and an older one that lost the race is skipped: the newest wins.
                    let mut last = LAST_SAVED.lock().unwrap_or_else(PoisonError::into_inner);
                    if seq < *last {
                        return Ok(());
                    }
                    *last = seq;
                    settings.save(&store_dir())
                })
                .await
                .unwrap_or_else(|e| Err(overdesk_net::transport::NetError::Io(e.to_string())));
                if let Err(e) = &saved {
                    overdesk_proto::log::warn(format_args!("could not save the gesture choices: {e}"));
                }
                saved.is_ok()
            },
            Message::GesturesSaved,
        )
    }

    /// Drops what a new `phase` and list of `paired` devices made stale.
    fn drop_stale(&mut self, phase: &Phase, paired: &[PairedDevice]) {
        if !matches!(phase, Phase::Pairing { .. }) {
            self.answered = None;
        }
        // A device that is gone (forgotten here or by the other side) has nothing left to confirm.
        if self.confirm_forget.is_some_and(|id| !paired.iter().any(|d| d.id == id)) {
            self.confirm_forget = None;
        }
    }

    /// Re-reads the macOS permissions and starts the controller once both are granted.
    fn poll_permissions(&mut self) -> Task<Message> {
        if let Screen::Permissions {
            input_monitoring,
            accessibility,
        } = &mut self.screen
        {
            (*input_monitoring, *accessibility) = permissions();
            if *input_monitoring && *accessibility && !self.late_start {
                // Both granted: try to start the controller as `boot` does; if the start fails the
                // screen asks for a relaunch (see `late_start`).
                self.late_start = true;
                self.screen = Screen::Starting;
                return Task::perform(start(), Message::Started);
            }
        }
        Task::none()
    }

    /// Sends a command to the controller, if it is running.
    fn send(&self, c: Command) {
        if let Screen::Running { commands, .. } = &self.screen {
            let _ = commands.send(c);
        }
    }

    /// Follows the system theme and the controller's state, plus animation frames while
    /// the cursor is on another device.
    fn subscription(&self) -> Subscription<Message> {
        // A preview renders made-up states; a live state would overwrite them. A film keeps the ribbon moving.
        #[cfg(feature = "preview")]
        if std::env::var_os("OVERDESK_PREVIEW").is_some() || std::env::var_os("OVERDESK_PREVIEW_FILM").is_some() {
            let away = matches!(&self.screen, Screen::Running { state, .. } if matches!(
                state.phase,
                Phase::Connected { mode: Mode::Driving | Mode::Driven, .. }
            ));
            return if away && !motion::reduced() {
                iced::time::every(FRAME_EVERY).map(Message::Frame)
            } else {
                Subscription::none()
            };
        }
        let mut subs = vec![
            iced::window::close_requests().map(|id| Message::Host(HostMsg::CloseRequested(id))),
            Subscription::run(tray::actions).map(|a| Message::Host(HostMsg::Tray(a))),
            // A second launch asks this copy to come forward, as the tray's "Open" does.
            Subscription::run(sys::second_launches).map(|()| host::show()),
            iced::system::theme_changes().map(Message::Theme),
            // Tab and Shift+Tab walk the controls; a field that wants the key has already taken it.
            iced::event::listen_with(|event, status, _| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                    key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab),
                    modifiers,
                    ..
                }) if status == iced::event::Status::Ignored => Some(Message::Tab(modifiers.shift())),
                _ => None,
            }),
            iced::window::events().filter_map(|(_, e)| match e {
                iced::window::Event::Focused => Some(Message::Focus(true)),
                iced::window::Event::Unfocused => Some(Message::Focus(false)),
                _ => None,
            }),
        ];
        if self.ext.is_some() {
            subs.push(Subscription::run(host_requests).map(|r| Message::Host(HostMsg::Request(r))));
        }
        // Granting a permission in System Settings sends no event, so poll while waiting.
        // Not after a start that failed: the screen then waits for a relaunch and polling does nothing.
        if matches!(self.screen, Screen::Permissions { .. }) && !self.late_start {
            subs.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::PollPermissions));
        }
        if let Screen::Running { state, .. } = &self.screen {
            subs.push(Subscription::run(watch_state));
            // The pairing window lasts 120 s; renew it before it closes, while still wanted.
            if self.pairing_wanted() {
                subs.push(iced::time::every(Duration::from_secs(90)).map(|_| Message::KeepPairingOpen));
            }
            // Animate the ribbon only while the cursor is on another device and the window is in use:
            // not covered or in the background, and not under reduce-motion (it is drawn still then).
            let away = matches!(
                state.phase,
                Phase::Connected {
                    mode: Mode::Driving | Mode::Driven,
                    ..
                }
            );
            if away && self.visible && self.focused && !motion::reduced() {
                subs.push(iced::time::every(FRAME_EVERY).map(Message::Frame));
            }
        }
        Subscription::batch(subs)
    }

    /// The brand theme for the current light or dark mode.
    fn theme(&self) -> Option<Theme> {
        Some(style::theme(self.theme))
    }
}

/// What an extension's screens draw from.
#[cfg(feature = "preview")]
type ExtState = Arc<dyn Any + Send + Sync>;

/// The preview named `which`: the window state, the permission flags if it is the permissions
/// screen, and the extension's state. An extension may bring its own preview states.
#[cfg(feature = "preview")]
fn preview_state(which: &str) -> (AppState, Option<(bool, bool)>, Option<ExtState>) {
    let (state, perms) = preview::state(which);
    match EXTENSION.get().and_then(|e| e.preview(which)) {
        Some((state, ext)) => (state, perms, Some(ext)),
        None => (state, perms, None),
    }
}

/// The OS's "reduce motion" setting, read off the UI thread (on Linux it asks the desktop portal).
async fn read_reduce_motion() -> bool {
    tokio::task::spawn_blocking(overdesk_platform::reduce_motion)
        .await
        .unwrap_or(false)
}

/// Streams what the extension asks for as [`HostMsg::Request`].
fn host_requests() -> impl iced::futures::Stream<Item = Request> {
    iced::stream::channel(16, async |mut out: iced::futures::channel::mpsc::Sender<Request>| {
        let taken = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(mut rx) = taken else { return };
        while let Some(request) = rx.recv().await {
            if out.send(request).await.is_err() {
                return;
            }
        }
    })
}

/// Streams each new controller state to the app as [`Message::State`]; when the controller ends
/// (or panics), a [`Message::Started`] error, so the window shows Retry instead of a frozen state.
fn watch_state() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, async |mut out: iced::futures::channel::mpsc::Sender<Message>| {
        let rx = STATE.lock().unwrap_or_else(PoisonError::into_inner).take();
        relay(rx, &mut out).await;
    })
}

/// Sends `out` each state `rx` changes to; once `rx` is gone or its sender dropped, the error that
/// moves the app to its failed screen. A closed `out` means the app stopped listening: nothing more.
async fn relay(rx: Option<watch::Receiver<AppState>>, out: &mut iced::futures::channel::mpsc::Sender<Message>) {
    if let Some(mut rx) = rx {
        // `changed` fails once the controller drops its sender.
        while rx.changed().await.is_ok() {
            let now = rx.borrow_and_update().clone();
            if out.send(Message::State(now)).await.is_err() {
                return;
            }
        }
    }
    let _ = out
        .send(Message::Started(Err(
            "Overdesk stopped unexpectedly. Try again, and if it keeps happening, send a bug report.".into(),
        )))
        .await;
}

// Re-exported for the official build, which keeps its licence in the same folder as the identity.
pub use ext::{Ctx, ExtMsg, Extension, Host, MenuItemSpec, Msg, ProUi, Slot, StatusLine};
pub use overdeskd::store_dir;
#[doc(hidden)]
pub use sys::device_name;

/// A fresh, empty folder for one test, named for it and this process.
#[cfg(test)]
pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("overdesk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;
    use overdesk_proto::Os;

    /// A peer id made of one repeated byte.
    fn id_of(n: u8) -> PeerId {
        PeerId([n; 16])
    }

    #[test]
    fn a_failed_start_after_granting_permissions_asks_for_a_reopen_and_is_not_retried() {
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        app.screen = Screen::Starting;
        app.late_start = true;
        let _ = app.apply(Message::Started(Err("denied".into())));
        assert!(matches!(
            app.screen,
            Screen::Permissions {
                input_monitoring: true,
                accessibility: true
            }
        ));
        let _ = app.poll_permissions();
        assert!(
            matches!(app.screen, Screen::Permissions { .. }),
            "the poll must not start it again"
        );
        // A failure at boot is still the plain failure screen.
        app.late_start = false;
        let _ = app.apply(Message::Started(Err("x".into())));
        assert!(matches!(app.screen, Screen::Failed(_)));
    }

    #[test]
    fn a_start_that_worked_clears_the_late_start_mark() {
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        app.late_start = true;
        let (tx, _rx) = mpsc::unbounded_channel();
        let _ = app.apply(Message::Started(Ok((tx, AppState::new("Me".into(), Os::MacOs)))));
        let _ = app.apply(Message::Started(Err("crashed".into())));
        assert!(matches!(app.screen, Screen::Failed(_)));
    }

    #[test]
    fn forgetting_a_paired_device_asks_first_and_can_be_cancelled() {
        let id = id_of(5);
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = AppState::new("Me".into(), Os::MacOs);
        app.screen = Screen::Running { commands: tx, state };
        let _ = app.apply(Message::AskForget(id));
        assert_eq!(app.confirm_forget, Some(id));
        assert!(rx.try_recv().is_err(), "asking forgets nothing");
        let _ = app.apply(Message::CancelForget);
        let _ = app.apply(Message::ConfirmForget);
        assert!(rx.try_recv().is_err(), "a cancelled question forgets nothing");
        let _ = app.apply(Message::AskForget(id));
        let _ = app.apply(Message::ConfirmForget);
        assert_eq!(rx.try_recv().unwrap(), Command::Forget(id));
        assert_eq!(app.confirm_forget, None);
    }

    #[test]
    fn swapping_the_forget_control_hands_the_focus_on() {
        let id = id_of(5);
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        assert_eq!(
            app.apply(Message::CancelForget).units(),
            0,
            "nothing was asked: nothing to refocus"
        );
        assert_eq!(
            app.apply(Message::AskForget(id)).units(),
            1,
            "the confirm button takes the focus"
        );
        assert_eq!(
            app.apply(Message::CancelForget).units(),
            1,
            "the Forget button takes it back"
        );
        assert_eq!(app.apply(Message::PickGesture(None)).units(), 0);
    }

    #[test]
    fn a_pending_forget_is_dropped_when_the_device_leaves_the_paired_list() {
        let id = id_of(5);
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        let mut state = AppState {
            paired: vec![overdeskd::controller::PairedDevice {
                id,
                name: "PC".into(),
                online: true,
                os: None,
            }],
            ..AppState::new("Mac".into(), Os::MacOs)
        };
        app.screen = Screen::Running {
            commands: tx,
            state: state.clone(),
        };
        let _ = app.apply(Message::AskForget(id));
        let _ = app.apply(Message::State(state.clone()));
        assert_eq!(app.confirm_forget, Some(id), "still paired: the question stays");
        state.paired.clear();
        let _ = app.apply(Message::State(state));
        assert_eq!(app.confirm_forget, None, "the other side forgot us meanwhile");
    }
    #[test]
    fn the_app_moves_to_failed_when_the_controller_ends() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (tx, rx) = watch::channel(AppState::new("Me".into(), Os::MacOs));
        let (mut out, mut got) = iced::futures::channel::mpsc::channel(16);
        drop(tx); // the controller ended
        rt.block_on(relay(Some(rx), &mut out));
        assert!(matches!(got.try_recv(), Ok(Message::Started(Err(_)))));
        // A start that left no receiver ends the same way.
        rt.block_on(relay(None, &mut out));
        assert!(matches!(got.try_recv(), Ok(Message::Started(Err(_)))));
    }

    #[test]
    fn dropping_the_executor_does_not_wait_for_a_parked_blocking_task() {
        use iced::Executor as _;
        let ex = Executor::new().unwrap();
        let (release, parked) = std::sync::mpsc::channel::<()>();
        ex.enter(|| tokio::task::spawn_blocking(move || parked.recv()));
        let started = Instant::now();
        drop(ex);
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(release);
    }

    #[test]
    fn the_ribbon_phase_follows_the_clock_not_the_frame_count() {
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        let t = app.epoch;
        let _ = app.apply(Message::Frame(t + Duration::from_millis(100)));
        assert!((app.phase - 0.24).abs() < 1e-3, "{}", app.phase);
        // 500 ms is 1.2 turns: the phase wraps.
        let _ = app.apply(Message::Frame(t + Duration::from_millis(500)));
        assert!((app.phase - 0.2).abs() < 1e-3, "{}", app.phase);
        // Days of uptime: 2.4 turns a second is a whole number of turns every 5 s.
        let _ = app.apply(Message::Frame(t + Duration::from_millis(1_000_000_100)));
        assert!((app.phase - 0.24).abs() < 1e-3, "{}", app.phase);
    }

    #[test]
    fn focusing_the_window_marks_it_visible() {
        let mut app = App::new(Screen::Starting, ThemeMode::Light);
        app.visible = false;
        let _ = app.apply(Message::Focus(false));
        assert!(!app.visible);
        let _ = app.apply(Message::Focus(true));
        assert!(app.visible);
    }
}
