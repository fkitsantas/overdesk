// SPDX-License-Identifier: AGPL-3.0-only
//! The menu-bar (macOS), system-tray (Windows) and notification-area (Linux) icon: a status line, a way back to the
//! window, Connect for each paired device nearby, Disconnect and Quit. It is a native menu, so screen readers
//! read it and the keyboard drives it: the app's own window offers neither of them to a screen reader. Closing the window only hides it, so this icon is how
//! the app is reopened and ended.
//!
//! On Linux the icon is a StatusNotifierItem served over D-Bus from tray-icon's own worker
//! thread (its `ksni` backend), so no GTK main loop is needed next to iced. A desktop with
//! no StatusNotifier host (stock GNOME without the AppIndicator extension) shows no icon;
//! the window then still works, but closing it hides it with no way back, so see
//! `HostMsg::CloseRequested`, which quits when creating the tray failed.

use std::cell::RefCell;

use crate::ext::MenuItemSpec;
use iced::futures::SinkExt;
use overdesk_proto::PeerId;
use overdeskd::Mode;
use overdeskd::controller::{AppState, Phase, ends_attempt};
use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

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
/// Prefix of the id of a "Connect to {name}" item; the rest names the paired device (see [`peer_key`]).
const CONNECT: &str = "connect:";
/// Where the Connect items go in the menu: after the status line, its separator and "Pair a device…".
const CONNECT_AT: usize = 3;
/// The most Connect items shown; a longer list is for the window.
const CONNECT_MAX: usize = 8;
/// Menu item id of "Codes match", the pairing prompt's yes.
const CODES_MATCH: &str = "codes-match";
/// Menu item id of "Cancel pairing", the pairing prompt's no.
const CODES_CANCEL: &str = "codes-cancel";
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
    /// Connect to the paired device with this [`peer_key`].
    Connect(String),
    /// An item the build's extension added, by its id.
    Menu(String),
    /// Save the diagnostics file and open the support page.
    Report,
    /// Save the diagnostics file and show it in the file manager.
    SaveDiagnostics,
    /// Flip "Open at login".
    ToggleLogin,
    /// Answer the pairing prompt: `true` for "Codes match", `false` for "Cancel pairing".
    Answer(bool),
    /// Disconnect if needed and exit.
    Quit,
}

/// The live tray icon and the menu items that change with the controller's state.
///
/// Not `Send` on macOS: create and use it on the main thread only.
pub struct Tray {
    /// The icon itself; dropping it removes it from the menu bar.
    icon: TrayIcon,
    /// The menu, shared with the icon, to add and take away the Connect items.
    menu: Menu,
    /// The Connect items now in the menu.
    connects: RefCell<Vec<MenuItem>>,
    /// The disabled first line describing the connection.
    status: MenuItem,
    /// "Disconnect", enabled while connected or an attempt is live.
    disconnect: MenuItem,
    /// "Codes match" and "Cancel pairing", enabled while a pairing code waits for an answer.
    answers: [MenuItem; 2],
    /// The checkable "Open at login".
    login: CheckMenuItem,
    /// The status line, Disconnect state and Connect items (key, label) last shown, so an unchanged state touches nothing.
    shown: RefCell<Option<Shown>>,
}

/// What the menu shows of the controller's state.
type Shown = (String, bool, Option<u32>, Vec<(String, String)>);

/// A paired device's id as text, to carry in a menu item's id.
pub fn peer_key(id: &PeerId) -> String {
    id.0.iter().map(|b| format!("{b:02x}")).collect()
}

impl Tray {
    /// Creates the icon and its menu, showing `state`. Must run on the main thread once
    /// the event loop is up (macOS requirement).
    pub fn new(host: bool, state: Option<&AppState>, login: bool, extra: &[MenuItemSpec]) -> Result<Self, String> {
        if !host {
            return Err("no StatusNotifier host on the session bus".into());
        }
        let status = MenuItem::new("Not connected", false, None);
        let disconnect = MenuItem::with_id(DISCONNECT, "Disconnect", false, None);
        let answers = [
            MenuItem::with_id(CODES_MATCH, "Codes match", false, None),
            MenuItem::with_id(CODES_CANCEL, "Cancel pairing", false, None),
        ];
        let login = CheckMenuItem::with_id(LOGIN, "Open at login", true, login, None);
        let extra: Vec<MenuItem> = extra
            .iter()
            .map(|i| MenuItem::with_id(format!("{EXT}{}", i.id), &i.label, true, None))
            .collect();
        let help = [
            MenuItem::with_id(REPORT, "Report a bug…", true, None),
            MenuItem::with_id(DIAGNOSTICS, "Save diagnostics file", true, None),
        ];
        let (pair, show, quit) = (
            MenuItem::with_id(PAIR, "Pair a device…", true, None),
            MenuItem::with_id(SHOW, "Show Overdesk", true, None),
            MenuItem::with_id(QUIT, "Quit Overdesk", true, None),
        );
        let separator = PredefinedMenuItem::separator();
        let mut items: Vec<&dyn IsMenuItem> = vec![
            &status,
            &separator,
            &pair,
            &show,
            &answers[0],
            &answers[1],
            &disconnect,
            &separator,
        ];
        items.extend(extra.iter().map(|i| i as &dyn IsMenuItem));
        items.extend(help.iter().map(|i| i as &dyn IsMenuItem));
        items.extend([&login as &dyn IsMenuItem, &quit]);
        let menu = Menu::with_items(&items).map_err(|e| e.to_string())?;
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_tooltip("Overdesk");
        let icon = decode(ICON)?;
        // The template flag lets macOS tint the glyph for light and dark menu bars.
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);
        let icon = builder.build().map_err(|e| e.to_string())?;
        let tray = Self {
            icon,
            menu,
            connects: RefCell::new(Vec::new()),
            status,
            disconnect,
            answers,
            login,
            shown: RefCell::new(None),
        };
        if let Some(state) = state {
            tray.sync(state);
        }
        Ok(tray)
    }

    /// Ticks or clears "Open at login" to match the real setting.
    pub fn set_login(&self, on: bool) {
        self.login.set_checked(on);
    }

    /// The pairing code the menu shows now, if any: a "Codes match" pick answers this one, so a
    /// pick made before a newer pairing reached the menu cannot confirm it.
    pub fn shown_code(&self) -> Option<u32> {
        self.shown.borrow().as_ref().and_then(|s| s.2)
    }

    /// Reflects the controller's state in the status line, tooltip and Disconnect item.
    pub fn sync(&self, state: &AppState) {
        // Also while an attempt is live, so a stuck Connecting can be ended.
        let busy = ends_attempt(&state.phase);
        // Paired devices heard now, while nothing else is going on.
        let devices = state
            .nearby
            .iter()
            .filter(|d| d.paired && !busy)
            .take(CONNECT_MAX)
            .map(|d| (peer_key(&d.id), format!("Connect to {}", d.name)))
            .collect();
        let pairing = match state.phase {
            Phase::Pairing { code, .. } => Some(code),
            _ => None,
        };
        let now = (status_text(state), busy, pairing, devices);
        let mut shown = self.shown.borrow_mut();
        if shown.as_ref() == Some(&now) {
            return; // every menu call is an OS call: only make them when something changed
        }
        if shown.as_ref().is_none_or(|s| s.3 != now.3) {
            let mut items = self.connects.borrow_mut();
            for old in items.drain(..) {
                let _ = self.menu.remove(&old);
            }
            for (at, (key, label)) in now.3.iter().enumerate() {
                let item = MenuItem::with_id(format!("{CONNECT}{key}"), label, true, None);
                if self.menu.insert(&item, CONNECT_AT + at).is_ok() {
                    items.push(item);
                }
            }
        }
        self.status.set_text(&now.0);
        self.disconnect.set_enabled(now.1);
        for item in &self.answers {
            item.set_enabled(now.2.is_some());
        }
        let _ = self.icon.set_tooltip(Some(format!("Overdesk: {}", now.0)));
        *shown = Some(now);
    }
}

/// Whether the desktop has a tray to show the icon in, asked off the UI thread because the
/// Linux/BSD answer waits on the session bus. Other systems always have one.
pub async fn probe() -> bool {
    #[cfg(free_unix)]
    return tokio::task::spawn_blocking(host_present).await.unwrap_or(false);
    #[cfg(not(free_unix))]
    true
}

/// Whether a StatusNotifier host (the desktop's tray) is running. tray-icon's Linux backend
/// assumes one and would otherwise draw nothing while the window hid itself on close.
/// No session bus counts as no host. zbus 6 is async-only, so a throwaway runtime on its own
/// thread (never nested in one the caller may be inside) answers this one query.
#[cfg(free_unix)]
fn host_present() -> bool {
    async fn owned() -> zbus::Result<bool> {
        let bus = zbus::Connection::session().await?;
        let name = zbus::names::BusName::try_from("org.kde.StatusNotifierWatcher")?;
        zbus::fdo::DBusProxy::new(&bus)
            .await?
            .name_has_owner(name)
            .await
            .map_err(Into::into)
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .is_ok_and(|rt| rt.block_on(owned()).unwrap_or(false)),
        );
    });
    // A stuck session bus must not hold up the window: no answer soon counts as no host.
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false)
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
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .map_err(|e| e.to_string())?;
    let mut rgba = vec![0; reader.output_buffer_size().ok_or("tray icon too large")?];
    let frame = reader.next_frame(&mut rgba).map_err(|e| e.to_string())?;
    rgba.truncate(frame.buffer_size());
    Icon::from_rgba(rgba, frame.width, frame.height).map_err(|e| e.to_string())
}

/// Streams the user's tray menu picks.
///
/// `MenuEvent::receiver()` is a blocking crossbeam channel. A dedicated blocking task
/// waits on it, so a pick reaches the UI the moment it happens, with no idle polling
/// and no timer waking the app several times a second.
pub fn actions() -> impl iced::futures::Stream<Item = Action> {
    iced::stream::channel(8, async |mut out: iced::futures::channel::mpsc::Sender<Action>| {
        loop {
            let Ok(Ok(event)) = tokio::task::spawn_blocking(|| MenuEvent::receiver().recv()).await else {
                return;
            };
            let action = match event.id.as_ref() {
                SHOW | PAIR => Action::Show,
                other if other.starts_with(CONNECT) => Action::Connect(other[CONNECT.len()..].to_owned()),
                DISCONNECT => Action::Disconnect,
                CODES_MATCH => Action::Answer(true),
                CODES_CANCEL => Action::Answer(false),
                REPORT => Action::Report,
                DIAGNOSTICS => Action::SaveDiagnostics,
                LOGIN => Action::ToggleLogin,
                QUIT => Action::Quit,
                other => Action::Menu(other.strip_prefix(EXT).unwrap_or(other).to_owned()),
            };
            if out.send(action).await.is_err() {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(phase: Phase) -> AppState {
        AppState {
            phase,
            ..AppState::new("Mac".into(), overdesk_proto::Os::MacOs)
        }
    }

    #[test]
    fn the_status_line_tells_each_phase_apart() {
        let text = |p| status_text(&state(p));
        assert_eq!(text(Phase::Idle), "Not connected");
        assert_eq!(text(Phase::Error("x".into())), "Couldn't connect: x");
        assert_eq!(text(Phase::Error(String::new())), "Couldn't connect");
        let long = text(Phase::Error("e".repeat(500)));
        assert_eq!(
            long.chars().count(),
            "Couldn't connect: ".len() + ERROR_MAX + 1,
            "kept short"
        );
        assert_eq!(
            text(Phase::Connecting {
                host: "10.0.0.1".into()
            }),
            "Connecting…"
        );
        assert_eq!(
            text(Phase::Pairing {
                peer: "p".into(),
                code: 123_456
            }),
            "Pairing, code 123 456"
        );
        assert_eq!(text(Phase::Lost { peer: "PC".into() }), "Lost connection to PC");
        let peer = |mode| Phase::Connected {
            peer: overdeskd::controller::PeerView {
                id: overdesk_proto::PeerId([1; 16]),
                name: "PC".into(),
                os: overdesk_proto::Os::Windows,
                features: 0,
            },
            mode,
        };
        assert_eq!(text(peer(Mode::Driving)), "Connected to PC, cursor on PC");
        assert!(text(peer(Mode::Local)).starts_with("Connected to PC, cursor on "));
    }

    #[test]
    fn a_peer_key_is_its_id_in_hex() {
        assert_eq!(peer_key(&PeerId([0xab; 16])), "ab".repeat(16));
    }
}
