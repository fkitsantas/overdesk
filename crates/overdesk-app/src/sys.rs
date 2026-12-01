// SPDX-License-Identifier: AGPL-3.0-only
//! The operating system as the app meets it: starting the platform and controller, the
//! computer's name and address, permissions, and relaunching.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::PoisonError;

use overdesk_net::text::sanitize_name;
use overdeskd::controller::{self, AppState, Command, StartError};
use overdeskd::native::{self, NativePlatform};
use overdeskd::{Me, store_dir};
use tokio::sync::mpsc;

use super::{PORT, Permission, SPAWN, STATE};

/// Starts the native platform and the controller, and hands back its command sender
/// and first state.
pub(super) async fn start() -> Result<(mpsc::UnboundedSender<Command>, AppState), String> {
    let spawn = SPAWN.get().ok_or("the app was started without a controller")?;
    native::set_name_reader(device_name);
    // Both can block (the OS grants capture and injection, `scutil` answers), and neither needs
    // the other: start them together, off the async threads.
    let (platform, name, displays) = iced::futures::future::join3(
        tokio::task::spawn_blocking(NativePlatform::start),
        tokio::task::spawn_blocking(device_name),
        tokio::task::spawn_blocking(|| (overdeskd::native::main_display_size(), overdeskd::native::monitors())),
    )
    .await;
    let platform = platform
        .map_err(|e| {
            overdesk_proto::log::warn(format_args!("platform start failed: {e}"));
            "Overdesk couldn't set up keyboard and mouse sharing on this computer.".to_owned()
        })?
        .map_err(|e| start_error_text(&StartError::Input(e)))?;
    let ((width, height), monitors) = displays.unwrap_or_default();
    overdesk_proto::log::info(format_args!(
        "displays: {}",
        monitors
            .iter()
            .map(|m| format!("{}x{}", m.w, m.h))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let config = controller::Config {
        store_dir: store_dir(),
        listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT),
        discovery: true,
        admit: None,
        me: Me {
            name: name.unwrap_or_else(|_| FALLBACK_NAME.into()),
            os: overdeskd::this_os(),
            width,
            height,
            features: 0,
        },
    };
    let (commands, state) = spawn(config, platform).await.map_err(|e| start_error_text(&e))?;
    let now = state.borrow().clone();
    // The subscription takes the state from here, once per start.
    *STATE.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
    Ok((commands, now))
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
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| FALLBACK_NAME.into())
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

/// Opens System Settings at the pane that grants `which`, on macOS.
pub(super) fn open_settings(which: Permission) {
    #[cfg(target_os = "macos")]
    {
        overdeskd::native::request_permissions();
        let pane = match which {
            Permission::InputMonitoring => "Privacy_ListenEvent",
            Permission::Accessibility => "Privacy_Accessibility",
        };
        match std::process::Command::new("open")
            .arg(format!(
                "x-apple.systempreferences:com.apple.preference.security?{pane}"
            ))
            .spawn()
        {
            Ok(child) => reap(child),
            Err(e) => overdesk_proto::log::warn(format_args!("could not open System Settings: {e}")),
        }
    }
    // Other platforms have no settings pane to open.
    let _ = which;
}

/// Opens `target` (an `https://` address) in the default browser. Returns once the opener has
/// started. Anything else is refused: the opener would run a file or a program just as readily.
pub(super) fn open(target: &str) -> std::io::Result<()> {
    use std::process::Command;
    if !target.starts_with("https://") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not an https address",
        ));
    }
    // No shell on Windows: `&` in the address would end a `cmd` command.
    let mut opener = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        Command::new("xdg-open")
    };
    opener.arg(target).spawn().map(reap)
}

/// Shows `file` in the file manager: selected in Finder or Explorer, or its folder on Linux and the BSDs.
pub(super) fn reveal(file: &std::path::Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    return Command::new("open").arg("-R").arg(file).spawn().map(reap);
    // Raw, since std would quote `/select,<path>` as one word, which Explorer misreads.
    #[cfg(windows)]
    return std::os::windows::process::CommandExt::raw_arg(&mut Command::new("explorer"), select_arg(file))
        .spawn()
        .map(reap);
    #[cfg(not(any(target_os = "macos", windows)))]
    Command::new("xdg-open")
        .arg(file.parent().unwrap_or(file))
        .spawn()
        .map(reap)
}

/// Waits for an opener on a short-lived thread, so it does not stay a zombie once it exits.
fn reap(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Takes the one-per-user lock in the store folder and keeps it until the process ends. `false`
/// when another copy holds it. It retries for a second, since a relaunch starts the new copy
/// while the old one is still exiting. Any other failure (the folder, the file, the lock) is logged
/// and counts as free, so `true`: this guard must not stop Overdesk from starting.
pub(super) fn single_instance() -> bool {
    lock_in(&store_dir()) || {
        notify_running(&store_dir());
        false
    }
}

/// Where the running copy listens: a socket in the (private) store folder, or, when that path is too long
/// for a socket address, a short one per user (`$XDG_RUNTIME_DIR`, else `/tmp`).
#[cfg(unix)]
fn endpoint(dir: &std::path::Path) -> std::path::PathBuf {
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
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from); // 0700 and ours, where it exists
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

/// Where the running copy listens: a pipe named for this user. Windows' default pipe security gives
/// write access to the creator, administrators and the system only, and the server refuses remote clients.
#[cfg(windows)]
fn endpoint(_dir: &std::path::Path) -> String {
    format!(r"\\.\pipe\overdesk-{}", std::env::var("USERNAME").unwrap_or_default())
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
    if let Err(e) = sent {
        overdesk_proto::log::warn(format_args!("single instance: could not reach the running copy: {e}"));
    }
}

/// Binds the endpoint. Only the lock holder calls this, so a socket file left by a crash is stale.
#[cfg(unix)]
fn listen(dir: &std::path::Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::MetadataExt;
    let path = endpoint(dir);
    // Only the /tmp fallback sits in a folder of its own; there it must be ours before anything is bound.
    if let Some(parent) = path.parent().filter(|p| *p != dir && p.starts_with("/tmp")) {
        private_folder(parent, std::fs::metadata(dir)?.uid())?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path)?;
    let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    Ok(listener)
}

/// Yields once for every second launch, which asks this copy to show its window. Ends if the
/// endpoint cannot be made (the second launch then just exits, as before).
pub(super) fn second_launches() -> impl iced::futures::Stream<Item = ()> {
    iced::stream::channel(4, async |mut out: iced::futures::channel::mpsc::Sender<()>| {
        let dir = store_dir();
        #[cfg(unix)]
        let listener = match listen(&dir) {
            Ok(l) => l,
            Err(e) => return overdesk_proto::log::warn(format_args!("single instance: no listener: {e}")),
        };
        #[cfg(windows)]
        let mut server = {
            use tokio::net::windows::named_pipe::ServerOptions;
            // The first instance only: a pipe someone else made under this name is not ours to use.
            match ServerOptions::new().first_pipe_instance(true).create(endpoint(&dir)) {
                Ok(s) => s,
                Err(e) => return overdesk_proto::log::warn(format_args!("single instance: no listener: {e}")),
            }
        };
        loop {
            #[cfg(unix)]
            let ok = listener.accept().await.map(drop);
            #[cfg(windows)]
            let ok = server.connect().await.and_then(|()| {
                tokio::net::windows::named_pipe::ServerOptions::new()
                    .create(endpoint(&dir))
                    .map(|next| drop(std::mem::replace(&mut server, next)))
            });
            // `server` is still the connected instance if the next one could not be made: it would
            // answer "connected" at once, every time. Rebuild it before the loop goes on.
            #[cfg(windows)]
            if ok.is_err() {
                match tokio::net::windows::named_pipe::ServerOptions::new().create(endpoint(&dir)) {
                    Ok(fresh) => server = fresh,
                    Err(e) => {
                        overdesk_proto::log::warn(format_args!("single instance: pipe lost: {e}"));
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                }
            }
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
        }
    })
}

/// Opens (creating, private to the user) the lock file in `dir`, which is created the same way:
/// a Pro start claims the instance before anything else, so this may be the store folder's first
/// creation.
fn open_lock(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    if let Err(e) = overdesk_proto::log::private_dirs(dir) {
        overdesk_proto::log::warn(format_args!("single instance: no folder: {e}"));
    }
    let mut open = std::fs::OpenOptions::new();
    open.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(dir.join("overdesk.lock"))
}

/// [`single_instance`] with the folder given.
fn lock_in(dir: &std::path::Path) -> bool {
    static LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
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
                let _ = LOCK.set(file); // kept open for the life of the process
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

/// Starts a fresh process, since permissions take effect for a new process only. Inside a
/// macOS `.app` bundle it goes through `open -n`, so LaunchServices attributes the
/// permissions to the bundle rather than to the terminal or parent that started it. An
/// AppImage runs from a temporary mount, so it restarts the file `$APPIMAGE` names instead
/// (which may just have been replaced). On success the caller ends this process with
/// [`exit_after_relaunch`]; on failure this one must stay.
pub(super) fn relaunch() -> std::io::Result<()> {
    let exe = std::env::var_os("APPIMAGE")
        .filter(|_| cfg!(target_os = "linux"))
        .map(std::path::PathBuf::from)
        .map_or_else(std::env::current_exe, Ok)?;
    let background = crate::background(); // a login-started copy stays in the tray
    let path = exe.to_string_lossy();
    let bundle = if cfg!(target_os = "macos") {
        path.split_once(".app/Contents/MacOS/")
            .map(|(prefix, _)| format!("{prefix}.app"))
    } else {
        None
    };
    match bundle {
        Some(bundle) => {
            let mut open = std::process::Command::new("open");
            open.arg("-n").arg(bundle);
            if background {
                open.args(["--args", crate::BACKGROUND_ARG]);
            }
            open.spawn()
        }
        None => {
            let mut cmd = std::process::Command::new(exe);
            if background {
                cmd.arg(crate::BACKGROUND_ARG);
            }
            cmd.spawn()
        }
    }
    .map(drop)
}

/// Ends this process once [`relaunch`] started the new one.
pub(super) fn exit_after_relaunch() -> ! {
    overdesk_proto::log::flush(); // a pending "repeated N times" is not lost at exit
    std::process::exit(0);
}

/// Parses an IPv4 `ip:port`, or a bare IPv4 address on the default port.
pub(super) fn parse_address(s: &str) -> Option<SocketAddrV4> {
    let s = s.trim();
    s.parse::<SocketAddrV4>()
        .ok()
        .or_else(|| s.parse::<Ipv4Addr>().ok().map(|ip| SocketAddrV4::new(ip, PORT)))
}

/// This computer's address on the local network, as the route to a public address would use
/// it. A UDP `connect` sends nothing; it only makes the OS pick the interface.
pub(super) fn lan_ip() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?; // TEST-NET-1: never routed, so nothing leaves
    match socket.local_addr().ok()? {
        std::net::SocketAddr::V4(a) => Some(*a.ip()).filter(|ip| !ip.is_unspecified()),
        std::net::SocketAddr::V6(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_long_store_path_still_gets_a_socket_path_that_fits() {
        let short = std::path::Path::new("/tmp/store");
        assert_eq!(endpoint(short), short.join("overdesk.sock"));
        let long = std::path::PathBuf::from(format!("/tmp/{}", "d".repeat(120)));
        let path = endpoint(&long);
        assert!(path.as_os_str().len() < 104, "{path:?}");
        assert!(path.file_name().unwrap().to_str().unwrap().starts_with("overdesk"));
        assert!(
            path.starts_with("/tmp") || std::env::var_os("XDG_RUNTIME_DIR").is_some(),
            "{path:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_tmp_folder_is_made_private_and_a_foreign_or_loose_one_is_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = crate::scratch("priv");
        let uid = std::fs::metadata(&base).unwrap().uid();
        let dir = base.join("overdesk-x");
        private_folder(&dir, uid).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        private_folder(&dir, uid).expect("an existing private folder is fine");
        assert!(private_folder(&dir, uid + 1).is_err(), "someone else's folder");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_folder(&dir, uid).is_err(), "a folder others can enter");
        let link = base.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(private_folder(&link, uid).is_err(), "a link");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_address_may_leave_out_the_port() {
        assert_eq!(
            parse_address(" 10.0.0.2:7 "),
            Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 7))
        );
        assert_eq!(
            parse_address("10.0.0.2"),
            Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), PORT))
        );
        assert_eq!(parse_address("my-mac.local"), None);
        assert_eq!(parse_address("[2001:db8::5]"), None, "IPv4 only");
        assert_eq!(parse_address("[2001:db8::5]:24801"), None);
        assert_eq!(parse_address("2001:db8::5"), None);
        assert_eq!(parse_address(""), None);
    }

    #[test]
    fn each_start_failure_has_its_own_sentence_without_the_raw_error() {
        let detail = "raw-os-detail";
        let errors = [
            StartError::Bind(detail.into()),
            StartError::Store(detail.into()),
            StartError::Layout(detail.into()),
            StartError::Input(native::StartError::PermissionDenied),
            StartError::Input(native::StartError::Capture(detail.into())),
        ];
        let texts: Vec<_> = errors.iter().map(start_error_text).collect();
        for (i, text) in texts.iter().enumerate() {
            assert!(!text.contains(detail), "{text}");
            assert!(!texts[..i].contains(text), "two failures read the same: {text}");
        }
        assert!(
            texts[0].contains(&PORT.to_string()),
            "the port in use is named: {}",
            texts[0]
        );
    }

    #[test]
    fn a_device_name_is_cleaned_and_never_empty() {
        assert_eq!(clean_name("Ada\u{202e}'s\nMac\u{0}"), "Ada'sMac");
        assert_eq!(clean_name(&"x".repeat(500)).chars().count(), 64);
        assert_eq!(mid(&clean_name("")), "this computer", "lower-case inside a sentence");
        assert_eq!(mid("Office PC"), "Office PC");
        assert_eq!(clean_name(""), "This computer");
        assert_eq!(clean_name("\u{202e}\n \u{200b}"), "This computer");
    }

    #[test]
    fn a_second_copy_does_not_get_the_lock() {
        let dir = crate::scratch("lock");
        assert!(lock_in(&dir));
        assert!(!lock_in(&dir), "a second try in the same process is refused too");
        let other = std::fs::File::open(dir.join("overdesk.lock")).unwrap();
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_first_run_creates_the_folder_and_lock_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::scratch("lock-mode").join("new");
        open_lock(&dir).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("overdesk.lock"))), (0o700, 0o600));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_second_launch_reaches_the_running_copy() {
        let dir = crate::scratch("wake");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = listen(&dir).unwrap();
            notify_running(&dir);
            tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                .await
                .expect("the listener saw the second launch")
                .unwrap();
        });
        // A stale socket file from a crash does not stop the next holder.
        rt.block_on(async { listen(&dir).unwrap() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_https_addresses_are_opened() {
        for target in [
            "file:///etc/passwd",
            "calc.exe",
            "http://overdesk.org",
            "/bin/sh",
            "-a Calculator",
            "",
        ] {
            let e = open(target).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{target}");
        }
    }

    #[test]
    fn explorer_gets_the_path_quoted_on_its_own_with_backslashes() {
        let arg = |p: &str| select_arg(std::path::Path::new(p));
        assert_eq!(
            arg(r"C:\Users\Ada B\Downloads\d.txt"),
            r#"/select,"C:\Users\Ada B\Downloads\d.txt""#
        );
        assert_eq!(arg(r"D:\A, B\x,y.txt"), r#"/select,"D:\A, B\x,y.txt""#);
        assert_eq!(arg("C:/Users/Ada/d.txt"), r#"/select,"C:\Users\Ada\d.txt""#);
    }
}
