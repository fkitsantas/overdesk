// SPDX-License-Identifier: AGPL-3.0-only
//! The live connection of the X11 layout lookup: only raw X requests and events, which need a
//! running X server. What the answers mean is in the parent module.

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use super::super::keysym::{KeyMap, has_alt_gr_level};
use super::super::x11::connect;
use super::{group_and_num_lock, held_mods};
use crate::text::OsMods;

/// A live connection and what it has learned. A key press costs no round trip: the keyboard
/// mapping is fetched once and the XKB group follows state-notify events, both drained from
/// the socket without waiting.
pub(super) struct Live {
    /// The connection, with XKB state and keyboard-change events selected where XKB exists.
    conn: RustConnection,
    /// The whole keyboard mapping; `None` after the server reported a change, until refetched.
    pub(super) map: Option<KeyMap>,
    /// The active XKB group.
    pub(super) group: usize,
    /// Num Lock (Mod2) is locked on.
    pub(super) num: bool,
}

impl Live {
    /// Connects and reads the initial group; `None` if the server cannot be reached.
    pub(super) fn connect() -> Option<Self> {
        let (conn, _) = connect().ok()?;
        let (mut group, mut num) = (0, false);
        // Without XKB the first group is used and never changes.
        if xkb::use_extension(&conn, 1, 0).ok()?.reply().is_ok_and(|r| r.supported) {
            // State changes only for the group and the locks: every modifier press would queue an
            // event that nothing reads between sessions.
            let read = xkb::StatePart::GROUP_STATE | xkb::StatePart::MODIFIER_LOCK;
            let state_notify = xkb::SelectEventsAuxStateNotify {
                affect_state: read,
                state_details: read,
            };
            // Map changes must name their parts, or the server sends neither an XKB map notify nor
            // the core MappingNotify, and an xmodmap remap would leave the cached keysyms stale.
            let keys = xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS;
            conn.xkb_select_events(
                xkb::ID::USE_CORE_KBD.into(),
                xkb::EventType::from(0u16),
                xkb::EventType::NEW_KEYBOARD_NOTIFY | xkb::EventType::MAP_NOTIFY,
                keys,
                keys,
                &xkb::SelectEventsAux::new().state_notify(state_notify),
            )
            .ok()?;
            let state = conn.xkb_get_state(xkb::ID::USE_CORE_KBD.into()).ok()?.reply().ok()?;
            (group, num) = group_and_num_lock(u8::from(state.group), u16::from(state.locked_mods));
        }
        Some(Self {
            conn,
            map: None,
            group,
            num,
        })
    }

    /// Applies the events that arrived since last time; `Err` if the connection is broken.
    pub(super) fn drain(&mut self) -> Result<(), ()> {
        while let Some(event) = self.conn.poll_for_event().map_err(|_| ())? {
            match event {
                Event::XkbStateNotify(s) => {
                    (self.group, self.num) = group_and_num_lock(u8::from(s.group), u16::from(s.locked_mods));
                }
                Event::MappingNotify(_) | Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => self.map = None,
                _ => {}
            }
        }
        Ok(())
    }

    /// Applies `pick` to the keysyms of `keycode` and the active group, inside the borrow so no
    /// copy is made per key; `Err` if the connection is broken.
    pub(super) fn lookup<T>(
        &mut self,
        keycode: u8,
        pick: impl FnOnce(&[u32], usize, bool) -> T,
    ) -> Result<Option<T>, ()> {
        self.load_map()?; // first, so the group and Num Lock read below are the newest
        let (group, num) = (self.group, self.num);
        Ok(self
            .map
            .as_ref()
            .and_then(|m| m.of(keycode))
            .map(|syms| pick(syms, group, num)))
    }

    /// Whether the active group has an AltGr key (`ISO_Level3_Shift`); `Err` if the connection is broken.
    pub(super) fn has_alt_gr_level(&mut self) -> Result<bool, ()> {
        self.load_map()?;
        Ok(self.map.as_ref().is_some_and(|m| has_alt_gr_level(m, self.group)))
    }

    /// Applies queued events, then fetches the keyboard mapping if a change dropped it.
    fn load_map(&mut self) -> Result<(), ()> {
        self.drain()?;
        if self.map.is_none() {
            let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
            let r = self
                .conn
                .get_keyboard_mapping(min, max - min + 1)
                .map_err(|_| ())?
                .reply()
                .map_err(|_| ())?;
            self.map = Some(KeyMap {
                min,
                per: usize::from(r.keysyms_per_keycode),
                syms: r.keysyms,
            });
        }
        Ok(())
    }

    /// The modifier state the server holds; `Err` if the connection is broken.
    pub(super) fn os_mods(&mut self) -> Result<OsMods, ()> {
        let r = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .map_err(|_| ())?
            .reply()
            .map_err(|_| ())?;
        Ok(held_mods(
            u16::from(r.base_mods),
            u16::from(r.latched_mods),
            u16::from(r.locked_mods),
        ))
    }
}
