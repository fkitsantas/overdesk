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
    /// The menu, shared with the icon, to add and take away the Connect items and the answers.
    menu: Menu,
    /// The Connect items now in the menu.
    connects: RefCell<Vec<MenuItem>>,
    /// The disabled first line describing the connection.
    status: MenuItem,
    /// "Disconnect", enabled while connected or an attempt is live.
    disconnect: MenuItem,
    /// "Codes match" and "Cancel pairing", enabled while a pairing code waits for an answer.
    answers: RefCell<Vec<MenuItem>>,
    /// The checkable "Open at login".
    login: CheckMenuItem,
    /// What the menu last showed, so an unchanged state touches nothing; `None` before that, or when an item could not be added.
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
        let answers = answer_items(None);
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
        // Nothing reads pointer events over the icon, and without a handler each one waits in an unbounded queue for good.
        tray_icon::TrayIconEvent::set_event_handler(Some(|_| {}));
        let tray = Self {
            icon,
            menu,
            connects: RefCell::new(Vec::new()),
            status,
            disconnect,
            answers: RefCell::new(answers.into()),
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

    fn sync(&self, state: &AppState) {
        let now = shown_of(state);
        let mut shown = self.shown.borrow_mut();
        if shown.as_ref() == Some(&now) {
            return; // every menu call is an OS call: only make them when something changed
        }
        let mut failed = false;
        if shown.as_ref().is_none_or(|s| s.3 != now.3) {
            let mut items = self.connects.borrow_mut();
            // An item whose removal failed stays tracked, so the next sync tries again.
            items.retain(|old| self.menu.remove(old).is_err());
            failed |= !items.is_empty();
            for (key, label) in &now.3 {
                let item = MenuItem::with_id(format!("{CONNECT}{key}"), escape(label), true, None);
                if self.menu.insert(&item, CONNECT_AT + items.len()).is_ok() {
                    items.push(item);
                } else {
                    failed = true;
                }
            }
        }
        if shown.as_ref().is_none_or(|s| s.2 != now.2) {
            let mut items = self.answers.borrow_mut();
            items.retain(|old| self.menu.remove(old).is_err());
            failed |= !items.is_empty();
            // After the Connect items and "Show Overdesk".
            let first = CONNECT_AT + self.connects.borrow().len() + 1 + items.len();
            for (at, item) in answer_items(now.2).into_iter().enumerate() {
                if self.menu.insert(&item, first + at).is_ok() {
                    items.push(item);
                } else {
                    failed = true;
                }
            }
        }
        self.status.set_text(escape(&now.0));
        self.disconnect.set_enabled(now.1);
        let _ = self.icon.set_tooltip(Some(format!("Overdesk: {}", now.0)));
        // With an item missing nothing counts as shown, so the next sync tries again instead of trusting the menu.
        *shown = (!failed).then_some(now);
    }
}

/// "Codes match" and "Cancel pairing" for `code`; disabled while there is none. An item's id never changes,
/// so each code gets its own two.
fn answer_items(code: Option<u32>) -> [MenuItem; 2] {
    let id = code.map(|c| c.to_string()).unwrap_or_default();
    [(CODES_MATCH, "Codes match"), (CODES_CANCEL, "Cancel pairing")]
        .map(|(prefix, label)| MenuItem::with_id(format!("{prefix}{id}"), label, code.is_some(), None))
}

/// `text` for a menu label: muda reads `&` as a mnemonic marker (and drops it), so a device named
/// "Tom & Anna" would show as "Tom  Anna"; `&&` shows one `&`. Linux's `_` is escaped by muda itself.
fn escape(text: &str) -> String {
    text.replace('&', "&&")
}

/// Whether the desktop has a tray to show the icon in, asked off the UI thread because the
/// Linux/BSD answer waits on the session bus. Other systems always have one.
pub async fn probe() -> bool {
    // A stuck session bus must not hold up the window: no answer soon counts as no host, and drops the query.
    #[cfg(free_unix)]
    return tokio::time::timeout(std::time::Duration::from_secs(2), host_present())
        .await
        .is_ok_and(|present| present.unwrap_or(false));
    #[cfg(not(free_unix))]
    true
}

/// Whether a StatusNotifier host (the desktop's tray) is running. tray-icon's Linux backend
/// assumes one and would otherwise draw nothing while the window hid itself on close.
/// No session bus is an error, which counts as no host.
#[cfg(free_unix)]
async fn host_present() -> zbus::Result<bool> {
    let bus = zbus::Connection::session().await?;
    bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &("org.kde.StatusNotifierWatcher",),
    )
    .await?
    .body()
    .deserialize::<bool>()
}

/// Streams the user's tray menu picks.
///
/// The menu library calls a handler on every pick; the handler hands it to this stream
/// through a channel. A pick reaches the UI the moment it happens, with no idle polling,
/// no timer, and no thread parked waiting (a parked thread would hold up the runtime's shutdown).
pub fn actions() -> impl iced::futures::Stream<Item = Action> {
    iced::stream::channel(8, async |mut out: iced::futures::channel::mpsc::Sender<Action>| {
        let (picks, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
            let _ = picks.send(event); // only fails once this stream is gone
        })));
        while let Some(event) = inbox.recv().await {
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
