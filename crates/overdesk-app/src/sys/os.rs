// SPDX-License-Identifier: AGPL-3.0-only
//! The calls into the running system that no test may make: starting the keyboard and mouse capture,
//! asking macOS for its permission prompt, taking the real user's lock and socket, starting a new copy
//! and ending the process. Each is a thin wrapper around something that is tested on its own
//! (`controller_config`, `settings_url`, `single_instance_in`, `serve`, `relaunch_command`).

use std::sync::PoisonError;

use overdeskd::controller::{AppState, Command, StartError};
use overdeskd::native::{self, NativePlatform};
use tokio::sync::mpsc;

use super::{
    Permission, controller_config, device_name, relaunch_command, relaunch_exe, serve, single_instance_in,
    start_error_text,
};
use crate::{SPAWN, STATE};
use overdeskd::store_dir;

/// Starts the native platform and the controller, and hands back its command sender
/// and first state.
pub(crate) async fn start() -> Result<(mpsc::UnboundedSender<Command>, AppState), String> {
    let spawn = SPAWN.get().ok_or("the app was started without a controller")?;
    native::set_name_reader(device_name);
    // Both can block (the OS grants capture and injection, `scutil` answers), and neither needs
    // the other: start them together, off the async threads.
    let (platform, name, displays) = iced::futures::future::join3(
        tokio::task::spawn_blocking(NativePlatform::start),
        tokio::task::spawn_blocking(device_name),
        tokio::task::spawn_blocking(|| (native::main_display_size(), native::monitors())),
    )
    .await;
    let platform = platform
        .map_err(|e| {
            overdesk_proto::log::warn(format_args!("platform start failed: {e}"));
            "Overdesk couldn't set up keyboard and mouse sharing on this computer.".to_owned()
        })?
        .map_err(|e| start_error_text(&StartError::Input(e)))?;
    let (size, monitors) = displays.unwrap_or_default();
    overdesk_proto::log::info(format_args!("displays: {}", super::displays_text(&monitors)));
    let config = controller_config(name.ok(), size);
    let (commands, state) = spawn(config, platform).await.map_err(|e| start_error_text(&e))?;
    let now = state.borrow().clone();
    // The subscription takes the state from here, once per start.
    *STATE.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
    Ok((commands, now))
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
/// AppImage runs from a temporary mount, so it restarts the file `$APPIMAGE` names instead
/// (which may just have been replaced). On success the caller ends this process with
/// [`exit_after_relaunch`]; on failure this one must stay.
pub(crate) fn relaunch() -> std::io::Result<()> {
    let exe = relaunch_exe(std::env::var_os("APPIMAGE"))?;
    // A login-started copy stays in the tray.
    relaunch_command(&exe, crate::background(), cfg!(target_os = "macos"))
        .spawn()
        .map(drop)
}
