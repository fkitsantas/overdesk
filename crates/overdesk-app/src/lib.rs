// SPDX-License-Identifier: AGPL-3.0-only
//! The Overdesk app: one quiet window around the controller. It renders the state the
//! controller publishes and sends it commands; capture, the engine and every failsafe
//! live in Rust below it, so the UI can never lock anyone out.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
mod a11y;
mod arranger;
mod backdrop;
mod desk;
mod diag;
mod ext;
mod focus;
mod form;
mod host;
mod icons;
mod keyed;
pub mod kit;
mod launch;
mod login;
mod motion;
#[doc(hidden)]
pub mod moves;
#[cfg(feature = "preview")]
mod preview;
mod rows;
pub mod style;
mod sys;
mod tray;
mod view;

use ext::Request;
use form::{Activation, AddressForm, ImportForm};
use host::HostMsg;
pub use launch::{claim_single_instance, run, run_with};

/// Tells the user why the app cannot start (a message box on Windows, where a release build has no console, else
/// stderr), then ends the process with status 1. For a start that fails before the log exists.
pub fn start_failed(message: &str) -> ! {
    sys::start_failed(message)
}
use sys::{exit_after_relaunch, open_settings, permissions, relaunch, start};

use std::any::Any;
use std::cell::RefCell;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::advanced::widget::operation::{Focusable, Outcome};
use iced::advanced::widget::{Id, Operation, operate};
use iced::futures::SinkExt;
use iced::theme::Mode as ThemeMode;
use iced::{Font, Subscription, Task, Theme};
use overdesk_proto::PeerId;
use overdesk_proto::sync::Relock;
use overdeskd::controller::{self, AppState, Command, Phase, StartError};
use overdeskd::gestures::Trigger;
use overdeskd::native::NativePlatform;
use overdeskd::{Mode, Placement, Side};
use tokio::sync::{mpsc, watch};

/// The notice for a gesture choice that could not be written to disk.
const GESTURE_SAVE_FAILED: &str = "Couldn't save that choice. It applies until you quit.";

/// The port the controller listens on, and the one assumed when an address has none.
const PORT: u16 = overdesk_proto::DEFAULT_PORT;
// Inter (SIL OFL 1.1, assets/fonts/Inter-LICENSE.txt): the grotesk of the wordmark,
// identical on macOS and Windows, with a real semibold.
/// The app's typeface, bundled so every platform renders the same.
const INTER: Font = Font::with_name("Inter");

/// How long the controller gets to say goodbye and release input before the process ends.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(300);
/// The least time between two reads of the reduce-motion setting on Linux and the BSDs, where each read is a D-Bus call.
const MOTION_READ_GAP: Duration = Duration::from_secs(30);
/// How often the ribbon animation redraws (15 frames a second; the phase follows elapsed time, so the speed does not depend on this).
const FRAME_EVERY: Duration = Duration::from_millis(66);
/// Full turns of the ribbon animation's phase per second.
const PHASE_PER_SEC: f64 = 2.4;

/// What starts the controller: the contract of [`controller::spawn`], with the future boxed so that any async
/// function or closure fits. It is called again after a failure, so it keeps what it needs rather than giving it up.
pub type Spawn = Arc<dyn Fn(controller::Config, NativePlatform) -> SpawnFuture + Send + Sync>;

/// The future a [`Spawn`] returns: the controller's command sender and live state.
pub type SpawnFuture = Pin<
    Box<dyn Future<Output = Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), StartError>> + Send>,
>;

/// An "Activate Pro" that has started: the browser page where the user signs in and approves
/// this computer, and the wait for the licence to arrive.
pub struct ActivationStart {
    /// The overdesk.org page to open; empty when the activation could not start (`done` then says why).
    pub url: String,
    /// Resolves with the licensed email once the licence is stored, or why it was not (a sentence for the user).
    pub done: Pin<Box<dyn Future<Output = Result<String, String>> + Send>>,
}

impl std::fmt::Debug for ActivationStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivationStart").finish_non_exhaustive()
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
    /// Whether this edition finds a VPN active, or `None` to use the open app's test. An edition
    /// with its own test fills it, so the report agrees with the app's connection hints.
    pub vpn: Option<bool>,
}

/// The open app's [`Extension::report`]: Free, at this crate's version, with no extra lines.
pub fn free_report() -> EditionReport {
    EditionReport {
        pro: false,
        version: env!("CARGO_PKG_VERSION"),
        lines: Vec::new(),
        vpn: None,
    }
}

/// What the caller of [`run_with`] gave the app, kept by the boot closure (iced boots once, but asks a closure).
#[derive(Clone)]
struct Launch {
    /// Starts the controller.
    spawn: Spawn,
    /// The build's extension, if any.
    ext: Option<Arc<dyn Extension>>,
    /// The extension's way back to the app, when there is an extension.
    host: Option<Host>,
    /// What the extension asks for, when there is one.
    inbox: Option<Inbox>,
}

/// What the extension asks for. The subscription holds the lock while it streams, so a second stream waits
/// instead of finding nothing; the pointer is the subscription's identity.
#[derive(Clone)]
struct Inbox(Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Request>>>);

impl Hash for Inbox {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

/// The controller's live state, as a subscription: `id` is which start it belongs to, so a new start is a
/// new subscription and an old one ends with its controller.
#[derive(Clone)]
struct Feed {
    /// Counts the starts.
    id: u64,
    /// The controller's state.
    rx: watch::Receiver<AppState>,
}

impl Hash for Feed {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Makes a panic on any thread leave its place and message in the log (and so in the diagnostics
/// file), then lets the previous hook print as before. Once only.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn log_panics() {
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
/// waits on a few sockets and timers. The runtime itself is in [`RUNTIME`], for [`end_runtime`].
struct Executor(tokio::runtime::Handle);

thread_local! {
    /// The app's runtime, on the main thread, where the window's loop runs and where a Mac says that it ends the app.
    /// Not dropped with the thread: a plain drop of a runtime can wait for ever (see [`end_runtime`]).
    static RUNTIME: ManuallyDrop<RefCell<Option<tokio::runtime::Runtime>>> =
        const { ManuallyDrop::new(RefCell::new(None)) };
}

/// Ends the app's runtime, if it has not ended yet. Dropping a runtime waits for its blocking tasks, and one stuck in
/// an operating-system call can never end: wait only briefly, so this computer's goodbye to the network still goes
/// out, then leave them behind.
fn end_runtime() {
    if let Some(runtime) = RUNTIME.with(|r| r.take()) {
        runtime.shutdown_timeout(SHUTDOWN_GRACE);
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        end_runtime();
    }
}

#[cfg(any(target_os = "macos", windows))]
thread_local! {
    /// Where [`system_quit`] reaches the running controller. Weak: the controller ends when the app lets go of its sender.
    static COMMANDS: RefCell<Option<mpsc::WeakUnboundedSender<Command>>> = const { RefCell::new(None) };
}

/// Ends every session with a goodbye: what the app says before its process ends or is replaced. `false`: the
/// controller is gone.
fn say_goodbye(commands: &mpsc::UnboundedSender<Command>) -> bool {
    commands.send(Command::Quit).is_ok()
}

/// Cmd+Q, the Dock's Quit or a logout on a Mac, or the end of a Windows session: the process ends when this returns,
/// and neither [`App::quit`] nor anything after the window's loop runs. So the same goodbyes are said here, and take no
/// longer.
#[cfg(any(target_os = "macos", windows))]
fn system_quit(ext: Option<&dyn Extension>) {
    let commands = COMMANDS.with_borrow(|c| c.as_ref()?.upgrade());
    if commands.is_some_and(|c| say_goodbye(&c)) {
        std::thread::sleep(SHUTDOWN_GRACE); // the controller works on the runtime's own threads
    }
    end_runtime();
    if let Some(ext) = ext {
        ext.on_system_quit();
    }
    overdesk_proto::log::flush(); // a pending "repeated N times" is not lost at exit
}

impl iced::Executor for Executor {
    fn new() -> Result<Self, std::io::Error> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            // Idle blocking threads go after 5 s, not tokio's 10 s, yet outlive the 2 s display poll so it reuses one.
            .thread_keep_alive(std::time::Duration::from_secs(5))
            .enable_all()
            .build()
            .map(|runtime| {
                let handle = runtime.handle().clone();
                RUNTIME.with(|r| r.replace(Some(runtime)));
                Self(handle)
            })
    }

    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        drop(self.0.spawn(future));
    }

    fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        self.0.block_on(future)
    }

    fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.0.enter();
        f()
    }
}

/// The smallest the window gets at its normal size. Narrower, the buttons at the end of a row have no room left, so
/// the page is never narrower than this in its own points, however far it is enlarged.
const MIN: iced::Size = iced::Size::new(640.0, 480.0);

/// Keeps the open window `id` wide enough for its page, now drawn at `zoom` times its normal size (see [`MIN`]).
fn fit_window(id: iced::window::Id, zoom: f32) -> Task<Message> {
    let min = iced::Size::new(MIN.width, MIN.height / zoom);
    iced::window::set_min_size(id, Some(min)).chain(iced::window::size(id).then(move |now| {
        // Not every system enlarges a window that is below its new smallest size.
        if now.width < min.width {
            iced::window::resize(id, iced::Size::new(min.width, now.height))
        } else {
            Task::none()
        }
    }))
}

/// How many times its normal size the window is drawn at `zoom` steps.
fn scale(zoom: u8) -> f32 {
    overdeskd::gestures::Settings {
        zoom,
        ..Default::default()
    }
    .scale()
}

/// Asks how wide the monitor of the open window `id`, drawn at `zoom` times its normal size, is: [`Message::Room`] answers.
fn ask_room(id: iced::window::Id, zoom: f32, grow: bool) -> Task<Message> {
    iced::window::monitor_size(id).map(move |size| Message::Room {
        // iced counts in the page's own points. A system that does not say (Wayland at first) sets no limit.
        width: size.map_or(f32::INFINITY, |s| s.width * zoom),
        grow,
    })
}

/// The most zoom steps at which the page (see [`MIN`]) is no wider than a monitor `width` points wide: a window wider
/// than that would hold buttons nobody can reach, as the page scrolls only up and down.
fn widest_zoom(width: f32) -> u8 {
    (1..=overdeskd::gestures::ZOOM_MAX)
        .take_while(|z| MIN.width * scale(*z) <= width)
        .last()
        .unwrap_or(0)
}

/// The window: 760x720 (never below 640x480), with a transparent title bar merged into the
/// content on macOS so the backdrop runs to the top edge. Closing it only asks (the app hides it, or quits with no tray).
/// With `zoom` it is only as much wider as the page needs: iced would enlarge both ways, past the screen's bottom,
/// where the page can scroll instead.
fn window_settings(zoom: f32) -> iced::window::Settings {
    iced::window::Settings {
        exit_on_close_request: false,
        // iced enlarges the opening size by the zoom, but not the smallest one.
        size: iced::Size::new((760.0 / zoom).max(MIN.width), 720.0 / zoom),
        min_size: Some(iced::Size::new(MIN.width * zoom, MIN.height)),
        #[cfg(target_os = "macos")]
        platform_specific: iced::window::settings::PlatformSpecific {
            title_hidden: true,
            titlebar_transparent: true,
            fullsize_content_view: true,
        },
        // Windows: opened hidden, because the screen reader's adapter must subclass it before it is first shown
        // (iced would show it at once); `host` attaches the adapter, then shows it.
        visible: !SHOW_AFTER_ATTACH,
        // macOS takes the bundle's icon; elsewhere the window's is the one on its taskbar button.
        #[cfg(not(target_os = "macos"))]
        icon: window_icon(),
        ..iced::window::Settings::default()
    }
}

/// Whether the window opens hidden and is shown once the screen reader is attached (Windows; see `window_settings`).
const SHOW_AFTER_ATTACH: bool = cfg!(windows);

/// The app icon for the window's title bar and taskbar button.
#[cfg(not(target_os = "macos"))]
fn window_icon() -> Option<iced::window::Icon> {
    let (rgba, width, height) = tray::rgba(include_bytes!("../../../assets/brand/icons/app-icon-256.png")).ok()?;
    iced::window::icon::from_rgba(rgba, width, height).ok()
}

/// The argument the login item passes: start hidden in the tray instead of opening the window.
pub(crate) use overdesk_proto::relaunch::BACKGROUND_ARG;

/// Whether a start opens the window. One `at_login` waits for the user to ask, unless a permission is missing, which
/// only the window says.
fn opens_window(at_login: bool, screen: &Screen) -> bool {
    !at_login || matches!(screen, Screen::Permissions { .. })
}

/// Whether this run was started at login, to sit in the tray.
fn background() -> bool {
    background_in(std::env::args())
}

/// [`background`] for a command line: its first item is the program's name.
fn background_in(args: impl Iterator<Item = String>) -> bool {
    args.skip(1).any(|a| a == BACKGROUND_ARG)
}

/// A macOS privacy permission that Overdesk needs before it can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    /// Lets Overdesk capture the keyboard and mouse.
    InputMonitoring,
    /// Lets Overdesk inject input on this Mac.
    Accessibility,
}

/// Which screen is showing, apart from what it says; the focus rules on a page change match on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ScreenKey {
    /// The permissions page.
    Permissions,
    /// The start-up page.
    Starting,
    /// The page of a controller that failed.
    Failed,
    /// Idle: ready to pair.
    Idle,
    /// Connecting out.
    Connecting,
    /// Pairing: a code is showing.
    Pairing,
    /// Connected to a peer.
    Connected,
    /// The link to the peer was lost.
    Lost,
    /// The session ended in an error.
    Error,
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
    /// The address fallback.
    form: AddressForm,
    /// The setup import on the desk.
    import: ImportForm,
    /// The computer picked up from the keyboard, and what the desk's live line says.
    moves: moves::Moves,
    /// The ribbon animation's position, 0.0..1.0, a function of time (see [`Message::Frame`]).
    phase: f32,
    /// When the app started: the animation's clock runs from here.
    epoch: Instant,
    /// Whether the window is on screen. A hidden window animates nothing.
    visible: bool,
    /// The open window, if any: hiding closes it (its buffers are freed), showing opens it again. At most one.
    window: Option<iced::window::Id>,
    /// The pairing code the user has answered, while waiting for the peer; a new code is unanswered.
    /// Reset whenever the phase leaves [`Phase::Pairing`].
    answered: Option<u32>,
    /// Whether the "Paired devices" section is expanded.
    show_paired: bool,
    /// The controller was started by the permissions poll and failed: macOS often wants a relaunch
    /// before an event tap works, so the permissions screen then asks for one instead of retrying.
    late_start: bool,
    /// Which device is being forgotten and how far it is: asked, sent, or said by the quiet line on the idle page
    /// until the screen changes or the window loses focus.
    forget: kit::Forget,
    /// Whether the window has focus. Pairing opens only while it does: pairing needs
    /// both people looking at both screens anyway, and an unattended machine must
    /// never let a LAN device pop a code prompt. Starts `false`, so it fails closed.
    focused: bool,
    /// The menu-bar / system-tray icon, once created (never in a preview).
    tray: Option<Box<dyn tray::TrayMenu>>,
    /// Whether the system refused a tray icon once: a later try says nothing again.
    tray_refused: bool,
    /// Whether a tray probe is running: at most one is, so overlapping asks cannot build two icons.
    probing: bool,
    /// When the last tray probe began: a focus retry waits [`host::TRAY_RETRY_GAP`] after it, so a few quick focus
    /// changes at login cannot use the retries up before the panel exists.
    last_probe: Option<std::time::Instant>,
    /// When the reduce-motion setting was last read: on Linux a read is a D-Bus call, so a focus gain reads it
    /// again only after [`MOTION_READ_GAP`]. On FreeBSD and OpenBSD the colour scheme is read with it.
    motion_read: Option<std::time::Instant>,
    /// Starts the controller; absent only in a test that never starts one.
    spawn: Option<Spawn>,
    /// The build's extension, if any.
    ext: Option<Arc<dyn Extension>>,
    /// What the extension asks for, streamed by the subscription.
    inbox: Option<Inbox>,
    /// The running controller's state, streamed by the subscription.
    feed: Option<Feed>,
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
    /// What each gesture a Mac reports does on this computer, the Mac that made the choices appear, and the window's zoom.
    gestures: overdeskd::gestures::Settings,
    /// The zoom steps the window is drawn at: the saved ones, or fewer while its monitor has no room for them.
    drawn: u8,
    /// Whether those could not be read at start, so they are the defaults and the file may still hold the user's own:
    /// nothing is saved over it until the user changes one.
    gestures_unread: bool,
    /// Counts the gesture saves, so the newest one wins when they finish out of order.
    save_seq: u64,
    /// The newest gesture save that has been written; older ones that arrive late are skipped.
    last_saved: Arc<Mutex<u64>>,
    /// The nearby devices on screen, those fading out included.
    shown: Vec<rows::Listed>,
    /// Which screen is showing (see [`App::screen_key`]), to notice a change.
    key: ScreenKey,
    /// When the screen last changed, for its fade; `None` before the first change.
    changed: Option<Instant>,
    /// The gesture whose choices are listed open, if any.
    picking: Option<Trigger>,
    /// How far the page is scrolled, for the fade of the rows in it.
    scroll: f32,
    /// The folder the settings, the identity and the logs live in.
    store: std::path::PathBuf,
    /// Whether Try again was pressed and its start has not ended yet: the button went with its page, so the page
    /// that comes takes the focus.
    retried: bool,
    /// The control the extension asked to focus while no window was open, for the next one.
    pending_focus: Option<String>,
}

/// Everything that can change the app: controller events, system events and user input.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // a state is moved once per publish: boxing it would only add an allocation
enum Message {
    /// The user chose what a gesture does.
    Gesture(Trigger, overdeskd::gestures::GestureAction),
    /// The user opened (or closed, with `None`) the list of choices for a gesture.
    PickGesture(Option<Trigger>),
    /// Tab (or, `true`, Shift+Tab) was pressed: move the keyboard focus.
    Tab(bool),
    /// The page was scrolled to this offset.
    Scrolled(f32),
    /// A shortcut asked for a larger page, a smaller one or the normal size.
    Zoom(Zoom),
    /// How wide the window's monitor is (see [`ask_room`]).
    Room {
        /// Its width in points at the normal size; infinite when the system does not say.
        width: f32,
        /// Whether a step larger waits for this; otherwise the window has just opened at its saved zoom.
        grow: bool,
    },
    /// A key asked the page to scroll by this many pixels (negative is up).
    Page(f32),
    /// The controller started, or failed to.
    Started(Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), String>),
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
    /// The gesture choices were saved on the blocking pool: whether that worked, or `None` when a newer save
    /// had already taken over and nothing was written.
    GesturesSaved(Option<bool>),
    /// The window gained (`true`) or lost (`false`) focus.
    Focus(bool),
    /// A screen reader asked for something.
    A11y(a11y::Ask),
    /// Whether the window is minimised, asked when it loses the focus.
    Minimized(bool),
    /// The address field changed.
    Address(String),
    /// The path of a setup file to import changed.
    ImportPath(String),
    /// The user asked to import the setup at the typed path.
    Import,
    /// The setup file at a typed path was read, or why it could not be.
    ImportRead(String, Result<Vec<u8>, String>),
    /// The Move button of a computer on the desk: picks it up, or drops it where it is.
    Move(PeerId),
    /// An arrow key or a step button while a computer is picked up: the way, and whether Shift made it a fine step.
    Nudge(Side, bool),
    /// Escape while a computer is picked up.
    CancelMove,
    /// Tab took the focus off the picked-up computer's Move button and its step buttons: it goes back.
    TabbedOut,
    /// The pointer dropped a computer at a place on the desk.
    Arrange(PeerId, Placement),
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
    /// The user chose to copy the Activate Pro page's link, for a browser that would not open.
    CopyLink(String),
    /// The link reached the clipboard, or why not.
    #[cfg(target_os = "macos")]
    LinkCopied(Result<(), String>),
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
        let store = store_dir();
        let loaded = overdeskd::gestures::Settings::load(&store);
        let gestures_unread = loaded.is_err();
        let gestures = loaded.unwrap_or_default();
        a11y::set_zoom(gestures.scale());
        Self {
            screen,
            theme,
            form: AddressForm::new(),
            import: ImportForm::default(),
            moves: moves::Moves::default(),
            phase: 0.0,
            epoch: Instant::now(),
            visible: !background(),
            window: None,
            answered: None,
            show_paired: false,
            late_start: false,
            forget: kit::Forget::Idle,
            focused: false,
            tray: None,
            tray_refused: false,
            probing: false,
            last_probe: None,
            motion_read: None,
            spawn: None,
            ext: None,
            inbox: None,
            feed: None,
            status: None,
            host: None,
            ext_state: None,
            login: false,
            pro: false,
            login_error: None,
            licence: Activation::default(),
            notice: None,
            drawn: gestures.zoom,
            gestures,
            gestures_unread,
            save_seq: 0,
            last_saved: Arc::default(),
            shown: Vec::new(),
            key: ScreenKey::Permissions,
            changed: None,
            picking: None,
            scroll: 0.0,
            store,
            retried: false,
            pending_focus: None,
        }
        .settled()
    }

    /// This app as `launch` gives it: the controller starter and the extension with its way back.
    fn launched(mut self, launch: &Launch) -> Self {
        self.spawn = Some(launch.spawn.clone());
        self.ext.clone_from(&launch.ext);
        self.host.clone_from(&launch.host);
        self.inbox.clone_from(&launch.inbox);
        self.refresh_pro();
        self
    }

    /// Takes the screen as it is, with nothing fading: the start, and a preview.
    fn settled(mut self) -> Self {
        self.key = self.screen_key();
        let _ = self.sync_nearby(false); // nothing animates, so there is nothing to sweep
        self
    }

    /// Which screen shows: it changes when the screen does, not when what it says does.
    fn screen_key(&self) -> ScreenKey {
        match &self.screen {
            Screen::Permissions { .. } => ScreenKey::Permissions,
            Screen::Starting => ScreenKey::Starting,
            Screen::Failed(_) => ScreenKey::Failed,
            Screen::Running { state, .. } => match state.phase {
                Phase::Idle => ScreenKey::Idle,
                Phase::Connecting { .. } => ScreenKey::Connecting,
                Phase::Pairing { .. } => ScreenKey::Pairing,
                Phase::Connected { .. } => ScreenKey::Connected,
                Phase::Lost { .. } => ScreenKey::Lost,
                Phase::Error(_) => ScreenKey::Error,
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
    fn boot(launch: &Launch) -> (Self, Task<Message>) {
        Self::boot_with(background(), launch)
    }

    /// [`boot`](Self::boot) for a start `at_login` (`--background`) or not.
    fn boot_with(at_login: bool, launch: &Launch) -> (Self, Task<Message>) {
        let (mut app, task) = Self::boot_state(launch);
        app.visible = opens_window(at_login, &app.screen);
        let open = if app.visible { app.open_window() } else { Task::none() };
        (app, Task::batch([open, task]))
    }

    /// [`boot`](Self::boot) without the window: the first state and the tasks that read the system.
    fn boot_state(launch: &Launch) -> (Self, Task<Message>) {
        #[cfg(feature = "preview")]
        let film = preview::film();
        #[cfg(feature = "preview")]
        if let Some(which) = film
            .as_ref()
            .and_then(|f| f.first().map(|(w, _)| w.clone()))
            .or_else(|| std::env::var("OVERDESK_PREVIEW").ok())
        {
            let (state, perms, ext_state) = preview_state(launch.ext.as_deref(), &which);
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
            let mut app = Self {
                phase: 0.3,
                ext_state,
                licence: if which == "licence-error" {
                    Activation::Failed("There is no active Pro licence on that account.".into())
                } else {
                    Activation::default()
                },
                ..Self::new(screen, preview::theme())
            }
            .launched(launch);
            // A licence preview shows the licence row of an edition that is not there.
            if app.ext.is_none() {
                app.ext = preview::edition(&which);
                app.refresh_pro();
            }
            return match film {
                Some(film) => (app, preview::next(&film, 0)),
                None => (app, preview::shoot()),
            };
        }
        Self::begin(first_screen(permissions()), launch)
    }

    /// The first screen, and the tasks that read the system's theme, tray, reduce-motion and login settings.
    fn begin(screen: Screen, launch: &Launch) -> (Self, Task<Message>) {
        let starting = matches!(screen, Screen::Starting);
        let mut app = Self::new(screen, ThemeMode::Light).launched(launch);
        app.probing = true; // the probe below is the first
        app.last_probe = Some(std::time::Instant::now());
        app.motion_read = app.last_probe;
        if matches!(app.screen, Screen::Permissions { .. }) {
            app.tell_no_controller();
        }
        let theme = Task::batch([
            system_theme(),
            Task::perform(tray::probe(), HostMsg::CreateTray).map(Message::Host),
            Task::perform(read_reduce_motion(), Message::ReduceMotion),
            host::login_at_start(),
        ]);
        let task = if starting {
            Task::batch([theme, Task::perform(start(app.spawn.clone()), Message::Started)])
        } else {
            theme
        };
        (app, task)
    }

    /// Tells the extension that no controller is running, on a page that has none: until it has heard an idle
    /// state (or after a stale connecting one) it holds back an update install.
    fn tell_no_controller(&self) {
        if let Some(ext) = &self.ext {
            ext.on_state(&AppState::new(String::new(), overdeskd::this_os()));
        }
    }

    /// Whether pairing should be open: only while the window is focused and the
    /// controller is idle. Pairing needs both people looking at both screens anyway.
    fn pairing_wanted(&self) -> bool {
        self.focused && matches!(&self.screen, Screen::Running { state, .. } if state.phase == Phase::Idle)
    }

    /// Applies a message, then opens or closes pairing if [`Self::pairing_wanted`] changed.
    /// Connection changes happen only by sending controller commands.
    fn update(&mut self, message: Message) -> Task<Message> {
        self.update_for(message, a11y::active())
    }

    /// [`update`](Self::update), with a screen reader listening or not.
    fn update_for(&mut self, message: Message, reader: bool) -> Task<Message> {
        let before = self.pairing_wanted();
        // A frame changes no words; every other message may.
        let frame = matches!(message, Message::Frame(_));
        // Confirming Forget moves the focus, and that task ends in its own snapshot: a second one beside it could
        // say "Forgot {name}" before the focus lands. A page change that moves the focus does the same.
        let mut sequenced = matches!(message, Message::ConfirmForget);
        let mut task = Task::none();
        if let Message::Focus(f) = message {
            a11y::set_focused(f);
            if f {
                task = a11y::reattach();
            }
        }
        let mut task = Task::batch([task, self.apply(message)]);
        let key = self.screen_key();
        if key != self.key {
            let retried = matches!(key, ScreenKey::Failed | ScreenKey::Idle) && std::mem::take(&mut self.retried);
            let heir = match key {
                // Back to idle from a connecting, pairing, connected, lost or error page: the button that ended it (Disconnect,
                // Cancel, Done, OK) went with it, so the address toggle takes the focus, not the window. An extension's page
                // has no such toggle: there its first control does.
                // The same after Try again, but not after a plain start, where nobody has pressed anything. Nor when a
                // session ended under an extension's page: that page stays as it was, with the focus on it.
                ScreenKey::Idle if matches!(self.key, ScreenKey::Connected | ScreenKey::Lost) && self.on_ext_page() => {
                    None
                }
                ScreenKey::Idle
                    if retried
                        || matches!(
                            self.key,
                            ScreenKey::Connecting
                                | ScreenKey::Pairing
                                | ScreenKey::Connected
                                | ScreenKey::Lost
                                | ScreenKey::Error
                        ) =>
                {
                    Some(view::ADDRESS_TOGGLE)
                }
                ScreenKey::Failed if retried => Some(view::RETRY_BUTTON),
                _ => None,
            };
            if let Some(id) = heir.filter(|_| self.focused) {
                let landed = if id == view::ADDRESS_TOGGLE && self.on_ext_page() {
                    focus::first()
                } else {
                    focus::to(id)
                };
                task = Task::batch([task, landed]);
                sequenced = true; // the focus move ends in its own snapshot
            }
            (self.key, self.changed) = (key, Some(Instant::now()));
            self.forget.clear_said(); // said on the idle page it was set for; later it would hide "Ready to pair"
            self.sync_tray(); // a failed or restarting controller must not leave "Connected" in the menu
        }
        let after = self.pairing_wanted();
        if before != after {
            self.send(Command::AllowPairing(after));
        }
        a11y::beside(reader && !frame && !sequenced, task)
    }

    /// Applies a message to the app's state.
    fn apply(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Started(Ok((commands, rx))) => {
                let state = rx.borrow().clone();
                if let Some(ext) = &self.ext {
                    ext.on_state(&state);
                }
                #[cfg(any(target_os = "macos", windows))]
                COMMANDS.set(Some(commands.downgrade()));
                self.screen = Screen::Running { commands, state };
                self.feed = Some(Feed {
                    id: self.feed.as_ref().map_or(1, |f| f.id + 1),
                    rx,
                });
                // A later failure is a plain failure, not a permissions one.
                self.late_start = false;
                // What belonged to the last controller's session must not carry into this one.
                self.forget = kit::Forget::Idle;
                self.answered = None;
                self.picking = None;
                self.moves = moves::Moves::default();
                // The controller's start reads the gesture file again; the injector follows what the page shows.
                overdeskd::gestures::set_live(self.gestures.map);
                let _ = self.sync_nearby(false);
            }
            Message::Started(Err(e)) if self.late_start => {
                // Permissions were just granted and the start failed: reopening is the way out.
                overdesk_proto::log::warn(format_args!("start after granting permissions failed: {e}"));
                self.screen = Screen::Permissions {
                    input_monitoring: true,
                    accessibility: true,
                };
                self.tell_no_controller();
                // The permissions window may have been closed to the tray.
                if !self.visible {
                    return Task::done(host::show());
                }
            }
            Message::Started(Err(e)) => {
                self.tell_no_controller();
                self.screen = Screen::Failed(e);
                // A login start or a tray-only run has no window, and the tray reads "Not connected" as when idle.
                if !self.visible {
                    return Task::done(host::show());
                }
            }
            Message::Retry => {
                self.screen = Screen::Starting;
                self.retried = true;
                return Task::perform(start(self.spawn.clone()), Message::Started);
            }
            Message::Quit => return iced::exit(),
            Message::A11y(ask) => return a11y::answer(ask),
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
                self.forget = kit::Forget::Asking(id);
                return focus::to(kit::forget_cancel_id(&id)); // the Forget button is gone: Cancel takes the focus, not the destructive button
            }
            Message::CancelForget => {
                if let Some(id) = self.forget.cancel() {
                    return focus::to(kit::forget_id(&id));
                }
            }
            Message::ConfirmForget => {
                let name = match (&self.screen, self.forget.asking()) {
                    (Screen::Running { state, .. }, Some(id)) => {
                        state.paired.iter().find(|d| d.id == id).map(|d| d.name.clone())
                    }
                    _ => None,
                };
                if let Some(id) = self.forget.confirm(name) {
                    return self.apply(Message::Send(Command::Forget(id)));
                }
            }
            Message::Focus(f) => return self.on_focus(f),
            Message::Minimized(m) => {
                self.visible &= !m; // a hidden window stays hidden
                self.focused &= !m;
            }
            Message::DismissNotice => {
                self.notice = None;
                // Dismiss is gone with its notice: with nothing focused, the next control is the screen's first.
                return focus::step(false);
            }
            Message::PickGesture(t) => {
                // Opening or closing a list shifts the controls after it: the toggle keeps the focus by id.
                let toggle = t.or(self.picking);
                self.picking = t;
                return toggle.map_or_else(Task::none, |t| focus::to(view::gesture_id(t)));
            }
            Message::Tab(back) => {
                // The step buttons under the Move button belong to the pick-up: only Tab past them puts it back.
                return match self.held_move() {
                    Some(id) => focus::step(back).chain(tabbed_out(id)),
                    None => focus::step(back),
                };
            }
            Message::TabbedOut => self.cancel_moves(),
            Message::Page(by) => return focus::page(by),
            Message::Zoom(z) => {
                return match z {
                    // Only as far as the monitor has room.
                    Zoom::In => self
                        .window
                        .map_or_else(Task::none, |id| ask_room(id, scale(self.drawn), true)),
                    Zoom::Out => self.zoom_to(self.drawn.saturating_sub(1)),
                    Zoom::Reset => self.zoom_to(0),
                };
            }
            Message::Room { width, grow } => {
                let (now, most) = (self.drawn, widest_zoom(width));
                if grow && now < most {
                    return self.zoom_to(now + 1);
                }
                if let Some(id) = self.window.filter(|_| now > most) {
                    // Not saved: the user's choice was made on a wider monitor. The window opened too wide for this
                    // one, perhaps partly off it: maximised, it is all there.
                    return self.draw_at(most).chain(iced::window::maximize(id, true));
                }
            }
            Message::Scrolled(y) => self.scroll = y,
            Message::Gesture(trigger, action) => {
                self.picking = None;
                self.gestures.map.set(trigger, action);
                overdeskd::gestures::set_live(self.gestures.map);
                return Task::batch([self.save_gestures(), focus::to(view::gesture_id(trigger))]);
            }
            // A save that a newer one overtook wrote nothing, so it says nothing about the file.
            Message::GesturesSaved(None) => {}
            Message::GesturesSaved(Some(saved)) => {
                // A later save that works makes the old failure notice untrue: the file holds the newest choice.
                if !saved {
                    self.notice = Some(GESTURE_SAVE_FAILED.into());
                } else if self.notice.as_deref() == Some(GESTURE_SAVE_FAILED) {
                    self.notice = None;
                }
            }
            // The subscription only exists while wanted, but a queued tick may outlive it.
            Message::KeepPairingOpen => {
                if self.pairing_wanted() {
                    self.send(Command::AllowPairing(true));
                }
            }
            Message::Address(a) => (self.form.address, self.form.declined) = (a, false),
            Message::ImportPath(p) => (self.import.path, self.import.said) = (p, String::new()),
            Message::Import => {
                if let Some(path) = desk_of(&self.screen).and_then(|d| self.import.request(d)) {
                    let read = path.clone();
                    return Task::perform(
                        host::off_thread(move || form::read_file(&read), |e| Err(form::unread(e))),
                        move |file| Message::ImportRead(path.clone(), file),
                    );
                }
            }
            Message::ImportRead(path, file) => {
                // Dropped if the field changed while the read ran.
                if path == self.import.path.trim().trim_matches('"')
                    && let Screen::Running { state, .. } = &self.screen
                    && let Some(desk) = &state.desk
                {
                    let command = self.import.finish(desk, &state.name, file, &mut self.moves);
                    self.send_some(command);
                }
            }
            Message::Move(peer) => {
                self.import.said.clear(); // the desk is changing: the import line would go stale
                let command = desk_of(&self.screen).and_then(|d| self.moves.press(d, peer));
                self.send_some(command);
                // A pointer or a voice picked it up: the button takes the focus, so Enter drops it as the line says.
                if self.moves.held() == Some(peer) {
                    return focus::to(view::MOVE_BUTTON);
                }
            }
            Message::Nudge(dir, fine) => {
                if let Some(d) = desk_of(&self.screen) {
                    self.moves.nudge(d, dir, fine);
                }
                if let Some(ui) = self.ext_ui() {
                    ui.nudge(dir, fine);
                }
                // A step button pressed keeps the focus otherwise, and Enter would step again instead of dropping.
                if let Some(id) = self.held_move() {
                    return focus::to(id);
                }
            }
            Message::CancelMove => {
                let held = self.held_move();
                self.cancel_moves();
                // Escape removes the step buttons: one a screen reader focused must not leave the focus nowhere.
                if let Some(id) = held {
                    return focus::to(id);
                }
            }
            Message::Arrange(peer, placement) => {
                let command = desk_of(&self.screen).map(|d| self.moves.arranged(d, peer, placement));
                self.send_some(command);
            }
            Message::Connect => self.on_connect(),
            Message::Ext(m) => {
                if let (Some(ui), Some(host)) = (self.ext_ui(), &self.host) {
                    let any: &dyn Any = &*m;
                    ui.update(any, host);
                }
            }
            Message::Send(c) => return self.on_send(c),
            Message::Activate => {
                if let Some(started) = self.ext.as_ref().and_then(|e| e.activate()) {
                    return Task::batch([self.licence.start(started), focus::to(view::LICENCE_BUTTON)]);
                }
            }
            Message::CopyLink(text) => {
                // On macOS the toolkit's write would skip the clipboard lock; elsewhere it is the window's own clipboard.
                #[cfg(target_os = "macos")]
                return Task::perform(
                    async move { overdeskd::native::copy_text(&text).map_err(|e| e.to_string()) },
                    Message::LinkCopied,
                );
                // The toolkit's write reports no result, so the line is shown as it starts.
                #[cfg(not(target_os = "macos"))]
                {
                    self.licence.copied();
                    return iced::clipboard::write(text);
                }
            }
            #[cfg(target_os = "macos")]
            Message::LinkCopied(result) => match result {
                Ok(()) => self.licence.copied(),
                Err(e) => {
                    overdesk_proto::log::warn(format_args!("could not set the clipboard: {e}"));
                    self.notice = Some("Couldn't copy the link. Try again.".into());
                }
            },
            Message::CancelActivate => {
                if self.ext.as_ref().is_none_or(|e| e.cancel_activation()) {
                    self.licence.cancel();
                    return focus::to(view::LICENCE_BUTTON);
                }
                // Refused: the button is now off and takes no focus; `Activated` gives it to the next one.
                self.licence.saving();
            }
            Message::Activated(result) => {
                self.licence.finish(result);
                self.refresh_pro();
                // The result can land anywhere: only a focused window showing the row (the idle page) has a button to
                // move to, and only a focus that went with the row's old buttons moves: the user may be typing an address.
                if self.pairing_wanted() {
                    return focus::to_if_lost(view::LICENCE_BUTTON);
                }
            }
            Message::OpenSettings(p) => open_settings(p),
            // As the user sees it now, however this copy was started: an open window comes back, a hidden one stays in the tray.
            Message::Relaunch => match relaunch(self.window.is_none()) {
                // The new copy is up: exit without unwinding, so drop the icon now or Windows keeps a ghost.
                Ok(()) => self.exit_now(),
                Err(e) => return self.relaunch_failed(&e),
            },
            #[cfg(feature = "preview")]
            Message::Shot(shot) => preview::save(shot),
            #[cfg(feature = "preview")]
            Message::Film(i) => return self.on_film(i),
            Message::Host(m) => return self.apply_host(m),
        }
        Task::none()
    }

    /// Draws the page `zoom` steps larger than normal and saves that, if it is not so already. While the gesture
    /// file could not be read, the zoom applies for this run only, and a notice says so: saving it would write the
    /// defaults over the user's gesture choices.
    fn zoom_to(&mut self, zoom: u8) -> Task<Message> {
        if zoom == self.drawn && zoom == self.gestures.zoom {
            return Task::none();
        }
        self.gestures.zoom = zoom;
        let drawn = self.draw_at(zoom);
        let saved = if self.gestures_unread {
            self.notice = Some("Couldn't read your settings file. This zoom applies until you quit.".into());
            Task::none()
        } else {
            self.save_gestures()
        };
        Task::batch([saved, drawn])
    }

    /// Draws the page `zoom` steps larger than normal, in a window wide enough for it.
    fn draw_at(&mut self, zoom: u8) -> Task<Message> {
        self.drawn = zoom;
        let scale = scale(zoom);
        a11y::set_zoom(scale);
        let fit = self.window.map_or_else(Task::none, |id| fit_window(id, scale));
        // The page is laid out anew: what the keyboard is on must still show.
        fit.chain(focus::reveal())
    }

    /// The window gained or lost the focus (`f`).
    fn on_focus(&mut self, f: bool) -> Task<Message> {
        self.focused = f;
        if !f {
            self.cancel_moves(); // looking away puts a picked-up computer back, as Escape does
        }
        // A focused window is on screen, whatever hid it (the tray cannot always say).
        self.visible |= f;
        // Minimising sends no event of its own but takes the focus: ask whether that is why.
        if !f {
            // The user looked away: it was seen.
            self.forget.dismiss();
            return self.window.map_or_else(Task::none, |id| {
                iced::window::is_minimized(id).map(|m| Message::Minimized(m.unwrap_or(false)))
            });
        }
        let now = std::time::Instant::now();
        // The setting is cheap to read on a Mac or Windows; on Linux it is a D-Bus call, so it waits out a gap.
        let gap = if cfg!(free_unix) {
            MOTION_READ_GAP
        } else {
            std::time::Duration::ZERO
        };
        Task::batch([self.refresh_motion(now, gap), self.retry_tray(now)])
    }

    /// Reads the reduce-motion setting (on FreeBSD and OpenBSD the colour scheme too) again unless it was read less
    /// than `gap` before `now` (`now` is passed in so tests need no clock).
    fn refresh_motion(&mut self, now: std::time::Instant, gap: std::time::Duration) -> Task<Message> {
        if self
            .motion_read
            .is_some_and(|at| now.saturating_duration_since(at) < gap)
        {
            return Task::none();
        }
        self.motion_read = Some(now);
        let motion = Task::perform(read_reduce_motion(), Message::ReduceMotion);
        // Nothing tells the app of a changed colour scheme here, so it is read again with the setting.
        #[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
        let motion = Task::batch([motion, system_theme()]);
        motion
    }

    /// The user asked to connect to the typed address.
    fn on_connect(&mut self) {
        if let Some(address) = self.form.target() {
            self.send(Command::Connect {
                address,
                side: None,   // the saved place, or the default for a computer not placed yet
                expect: None, // a typed address has no earlier identity to hold it to
            });
        } else if !self.form.address.trim().is_empty() {
            // Not an address this app reads: only an extension may.
            let text = self.form.address.trim().to_owned();
            if let Some(ui) = self.ext_ui() {
                self.form.declined = !ui.connect_text(&text);
            }
        }
    }

    /// Forwards `c` to the controller, and puts the focus where a control that has just gone leaves it.
    fn on_send(&mut self, c: Command) -> Task<Message> {
        // A "no" ends the prompt: only a match waits for the other side.
        let waits = matches!(&c, Command::Answer { matches: true, .. });
        if let Command::Answer { code, matches: true } = &c {
            self.answered = Some(*code);
        }
        let forgotten = if let Command::Forget(id) = &c { Some(*id) } else { None };
        let dismissed = matches!(c, Command::DismissNotice);
        self.send(c);
        // The confirming Forget button is gone, in this app's nearby and paired lists (Pro's
        // TV rows hand on their own focus).
        if let Some(id) = forgotten {
            return focus::to(self.focus_after_forget(&id));
        }
        // "Codes match" is replaced by the waiting line's Cancel: it takes the focus (only a window the
        // user is in: the tray can answer too).
        if waits && self.focused {
            return focus::to(view::STATUS_ACTION);
        }
        // The controller's notice goes with its Dismiss button, as in `Message::DismissNotice`.
        if dismissed {
            return focus::step(false);
        }
        Task::none()
    }

    /// Step `i` of a preview film: its state, then the wait for the next step (past the end: exit).
    #[cfg(feature = "preview")]
    fn on_film(&mut self, i: usize) -> Task<Message> {
        let film = preview::film().unwrap_or_default();
        let Some((which, _)) = film.get(i) else {
            return iced::exit();
        };
        let (state, _, ext_state) = preview_state(self.ext.as_deref(), which);
        self.ext_state = ext_state;
        Task::batch([self.on_state(state), preview::next(&film, i)])
    }

    /// Ends the process without unwinding: the icon goes first, or Windows keeps a ghost. A deliberate, healthy exit:
    /// the extension confirms it as a quit does, or quick restarts look like crashes.
    fn exit_now(&mut self) -> ! {
        self.tray = None;
        if let Some(ext) = &self.ext {
            ext.on_system_quit();
        }
        exit_after_relaunch()
    }

    /// Tells the user the new copy did not start: this one stays.
    fn relaunch_failed(&mut self, e: &std::io::Error) -> Task<Message> {
        overdesk_proto::log::warn(format_args!("could not start a new copy: {e}"));
        self.notice = Some("Couldn't restart Overdesk. Quit and open it again.".into());
        // The notice is in the window, which may be hidden in the tray.
        Task::done(host::show())
    }

    /// The screens the build's extension adds, if it has any.
    fn ext_ui(&self) -> Option<&dyn ProUi> {
        self.ext.as_ref()?.ui()
    }

    /// Asks the extension whether Pro is on now (the licence can change while running).
    fn refresh_pro(&mut self) {
        self.pro = self.ext.as_ref().is_some_and(|e| e.pro());
    }

    /// Takes a state the controller published.
    fn on_state(&mut self, new: AppState) -> Task<Message> {
        self.refresh_pro();
        self.drop_stale(&new.phase);
        // Said once the device is really gone; a notice that was not already showing, with it still paired,
        // means the Forget failed.
        let old = match &self.screen {
            Screen::Running { state, .. } => state.notice.as_ref(),
            _ => None,
        };
        let fresh = new.notice.is_some() && new.notice.as_ref() != old;
        self.forget.settle(|id| new.paired.iter().any(|d| d.id == id), fresh);
        if let Some(ext) = &self.ext {
            ext.on_state(&new);
        }
        let old_desk = match &self.screen {
            Screen::Running { state, .. } => state.desk.as_ref(),
            _ => None,
        };
        self.moves.settle(old_desk, new.desk.as_ref());
        let saving = self.remember_gesture_mac(&new.phase);
        if let Screen::Running { state, .. } = &mut self.screen {
            *state = new;
        }
        self.sync_tray();
        Task::batch([saving, self.sync_nearby(true)])
    }

    /// Where Tab goes once the confirming Forget button for `id` is gone: the device's row goes too, so the
    /// always-present address button takes the focus. An offline device sits in the paired list, whose toggle is
    /// nearer, but the view draws that only while another offline device is left.
    fn focus_after_forget(&self, id: &PeerId) -> &'static str {
        let Screen::Running { state, .. } = &self.screen else {
            return view::ADDRESS_TOGGLE;
        };
        let mut offline = state.paired.iter().filter(|d| !d.online);
        if offline.clone().any(|d| d.id == *id) && offline.any(|d| d.id != *id) {
            view::PAIRED_TOGGLE
        } else {
            view::ADDRESS_TOGGLE
        }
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
            if !self.gestures_unread {
                return self.save_gestures();
            }
        }
        Task::none()
    }

    /// Saves the gesture choices and the zoom on the blocking pool (the write is synced to disk); they already
    /// apply, and a failure only costs them at the next start. [`Message::GesturesSaved`] says how it went.
    fn save_gestures(&mut self) -> Task<Message> {
        let settings = self.gestures.clone();
        self.gestures_unread = false; // from here on the file holds what this run knows
        self.save_seq += 1;
        let (seq, store, last) = (self.save_seq, self.store.clone(), self.last_saved.clone());
        Task::perform(
            async move {
                let saved = host::off_thread(
                    move || save_newest(&last, seq, &settings, &store),
                    |e| Err(overdesk_net::transport::NetError::Io(e)),
                )
                .await;
                if let Err(e) = &saved {
                    overdesk_proto::log::warn(format_args!("could not save the gesture choices: {e}"));
                }
                saved.map_or(Some(false), |wrote| wrote.then_some(true))
            },
            Message::GesturesSaved,
        )
    }

    /// Drops what a new `phase` made stale.
    fn drop_stale(&mut self, phase: &Phase) {
        if !matches!(phase, Phase::Pairing { .. }) {
            self.answered = None;
        }
    }

    /// Re-reads the macOS permissions and starts the controller once both are granted.
    fn poll_permissions(&mut self) -> Task<Message> {
        self.on_permissions(permissions())
    }

    /// Takes the permissions as just read (Input Monitoring, Accessibility): shows them, and starts the
    /// controller once both are granted.
    fn on_permissions(&mut self, (listen, post): (bool, bool)) -> Task<Message> {
        if let Screen::Permissions {
            input_monitoring,
            accessibility,
        } = &mut self.screen
        {
            (*input_monitoring, *accessibility) = (listen, post);
            if *input_monitoring && *accessibility && !self.late_start {
                // Both granted: try to start the controller as `boot` does; if the start fails the
                // screen asks for a relaunch (see `late_start`).
                self.late_start = true;
                self.screen = Screen::Starting;
                return Task::perform(start(self.spawn.clone()), Message::Started);
            }
        }
        Task::none()
    }

    /// The id of the Move button of the computer picked up, here or on the extension's own desk.
    fn held_move(&self) -> Option<String> {
        let own = self.moves.held().map(|_| view::MOVE_BUTTON.to_owned());
        own.or_else(|| self.ext_ui().and_then(|ui| ui.holding()))
    }

    /// Puts back any computer picked up, here or in the extension's own desk.
    fn cancel_moves(&mut self) {
        self.moves.cancel();
        if let Some(ui) = self.ext_ui() {
            ui.cancel_move();
        }
    }

    /// Sends `c`, if there is one.
    fn send_some(&self, c: Option<Command>) {
        if let Some(c) = c {
            self.send(c);
        }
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
            iced::window::close_requests()
                .map(HostMsg::CloseRequested)
                .map(Message::Host),
            Subscription::run(tray::actions).map(HostMsg::Tray).map(Message::Host),
            // A second launch asks this copy to come forward, as the tray's "Open" does.
            Subscription::run(sys::second_launches).map(|()| host::show()),
            #[cfg(unix)]
            Subscription::run(sys::end_requests).map(|()| Message::Host(HostMsg::Tray(tray::Action::Quit))),
            // Not on FreeBSD or OpenBSD, where iced has no theme to report and would undo the portal's.
            #[cfg(not(any(target_os = "freebsd", target_os = "openbsd")))]
            iced::system::theme_changes().map(Message::Theme),
            // Tab and Shift+Tab walk the controls; a field that wants the key has already taken it.
            iced::event::listen_with(tab_key),
            iced::event::listen_with(|event, _, _| zoom_key(&event).map(Message::Zoom)),
            iced::window::events().filter_map(|(_, e)| focus_change(&e, a11y::active())),
        ];
        // Arrows move the computer picked up, Escape puts it back: only while one is held, so they
        // are free for everything else the rest of the time.
        if self.held_move().is_some() {
            subs.push(iced::event::listen_with(move_key));
        }
        subs.push(Subscription::run(a11y::events).map(Message::A11y));
        if let Some(inbox) = &self.inbox {
            subs.push(
                Subscription::run_with(inbox.clone(), host_requests)
                    .map(HostMsg::Request)
                    .map(Message::Host),
            );
        }
        // Granting a permission in System Settings sends no event, so poll while waiting.
        // Not after a start that failed: the screen then waits for a relaunch and polling does nothing.
        if matches!(self.screen, Screen::Permissions { .. }) && !self.late_start {
            subs.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::PollPermissions));
        }
        if let Screen::Running { state, .. } = &self.screen {
            if let Some(feed) = &self.feed {
                subs.push(Subscription::run_with(feed.clone(), watch_state));
            }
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
fn preview_state(ext: Option<&dyn Extension>, which: &str) -> (AppState, Option<(bool, bool)>, Option<ExtState>) {
    let (state, perms) = preview::state(which);
    match ext.and_then(|e| e.preview(which)) {
        Some((state, ext)) => (state, perms, Some(ext)),
        None => (state, perms, None),
    }
}

/// The desk of the running screen, as the controller last published it.
fn desk_of(screen: &Screen) -> Option<&controller::DeskView> {
    match screen {
        Screen::Running { state, .. } => state.desk.as_ref(),
        _ => None,
    }
}

/// The screen to open on given the permissions (Input Monitoring, Accessibility): the controller starts
/// once both are granted, until then the user is asked for the rest.
fn first_screen((listen, post): (bool, bool)) -> Screen {
    if listen && post {
        Screen::Starting
    } else {
        Screen::Permissions {
            input_monitoring: listen,
            accessibility: post,
        }
    }
}

/// The named key `event` presses, with its modifiers, when no control took it and it is no shortcut: Ctrl, Alt and
/// Logo make one (Alt+Space, Ctrl+Tab, Cmd+Tab) that belongs to the system or a control.
fn plain_key(
    event: iced::Event,
    status: iced::event::Status,
) -> Option<(iced::keyboard::key::Named, iced::keyboard::Modifiers)> {
    let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(key),
        modifiers,
        ..
    }) = event
    else {
        return None;
    };
    let taken = status != iced::event::Status::Ignored || modifiers.control() || modifiers.alt() || modifiers.logo();
    (!taken).then_some((key, modifiers))
}

/// A key pressed where no field or focused control took it: Tab (or Shift+Tab) moves the keyboard
/// focus; PageUp, PageDown, Home, End and Space (Shift+Space back) scroll the page, so text below
/// the fold can be reached without a mouse; a press with Ctrl, Alt or Logo held is left alone. A focused control takes Space itself (repeats too), so it only scrolls
/// when nothing is focused.
fn tab_key(event: iced::Event, status: iced::event::Status, _: iced::window::Id) -> Option<Message> {
    use iced::keyboard::key::Named;
    let (key, modifiers) = plain_key(event, status)?;
    let back = if modifiers.shift() { -1.0 } else { 1.0 };
    match key {
        Named::Tab => Some(Message::Tab(modifiers.shift())),
        Named::PageDown => Some(Message::Page(focus::STEP)),
        Named::PageUp => Some(Message::Page(-focus::STEP)),
        Named::Space => Some(Message::Page(back * focus::STEP)),
        Named::Home => Some(Message::Page(-focus::EDGE)),
        Named::End => Some(Message::Page(focus::EDGE)),
        _ => None,
    }
}

/// What a zoom shortcut asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zoom {
    /// A step larger.
    In,
    /// A step smaller, never below the normal size.
    Out,
    /// The normal size.
    Reset,
}

/// The zoom shortcut `event` is, as in a browser: Ctrl (Cmd on a Mac) with plus, minus or 0. The key as it is without
/// Shift comes first; with Shift is for layouts that have the plus or the 0 there. Plus shares its key with `=` on many.
fn zoom_key(event: &iced::Event) -> Option<Zoom> {
    let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key,
        modified_key,
        modifiers,
        ..
    }) = event
    else {
        return None;
    };
    // AltGr is Ctrl+Alt on Windows, and types a character.
    if !modifiers.command() || modifiers.alt() {
        return None;
    }
    [key, modified_key].into_iter().find_map(|k| match k.as_ref() {
        iced::keyboard::Key::Character("+" | "=") => Some(Zoom::In),
        iced::keyboard::Key::Character("-") => Some(Zoom::Out),
        iced::keyboard::Key::Character("0") => Some(Zoom::Reset),
        _ => None,
    })
}

/// A key pressed while a computer is picked up (see [`moves`]): an arrow moves it a step, with Shift a small one,
/// and Escape puts it back. Keys with Ctrl, Alt or Logo held, and keys a control took, are left alone.
fn move_key(event: iced::Event, status: iced::event::Status, _: iced::window::Id) -> Option<Message> {
    use iced::keyboard::key::Named;
    let (key, modifiers) = plain_key(event, status)?;
    let step = |side| Some(Message::Nudge(side, modifiers.shift()));
    match key {
        Named::ArrowLeft => step(Side::Left),
        Named::ArrowRight => step(Side::Right),
        Named::ArrowUp => step(Side::Above),
        Named::ArrowDown => step(Side::Below),
        Named::Escape => Some(Message::CancelMove),
        _ => None,
    }
}

/// After Tab moved the focus: [`Message::TabbedOut`] unless it is on `held` (the picked-up computer's Move button)
/// or one of its step buttons.
fn tabbed_out(held: String) -> Task<Message> {
    operate(OnPickUp::of(held)).then(|on| {
        if on {
            Task::none()
        } else {
            Task::done(Message::TabbedOut)
        }
    })
}

/// Finds whether the focused control is one of `keep`; unlike iced's `find_focused`, it answers when none is.
struct OnPickUp {
    /// The Move button and the step buttons of the computer picked up.
    keep: Vec<Id>,
    /// Whether the focused control is one of them.
    on: bool,
}

impl OnPickUp {
    /// The check for the computer whose Move button is `held`, and the step buttons under it.
    fn of(held: String) -> Self {
        let keep = kit::STEPS.map(Id::new).into_iter().chain([Id::from(held)]).collect();
        Self { keep, on: false }
    }
}

impl Operation<bool> for OnPickUp {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<bool>)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _bounds: iced::Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.on = id.is_some_and(|id| self.keep.contains(id));
        }
    }

    fn finish(&self) -> Outcome<bool> {
        Outcome::Some(self.on)
    }
}

/// The window gaining or losing the focus, or, with a `reader` listening, moving or resizing (it is told where the
/// window is now; with none, a message would rebuild the page for nothing). Any other window event says nothing the app needs.
fn focus_change(event: &iced::window::Event, reader: bool) -> Option<Message> {
    match event {
        iced::window::Event::Focused => Some(Message::Focus(true)),
        iced::window::Event::Unfocused => Some(Message::Focus(false)),
        iced::window::Event::Moved(_) | iced::window::Event::Resized(_) if reader => {
            Some(Message::A11y(a11y::Ask::Refresh))
        }
        _ => None,
    }
}

/// Writes `settings` into `store` unless a newer save (a larger `seq`) already went through `last`.
/// One write at a time, so the newest choice wins however the saves finish. `Ok(false)` means it was skipped.
fn save_newest(
    last: &Mutex<u64>,
    seq: u64,
    settings: &overdeskd::gestures::Settings,
    store: &std::path::Path,
) -> Result<bool, overdesk_net::transport::NetError> {
    let mut last = last.relock();
    if seq < *last {
        return Ok(false);
    }
    *last = seq;
    settings.save(store).map(|()| true)
}

/// Reads the system's light or dark theme, as [`Message::Theme`].
#[cfg(not(any(target_os = "freebsd", target_os = "openbsd")))]
fn system_theme() -> Task<Message> {
    iced::system::theme().map(Message::Theme)
}

/// Reads the desktop portal's colour scheme off the UI thread, as [`Message::Theme`]: iced detects none on
/// these systems. No answer leaves the theme as it is.
#[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
fn system_theme() -> Task<Message> {
    Task::future(host::off_thread(overdesk_platform::prefers_dark, |_| None))
        .and_then(|dark| Task::done(Message::Theme(if dark { ThemeMode::Dark } else { ThemeMode::Light })))
}

/// The OS's "reduce motion" setting, read off the UI thread (on Linux it asks the desktop portal).
async fn read_reduce_motion() -> bool {
    host::off_thread(overdesk_platform::reduce_motion, |_| false).await
}

/// Streams what the extension asks for as [`HostMsg::Request`].
fn host_requests(inbox: &Inbox) -> impl iced::futures::Stream<Item = Request> + use<> {
    let inbox = inbox.0.clone();
    iced::stream::channel(
        16,
        async move |mut out: iced::futures::channel::mpsc::Sender<Request>| {
            let mut rx = inbox.lock().await;
            while let Some(request) = rx.recv().await {
                if out.send(request).await.is_err() {
                    return;
                }
            }
        },
    )
}

/// Streams each new controller state to the app as [`Message::State`]; when the controller ends
/// (or panics), a [`Message::Started`] error, so the window shows Retry instead of a frozen state.
fn watch_state(feed: &Feed) -> impl iced::futures::Stream<Item = Message> + use<> {
    let rx = feed.rx.clone();
    iced::stream::channel(
        16,
        async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
            relay(rx, &mut out).await;
        },
    )
}

/// Sends `out` each state `rx` changes to; once its sender is dropped, the error that moves the app to its
/// failed screen. A closed `out` means the app stopped listening: nothing more.
async fn relay(mut rx: watch::Receiver<AppState>, out: &mut iced::futures::channel::mpsc::Sender<Message>) {
    // `changed` fails once the controller drops its sender.
    while rx.changed().await.is_ok() {
        let now = rx.borrow_and_update().clone();
        if out.send(Message::State(now)).await.is_err() {
            return;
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

/// A fresh, empty folder for one test: the daemon's own helper.
#[cfg(test)]
pub(crate) use overdeskd::testing::scratch;

#[cfg(test)]
pub(crate) mod testing;

#[cfg(test)]
mod tests;
