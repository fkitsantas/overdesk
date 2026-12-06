// SPDX-License-Identifier: AGPL-3.0-only
//! Choosing the keysym a key gives under the X server's keyboard mapping, and what it is.
//! Pure, so it is tested on every OS; the X11 requests live in `layout`.
//!
//! The core protocol's mapping lists, per keycode: group 1 levels 1-2, group 2 levels 1-2,
//! then group 1 levels 3 and up (the AltGr levels). `shortcut:` keys of more than two
//! groups, and levels above 4, are not read; upgrade by reading the XKB key types.

use xkeysym::Keysym;

use crate::text::OsMods;

/// The whole core keyboard mapping, fetched once and used until the server says it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyMap {
    /// The keycode of the first entry.
    pub min: u8,
    /// Keysyms listed per keycode.
    pub per: usize,
    /// `per` keysyms for each keycode from `min`, in order.
    pub syms: Vec<u32>,
}

impl KeyMap {
    /// The keysyms of `keycode`; `None` if it is outside the map.
    pub fn of(&self, keycode: u8) -> Option<&[u32]> {
        let start = usize::from(keycode.checked_sub(self.min)?).checked_mul(self.per)?;
        self.syms.get(start..start.checked_add(self.per)?)
    }
}

/// Whether `group` has a real AltGr: some key gives `ISO_Level3_Shift`. A level-3 keysym alone
/// proves nothing, since the 102nd key (`<LSGT>`) has one on a plain US layout. Only the first
/// group has levels past two in the core mapping (see [`pick`]), so any other group reports none.
pub fn has_alt_gr_level(map: &KeyMap, group: usize) -> bool {
    // Mode_switch (0xFF7E) is a group shift that `pick` never reads as level 3, so those layouts are not handled.
    const ISO_LEVEL3_SHIFT: u32 = 0xFE03;
    group == 0 && map.syms.contains(&ISO_LEVEL3_SHIFT)
}

/// Modifier state from XKB masks: `held` is base plus latched modifiers, `locked` the locked
/// ones. Shift, Control, Mod1 (Alt), Mod4 (Super) and Mod5 (AltGr, the usual home of
/// ISO_Level3_Shift) are read from `held`; Caps Lock is the `Lock` bit of `locked`.
pub fn mods_from_xkb(held: u16, locked: u16) -> OsMods {
    OsMods {
        shift: held & 0x01 != 0,
        ctrl: held & 0x04 != 0,
        alt: held & 0x08 != 0,
        alt_gr: held & 0x80 != 0,
        gui: held & 0x40 != 0,
        caps: locked & 0x02 != 0,
    }
}

/// What a keysym is for typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sym {
    /// No keysym: the key types nothing here.
    None,
    /// A character (possibly a control character such as Return).
    Char(char),
    /// A dead key, standing for this spacing accent.
    Dead(char),
}

/// The column of `(group, level)` in a keycode's keysym list, if the layout has it.
fn column(len: usize, group: usize, level: usize) -> Option<usize> {
    let col = match (group, level) {
        (0 | 1, 0 | 1) => 2 * group + level,
        (0, l) => 4 + (l - 2),
        // Higher levels of group 2 are not in the core mapping: use its first two.
        (1, l) => 2 + (l & 1),
        _ => return None,
    };
    (col < len).then_some(col)
}

/// The keysym for the held modifiers: Shift picks level 2, AltGr adds 2, Caps Lock acts
/// as Shift on a key whose unshifted keysym is a letter, and Num Lock (`num`, Mod2) as Shift
/// on a keypad key (`XK_KP_*`, 0xFF80..=0xFFBF), so the keypad types digits, not KP_Home. `0` is no symbol.
pub fn pick(syms: &[u32], group: usize, shift: bool, alt_gr: bool, caps: bool, num: bool) -> u32 {
    let at = |g: usize, l: usize| column(syms.len(), g, l).map_or(0, |c| syms[c]);
    let letter = |s: u32| Keysym::new(s).key_char().is_some_and(char::is_alphabetic);
    let keypad = (0xFF80..=0xFFBF).contains(&at(group, 0));
    let shift = shift ^ (caps && !alt_gr && letter(at(group, 0))) ^ (num && keypad);
    let level = usize::from(shift) + if alt_gr { 2 } else { 0 };
    // A key without that level types its next lower one; a layout without a second group
    // uses the first.
    [
        (group, level),
        (group, level & 1),
        (group, 0),
        (0, level),
        (0, level & 1),
        (0, 0),
    ]
    .into_iter()
    .map(|(g, l)| at(g, l))
    .find(|&s| s != 0)
    .unwrap_or(0)
}

/// Classifies a keysym.
pub fn classify(sym: u32) -> Sym {
    if sym == 0 {
        return Sym::None;
    }
    // XK_dead_grave .. XK_dead_cedilla, to the spacing accents.
    const DEAD: &[(u32, char)] = &[
        (0xFE50, '`'),
        (0xFE51, '´'),
        (0xFE52, '^'),
        (0xFE53, '~'),
        (0xFE54, '¯'),
        (0xFE55, '˘'),
        (0xFE56, '˙'),
        (0xFE57, '¨'),
        (0xFE58, '°'),
        (0xFE59, '˝'),
        (0xFE5A, 'ˇ'),
        (0xFE5B, '¸'),
    ];
    if let Some(d) = DEAD.iter().find(|d| d.0 == sym) {
        return Sym::Dead(d.1);
    }
    Keysym::new(sym).key_char().map_or(Sym::None, Sym::Char)
}

/// Where `c` is typed under `map` in `group`: the keycode and whether Shift and AltGr must be held.
/// The lowest level wins, then the lowest keycode. `None` when no key gives it, or in a group the
/// core mapping does not list (see [`pick`]). Keypad keys are skipped: Num Lock changes them.
/// AltGr levels are tried only when `alt_gr` says Right Alt is AltGr; otherwise holding it would
/// press an Alt shortcut. With `caps` (Caps Lock on), a cased `c` is only taken from the first two
/// levels of a key whose two levels are a lower and upper case pair, the only keys where XKB lets
/// Shift undo Caps Lock; elsewhere Caps Lock would change its case, so it is not found.
pub fn locate(map: &KeyMap, group: usize, c: char, caps: bool, alt_gr: bool) -> Option<(u8, bool, bool)> {
    if group > 1 {
        return None;
    }
    let keys = u8::try_from(map.syms.len() / map.per.max(1)).ok()?;
    let cased = c.is_lowercase() || c.is_uppercase();
    [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .filter(|&(_, level3)| alt_gr || !level3)
        .find_map(|(shift, level3)| {
            (map.min..=map.min.saturating_add(keys.saturating_sub(1))).find_map(|keycode| {
                let syms = map.of(keycode)?;
                let pair = caps && case_pair(syms, group);
                if caps && cased && (level3 || !pair) {
                    return None;
                }
                let sym = pick(syms, group, shift, level3, pair, false);
                (!(0xFF80..=0xFFBF).contains(&sym) && classify(sym) == Sym::Char(c)).then_some((keycode, shift, level3))
            })
        })
}

/// Whether levels 1 and 2 of `group` on this key are a lowercase letter and its uppercase.
fn case_pair(syms: &[u32], group: usize) -> bool {
    let at = |l| column(syms.len(), group, l).map(|c| classify(syms[c]));
    match (at(0), at(1)) {
        (Some(Sym::Char(lo)), Some(Sym::Char(up))) => lo.is_lowercase() && one(lo.to_uppercase()) == Some(up),
        _ => false,
    }
}

/// The only character of `it`, if it has exactly one.
fn one(mut it: impl Iterator<Item = char>) -> Option<char> {
    it.next().filter(|_| it.next().is_none())
}

/// The `per` keysyms to give the spare keycode while it types `c`, and whether Shift must be held.
/// Every level gives `c`, except with Caps Lock on for a letter with a one-character case pair:
/// then the levels alternate lower and upper case, which makes XKB treat the key as alphabetic,
/// so Shift undoes Caps Lock and the lowercase letter is typed with Shift held.
/// `shortcut:` a letter given only as a Unicode keysym may not be seen as a pair by the server;
/// upgrade if hand tests show it typed in the wrong case.
pub fn spare_syms(c: char, per: usize, caps: bool) -> (Vec<u32>, bool) {
    let sym = |c: char| Keysym::from_char(c).raw();
    match (one(c.to_lowercase()), one(c.to_uppercase())) {
        (Some(lo), Some(up)) if caps && lo != up && (c == lo || c == up) => (
            (0..per).map(|i| sym(if i % 2 == 0 { lo } else { up })).collect(),
            c == lo,
        ),
        _ => (vec![sym(c); per], false),
    }
}

/// A keycode that gives no keysym at all, free to borrow for a character the layout lacks (the
/// highest, where real keys are least likely).
pub fn spare(map: &KeyMap) -> Option<u8> {
    let keys = u8::try_from(map.syms.len() / map.per.max(1)).ok()?;
    (map.min..=map.min.saturating_add(keys.saturating_sub(1)))
        .rev()
        .find(|&k| map.of(k).is_some_and(|s| s.iter().all(|&x| x == 0)))
}

#[cfg(test)]
mod tests;
