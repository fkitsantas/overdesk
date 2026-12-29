// SPDX-License-Identifier: AGPL-3.0-only
//! "Open at login", per user and never admin: a LaunchAgent in `~/Library/LaunchAgents`
//! on macOS and an XDG autostart `.desktop` file in `~/.config/autostart` on Linux, FreeBSD and OpenBSD,
//! both written here; the `HKCU\...\Run` key on Windows, through the `auto-launch` crate.
//! The login item passes `--background`, so the app starts hidden in the tray instead of opening its window
//! at every login.
//!
//! macOS uses a LaunchAgent on purpose: it is only a plist the user owns and works for an
//! ad-hoc-signed app. A System Events login item would trigger an Automation permission
//! prompt, and SMAppService needs a signed, notarised bundle.

use std::path::Path;

mod os;
pub use os::{change, set};

#[cfg(windows)]
use auto_launch::{AutoLaunch, AutoLaunchBuilder, WindowsEnableMode};

/// The login item's name: the app's bundle identifier, which is also the LaunchAgent label.
const NAME: &str = "org.overdesk.Overdesk";
/// Marker file in the store directory: the first-run default was already applied, so a
/// user who turned the setting off is never switched back on. It holds the program's path at the last
/// start, so a login item left behind by a moved app is noticed.
const MARKER: &str = "login-default-applied";

/// Whether `exe` is an installed copy rather than a development build: inside a macOS
/// `.app` bundle, under `local_app_data\Programs` on Windows, under `/usr/bin`, `/usr/local/bin`
/// or `/opt` on Linux (a .deb), or an AppImage (`appimage`, from [`overdesk_proto::running_appimage`]).
/// Deliberately conservative: anything under a `target` directory (a `cargo run` or a
/// freshly packaged build) is not, nor is a Mac app opened from its disk image or run by Gatekeeper
/// from a temporary copy (App Translocation), whose paths are gone by the next login.
pub(super) fn is_packaged(exe: &Path, local_app_data: Option<&Path>, appimage: Option<&Path>) -> bool {
    let exe = launch_path(exe, appimage);
    let lower = exe.to_string_lossy().to_lowercase().replace('\\', "/");
    if lower.starts_with("/volumes/")
        || lower
            .split('/')
            .any(|part| part == "target" || part == "apptranslocation")
    {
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
fn autostart_file() -> Result<std::path::PathBuf, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .ok_or("no home folder")?;
    Ok(config.join("autostart").join(format!("{NAME}.desktop")))
}

/// `text` as the XML text of a plist `<string>`.
#[cfg(any(test, target_os = "macos"))]
fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The LaunchAgent's text for the program at `path`. Byte for byte what earlier versions wrote through the
/// `auto-launch` crate, so a login item they made reads as ours.
#[cfg(any(test, target_os = "macos"))]
fn launch_agent(path: &Path) -> String {
    let path = xml_text(&path.to_string_lossy());
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "  <dict>\n",
            "  <key>Label</key>\n",
            "  <string>{name}</string>\n",
            "  <key>AssociatedBundleIdentifiers</key>\n",
            "  <array></array>\n",
            "  <key>ProgramArguments</key>\n",
            "  <array><string>{path}</string><string>{arg}</string></array>\n",
            "  <key>RunAtLoad</key>\n",
            "  <true/>\n",
            "  </dict>\n",
            "</plist>"
        ),
        name = NAME,
        path = path,
        arg = crate::BACKGROUND_ARG
    )
}

/// The LaunchAgent file, `~/Library/LaunchAgents/<NAME>.plist`.
#[cfg(target_os = "macos")]
fn agent_file() -> Result<std::path::PathBuf, String> {
    let home = std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or("no home folder")?;
    Ok(home.join("Library/LaunchAgents").join(format!("{NAME}.plist")))
}

/// The Windows Run value's program: quoted, so a space in the path (a user name) cannot
/// split it into another program.
#[cfg(any(test, windows))]
fn quoted(path: &str) -> String {
    format!("\"{path}\"")
}

/// An error as the sentence the window shows.
#[cfg(windows)]
fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The login item for the running executable.
#[cfg(windows)]
fn item() -> Result<AutoLaunch, String> {
    overdesk_proto::current_exe()
        .map_err(text)
        .and_then(|exe| item_for(&exe))
}

/// The login item for the program at `exe`.
#[cfg(windows)]
fn item_for(exe: &Path) -> Result<AutoLaunch, String> {
    let appimage = overdesk_proto::running_appimage(exe);
    let path = quoted(&launch_path(exe, appimage.as_deref()).to_string_lossy());
    AutoLaunchBuilder::new()
        .set_app_name(NAME)
        .set_app_path(&path)
        .set_args(&[crate::BACKGROUND_ARG])
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .build()
        .map_err(text)
}

/// Whether the desktop starts the autostart `entry` at login: its settings may switch one off in place, with the
/// Desktop Entry spec's `Hidden=true` or a desktop's own `X-GNOME-Autostart-enabled=false` (MATE has one too).
#[cfg(any(test, free_unix))]
fn starts(entry: &str) -> bool {
    !entry.lines().filter_map(|l| l.split_once('=')).any(|(key, value)| {
        let (key, value) = (key.trim(), value.trim());
        key == "Hidden" && value == "true" || key.ends_with("-Autostart-enabled") && value == "false"
    })
}

/// Whether Overdesk is registered to open at login.
#[cfg(free_unix)]
pub fn is_enabled() -> bool {
    autostart_file().is_ok_and(|f| std::fs::read_to_string(f).is_ok_and(|entry| starts(&entry)))
}

/// Whether Overdesk is registered to open at login.
#[cfg(target_os = "macos")]
pub fn is_enabled() -> bool {
    agent_file().is_ok_and(|f| f.exists())
}

/// Whether Overdesk is registered to open at login.
#[cfg(windows)]
pub fn is_enabled() -> bool {
    // A login item that cannot be read is not on.
    item().ok().and_then(|i| i.is_enabled().ok()).unwrap_or(false)
}

/// Whether the LaunchAgent `plist` starts the program at `path`.
#[cfg(target_os = "macos")]
fn names(plist: &str, path: &Path) -> bool {
    plist.contains(&format!("<string>{}</string>", xml_text(&path.to_string_lossy())))
}

/// Whether the login item is on and may start another path than `program`. On Windows and the free systems writing
/// the same item again changes nothing, and [`is_enabled`] knows one switched off in the system's own settings. On a
/// Mac it does not, so a right LaunchAgent is never touched there.
fn stale(program: &Path) -> bool {
    #[cfg(target_os = "macos")]
    if let Ok(file) = agent_file()
        && let Ok(plist) = std::fs::read_to_string(file)
        && names(&plist, program)
    {
        return false;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = program;
    is_enabled()
}

/// On the first run of a packaged build, turns "Open at login" on once, so Overdesk
/// behaves like a background utility. After that it only registers again, at the new path, an app that
/// has moved and whose setting is on, so turning it off sticks. Does nothing for development builds.
pub fn apply_default(store: &Path) {
    let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    if let Ok(exe) = overdesk_proto::current_exe()
        && let appimage = overdesk_proto::running_appimage(&exe)
        && is_packaged(&exe, local.as_deref(), appimage.as_deref())
    {
        apply_default_with(store, launch_path(&exe, appimage.as_deref()), &stale, &mut set);
    }
}

/// [`apply_default`] for a packaged build started from `program`, asking `stale` about the login item and
/// registering through `set`.
fn apply_default_with(
    store: &Path,
    program: &Path,
    stale: &dyn Fn(&Path) -> bool,
    set: &mut dyn FnMut(bool) -> Result<(), String>,
) {
    let marker = store.join(MARKER);
    let path = program.as_os_str().as_encoded_bytes();
    let first = !marker.exists();
    if !first && std::fs::read(&marker).is_ok_and(|at| at == path) {
        return;
    }
    // Only remember the path once it took; a failure is retried on the next start.
    if (first || stale(program))
        && let Err(e) = set(true)
    {
        overdesk_proto::log::warn(format_args!("could not turn on open at login: {e}"));
        return;
    }
    if std::fs::create_dir_all(store)
        .and_then(|()| std::fs::write(marker, path))
        .is_err()
    {
        overdesk_proto::log::warn("could not record the login default");
    }
}

#[cfg(test)]
mod tests;
