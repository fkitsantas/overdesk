// SPDX-License-Identifier: AGPL-3.0-only
//! The icon itself: the calls into the system's menu bar, tray or notification area that need a real
//! desktop session (macOS wants the main thread for them), so no test can make them. What the menu
//! says and does is decided in the parent module, which is tested; this file only draws it.

use std::cell::RefCell;

use iced::futures::SinkExt;
use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use super::{
    Action, CODES_CANCEL, CODES_MATCH, CONNECT, CONNECT_AT, DIAGNOSTICS, DISCONNECT, EXT, ICON, LOGIN, PAIR, QUIT,
    REPORT, SHOW, Shown, TrayMenu, action_for, decode, shown_of,
};
use crate::ext::MenuItemSpec;
use overdeskd::controller::AppState;

/// The live tray icon and the menu items that change with the controller's state.
///
/// Not `Send` on macOS: create and use it on the main thread only.
struct Tray {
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

/// Creates the icon and its menu, showing `state`. Must run on the main thread once
/// the event loop is up (macOS requirement).
pub fn open(
    host: bool,
    state: Option<&AppState>,
    login: bool,
    extra: &[MenuItemSpec],
) -> Result<Box<dyn TrayMenu>, String> {
    Tray::new(host, state, login, extra).map(|t| Box::new(t) as Box<dyn TrayMenu>)
}

impl Tray {
    /// Creates the icon and its menu, showing `state`.
    fn new(host: bool, state: Option<&AppState>, login: bool, extra: &[MenuItemSpec]) -> Result<Self, String> {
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
}

impl TrayMenu for Tray {
    fn set_login(&self, on: bool) {
        self.login.set_checked(on);
    }

    fn shown_code(&self) -> Option<u32> {
        self.shown.borrow().as_ref().and_then(|s| s.2)
    }

    fn sync(&self, state: &AppState) {
        let mut now = shown_of(state);
        let mut shown = self.shown.borrow_mut();
        if shown.as_ref() == Some(&now) {
            return; // every menu call is an OS call: only make them when something changed
        }
        let mut failed = false;
        if shown.as_ref().is_none_or(|s| s.3 != now.3) {
            let mut items = self.connects.borrow_mut();
            for old in items.drain(..) {
                let _ = self.menu.remove(&old);
            }
            for (at, (key, label)) in now.3.iter().enumerate() {
                let item = MenuItem::with_id(format!("{CONNECT}{key}"), escape(label), true, None);
                if self.menu.insert(&item, CONNECT_AT + at).is_ok() {
                    items.push(item);
                } else {
                    // Remembered as not shown, so the next sync tries the list again instead of trusting it.
                    failed = true;
                }
            }
        }
        self.status.set_text(escape(&now.0));
        self.disconnect.set_enabled(now.1);
        for item in &self.answers {
            item.set_enabled(now.2.is_some());
        }
        let _ = self.icon.set_tooltip(Some(format!("Overdesk: {}", now.0)));
        if failed {
            now.3.clear();
        }
        *shown = Some(now);
    }
}

/// `text` for a menu label: muda reads `&` as a mnemonic marker (and drops it), so a device named
/// "Tom & Anna" would show as "Tom  Anna"; `&&` shows one `&`. Linux's `_` is escaped by muda itself.
fn escape(text: &str) -> String {
    text.replace('&', "&&")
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
            if out.send(action_for(event.id.as_ref())).await.is_err() {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn an_ampersand_in_a_name_is_doubled_so_the_menu_shows_it() {
        assert_eq!(escape("Tom & Anna"), "Tom && Anna");
        assert_eq!(escape("A&B"), "A&&B");
        assert_eq!(escape("Plain_name"), "Plain_name");
    }
}
