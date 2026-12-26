// SPDX-License-Identifier: AGPL-3.0-only
//! `overdeskd`: run one Overdesk peer.
//!
//!   overdeskd listen [ADDR] [--pair] [--headless] [--name NAME]
//!   overdeskd connect ADDR  [--pair] [--headless] [--name NAME] [--left|--right|--above|--below]
//!
//! It drives the app's controller. `--pair` keeps pairing open for a listener; an unknown device is
//! accepted after both users confirm the 6-digit code (answer `y` on stdin). `connect` offers pairing too.
//! Without a side, `connect` keeps the place saved for that computer (the right for a new one).
//! `--headless` prints what would be injected instead of touching input (for testing).
//! `--exit-after SECS` quits unconditionally after SECS: a safety net while testing,
//! since process exit always returns input to this device.
//! Ctrl+C, and SIGTERM on Unix, quit the same way: with a goodbye, and every injected key released.
//! `OVERDESK_HOME` overrides where the identity and pinned peers are stored.
//! On macOS, stdin, stdout and stderr must each be a terminal, pipe or file: one that is a socket is
//! pointed at `/dev/null` before anything runs, and a line in the log says so.

#![cfg_attr(test, allow(clippy::missing_docs_in_private_items))] // test names document themselves
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use overdesk_core::engine::{Action, Inject};
use overdesk_net::session::Me;
use overdesk_proto::{Os, log};
use overdeskd::controller::{AppState, Command, Config, PAIRING_WINDOW, Phase, spawn};
use overdeskd::{Clipboard, Platform, Side, escape_chord, redact_action, this_os, try_store_dir};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader, Lines};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

/// The port `listen` binds to when no address is given.
const DEFAULT_PORT: u16 = overdesk_proto::DEFAULT_PORT;

/// The parsed command line.
#[derive(Debug)]
struct Args {
    /// The address to accept connections on, when running `listen`.
    listen: Option<SocketAddrV4>,
    /// The address to dial, when running `connect`.
    connect: Option<SocketAddrV4>,
    /// Whether an unknown device may pair after both users confirm the code.
    pair: bool,
    /// Whether to print actions instead of touching real input.
    headless: bool,
    /// Where the peer's screen sits; only the dialer's choice counts. `None` keeps the saved place.
    side: Option<Side>,
    /// This device's name, as shown to the peer.
    name: String,
    /// Quit unconditionally after this many seconds, if set.
    exit_after: Option<u64>,
}

/// Parses the command line (without the program name), returning a usage message on error.
/// `name` is the device name used unless `--name` says otherwise.
fn parse(mut a: impl Iterator<Item = String>, name: String) -> Result<Args, String> {
    let default_listen = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT);
    let mut args = Args {
        listen: None,
        connect: None,
        pair: false,
        headless: false,
        side: None,
        name,
        exit_after: None,
    };
    let addr = |s: Option<String>| {
        s.ok_or("missing address")?
            .parse::<SocketAddrV4>()
            .map_err(|e| e.to_string())
    };
    match a.next().as_deref() {
        Some("listen") => args.listen = Some(default_listen),
        Some("connect") => args.connect = Some(addr(a.next())?),
        _ => {
            return Err(
                "usage: overdeskd listen [ADDR] | connect ADDR [--pair] [--headless] [--left|--right|--above|--below] [--name N] [--exit-after SECS]\n\
                 On macOS, standard input, output and error must be a terminal, pipe or file, not a socket."
                    .into(),
            );
        }
    }
    while let Some(arg) = a.next() {
        match arg.as_str() {
            "--pair" => args.pair = true,
            "--headless" => args.headless = true,
            "--left" => args.side = Some(Side::Left),
            "--right" => args.side = Some(Side::Right),
            "--above" => args.side = Some(Side::Above),
            "--below" => args.side = Some(Side::Below),
            "--name" => args.name = a.next().ok_or("--name needs a value")?,
            "--exit-after" => {
                let secs = a.next().ok_or("--exit-after needs seconds")?;
                args.exit_after = Some(secs.parse().map_err(|e| format!("--exit-after {secs}: {e}"))?);
            }
            // After `listen`, a bare argument is the address to bind.
            other if args.listen.is_some() => args.listen = Some(other.parse().map_err(|e| format!("{other}: {e}"))?),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(args)
}

/// Prints a line to standard output like `println!`, but a closed pipe (`| head -1`) is ignored, not a panic.
macro_rules! say {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

/// A [`Platform`] that prints what it would do, for testing without real input.
#[derive(Clone)]
struct Headless;

impl Clipboard for Headless {}

impl Platform for Headless {
    fn swallow(&self, on: bool) {
        say!("[headless] swallow {on}");
    }
    fn inject(&self, action: Inject) {
        say!("[headless] {:?}", redact_action(&Action::Inject(action)));
    }
}

/// This device as the peer first hears of it: `args`' name, with `os` and its screen size.
fn me_of(args: &Args, os: Os, (width, height): (u32, u32)) -> Me {
    Me {
        name: args.name.clone(),
        os,
        width,
        height,
        features: 0,
    }
}

/// Runs the app's controller on this command line and reports what it does on the terminal: a
/// pairing code is answered with `y` or anything else on stdin; `connect` ends with its session.
async fn serve(args: Args, platform: impl Platform + Clone, me: Me, store_dir: PathBuf) -> Result<(), String> {
    // Nobody on the network can reach a loopback listener, so it is not announced there either.
    let loopback = args.listen.is_some_and(|a| a.ip().is_loopback());
    let config = Config {
        store_dir,
        listen: args
            .listen
            .unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        me,
        // A dialer is not announced and finds nobody; a listener shows up under Nearby devices.
        discovery: args.connect.is_none() && !loopback,
        admit: None,
    };
    let (commands, state) = spawn(config, platform).await.map_err(|e| e.to_string())?;
    let exit_after = args.exit_after;
    let exit = async move {
        let Some(s) = exit_after else {
            return stopped().await;
        };
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(s)) => format!("--exit-after {s}s reached; exiting."),
            said = stopped() => said,
        }
    };
    let stdin = BufReader::new(tokio::io::stdin()).lines();
    report(&args, &commands, state, Some(stdin), exit).await
}

/// Tells the terminal what the controller behind `commands` and `state` does, and answers its pairing codes
/// from `stdin` (`None`: nobody can answer), until `exit` gives its line or a `connect` ends.
async fn report<R: AsyncBufRead + Unpin>(
    args: &Args,
    commands: &UnboundedSender<Command>,
    mut state: watch::Receiver<AppState>,
    mut stdin: Option<Lines<R>>,
    exit: impl Future<Output = String>,
) -> Result<(), String> {
    let send = |c| drop(commands.send(c));
    if let Some(address) = args.connect {
        send(Command::Connect {
            address,
            side: args.side,
            expect: None,
        });
    }
    // `--pair` is the user opening pairing for as long as this process runs.
    let mut reopen = tokio::time::interval(PAIRING_WINDOW / 2);
    let (mut shown, mut code) = (Phase::Idle, None);
    let mut started = false;
    let mut connected = false;
    tokio::pin!(exit);
    loop {
        tokio::select! {
            // Say goodbye first: the exit must release held injected keys, which a bare process exit skips.
            said = &mut exit => {
                send(Command::Disconnect);
                tokio::time::sleep(Duration::from_millis(300)).await;
                say!("{said}");
                return Ok(());
            }
            _ = reopen.tick(), if args.pair => send(Command::AllowPairing(true)),
            changed = state.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let (phase, notice) = {
                    let s = state.borrow_and_update();
                    (s.phase.clone(), s.notice.clone())
                };
                if let Some(text) = notice {
                    say!("{text}");
                    send(Command::DismissNotice);
                }
                if phase == shown {
                    continue;
                }
                match &phase {
                    Phase::Pairing { peer, code: c } => {
                        say!(
                            "Pairing request from {peer}. Code: {:03} {:03}. Does the other screen show the same? [y/N]",
                            c / 1000,
                            c % 1000
                        );
                        if stdin.is_some() {
                            code = Some(*c);
                        } else {
                            // Nobody can answer: say no now, so the other computer does not wait for nothing.
                            send(Command::Answer { code: *c, matches: false });
                        }
                    }
                    Phase::Connected { peer, .. } => {
                        connected = true;
                        if let Some(line) = connected_line(&shown, &peer.name) {
                            say!("{line}");
                        }
                    }
                    Phase::Error(e) if args.connect.is_some() => return Err(e.clone()),
                    // A listener outlives a failed inbound attempt: say so and clear the screen.
                    Phase::Error(e) => {
                        say!("{e}");
                        send(Command::Disconnect);
                    }
                    Phase::Lost { .. } | Phase::Idle if started && args.connect.is_some() => {
                        if !connected {
                            return Err("Couldn't connect.".into());
                        }
                        say!("Disconnected.");
                        return Ok(());
                    }
                    _ => {}
                }
                started |= !matches!(phase, Phase::Idle);
                shown = phase;
            }
            line = async { stdin.as_mut()?.next_line().await.ok().flatten() }, if stdin.is_some() => {
                // A line typed with no prompt open is dropped; a closed stdin is a "no", and the end of the reader.
                let yes = line.as_deref().is_some_and(|l| l.trim().eq_ignore_ascii_case("y"));
                if let Some(code) = code.take() {
                    send(Command::Answer { code, matches: yes });
                }
                if line.is_none() {
                    stdin = None;
                }
            }
        }
    }
}

/// Waits until the user or the system asks this process to stop (Ctrl+C, or SIGTERM on Unix), and returns the line to
/// print. A signal that cannot be listened for keeps its default, which ends the process.
async fn stopped() -> String {
    #[cfg(unix)]
    let terminate = heard(async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
            .recv()
            .await;
        Ok(())
    });
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    stopped_by(heard(tokio::signal::ctrl_c()), terminate).await
}

/// [`stopped`] for the two signals given as futures.
async fn stopped_by(interrupt: impl Future<Output = ()>, terminate: impl Future<Output = ()>) -> String {
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    "Stopped.".into()
}

/// Waits for `signal`; one that cannot be listened for never comes.
async fn heard(signal: impl Future<Output = std::io::Result<()>>) {
    if signal.await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Runs a Keychain helper child, or builds the runtime and serves.
fn main() -> ExitCode {
    // First, before the runtime opens anything: a Keychain helper child does one call and exits
    // here, and any other run lets go of every socket open now, which is only inherited ones.
    overdesk_net::store::keychain_helper_main();
    serve_on(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build(),
    )
}

/// Serves on `runtime`, or says why it could not be built.
fn serve_on(runtime: std::io::Result<tokio::runtime::Runtime>) -> ExitCode {
    match runtime {
        Ok(runtime) => {
            let code = runtime.block_on(run());
            // Not a plain drop: that waits for the read of standard input, which at a terminal ends only at Enter.
            runtime.shutdown_timeout(Duration::from_secs(1));
            code
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "Couldn't start: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The name used when `--name` is missing: the computer's host name, or "overdesk" when none is
/// found. A desktop session rarely exports HOSTNAME, so the `hostname` command (on every system we
/// support) is asked next.
fn default_name() -> String {
    pick_name(|key| std::env::var(key).ok(), hostname)
}

/// What the `hostname` command prints, if it runs.
fn hostname() -> Option<String> {
    let out = std::process::Command::new("hostname").output().ok()?;
    String::from_utf8(out.stdout).ok()
}

/// The first non-blank, trimmed name among `HOSTNAME`, `COMPUTERNAME` and the `hostname` command's
/// output, or "overdesk". The sources are passed in so the order can be tested.
fn pick_name(env: impl Fn(&str) -> Option<String>, command: impl FnOnce() -> Option<String>) -> String {
    let found = |n: String| Some(n.trim().to_owned()).filter(|n| !n.is_empty());
    env("HOSTNAME")
        .and_then(found)
        .or_else(|| env("COMPUTERNAME").and_then(found))
        .or_else(|| command().and_then(found))
        .unwrap_or_else(|| "overdesk".into())
}

/// Parses arguments and serves on the chosen platform.
async fn run() -> ExitCode {
    let dir = match try_store_dir() {
        Ok(dir) => dir,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return ExitCode::FAILURE;
        }
    };
    log::init(&dir);
    if overdesk_net::store::stdio_socket_detached() {
        // Never onto the socket: it is `/dev/null` by now, and the log file keeps the line.
        log::warn(
            "Standard input, output or error was a socket, so it was disconnected: use a terminal, pipe or file.",
        );
    }
    let name = default_name();
    let args = match parse(std::env::args().skip(1), name) {
        Ok(a) => a,
        Err(e) => {
            log::warn(&e);
            return ExitCode::from(2);
        }
    };
    let result = if args.headless {
        let me = me_of(&args, Os::Linux, (1920, 1080));
        serve(args, Headless, me, dir).await
    } else {
        start_native(args, dir).await
    };
    let code = match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::warn(&e);
            ExitCode::FAILURE
        }
    };
    log::flush(); // a pending "repeated N times" is not lost at exit
    code
}

/// Starts the real input adapter and serves with this device's display size.
#[cfg(any(target_os = "macos", windows, free_unix))]
async fn start_native(args: Args, dir: PathBuf) -> Result<(), String> {
    // Before the first display query: Windows refuses the change once a window exists.
    #[cfg(windows)]
    if let Some(w) = overdesk_platform::win::ffi::ensure_dpi_aware() {
        log::warn(w);
    }
    let me = me_of(&args, this_os(), overdeskd::native::main_display_size());
    let platform = overdeskd::native::NativePlatform::start(&dir)
        .map_err(|e| format!("Couldn't start keyboard and mouse sharing: {e}"))?;
    serve(args, platform, me, dir).await
}

/// Fails on operating systems without an input adapter.
#[cfg(not(any(target_os = "macos", windows, free_unix)))]
async fn start_native(_args: Args, _dir: PathBuf) -> Result<(), String> {
    Err("no input adapter for this OS yet; use --headless".into())
}

/// The line for a connection to `name`, or `None` when `shown` is already a connection: a mode change
/// is a new phase value too, and the line is for the connection.
fn connected_line(shown: &Phase, name: &str) -> Option<String> {
    (!matches!(shown, Phase::Connected { .. }))
        .then(|| format!("Connected to {name}. Escape hatch: {}.", escape_chord(this_os())))
}

#[cfg(test)]
mod tests;
