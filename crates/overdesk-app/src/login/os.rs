// SPDX-License-Identifier: AGPL-3.0-only
//! Writing the login item into the real user's login items (the LaunchAgent, the registry, the autostart
//! file): the one thing the tests must not do. What it writes is decided and tested in the parent module
//! (`item`, `desktop_entry`, `apply_default_with`).

use super::is_enabled;
#[cfg(not(free_unix))]
use super::item;
#[cfg(free_unix)]
use super::{autostart_file, desktop_entry, launch_path};
#[cfg(free_unix)]
use std::path::{Path, PathBuf};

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
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let entry = desktop_entry(launch_path(&exe, appimage.as_deref()))?;
    overdesk_net::store::write_private(&file, entry.as_bytes()).map_err(|e| e.to_string())
}

/// Registers or removes the login item.
#[cfg(not(free_unix))]
pub fn set(on: bool) -> Result<(), String> {
    let item = item()?;
    if on { item.enable() } else { item.disable() }.map_err(|e| e.to_string())
}

/// Registers or removes the login item, then reads back whether it is on.
pub fn change(on: bool) -> Result<bool, String> {
    set(on).map(|()| is_enabled())
}
