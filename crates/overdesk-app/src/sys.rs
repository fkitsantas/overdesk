// SPDX-License-Identifier: AGPL-3.0-only
//! The operating system as the app meets it: starting the platform and controller, the
//! computer's name and address, permissions, and relaunching.

use std::net::{Ipv4Addr, SocketAddrV4};

use overdesk_net::text::sanitize_name;
use overdeskd::controller::{self, StartError};
use overdeskd::native;
use overdeskd::{Me, store_dir};

use super::{PORT, Permission};

mod os;
#[cfg(target_os = "macos")]
pub(super) use os::on_system_quit;
pub(super) use os::{
    exit_after_relaunch, open_settings, relaunch, second_launches, single_instance, start, start_failed,
};

/// The controller's settings for this computer: listening on [`PORT`] and announcing itself, under
/// `name` (or the fallback when it could not be read) with a main screen of `size` pixels.
fn controller_config(name: Option<String>, (width, height): (u32, u32)) -> controller::Config {
    controller::Config {
        store_dir: store_dir(),
        listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT),
        discovery: true,
        admit: None,
        me: Me {
            name: name.unwrap_or_else(|| FALLBACK_NAME.into()),
            os: overdeskd::this_os(),
            width,
            height,
            features: 0,
        },
    }
}

/// The displays as the log lists them: "1440x900, 1920x1080".
pub(super) fn displays_text(monitors: &[overdesk_proto::Rect]) -> String {
    monitors
        .iter()
        .map(|m| format!("{}x{}", m.w, m.h))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The System Settings address of the pane that grants `which`.
#[cfg(any(target_os = "macos", test))]
fn settings_url(which: Permission) -> String {
    let pane = match which {
        Permission::InputMonitoring => "Privacy_ListenEvent",
        Permission::Accessibility => "Privacy_Accessibility",
    };
    format!("x-apple.systempreferences:com.apple.preference.security?{pane}")
}

/// What a person should read when the controller could not start, in place of the raw error.
pub(super) fn start_error_text(e: &StartError) -> String {
    // The raw error is only logged, never shown; the diagnostics file scrubs paths from the log.
    overdesk_proto::log::warn(format_args!("start error: {e}"));
    match e {
        StartError::Bind(_) => format!(
            "Overdesk couldn't open its network port ({PORT}). Another copy of Overdesk may already be \
             running. Close it and try again."
        ),
        StartError::Store(_) => {
            "Overdesk couldn't open its settings or read its saved security key. If a prompt asking for \
             access appeared, allow it, then try again."
                .into()
        }
        StartError::Input(native::StartError::PermissionDenied) => {
            "Overdesk needs permission to see and control the keyboard and mouse. Allow it in System Settings, \
             then try again."
                .into()
        }
        StartError::Input(_) => "Overdesk couldn't set up keyboard and mouse sharing on this computer.".into(),
        StartError::Layout(_) => {
            "Overdesk couldn't set up the screen layout of this computer. Check that a monitor is \
             connected, then try again."
                .into()
        }
    }
}

/// What `program` prints on success, trimmed; `None` if it fails or prints nothing.
#[cfg(any(target_os = "macos", all(free_unix, not(target_os = "linux"))))]
pub(super) fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).output().ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// [`raw_device_name`] cleaned of control and direction-changing characters and cut short, since it
/// goes to the tray, the map and the network; "This computer" when nothing is left.
#[doc(hidden)]
pub fn device_name() -> String {
    clean_name(&raw_device_name())
}

/// The name used when the real one is unreadable or empty.
pub(crate) const FALLBACK_NAME: &str = "This computer";

/// `name` for the middle of a sentence: the fallback name loses its capital there.
pub(crate) fn mid(name: &str) -> &str {
    if name == FALLBACK_NAME { "this computer" } else { name }
}

/// `raw` through [`sanitize_name`], or "This computer" when that leaves nothing.
fn clean_name(raw: &str) -> String {
    let name = sanitize_name(raw);
    if name.trim().is_empty() {
        FALLBACK_NAME.into()
    } else {
        name
    }
}

/// This device's name as people know it: the macOS computer name, the Windows one, or the
/// Linux or BSD hostname. Unsanitised.
fn raw_device_name() -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = command_output("scutil", &["--get", "ComputerName"]) {
        return name;
    }
    #[cfg(free_unix)]
    if let Some(name) = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
    {
        return name;
    }
    // FreeBSD has no /etc/hostname and a desktop session rarely exports HOSTNAME.
    #[cfg(all(free_unix, not(target_os = "linux")))]
    if let Some(name) = command_output("hostname", &[]) {
        return name;
    }
    std::env::var("COMPUTERNAME").unwrap_or(FALLBACK_NAME.into())
}

/// Whether Input Monitoring and Accessibility are granted.
#[cfg(target_os = "macos")]
pub(super) fn permissions() -> (bool, bool) {
    overdeskd::native::permissions()
}

/// Other operating systems need no permissions, so both count as granted.
#[cfg(not(target_os = "macos"))]
pub(super) fn permissions() -> (bool, bool) {
    (true, true)
}

/// Opens `target` (an `https://` address) in the default browser. Returns once the opener has
/// started. Anything else is refused: the opener would run a file or a program just as readily.
pub(super) fn open(target: &str) -> std::io::Result<()> {
    spawn_reaped(opener(target)?)
}

/// The command that opens `target` in the browser, if it is an `https://` address.
pub(super) fn opener(target: &str) -> std::io::Result<std::process::Command> {
    use std::process::Command;
    if !target.starts_with("https://") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not an https address",
        ));
    }
    #[cfg(target_os = "macos")]
    let mut opener = Command::new("open");
    // No shell on Windows: `&` in the address would end a `cmd` command.
    #[cfg(windows)]
    let mut opener = {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut opener = Command::new("xdg-open");
    opener.arg(target);
    Ok(opener)
}

/// The command that shows `file` in the file manager: selected in Finder or Explorer, or its folder on Linux and the BSDs.
pub(super) fn reveal_command(file: &std::path::Path) -> std::process::Command {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    return {
        let mut c = Command::new("open");
        c.arg("-R").arg(file);
        c
    };
    // Raw, since std would quote `/select,<path>` as one word, which Explorer misreads.
    #[cfg(windows)]
    return {
        let mut c = Command::new("explorer");
        std::os::windows::process::CommandExt::raw_arg(&mut c, select_arg(file));
        c
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let mut c = Command::new("xdg-open");
        c.arg(file.parent().unwrap_or(file));
        c
    }
}

/// Starts `command` and waits for it on a short-lived thread, so it does not stay a zombie once it exits.
/// An error also when the system refuses the thread (a spawn that panicked here would end the app from its window's
/// loop): the child then keeps running, and is reaped when this process ends. On unix a failed exit is logged.
pub(super) fn spawn_reaped(mut command: std::process::Command) -> std::io::Result<()> {
    let child = command.spawn()?;
    reap(child, &command)
}

/// Waits for `child`, started from `command`, on a thread of its own (see [`spawn_reaped`]).
fn reap(mut child: std::process::Child, command: &std::process::Command) -> std::io::Result<()> {
    // The name alone is logged: the arguments may hold an address with diagnostic facts in it.
    #[cfg(unix)]
    let program = command.get_program().to_owned();
    #[cfg(not(unix))]
    let _ = command;
    std::thread::Builder::new().spawn(move || {
        #[cfg(unix)]
        if let Ok(status) = child.wait()
            && !status.success()
        {
            overdesk_proto::log::warn(format_args!("{} failed: {status}", program.display()));
        }
        // Explorer exits 1 on success, so there is nothing to learn from it.
        #[cfg(not(unix))]
        let _ = child.wait();
    })?;
    Ok(())
}

/// [`spawn_reaped`] that first gives the command `patience` to fail, so that the user hears of it: an exit other than
/// success within it is an error. One still running then (`xdg-open` can stay for as long as the browser it started)
/// counts as started. Blocking: not for the window's thread.
#[cfg(unix)]
pub(super) fn spawn_checked(mut command: std::process::Command, patience: std::time::Duration) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    let start = std::time::Instant::now();
    while start.elapsed() < patience {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let program = command.get_program().display();
            return Err(std::io::Error::other(format!("{program} failed: {status}")));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    reap(child, &command)
}

/// Explorer exits 1 on success, so on Windows a started command is all there is to check.
#[cfg(not(unix))]
pub(super) fn spawn_checked(command: std::process::Command, _patience: std::time::Duration) -> std::io::Result<()> {
    spawn_reaped(command)
}

/// How long a quit gets before a further request to end counts as "it is stuck": a few times the shutdown grace.
#[cfg(unix)]
const QUIT_PATIENCE: std::time::Duration = std::time::Duration::from_millis(1200);

/// Yields each time the system asks this process to end (SIGTERM, or SIGHUP when a session closes). The app then quits
/// as the tray's Quit does, so the other computer is told goodbye, not left to time out. The handlers stay installed,
/// so a request made while that Quit is stuck is not lost: one that comes more than `QUIT_PATIENCE` after the first
/// ends the process at once. Those within it (a logout sends SIGHUP and SIGTERM together) are the same request.
#[cfg(unix)]
pub(super) fn end_requests() -> impl iced::futures::Stream<Item = ()> {
    use iced::futures::{FutureExt, SinkExt};
    use tokio::signal::unix::{SignalKind, signal};
    iced::stream::channel(1, async |mut out: iced::futures::channel::mpsc::Sender<()>| {
        let (Ok(mut term), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup())) else {
            return overdesk_proto::log::warn(format_args!("could not listen for the system's request to end"));
        };
        iced::futures::future::select(Box::pin(term.recv()), Box::pin(hup.recv())).await;
        let _ = out.send(()).await;
        // Signals of the same logout are waiting by now: they must not end the process before the goodbyes.
        tokio::time::sleep(QUIT_PATIENCE).await;
        let _ = (term.recv().now_or_never(), hup.recv().now_or_never());
        // Still asked while quitting: the loop is stuck, so end here, with the log written out.
        iced::futures::future::select(Box::pin(term.recv()), Box::pin(hup.recv())).await;
        overdesk_proto::log::flush();
        std::process::exit(0)
    })
}

/// [`single_instance`](os::single_instance) with the folder given and `keep` to hold the lock in, for the life of the process.
fn single_instance_in(dir: &std::path::Path, keep: &std::sync::OnceLock<std::fs::File>) -> bool {
    lock_in(dir, keep) || {
        notify_running(dir);
        false
    }
}

/// Where the running copy listens: a socket in the (private) store folder, or, when that path is too long
/// for a socket address, a short one per user (`$XDG_RUNTIME_DIR`, else `/tmp`).
#[cfg(unix)]
fn endpoint(dir: &std::path::Path) -> std::path::PathBuf {
    endpoint_with(dir, std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from)) // 0700 and ours, where it exists
}

/// [`endpoint`] given the runtime folder, if the session has one.
#[cfg(unix)]
fn endpoint_with(dir: &std::path::Path, run: Option<std::path::PathBuf>) -> std::path::PathBuf {
    use std::os::unix::fs::MetadataExt;
    // sun_path holds 104 bytes (BSD, macOS) to 108 (Linux), the NUL included; a longer path cannot be bound.
    const FITS: usize = 100;
    let own = dir.join("overdesk.sock");
    if own.as_os_str().len() < FITS {
        return own;
    }
    // Too long: a short per-user path, named for the store folder's owner (the store is private to this user).
    let uid = std::fs::metadata(dir).map_or(0, |m| m.uid());
    let name = "overdesk.sock";
    let short = run
        .filter(|r| r.as_os_str().len() + name.len() < FITS)
        .map(|r| r.join(name));
    // Under /tmp the socket lives in a private folder of its own (see `private_folder`).
    short.unwrap_or_else(|| std::path::Path::new("/tmp").join(format!("overdesk-{uid}")).join(name))
}

/// Makes `dir` (0700) if missing, and accepts it only when it is a real folder (not a link) of the
/// user `uid` with no access for anyone else: another user may have created the name first in `/tmp`.
#[cfg(unix)]
fn private_folder(dir: &std::path::Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = std::fs::symlink_metadata(dir)?;
    if m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{} is not a private folder of this user",
            dir.display()
        )))
    }
}

/// Where the running copy listens: a pipe named for this user's SID (a name is not unique: two accounts can
/// share it across domains, and `USERNAME` is only the fallback if the system will not tell). Windows' default
/// pipe security gives write access to the creator, administrators and the system only, and the server refuses remote clients.
#[cfg(windows)]
fn endpoint(_dir: &std::path::Path) -> String {
    let who = os::user_sid().or_else(|| std::env::var("USERNAME").ok());
    format!(r"\\.\pipe\overdesk-{}", who.unwrap_or_default())
}

/// Tells the copy that holds the lock to show its window: one byte down its endpoint, best effort.
/// Anything that connects means "show yourself"; the byte is never read.
fn notify_running(dir: &std::path::Path) {
    use std::io::Write;
    #[cfg(unix)]
    let sent = std::os::unix::net::UnixStream::connect(endpoint(dir)).and_then(|mut s| s.write_all(&[1]));
    #[cfg(windows)]
    let sent = std::fs::OpenOptions::new()
        .write(true)
        .open(endpoint(dir))
        .and_then(|mut p| p.write_all(&[1]));
    // The holder drops the connection as soon as it accepts it, so the byte often meets a closed end: that is the hand-off.
    if let Err(e) = sent
        && !hand_off_done(&e)
    {
        overdesk_proto::log::warn(format_args!("single instance: could not reach the running copy: {e}"));
    }
}

/// Whether a failed write to the running copy only means it already took the hand-off and hung up.
fn hand_off_done(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

/// Binds the endpoint. Only the lock holder calls this, so a socket file left by a crash is stale.
#[cfg(unix)]
fn listen(dir: &std::path::Path) -> std::io::Result<tokio::net::UnixListener> {
    listen_at(dir, endpoint(dir))
}

/// [`listen`] on `path`, the endpoint chosen for the store folder `dir`.
#[cfg(unix)]
fn listen_at(dir: &std::path::Path, path: std::path::PathBuf) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::MetadataExt;
    // Only the /tmp fallback sits in a folder of its own; there it must be ours before anything is bound.
    if let Some(parent) = path.parent().filter(|p| *p != dir && p.starts_with("/tmp")) {
        private_folder(parent, std::fs::metadata(dir)?.uid())?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path)?;
    if let Err(e) = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)) {
        overdesk_proto::log::warn(format_args!("single instance: could not restrict the socket: {e}"));
    }
    Ok(listener)
}

/// Answers each second launch on the endpoint in `dir` by sending to `out`, until `out` is closed.
async fn serve(dir: &std::path::Path, mut out: iced::futures::channel::mpsc::Sender<()>) {
    #[cfg(unix)]
    let listener = match listen(dir) {
        Ok(l) => l,
        Err(e) => return overdesk_proto::log::warn(format_args!("single instance: no listener: {e}")),
    };
    #[cfg(windows)]
    let mut server = {
        use tokio::net::windows::named_pipe::ServerOptions;
        // The first instance only: a pipe someone else made under this name is not ours to use.
        match ServerOptions::new().first_pipe_instance(true).create(endpoint(dir)) {
            Ok(s) => s,
            Err(e) => return overdesk_proto::log::warn(format_args!("single instance: no listener: {e}")),
        }
    };
    loop {
        #[cfg(unix)]
        let ok = listener.accept().await.map(drop);
        #[cfg(windows)]
        let ok = server.connect().await;
        match ok {
            // The caller going away ends the listener; an error (a dropped connection, no file
            // descriptors for a moment) must not, or a second launch would never be answered again.
            Ok(()) if out.try_send(()).is_err_and(|e| e.is_disconnected()) => return,
            Ok(()) => {}
            Err(e) => {
                overdesk_proto::log::warn(format_args!("single instance: accept failed: {e}"));
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        // The hand-off is already sent above, so a failure here cannot lose it. `server` is still
        // the connected (or failed) instance, which would answer "connected" at once, every time:
        // replace it before the loop goes on, and keep trying until a new instance exists.
        #[cfg(windows)]
        loop {
            match tokio::net::windows::named_pipe::ServerOptions::new().create(endpoint(dir)) {
                Ok(fresh) => break server = fresh,
                Err(e) => {
                    overdesk_proto::log::warn(format_args!("single instance: pipe lost: {e}"));
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
            }
        }
    }
}

/// Opens (creating, private to the user) the lock file in `dir`, which is created the same way:
/// a Pro start claims the instance before anything else, so this may be the store folder's first
/// creation.
fn open_lock(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    if let Err(e) = overdesk_proto::log::private_dirs(dir) {
        overdesk_proto::log::warn(format_args!("single instance: no folder: {e}"));
    }
    let mut open = std::fs::OpenOptions::new();
    // Read access too: Windows locks only a handle opened to read or write, and append alone is neither.
    open.create(true).read(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(dir.join("overdesk.lock"))
}

/// Takes the lock in `dir`, keeping it in `keep`.
fn lock_in(dir: &std::path::Path, keep: &std::sync::OnceLock<std::fs::File>) -> bool {
    let file = match open_lock(dir) {
        Ok(file) => file,
        Err(e) => {
            overdesk_proto::log::warn(format_args!("single instance: no lock file: {e}"));
            return true;
        }
    };
    for _ in 0..10 {
        match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(100)),
            other => {
                if let Err(e) = other {
                    overdesk_proto::log::warn(format_args!("single instance: could not lock: {e}"));
                }
                let _ = keep.set(file); // kept open for the life of the process
                return true;
            }
        }
    }
    false
}

/// Explorer's argument that selects `file`: `/select,` then the path in quotes on its own, so spaces
/// and commas stay in the path, with `\` separators (Explorer ignores the request given `/`).
#[cfg(any(windows, test))]
fn select_arg(file: &std::path::Path) -> String {
    format!("/select,\"{}\"", file.display().to_string().replace('/', "\\"))
}

/// The program a relaunch starts: the AppImage file `appimage` names, on Linux (this run is inside a
/// temporary mount that vanishes), else this executable.
fn relaunch_exe(appimage: Option<std::path::PathBuf>) -> std::io::Result<std::path::PathBuf> {
    appimage
        .filter(|_| cfg!(target_os = "linux"))
        .map_or_else(overdesk_proto::current_exe, Ok)
}

/// Parses an IPv4 `ip:port`, or a bare IPv4 address on the default port.
pub(super) fn parse_address(s: &str) -> Option<SocketAddrV4> {
    let s = s.trim();
    s.parse::<SocketAddrV4>()
        .ok()
        .or_else(|| s.parse::<Ipv4Addr>().ok().map(|ip| SocketAddrV4::new(ip, PORT)))
}

/// This computer's address on the local network, as the route to a public address would use
/// it. A UDP `connect` sends nothing; it only makes the OS pick the interface. `None` while a VPN
/// is up: the route would then be the tunnel's, an address no one on the LAN can reach.
pub(super) fn lan_ip() -> Option<Ipv4Addr> {
    if overdeskd::vpn_active() {
        return None;
    }
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?; // TEST-NET-1: never routed, so nothing leaves
    routable(socket.local_addr().ok()?)
}

/// The IPv4 address of a socket's local end, if it has a real one (not IPv6, not `0.0.0.0`).
fn routable(local: std::net::SocketAddr) -> Option<Ipv4Addr> {
    match local {
        std::net::SocketAddr::V4(a) => Some(*a.ip()).filter(|ip| !ip.is_unspecified()),
        std::net::SocketAddr::V6(_) => None,
    }
}

#[cfg(test)]
mod tests;
