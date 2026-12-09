// SPDX-License-Identifier: AGPL-3.0-only
//! Choosing the keysym a key gives under the X server's keyboard mapping, and what it is.
//! Pure, so it is tested on every OS; the X11 requests live in `layout` (lookup) and `x11` (typing).
//!
//! The core protocol's mapping lists, per keycode: group 1 levels 1-2, group 2 levels 1-2,
//! then group 1 levels 3 and up (the AltGr levels). `shortcut:` keys of more than two
//! groups, and levels above 4, are not read; upgrade by reading the XKB key types.

use xkeysym::Keysym;

use crate::text::OsMods;

/// The whole core keyboard mapping, as one read of the server returned it.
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

/// Every keycode that gives no keysym at all: free to borrow for characters the layout lacks, so a
/// long text needs no remapping (and no wait) part way. They come as runs of neighbouring keycodes,
/// each ascending so it is mapped in one request: the longest first, and of equal runs the highest,
/// where real keys are least likely.
pub fn spares(map: &KeyMap) -> Vec<u8> {
    let Ok(keys) = u8::try_from(map.syms.len() / map.per.max(1)) else {
        return Vec::new();
    };
    let empty: Vec<u8> = (map.min..=map.min.saturating_add(keys.saturating_sub(1)))
        .filter(|&k| map.of(k).is_some_and(|s| s.iter().all(|&x| x == 0)))
        .collect();
    let mut runs: Vec<&[u8]> = runs_of(&empty).collect();
    runs.sort_by_key(|r| std::cmp::Reverse((r.len(), r[0])));
    runs.concat()
}

/// The runs of neighbouring keycodes in `keys`, in order.
fn runs_of(keys: &[u8]) -> impl Iterator<Item = &[u8]> {
    keys.chunk_by(|&a, &b| a.checked_add(1) == Some(b))
}

/// The runs of neighbouring keycodes in `keys` (the start of [`spares`]), as first keycode and
/// count: each is mapped in one request.
pub fn runs(keys: &[u8]) -> impl Iterator<Item = (u8, u8)> + '_ {
    // Keycodes are distinct u8s from 8 up (X never uses 0 to 7), so a run has at most 248.
    runs_of(keys).map(|r| (r[0], r.len() as u8))
}

/// One batch of typing: every character to give a spare keycode, in the order of [`spares`], and
/// every key to tap, in order. A spare keeps its character for the whole batch, so it is never
/// remapped while a key event of the old character may still be on its way to an app.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// The characters the spares give, in the order of [`spares`].
    pub borrowed: Vec<char>,
    /// Each key to tap: keycode, and whether Shift and AltGr are held.
    pub taps: Vec<(u8, bool, bool)>,
    /// How many characters of the text this batch takes.
    pub used: usize,
    /// How many of them cannot be typed: the layout lacks them and there is no spare.
    pub skipped: usize,
}

impl Batch {
    /// Whether this batch types all `len` characters of a text: if not, spares still lent are wanted back.
    pub fn types_all(&self, len: usize) -> bool {
        // With no spare, a character the layout lacks is counted as used and as skipped.
        self.used == len && self.skipped == 0
    }
}

/// The batch that types the start of `chars` (see [`locate`] for `group`, `caps` and `alt_gr`):
/// it ends before the first character that needs one more spare than `spares` (see [`spares`]) has.
/// With `spare_all`, every character borrows a spare, even one the layout has.
pub fn batch(
    map: &KeyMap,
    group: usize,
    chars: &[char],
    caps: bool,
    alt_gr: bool,
    spare_all: bool,
    spares: &[u8],
) -> Batch {
    let mut b = Batch::default();
    for &c in chars {
        if let Some(tap) = locate(map, group, c, caps, alt_gr).filter(|_| !spare_all) {
            b.taps.push(tap);
        } else if !spares.is_empty() {
            let at = match b.borrowed.iter().position(|&x| x == c) {
                Some(at) => at,
                None if b.borrowed.len() < spares.len() => {
                    b.borrowed.push(c);
                    b.borrowed.len() - 1
                }
                None => break,
            };
            b.taps.push((spares[at], spare_syms(c, map.per, caps).1, false));
        } else {
            b.skipped += 1;
        }
        b.used += 1;
    }
    b
}

/// The `lent` keycodes (each with the keysyms last written to it) that `map` still gives only
/// those keysyms, in ascending order: the ones safe to empty again. An XKB server reads a row back
/// reshaped (`c c c c` then `NoSymbol`s for a written `[c; 6]`), so blanks are ignored. A keymap
/// reload may have given a lent keycode real keys since, and those are the user's.
pub fn still_lent(map: &KeyMap, lent: &[(u8, Vec<u32>)]) -> Vec<u8> {
    let mut keys: Vec<u8> = lent
        .iter()
        .filter(|(k, written)| {
            map.of(*k)
                .is_some_and(|now| now.iter().any(|&s| s != 0) && now.iter().all(|&s| s == 0 || written.contains(&s)))
        })
        .map(|(k, _)| *k)
        .collect();
    keys.sort_unstable();
    keys
}

#[cfg(test)]
mod tests;
