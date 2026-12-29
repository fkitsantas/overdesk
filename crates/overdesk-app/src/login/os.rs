// SPDX-License-Identifier: AGPL-3.0-only
//! Writing the login item into the real user's login items (the LaunchAgent, the registry, the autostart
//! file): the one thing the tests must not do, so the Mac test calls it only in a child process whose
//! `HOME` is a scratch folder. What it writes is decided and tested in the parent module
//! (`item`, `launch_agent`, `desktop_entry`, `apply_default_with`).

use super::is_enabled;
#[cfg(windows)]
use super::item;
#[cfg(target_os = "macos")]
use super::{agent_file, launch_agent};
#[cfg(free_unix)]
use super::{autostart_file, desktop_entry, launch_path};
#[cfg(not(windows))]
use std::path::Path;

/// Registers or removes the login item.
#[cfg(free_unix)]
pub fn set(on: bool) -> Result<(), String> {
    let file = autostart_file()?;
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let exe = overdesk_proto::current_exe().map_err(|e| e.to_string())?;
    let appimage = overdesk_proto::running_appimage(&exe);
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let entry = desktop_entry(launch_path(&exe, appimage.as_deref()))?;
    overdesk_net::store::write_private(&file, entry.as_bytes()).map_err(|e| e.to_string())
}

/// Registers or removes the login item.
#[cfg(target_os = "macos")]
pub fn set(on: bool) -> Result<(), String> {
    let file = agent_file()?;
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let exe = overdesk_proto::current_exe().map_err(|e| e.to_string())?;
    // An app moved while running would register a path with nothing at it.
    if !exe.exists() {
        return Err(format!("the app is no longer at {}", exe.display()));
    }
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    overdesk_net::store::write_private(&file, launch_agent(&exe).as_bytes()).map_err(|e| e.to_string())
}

/// Registers or removes the login item.
#[cfg(windows)]
pub fn set(on: bool) -> Result<(), String> {
    let item = item()?;
    if on { item.enable() } else { item.disable() }.map_err(|e| e.to_string())
}

/// Registers or removes the login item, then reads back whether it is on.
pub fn change(on: bool) -> Result<bool, String> {
    set(on).map(|()| is_enabled())
}
