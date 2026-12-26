// SPDX-License-Identifier: AGPL-3.0-only
//! The command that starts the app again, shared by the app itself and by an updater.

use std::path::Path;
use std::process::Command;

/// The argument that starts the app hidden in the tray; the login item passes it.
pub const BACKGROUND_ARG: &str = "--background";

/// macOS's `open`, by its full path, so that nothing earlier in `PATH` runs in its place.
const OPEN: &str = "/usr/bin/open";

/// The command that starts `exe` again, hidden in the tray when `background`. On a Mac (`mac`), inside a
/// `.app` bundle it is `open -n` on the bundle.
pub fn command(exe: &Path, background: bool, mac: bool) -> Command {
    let path = exe.to_string_lossy();
    let bundle = path
        .split_once(".app/Contents/MacOS/")
        .filter(|_| mac)
        .map(|(prefix, _)| format!("{prefix}.app"));
    let mut cmd = match bundle {
        Some(bundle) => {
            let mut open = Command::new(OPEN);
            open.arg("-n").arg(bundle);
            if background {
                open.arg("--args");
            }
            open
        }
        None => Command::new(exe),
    };
    if background {
        cmd.arg(BACKGROUND_ARG);
    }
    cmd
}

/// Starts `cmd`, a [`command`]. `open` only asks LaunchServices for the launch, so it is waited for and
/// its failure returned; the app itself is left running.
///
/// # Errors
///
/// The program could not be started, or `open` refused the launch.
pub fn run(mut cmd: Command) -> std::io::Result<()> {
    if cmd.get_program() != OPEN {
        return cmd.spawn().map(drop);
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("open: {status}")))
    }
}

#[cfg(test)]
mod tests;
