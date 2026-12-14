// SPDX-License-Identifier: AGPL-3.0-only
//! The calls into the running system that no test may make: starting the keyboard and mouse capture,
//! asking macOS for its permission prompt, taking the real user's lock and socket, starting a new copy
//! and ending the process. Each is a thin wrapper around something that is tested on its own
//! (`controller_config`, `settings_url`, `single_instance_in`, `serve`, `relaunch_command`).

use overdeskd::controller::{AppState, Command, StartError};
use overdeskd::native::{self, NativePlatform};
use tokio::sync::{mpsc, watch};

use super::{
    Permission, controller_config, device_name, relaunch_command, relaunch_exe, serve, single_instance_in,
    start_error_text,
};
use crate::Spawn;
use overdeskd::store_dir;

/// Starts the native platform and the controller with `spawn`, and hands back its command sender
/// and live state.
pub(crate) async fn start(
    spawn: Option<Spawn>,
) -> Result<(mpsc::UnboundedSender<Command>, watch::Receiver<AppState>), String> {
    let spawn = spawn.ok_or("the app was started without a controller")?;
    native::set_name_reader(device_name);
    // Both can block (the OS grants capture and injection, `scutil` answers), and neither needs
    // the other: start them together, off the async threads.
    // Only the probe has a deadline: a hung `scutil` must not leave the Starting page up for good, while the platform
    // start may be waiting on the user at a permission prompt.
    let (platform, quick) = iced::futures::future::join(
        tokio::task::spawn_blocking(|| NativePlatform::start(&store_dir())),
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(|| (Some(device_name()), native::main_display_size(), native::monitors())),
        ),
    )
    .await;
    let quick = quick.unwrap_or_else(|_| {
        overdesk_proto::log::warn(format_args!("display probe timed out"));
        Ok(Default::default())
    });
    let platform = platform
        .map_err(|e| {
            overdesk_proto::log::warn(format_args!("platform start failed: {e}"));
            "Overdesk couldn't set up keyboard and mouse sharing on this computer.".to_owned()
        })?
        .map_err(|e| start_error_text(&StartError::Input(e)))?;
    let (name, size, monitors) = quick.unwrap_or_else(|e| {
        overdesk_proto::log::warn(format_args!("display probe failed: {e}"));
        Default::default()
    });
    overdesk_proto::log::info(format_args!("displays: {}", super::displays_text(&monitors)));
    let config = controller_config(name, size);
    // Its own task: a panic while the controller starts then comes back as an error, not as a start that never answers.
    tokio::spawn(spawn(config, platform))
        .await
        .map_err(|e| {
            overdesk_proto::log::warn(format_args!("controller start failed: {e}"));
            "Overdesk couldn't start on this computer.".to_owned()
        })?
        .map_err(|e| start_error_text(&e))
}

/// Opens System Settings at the pane that grants `which`, on macOS.
pub(crate) fn open_settings(which: Permission) {
    #[cfg(target_os = "macos")]
    {
        native::request_permissions();
        let mut open = std::process::Command::new("open");
        open.arg(super::settings_url(which));
        if let Err(e) = super::spawn_reaped(open) {
            overdesk_proto::log::warn(format_args!("could not open System Settings: {e}"));
        }
    }
    // Other platforms have no settings pane to open.
    let _ = which;
}

/// Ends this process once [`relaunch`](super::relaunch) started the new one.
pub(crate) fn exit_after_relaunch() -> ! {
    overdesk_proto::log::flush(); // a pending "repeated N times" is not lost at exit
    std::process::exit(0);
}

/// Runs `quit` when the system ends the app itself: Cmd+Q, the Dock's Quit and a logout make AppKit tell `center` and
/// then end the process, without the window's loop ever returning. An observer, because the delegate that could be asked
/// is winit's own. `center` keeps it for as long as the process runs.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn on_system_quit(center: &objc2_foundation::NSNotificationCenter, quit: impl Fn() + Send + Sync + 'static) {
    let block = block2::RcBlock::new(move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| quit());
    // SAFETY: the name is AppKit's own constant, no object and no queue are given, so nothing can have the wrong type and
    // the block runs on the thread that posts; what it captures is `Send + Sync`, as a block that any posting thread may run must be. `center` copies the block.
    drop(unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSApplicationWillTerminateNotification),
            None,
            None,
            &block,
        )
    });
}

/// Takes the one-per-user lock in the store folder and keeps it until the process ends. `false`
/// when another copy holds it. It retries for a second, since a relaunch starts the new copy
/// while the old one is still exiting. Any other failure (the folder, the file, the lock) is logged
/// and counts as free, so `true`: this guard must not stop Overdesk from starting.
pub(crate) fn single_instance() -> bool {
    static LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
    single_instance_in(&store_dir(), &LOCK)
}

/// Yields once for every second launch, which asks this copy to show its window. Ends if the
/// endpoint cannot be made (the second launch then just exits, as before).
pub(crate) fn second_launches() -> impl iced::futures::Stream<Item = ()> {
    iced::stream::channel(4, async |out: iced::futures::channel::mpsc::Sender<()>| {
        serve(&store_dir(), out).await;
    })
}

/// Starts a fresh process, since permissions take effect for a new process only. Inside a
/// macOS `.app` bundle it goes through `open -n`, so LaunchServices attributes the
/// permissions to the bundle rather than to the terminal or parent that started it. An
/// AppImage runs from a temporary mount, so it restarts the AppImage file instead
/// (which may just have been replaced). On success the caller ends this process with
/// [`exit_after_relaunch`]; on failure this one must stay. With `background` the new copy starts in the tray.
pub(crate) fn relaunch(background: bool) -> std::io::Result<()> {
    let exe = relaunch_exe(overdesk_proto::running_appimage(&overdesk_proto::current_exe()?))?;
    relaunch_command(&exe, background, cfg!(target_os = "macos"))
        .spawn()
        .map(drop)
}

/// Tells the user why the app cannot start, then ends the process with status 1. A Windows release build has no console,
/// so a message box is the only place the words can show; elsewhere they go to stderr.
#[allow(unsafe_code)]
pub(crate) fn start_failed(message: &str) -> ! {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "Overdesk".encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated and outlive the call; no owner window is given.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }
    eprintln!("{message}");
    std::process::exit(1)
}

/// This user's SID as text (`S-1-5-21-...`), from the process token; `None` if the system will not say.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn user_sid() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process is always valid; `token` is a plain out-parameter.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut need = 0u32;
    // SAFETY: `token` is open; a null buffer of length 0 asks only for the size, and `need` is an out-parameter.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut need) };
    // u64 elements, so the buffer is aligned for TOKEN_USER (whose SID pointer is 8-aligned).
    let mut buf = vec![0u64; (need as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` holds at least `need` bytes and outlives the call; the token is closed after, once.
    let got = unsafe {
        let got = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), need, &mut need);
        CloseHandle(token);
        got
    };
    if got == 0 {
        return None;
    }
    let mut wide: *mut u16 = std::ptr::null_mut();
    // SAFETY: on success the buffer starts with a TOKEN_USER whose Sid points inside the buffer, which is alive
    // here; the converted string is allocated by the system, read up to its NUL, and freed once with LocalFree.
    unsafe {
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        if ConvertSidToStringSidW(user.User.Sid, &mut wide) == 0 {
            return None;
        }
        let len = (0..).take_while(|&i| *wide.add(i) != 0).count();
        let sid = String::from_utf16(std::slice::from_raw_parts(wide, len)).ok();
        LocalFree(wide.cast());
        sid
    }
}
