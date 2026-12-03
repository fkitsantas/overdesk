// SPDX-License-Identifier: AGPL-3.0-only
//! "Open at login", per user and never admin: a LaunchAgent in `~/Library/LaunchAgents`
//! on macOS, the `HKCU\...\Run` key on Windows (both through the `auto-launch` crate), an
//! XDG autostart `.desktop` file in `~/.config/autostart` on Linux, FreeBSD and OpenBSD,
//! written here because the crate leaves the `Exec` path unquoted. The login item passes `--background`, so the app
//! starts hidden in the tray instead of opening its window at every login.
//!
//! macOS uses the LaunchAgent mode on purpose: it only writes a plist the user owns and
//! works for an ad-hoc-signed app. The AppleScript mode would trigger an Automation
//! permission prompt for System Events, and SMAppService needs a signed, notarised bundle.

use std::path::{Path, PathBuf};

mod os;
pub use os::{change, set};

#[cfg(not(free_unix))]
use auto_launch::{AutoLaunch, AutoLaunchBuilder, MacOSLaunchMode, WindowsEnableMode};

/// The login item's name: the app's bundle identifier, which is also the LaunchAgent label.
const NAME: &str = "org.overdesk.Overdesk";
/// Marker file in the store directory: the first-run default was already applied, so a
/// user who turned the setting off is never switched back on.
const MARKER: &str = "login-default-applied";

/// Whether `exe` is an installed copy rather than a development build: inside a macOS
/// `.app` bundle, under `local_app_data\Programs` on Windows, under `/usr/bin`, `/usr/local/bin`
/// or `/opt` on Linux (a .deb), or an AppImage (`appimage` is the `APPIMAGE` path).
/// Deliberately conservative: anything under a `target` directory (a `cargo run` or a
/// freshly packaged build) is not.
pub(super) fn is_packaged(exe: &Path, local_app_data: Option<&Path>, appimage: Option<&Path>) -> bool {
    let exe = launch_path(exe, appimage);
    let lower = exe.to_string_lossy().to_lowercase().replace('\\', "/");
    if lower.split('/').any(|part| part == "target") {
        return false;
    }
    let installed_windows = local_app_data.is_some_and(|dir| {
        let programs = format!("{}/programs/", dir.to_string_lossy().to_lowercase().replace('\\', "/"));
        lower.starts_with(&programs)
    });
    // has_root, not is_absolute: the same `/...` AppImage path counts on every OS (Windows calls it relative without a drive).
    let installed_linux = appimage.is_some_and(Path::has_root)
        || ["/usr/bin/", "/usr/local/bin/", "/opt/"]
            .iter()
            .any(|d| lower.starts_with(d));
    lower.contains(".app/contents/macos/") || installed_windows || installed_linux
}

/// What to register for login: the AppImage file itself when running from one (the
/// executable is then inside a temporary mount that vanishes on exit), else `exe`.
fn launch_path<'a>(exe: &'a Path, appimage: Option<&'a Path>) -> &'a Path {
    appimage.filter(|a| a.has_root()).unwrap_or(exe)
}

/// The XDG autostart file's text, or why the path cannot be written into one. `Exec` quotes the
/// path: `%` is doubled, and `"`, `` ` ``, `$` and `\` get the Desktop Entry spec's backslash, itself
/// doubled by the string-escape layer applied first (so a literal `\` takes four). A line break
/// would start another key, so a path with one is refused.
#[cfg(any(test, free_unix))]
fn desktop_entry(path: &Path) -> Result<String, String> {
    let path = path.to_string_lossy();
    if path.contains(['\n', '\r']) {
        return Err("the program's path has a line break".into());
    }
    let mut exec = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '\\' => exec.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                exec.push_str(r"\\");
                exec.push(c);
            }
            '%' => exec.push_str("%%"),
            _ => exec.push(c),
        }
    }
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Overdesk\nExec=\"{exec}\" {}\nTerminal=false\n",
        crate::BACKGROUND_ARG
    ))
}

/// The XDG autostart file, `$XDG_CONFIG_HOME/autostart/<NAME>.desktop` (else under `~/.config`).
#[cfg(free_unix)]
fn autostart_file() -> Result<PathBuf, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or("no home folder")?;
    Ok(config.join("autostart").join(format!("{NAME}.desktop")))
}

/// The Windows Run value's program: quoted, so a space in the path (a user name) cannot
/// split it into another program.
#[cfg(any(test, windows))]
fn quoted(path: &str) -> String {
    format!("\"{path}\"")
}

/// The path as XML text for the LaunchAgent plist, which the crate writes verbatim.
#[cfg(any(test, target_os = "macos"))]
fn xml_escaped(path: &str) -> String {
    path.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// An error as the sentence the window shows.
#[cfg(not(free_unix))]
fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The login item for the running executable.
#[cfg(not(free_unix))]
fn item() -> Result<AutoLaunch, String> {
    overdesk_proto::current_exe()
        .map_err(text)
        .and_then(|exe| item_for(&exe))
}

/// The login item for the program at `exe`.
#[cfg(not(free_unix))]
fn item_for(exe: &Path) -> Result<AutoLaunch, String> {
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let path = launch_path(exe, appimage.as_deref()).to_string_lossy();
    #[cfg(windows)]
    let path = quoted(&path);
    #[cfg(target_os = "macos")]
    let path = xml_escaped(&path);
    AutoLaunchBuilder::new()
        .set_app_name(NAME)
        .set_app_path(&path)
        .set_args(&[crate::BACKGROUND_ARG])
        .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .build()
        .map_err(text)
}

/// Whether Overdesk is registered to open at login.
#[cfg(free_unix)]
pub fn is_enabled() -> bool {
    autostart_file().is_ok_and(|f| f.exists())
}

/// Whether Overdesk is registered to open at login.
#[cfg(not(free_unix))]
pub fn is_enabled() -> bool {
    // A login item that cannot be read is not on.
    item().ok().and_then(|i| i.is_enabled().ok()).unwrap_or(false)
}

/// On the first run of a packaged build, turns "Open at login" on once, so Overdesk
/// behaves like a background utility. Does nothing for development builds, and never
/// again after the first run, so turning it off sticks.
pub fn apply_default(store: &Path) {
    let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let packaged =
        overdesk_proto::current_exe().is_ok_and(|exe| is_packaged(&exe, local.as_deref(), appimage.as_deref()));
    apply_default_with(store, packaged, &mut set);
}

/// [`apply_default`] for a run known to be `packaged` or not, registering through `set`.
fn apply_default_with(store: &Path, packaged: bool, set: &mut dyn FnMut(bool) -> Result<(), String>) {
    let marker = store.join(MARKER);
    if !packaged || marker.exists() {
        return;
    }
    // Only remember the default once it took; a failure is retried on the next start.
    if let Err(e) = set(true) {
        overdesk_proto::log::warn(format_args!("could not turn on open at login: {e}"));
        return;
    }
    if std::fs::create_dir_all(store)
        .and_then(|()| std::fs::write(marker, b""))
        .is_err()
    {
        overdesk_proto::log::warn("could not record the login default");
    }
}

#[cfg(test)]
mod tests;
