// SPDX-License-Identifier: AGPL-3.0-only
//! The character a key press produces under the sender's own keyboard layout, for receivers
//! with no keyboard (an Android TV). The OS-specific part is a [`Layout`]; modifier tracking,
//! dead-key bookkeeping and the "is this text at all" rule live here, pure and tested.

use overdesk_proto::{PAGE_KEYBOARD, key_text_is_valid};

use crate::input::Pressed;

/// What the sender's layout makes of a key press that is not a plain `Key` for the receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChar {
    /// Type this text instead of the key (see `Control::KeyText`).
    Text(String),
    /// A dead key: nothing to type yet, and the key itself must not be sent either; the
    /// next key's text carries the composed character.
    Pending,
}

/// Modifier state read from the OS, to seed a [`Typist`] that has been tracking keys the OS
/// never saw (see [`Typist::sync`]). Which physical key (left or right) is unknown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OsMods {
    /// A Shift key is down.
    pub shift: bool,
    /// A Control key is down.
    pub ctrl: bool,
    /// Alt / Option (left) is down.
    pub alt: bool,
    /// Right Alt (AltGr, right Option) is down.
    pub alt_gr: bool,
    /// Windows / Command is down.
    pub gui: bool,
    /// Caps Lock is on.
    pub caps: bool,
}

/// Modifier groups, as bits of [`Mods::seeded`].
const G_SHIFT: u8 = 1;
/// Control group.
const G_CTRL: u8 = 2;
/// Left Alt group.
const G_ALT: u8 = 4;
/// Right Alt group.
const G_ALT_GR: u8 = 8;
/// Windows / Command group.
const G_GUI: u8 = 16;
/// Bit of [`Mods::held`] for the Caps Lock key (bits 0..=7 are usages 0xE0..=0xE7).
const CAPS_KEY: u16 = 1 << 8;

/// Which modifier keys are held, tracked from the keys themselves because a swallowed key
/// never reaches the OS's own modifier state. Held state is a set of usages, not a count:
/// a key-down for a usage already held is a repeat and changes nothing, and one key-up
/// always clears it, so a lost or repeated event cannot leave a modifier stuck.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Mods {
    /// Bit `n` (0..=7): modifier usage `0xE0 + n` is down; bit 8: the Caps Lock key is down.
    held: u16,
    /// Groups the OS reported held when tracking was seeded, for which the physical key is
    /// unknown; the first key event of the group takes over and clears it.
    seeded: u8,
    /// Caps Lock is on (toggled by each non-repeat press of the key).
    pub caps: bool,
}

impl Mods {
    /// Modifiers as the OS reports them (see [`Typist::sync`]).
    pub fn from_os(os: OsMods) -> Self {
        let bit = |on: bool, g: u8| if on { g } else { 0 };
        Self {
            held: 0,
            seeded: bit(os.shift, G_SHIFT)
                | bit(os.ctrl, G_CTRL)
                | bit(os.alt, G_ALT)
                | bit(os.alt_gr, G_ALT_GR)
                | bit(os.gui, G_GUI),
            caps: os.caps,
        }
    }

    /// The group of a modifier usage.
    fn group(usage: u32) -> Option<u8> {
        match usage {
            0xE1 | 0xE5 => Some(G_SHIFT),
            0xE0 | 0xE4 => Some(G_CTRL),
            0xE2 => Some(G_ALT),
            0xE6 => Some(G_ALT_GR),
            0xE3 | 0xE7 => Some(G_GUI),
            _ => None,
        }
    }

    /// Whether any key of `group` is held (or was reported held by the OS).
    fn any(&self, group: u8, usages: [u32; 2]) -> bool {
        self.seeded & group != 0 || usages.iter().any(|u| self.held & (1 << (u - 0xE0)) != 0)
    }

    /// Updates from `usage` (a keyboard-page HID usage); `false` if it is not a modifier.
    pub fn track(&mut self, usage: u32, pressed: bool) -> bool {
        let bit = match usage {
            0x39 => CAPS_KEY,
            0xE0..=0xE7 => 1 << (usage - 0xE0),
            _ => return false,
        };
        if usage == 0x39 && pressed && self.held & bit == 0 {
            self.caps = !self.caps; // only the first down toggles; a repeat does not
        }
        if let Some(g) = Self::group(usage) {
            self.seeded &= !g;
        }
        if pressed {
            self.held |= bit;
        } else {
            self.held &= !bit;
        }
        true
    }

    /// Whether Shift is held.
    pub fn shifted(&self) -> bool {
        self.any(G_SHIFT, [0xE1, 0xE5])
    }

    /// Whether Control is held.
    pub fn ctrl(&self) -> bool {
        self.any(G_CTRL, [0xE0, 0xE4])
    }

    /// Whether left Alt / Option is held.
    pub fn alt(&self) -> bool {
        self.any(G_ALT, [0xE2, 0xE2])
    }

    /// Whether right Alt (AltGr, right Option) is held.
    pub fn alt_gr(&self) -> bool {
        self.any(G_ALT_GR, [0xE6, 0xE6])
    }

    /// Whether the Windows / Command key is held.
    pub fn gui(&self) -> bool {
        self.any(G_GUI, [0xE3, 0xE7])
    }

    /// Whether the held modifiers make a key a shortcut rather than typing: Ctrl or the
    /// Windows/Command key, or Alt where Alt does not type (`option_types` is true on
    /// macOS, where Option makes characters). Right Alt types only where the layout has an
    /// AltGr level (`alt_gr_types`); otherwise it is a plain Alt. Ctrl beside a typing
    /// AltGr is not a shortcut: Windows reports AltGr as Ctrl+Alt.
    pub fn shortcut(&self, option_types: bool, alt_gr_types: bool) -> bool {
        let alt_gr = self.alt_gr() && alt_gr_types;
        let alt = self.alt() || (self.alt_gr() && !alt_gr_types);
        self.gui() || (self.ctrl() && !alt_gr) || (!option_types && alt)
    }
}

/// One layout lookup's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Raw {
    /// The key has no character under this layout.
    None,
    /// The key (with any dead key before it) produced this text, possibly control characters.
    Text(String),
    /// The key is a dead key; the layout remembers it for the next lookup.
    Dead,
}

/// The OS part: turns a key position into text under the current layout.
pub trait Layout {
    /// Whether Option/left Alt makes characters (macOS) rather than shortcuts.
    const OPTION_TYPES: bool;
    /// The text for `code` (a keyboard-page HID usage) with `mods` held, carrying dead-key
    /// state from the previous call.
    fn translate(&mut self, code: u32, mods: &Mods) -> Raw;
    /// Forgets any pending dead key.
    fn reset(&mut self);
    /// Re-reads the active layout where that must happen elsewhere (macOS: on the main
    /// queue); may complete later. The default does nothing.
    fn refresh(&mut self) {}
    /// The modifier keys and Caps Lock as the OS sees them now, or `None` if the platform
    /// cannot say. Seeds [`Typist::sync`].
    fn os_mods(&mut self) -> Option<OsMods> {
        None
    }
    /// Whether right Alt makes characters under the active layout (an AltGr level). Where
    /// it does not, right Alt is a plain Alt and keys typed with it are shortcuts.
    fn alt_gr_types(&mut self) -> bool {
        true
    }
}

/// Tracks modifiers and feeds a [`Layout`]; one per sender.
#[derive(Debug, Default)]
pub struct Typist<L> {
    /// Modifiers held.
    mods: Mods,
    /// Keyboard-page usages currently down, to tell an auto-repeat from a new press.
    down: Pressed<u32>,
    /// The dead key whose press armed the layout and has not been released, so its
    /// auto-repeats do not arm (and compose) it again.
    dead_key: Option<u32>,
    /// The OS layout lookup.
    layout: L,
}

impl<L: Layout> Typist<L> {
    /// A typist over `layout`.
    pub fn new(mut layout: L) -> Self {
        layout.refresh();
        Self {
            mods: Mods::default(),
            down: Pressed::default(),
            dead_key: None,
            layout,
        }
    }

    /// Re-reads the layout and replaces the tracked state with what the OS reports (see
    /// [`Typist::seed`]). Call it when translation starts.
    pub fn sync(&mut self) {
        self.layout.refresh();
        let os = self.layout.os_mods().unwrap_or_default();
        self.seed(os);
    }

    /// Replaces the tracked state with `os`: modifiers, Caps Lock, and no keys down or
    /// half-typed. Needed because keys pressed
    /// while input is swallowed never reach the OS: its Caps Lock stays put while ours
    /// toggles, so the two drift, and a modifier held before the cursor crossed over is
    /// unknown to us. Re-syncing at every start bounds the drift to one session.
    pub fn seed(&mut self, os: OsMods) {
        self.mods = Mods::from_os(os);
        self.down.clear();
        self.dead_key = None;
        self.layout.reset();
    }

    /// Feeds one captured key. Call it for every key so modifiers stay right; pass
    /// `translate = false` while input is not going to a receiver that wants text (it also
    /// drops a half-typed dead key). `Some` means: send this instead of the `Key`.
    pub fn key(&mut self, code: u32, pressed: bool, translate: bool) -> Option<KeyChar> {
        if code & 0xFFFF_0000 != PAGE_KEYBOARD {
            return None;
        }
        // A down for a usage already down is the OS's auto-repeat.
        let repeat = if pressed {
            self.down.set(code, true)
        } else {
            self.down.set(code, false);
            if self.dead_key == Some(code) {
                self.dead_key = None;
            }
            false
        };
        if self.mods.track(code, pressed) {
            return None;
        }
        if !translate {
            self.layout.reset();
            self.dead_key = None;
            return None;
        }
        if !pressed {
            return None;
        }
        if repeat && self.dead_key == Some(code) {
            return Some(KeyChar::Pending); // already armed; arming again would compose twice
        }
        // Only AltGr itself asks: ordinary keys skip the layout probe.
        let alt_gr_types = !self.mods.alt_gr() || self.layout.alt_gr_types();
        if self.mods.shortcut(L::OPTION_TYPES, alt_gr_types) {
            self.layout.reset();
            self.dead_key = None;
            return None;
        }
        let typed = self.layout.translate(code, &self.mods);
        self.dead_key = (typed == Raw::Dead).then_some(code);
        match typed {
            Raw::Dead => Some(KeyChar::Pending),
            Raw::Text(t) if key_text_is_valid(&t) => Some(KeyChar::Text(t)),
            // Enter, Backspace, Tab, arrows and the like come back as control characters.
            Raw::Text(_) | Raw::None => None,
        }
    }
}

/// `(spacing accent, letters, their accented forms)`, the last two in the same order.
const TABLE: &[(char, &str, &str)] = &[
    (
        '´',
        "aeiouyAEIOUYcCnNsSzZαεηιουωΑΕΗΙΟΥΩ",
        "áéíóúýÁÉÍÓÚÝćĆńŃśŚźŹάέήίόύώΆΈΉΊΌΎΏ",
    ),
    // Greek tonos: U+0384 on Windows, where X11 and macOS give the acute above.
    ('΄', "αεηιουωΑΕΗΙΟΥΩ", "άέήίόύώΆΈΉΊΌΎΏ"),
    ('`', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    ('^', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('¨', "aeiouyAEIOUYιυΙΥ", "äëïöüÿÄËÏÖÜŸϊϋΪΫ"),
    // Greek dialytika-tonos (U+0385).
    ('΅', "ιυ", "ΐΰ"),
    ('~', "anoANOiI", "ãñõÃÑÕĩĨ"),
    ('¸', "cCsStT", "çÇşŞţŢ"),
    ('°', "aAuU", "åÅůŮ"),
    ('ˇ', "cCsSzZeErRdDtTnN", "čČšŠžŽěĚřŘďĎťŤňŇ"),
    ('˘', "aAgGuU", "ăĂğĞŭŬ"),
    ('˙', "zZeEcCgGI", "żŻėĖċĊġĠİ"),
    ('¯', "aeiouAEIOU", "āēīōūĀĒĪŌŪ"),
    ('˝', "oOuU", "őŐűŰ"),
];

/// Composes a dead key with the next base character the way Windows and X11 layouts do:
/// the accented letter if there is one, else the accent followed by the letter; space
/// gives the accent alone. `accent` is the spacing accent the dead key stands for.
pub fn compose(accent: char, next: char) -> String {
    if next == ' ' {
        return accent.to_string();
    }
    TABLE
        .iter()
        .find(|t| t.0 == accent)
        .and_then(|t| t.1.chars().position(|c| c == next).and_then(|i| t.2.chars().nth(i)))
        .map_or_else(|| format!("{accent}{next}"), String::from)
}

/// `text` typed after a dead key `pending` (taken, so it is used once): the first character
/// composes with the accent, the rest follows.
///
/// shortcut: a control character (Enter, Tab, Backspace) after a dead key gives `"´\r"`, which
/// `key_text_is_valid` rejects, so the plain key goes alone and the accent is lost. Returning the
/// accent alone would instead replace the key (a `KeyChar::Text` is sent in its place), losing
/// Enter. Both need a two-part `KeyChar`; upgrade if users report it.
pub fn compose_pending(pending: &mut Option<char>, text: String) -> String {
    let Some(accent) = pending.take() else { return text };
    let mut chars = text.chars();
    let first = chars.next().map_or_else(String::new, |c| compose(accent, c));
    first + chars.as_str()
}

/// A dead key `accent` pressed after `pending`: the same accent twice types the accent itself (as
/// macOS does on its own); else it is remembered for the next key.
pub fn press_dead(pending: &mut Option<char>, accent: char) -> Raw {
    if *pending == Some(accent) {
        *pending = None;
        Raw::Text(accent.to_string())
    } else {
        *pending = Some(accent);
        Raw::Dead
    }
}

#[cfg(test)]
mod tests;
