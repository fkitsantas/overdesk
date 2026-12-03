// SPDX-License-Identifier: AGPL-3.0-only
//! Characters from the X server's keyboard mapping, in pure Rust (no libxkbcommon): the
//! core `GetKeyboardMapping` for the key, the active XKB group, and [`keysym`](super::keysym) to choose
//! the level. The mapping is fetched once and refreshed on `MappingNotify`; the active group
//! follows XKB state-notify events, so a layout switched at run time is followed with no
//! round trip per key. A failed connection is not retried for a few seconds.
//!
//! Wayland offers no keymap through the portals, so there this always answers "no
//! character" and the receiver falls back to its own key map for the key.

use std::time::{Duration, Instant};

use super::ffi::session_is_x11;
use super::keymap::x11_code_to_keycode as code_to_keycode;
use super::keysym::{KeyMap, Sym, classify, mods_from_xkb, pick};
use crate::text::{Layout, Mods, OsMods, Raw, compose_pending, press_dead};

mod live;

use live::Live;

/// How long to leave the X server alone after a failed connection before trying again, so a
/// missing or restarting server costs one attempt per interval, not one per key.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The XKB `Mod2` mask bit, where Num Lock lives on every common layout.
const MOD2: u16 = 0x10;

/// The active XKB group and whether Num Lock (Mod2) is locked on, from a state report.
fn group_and_num_lock(group: u8, locked_mods: u16) -> (usize, bool) {
    (usize::from(group), locked_mods & MOD2 != 0)
}

/// The modifiers the server holds: base and latched ones count as held, locked ones as toggles.
fn held_mods(base: u16, latched: u16, locked: u16) -> OsMods {
    mods_from_xkb(base | latched, locked)
}

/// Whether a failed connect at `retry_at` still forbids a new attempt at `now`.
fn backing_off(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_some_and(|t| now < t)
}

/// What the keysym `sym` types, remembering a dead key's accent in `pending` for the next one.
fn key_for(pending: &mut Option<char>, sym: u32) -> Raw {
    match classify(sym) {
        Sym::None => Raw::None,
        Sym::Dead(accent) => press_dead(pending, accent),
        Sym::Char(c) => Raw::Text(compose_pending(pending, c.to_string())),
    }
}

/// Whether any key of `map` has a level-3 keysym in `group`, the level AltGr selects. Only the
/// first group has levels past two in the core mapping (see `keysym::pick`), so any other group
/// reports none.
fn has_level_three(map: &KeyMap, group: usize) -> bool {
    group == 0
        && map
            .syms
            .chunks(map.per.max(1))
            .any(|k| k.get(4).is_some_and(|&s| s != 0))
}

/// The X11 layout lookup.
#[derive(Default)]
pub struct X11Layout {
    /// The connection to the X server, made at the first lookup and dropped on any request
    /// error, so a restarted server is picked up by the next key.
    live: Option<Live>,
    /// After a failed connect, no new attempt before this moment.
    retry_at: Option<Instant>,
    /// Spacing accent of the dead key pressed last, waiting for the next character.
    pending: Option<char>,
}

impl X11Layout {
    /// Runs `f` on the connection, making it first if due; `None` on Wayland, while backing
    /// off after a failed connect, or when `f` fails (which also drops the connection).
    fn with_live<T>(&mut self, f: impl FnOnce(&mut Live) -> Result<T, ()>) -> Option<T> {
        if self.live.is_none() {
            if !session_is_x11() || backing_off(self.retry_at, Instant::now()) {
                return None;
            }
            self.live = Live::connect();
            self.retry_at = self.live.is_none().then(|| Instant::now() + RETRY_AFTER);
        }
        let out = f(self.live.as_mut()?);
        if out.is_err() {
            self.live = None;
        }
        out.ok()
    }
}

impl Layout for X11Layout {
    const OPTION_TYPES: bool = false;

    fn translate(&mut self, code: u32, mods: &Mods) -> Raw {
        let Some(keycode) = code_to_keycode(code) else {
            return Raw::None;
        };
        let picked = |syms: &[u32], group, num| pick(syms, group, mods.shifted(), mods.alt_gr(), mods.caps, num);
        let Some(Some(sym)) = self.with_live(|l| l.lookup(keycode, picked)) else {
            return Raw::None;
        };
        key_for(&mut self.pending, sym)
    }

    fn reset(&mut self) {
        self.pending = None;
    }

    /// Drains the state-notify events queued while no key was translated, so they cannot pile up.
    fn refresh(&mut self) {
        self.with_live(Live::drain);
    }

    fn os_mods(&mut self) -> Option<OsMods> {
        self.with_live(Live::os_mods)
    }

    /// Right Alt is a plain Alt (so Alt+F stays a shortcut) unless the layout has an AltGr level.
    /// Without a server the default holds: AltGr types.
    fn alt_gr_types(&mut self) -> bool {
        self.with_live(Live::has_alt_gr_level).unwrap_or(true)
    }
}

#[cfg(test)]
mod tests;
