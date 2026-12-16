// SPDX-License-Identifier: AGPL-3.0-only
//! The menu-bar (macOS), system-tray (Windows) and notification-area (Linux) icon: a status line, a way back to the
//! window, Connect for each paired device nearby, Disconnect and Quit. It is a native menu, so screen readers
//! read it and the keyboard drives it. Closing the window only hides it, so this icon is how the app is reopened and ended.
//!
//! On Linux the icon is a StatusNotifierItem served over D-Bus from tray-icon's own worker
//! thread (its `ksni` backend), so no GTK main loop is needed next to iced. A desktop with
//! no StatusNotifier host (stock GNOME without the AppIndicator extension) shows no icon;
//! the window then still works, but closing it hides it with no way back, so see
//! `HostMsg::CloseRequested`, which quits when creating the tray failed.

use overdeskd::Mode;
use overdeskd::controller::{AppState, Phase, ends_attempt};
use tray_icon::Icon;

mod os;
pub use os::{actions, open, probe};

/// What makes the tray icon ([`open`]): whether the desktop has a tray, the state to show, whether
/// "Open at login" is on and the extension's items.
pub type Opener = fn(bool, Option<&AppState>, bool, &[crate::ext::MenuItemSpec]) -> Result<Box<dyn TrayMenu>, String>;

/// What the app asks of the tray icon: the real one draws a native menu, a test's stand-in records the calls.
pub trait TrayMenu {
    /// Reflects the controller's state in the status line, tooltip and menu items.
    fn sync(&self, state: &AppState);
    /// Ticks or clears "Open at login" to match the real setting.
    fn set_login(&self, on: bool);
}

/// The monochrome template glyph, 36x36 for Retina menu bars, rendered from
/// `assets/brand/tray-template.svg`. macOS tints it for light and dark menu bars.
#[cfg(target_os = "macos")]
const ICON: &[u8] = include_bytes!("../../../assets/brand/tray-template-36.png");
/// The full-colour app icon at 32x32, rendered from `assets/brand/app-icon-square-1024.png`.
#[cfg(not(target_os = "macos"))]
const ICON: &[u8] = include_bytes!("../../../assets/brand/tray-win-32.png");

/// Prefixes an extension item's id, so it can never equal a built-in id.
const EXT: &str = "ext:";
/// Menu item id of "Show Overdesk".
const SHOW: &str = "show";
/// Menu item id of "Pair a device…": the window opens on its Pair a device screen when nothing else is going on.
const PAIR: &str = "pair";
/// Prefix of the id of a "Connect to {name}" item; the rest is the paired device's id in hex.
const CONNECT: &str = "connect:";
/// Where the Connect items go in the menu: after the status line, its separator and "Pair a device…".
const CONNECT_AT: usize = 3;
/// The most Connect items shown; a longer list is for the window.
const CONNECT_MAX: usize = 8;
/// Prefix of the id of "Codes match", the pairing prompt's yes; the rest is the code it answers, so a pick
/// handled after a newer pairing reached the menu cannot confirm that one.
const CODES_MATCH: &str = "codes-match:";
/// Prefix of the id of "Cancel pairing", the pairing prompt's no; the rest is the code it answers.
const CODES_CANCEL: &str = "codes-cancel:";
/// The longest error shown in the menu, in characters; the window has the rest.
const ERROR_MAX: usize = 80;
/// Menu item id of "Disconnect".
const DISCONNECT: &str = "disconnect";
/// Menu item id of "Report a bug…".
const REPORT: &str = "report";
/// Menu item id of "Save diagnostics file".
const DIAGNOSTICS: &str = "diagnostics";
/// Menu item id of "Open at login".
const LOGIN: &str = "login";
/// Menu item id of "Quit Overdesk".
const QUIT: &str = "quit";

/// What the user picked from the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Reopen or focus the window.
    Show,
    /// End the current session.
    Disconnect,
    /// Connect to the paired device with this id, in hex.
    Connect(String),
    /// An item the build's extension added, by its id.
    Menu(String),
    /// Save the diagnostics file and open the support page.
    Report,
    /// Save the diagnostics file and show it in the file manager.
    SaveDiagnostics,
    /// Flip "Open at login".
    ToggleLogin,
    /// Answer the pairing prompt.
    Answer {
        /// The code the menu showed when the user picked the item.
        code: u32,
        /// `true` for "Codes match", `false` for "Cancel pairing".
        matches: bool,
    },
    /// Disconnect if needed and exit.
    Quit,
}

/// What the menu shows of the controller's state.
type Shown = (String, bool, Option<u32>, Vec<(String, String)>);

/// What the menu shows of `state`: the status line, whether Disconnect is on, the pairing code that
/// waits for an answer and the Connect items (key, label).
fn shown_of(state: &AppState) -> Shown {
    // Also while an attempt is live, so a stuck Connecting can be ended.
    let busy = ends_attempt(&state.phase);
    // Paired devices heard now, while nothing else is going on.
    let devices = state
        .nearby
        .iter()
        .filter(|d| d.paired && !busy)
        .take(CONNECT_MAX)
        .map(|d| (d.id.to_hex(), format!("Connect to {}", d.name)))
        .collect();
    let pairing = match state.phase {
        Phase::Pairing { code, .. } => Some(code),
        _ => None,
    };
    (status_text(state), busy, pairing, devices)
}

/// What picking the menu item with this `id` asks of the app.
fn action_for(id: &str) -> Action {
    for (prefix, matches) in [(CODES_MATCH, true), (CODES_CANCEL, false)] {
        if let Some(Ok(code)) = id.strip_prefix(prefix).map(str::parse) {
            return Action::Answer { code, matches };
        }
    }
    match id {
        SHOW | PAIR => Action::Show,
        other if other.starts_with(CONNECT) => Action::Connect(other[CONNECT.len()..].to_owned()),
        DISCONNECT => Action::Disconnect,
        REPORT => Action::Report,
        DIAGNOSTICS => Action::SaveDiagnostics,
        LOGIN => Action::ToggleLogin,
        QUIT => Action::Quit,
        other => Action::Menu(other.strip_prefix(EXT).unwrap_or(other).to_owned()),
    }
}

/// The status line for a state: "Not connected", "Connecting…", "Pairing, code 123 456" (the code to compare), "Couldn't connect: {why}" after an error, "Lost connection
/// to {peer}", "Connected to {peer}, cursor on {this computer}" or "... cursor on {peer}", or "{peer} is using
/// {this computer}" while driven. It says where the cursor is because a screen reader user cannot see the Desk map.
fn status_text(state: &AppState) -> String {
    let Phase::Connected { peer, mode } = &state.phase else {
        return match &state.phase {
            Phase::Connecting { .. } => "Connecting…".into(),
            Phase::Pairing { code, .. } => format!("Pairing, code {}", crate::view::code_text(*code)),
            Phase::Error(why) if why.chars().count() > ERROR_MAX => {
                format!("Couldn't connect: {}…", why.chars().take(ERROR_MAX).collect::<String>())
            }
            Phase::Error(why) if !why.is_empty() => format!("Couldn't connect: {why}"),
            Phase::Error(_) => "Couldn't connect".into(),
            Phase::Lost { peer } => format!("Lost connection to {peer}"),
            _ => "Not connected".into(),
        };
    };
    let (peer, me) = (peer.name.as_str(), crate::sys::mid(&state.name));
    match mode {
        Mode::Local => format!("Connected to {peer}, cursor on {me}"),
        Mode::Driving => format!("Connected to {peer}, cursor on {peer}"),
        Mode::Driven => format!("{peer} is using {me}"),
    }
}

/// Decodes an embedded 8-bit RGBA PNG into a tray icon.
fn decode(bytes: &[u8]) -> Result<Icon, String> {
    let (rgba, width, height) = rgba(bytes)?;
    Icon::from_rgba(rgba, width, height).map_err(|e| e.to_string())
}

/// An embedded 8-bit RGBA PNG's pixels, width and height.
pub(crate) fn rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .map_err(|e| e.to_string())?;
    let mut rgba = vec![0; reader.output_buffer_size().ok_or("icon too large")?];
    let frame = reader.next_frame(&mut rgba).map_err(|e| e.to_string())?;
    rgba.truncate(frame.buffer_size());
    Ok((rgba, frame.width, frame.height))
}

#[cfg(test)]
mod tests;
