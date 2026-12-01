// SPDX-License-Identifier: AGPL-3.0-only
//! The small files in the store folder: which side each peer's screen is on, and each paired
//! computer's name and OS.

use std::collections::BTreeMap;

use overdesk_proto::{Os, PeerId, log};

use overdesk_net::store::write_private;
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::NetError;

use super::Side;

/// The file in the store folder that remembers which side each peer's screen is on.
pub(super) const SIDES_FILE: &str = "sides.txt";
/// The file in the store folder that remembers each paired computer's name (hex id, tab, name).
pub const NAMES_FILE: &str = "names.txt";

/// The file in the store folder that remembers each paired computer's OS (hex id, tab, OS id), as
/// learned from its authenticated `Hello`. Older stores lack it, which only means no OS is known.
pub const OSES_FILE: &str = "oses.txt";

/// The text of `path`, empty if it is missing. Callers that rewrite the file must not go on after
/// any other error: that would erase what could not be read.
fn read_existing(path: &std::path::Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        text => text,
    }
}

/// [`read_existing`], with any error logged and read as empty.
fn read_or_empty(path: &std::path::Path) -> String {
    read_existing(path).unwrap_or_else(|e| {
        log::warn(format_args!("could not read a store file: {e}"));
        String::new()
    })
}

/// The saved side of `peer`'s screen, `Right` if none was saved or the file is unreadable.
pub(super) fn load_side(dir: &std::path::Path, peer: &PeerId) -> Side {
    let key = peer.to_hex();
    let text = read_or_empty(&dir.join(SIDES_FILE));
    let found = text
        .lines()
        .find_map(|l| l.strip_prefix(key.as_str())?.strip_prefix(' '));
    found.and_then(|word| word.parse().ok()).unwrap_or(Side::Right)
}

/// Rewrites the sides file without `peer`'s line, and with `side` for it if given, via a temp file
/// and rename, so a crash never leaves it half-written. A file that would not change is not written.
fn rewrite_side(dir: &std::path::Path, peer: &PeerId, side: Option<Side>) -> Result<(), NetError> {
    // One rewrite at a time: a Forget racing a session's start must not undo the other's line.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = peer.to_hex();
    let path = dir.join(SIDES_FILE);
    // Only a missing file is empty: rewriting after any other read error would erase the other peers' sides.
    let old = read_existing(&path).map_err(|e| NetError::Io(e.to_string()))?;
    let mut text: String = old
        .lines()
        .filter(|l| !l.starts_with(key.as_str()))
        .map(|l| format!("{l}\n"))
        .collect();
    if let Some(side) = side {
        text += &format!("{key} {}\n", side.as_str());
    }
    if text == old {
        return Ok(());
    }
    write_private(&path, text.as_bytes())
}

/// Remembers `side` for `peer`, leaving the other peers' sides as they are.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written; losing it only costs the default side.
pub(super) fn save_side(dir: &std::path::Path, peer: &PeerId, side: Side) -> Result<(), NetError> {
    rewrite_side(dir, peer, Some(side))
}

/// Forgets `peer`'s side, leaving the other peers' sides as they are.
///
/// # Errors
///
/// [`NetError::Io`] if the file cannot be read or rewritten.
pub(super) fn forget_side(dir: &std::path::Path, peer: &PeerId) -> Result<(), NetError> {
    rewrite_side(dir, peer, None)
}

/// `name` as a peer's name is made safe to show (no control or invisible characters, bounded),
/// without surrounding spaces.
pub fn clean_name(name: &str) -> String {
    sanitize_name(name)
}

/// Reads a tab file: one `hex-id<TAB>value` per line, `value` through `parse`; lines that are
/// malformed or that `parse` refuses are skipped.
fn parse_tab<T>(text: &str, parse: impl Fn(&str) -> Option<T>) -> BTreeMap<PeerId, T> {
    text.lines()
        .filter_map(|l| {
            let (id, value) = l.split_once('\t')?;
            Some((PeerId::from_hex(id)?, parse(value)?))
        })
        .collect()
}

/// The text of a tab file for `map`, each value through `show`.
fn render_tab<T>(map: &BTreeMap<PeerId, T>, show: impl Fn(&T) -> String) -> String {
    map.iter()
        .map(|(id, v)| format!("{}\t{}\n", id.to_hex(), show(v)))
        .collect()
}

/// Sets `id` to `value` in `map` and rewrites `file`, atomically. `Ok(true)` if that changed
/// anything; `map` has the value all the same if the file could not be written.
fn learn_tab<T: PartialEq>(
    (dir, file): (&std::path::Path, &str),
    map: &mut BTreeMap<PeerId, T>,
    id: PeerId,
    value: T,
    show: impl Fn(&T) -> String,
) -> Result<bool, NetError> {
    let changed = map.get(&id) != Some(&value);
    if changed {
        map.insert(id, value);
        write_private(&dir.join(file), render_tab(map, show).as_bytes())?;
    }
    Ok(changed)
}

/// Removes `id` from `map` and rewrites `file`; `map` has forgotten it even if that fails.
fn forget_tab<T>(
    (dir, file): (&std::path::Path, &str),
    map: &mut BTreeMap<PeerId, T>,
    id: PeerId,
    show: impl Fn(&T) -> String,
) -> Result<(), NetError> {
    if map.remove(&id).is_some() {
        write_private(&dir.join(file), render_tab(map, show).as_bytes())?;
    }
    Ok(())
}

/// Reads `names.txt` text: one `hex-id<TAB>name` per line; malformed lines are skipped.
pub(super) fn parse_names(text: &str) -> BTreeMap<PeerId, String> {
    parse_tab(text, |n| Some(clean_name(n)).filter(|n| !n.is_empty()))
}

/// The text of `names.txt` for `names`.
pub fn render_names(names: &BTreeMap<PeerId, String>) -> String {
    render_tab(names, |n| clean_name(n))
}

/// The saved names, empty if the file is missing or unreadable.
pub fn load_names(dir: &std::path::Path) -> BTreeMap<PeerId, String> {
    parse_names(&read_or_empty(&dir.join(NAMES_FILE)))
}

/// Remembers `name` for `id` in `names` and in `names.txt` as heard from the peer itself over
/// its authenticated link, replacing whatever was known. `Ok(true)` if that changed anything.
///
/// # Errors
///
/// [`NetError::Io`] if the change could not be saved; `names` has it all the same.
pub fn learn_name(
    dir: &std::path::Path,
    names: &mut BTreeMap<PeerId, String>,
    id: PeerId,
    name: &str,
) -> Result<bool, NetError> {
    let name = clean_name(name);
    if name.is_empty() {
        return Ok(false);
    }
    learn_tab((dir, NAMES_FILE), names, id, name, |n| clean_name(n))
}

/// Forgets the name of `id` in `names` and in `names.txt`.
///
/// # Errors
///
/// [`NetError::Io`] if the change could not be saved; `names` has forgotten it all the same.
pub fn forget_name(dir: &std::path::Path, names: &mut BTreeMap<PeerId, String>, id: PeerId) -> Result<(), NetError> {
    forget_tab((dir, NAMES_FILE), names, id, |n| clean_name(n))
}

/// Reads `oses.txt` text: one `hex-id<TAB>os-id` per line; malformed lines are skipped.
pub(super) fn parse_oses(text: &str) -> BTreeMap<PeerId, Os> {
    parse_tab(text, |os| Os::from_id(os.trim()))
}

/// The text of `oses.txt` for `oses`.
pub fn render_oses(oses: &BTreeMap<PeerId, Os>) -> String {
    render_tab(oses, |os| os.id().to_owned())
}

/// The saved OSes, empty if the file is missing or unreadable.
pub fn load_oses(dir: &std::path::Path) -> BTreeMap<PeerId, Os> {
    parse_oses(&read_or_empty(&dir.join(OSES_FILE)))
}

/// Remembers `os` for `id` in `oses` and in `oses.txt` as heard from the peer itself over its
/// authenticated link. `Ok(true)` if that changed anything.
///
/// # Errors
///
/// [`NetError::Io`] if the change could not be saved; `oses` has it all the same.
pub fn learn_os(dir: &std::path::Path, oses: &mut BTreeMap<PeerId, Os>, id: PeerId, os: Os) -> Result<bool, NetError> {
    learn_tab((dir, OSES_FILE), oses, id, os, |os| os.id().to_owned())
}

/// Forgets the OS of `id` in `oses` and in `oses.txt`.
///
/// # Errors
///
/// [`NetError::Io`] if the change could not be saved; `oses` has forgotten it all the same.
pub fn forget_os(dir: &std::path::Path, oses: &mut BTreeMap<PeerId, Os>, id: PeerId) -> Result<(), NetError> {
    forget_tab((dir, OSES_FILE), oses, id, |os| os.id().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty folder for one test, named for it and this process.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("overdesk-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_round_trip_and_survive_hostile_input() {
        let id = PeerId([0xab; 16]);
        let names = BTreeMap::from([(id, "Office PC".to_owned()), (PeerId([1; 16]), "Zed".to_owned())]);
        assert_eq!(parse_names(&render_names(&names)), names);
        // Bad ids, short ids, empty names, no tab and control characters are dropped or stripped.
        let key = id.to_hex();
        let text = format!("zz\tx\n{}\tshort\n{key}\t\n{key}\ta\rb\x1bc \nno tab here\n", &key[2..]);
        assert_eq!(parse_names(&text), BTreeMap::from([(id, "abc".to_owned())]));
        assert_eq!(
            PeerId::from_hex("é".repeat(16).as_str()),
            None,
            "non-ASCII of the right byte length"
        );
        assert_eq!(
            PeerId::from_hex(&format!("+{}", &key[1..])),
            None,
            "a sign is not a digit"
        );
        assert_eq!(clean_name("  a\tb\nc  "), "abc");
        assert_eq!(
            clean_name("a\u{202e}b"),
            "ab",
            "direction overrides are invisible characters"
        );
    }

    #[test]
    fn learned_names_are_saved_and_forgotten() {
        let dir = scratch("learn");
        let (id, mut names) = (PeerId([3; 16]), BTreeMap::new());
        assert!(learn_name(&dir, &mut names, id, " Desk\n").unwrap());
        assert!(!learn_name(&dir, &mut names, id, "Desk").unwrap(), "unchanged");
        assert!(!learn_name(&dir, &mut names, id, "  ").unwrap(), "empty is ignored");
        assert_eq!(load_names(&dir), BTreeMap::from([(id, "Desk".to_owned())]));
        forget_name(&dir, &mut names, id).unwrap();
        assert!(load_names(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oses_round_trip_skip_junk_and_are_learned_and_forgotten() {
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        let oses = BTreeMap::from([(a, Os::Windows), (b, Os::MacOs)]);
        assert_eq!(parse_oses(&render_oses(&oses)), oses);
        let text = format!("zz\twindows\n{}\tbeos\nno tab\n{}\tlinux\n", a.to_hex(), b.to_hex());
        assert_eq!(parse_oses(&text), BTreeMap::from([(b, Os::Linux)]));
        assert!(parse_oses("").is_empty(), "an older store has no file");

        let dir = scratch("oses");
        let mut known = BTreeMap::new();
        assert!(learn_os(&dir, &mut known, a, Os::Windows).unwrap());
        assert!(!learn_os(&dir, &mut known, a, Os::Windows).unwrap(), "unchanged");
        assert!(
            learn_os(&dir, &mut known, a, Os::Linux).unwrap(),
            "the peer's word replaces"
        );
        assert_eq!(load_oses(&dir), BTreeMap::from([(a, Os::Linux)]));
        forget_os(&dir, &mut known, a).unwrap();
        assert!(load_oses(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sides_round_trip_per_peer() {
        let dir = scratch("sides");
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        assert_eq!(load_side(&dir, &a), Side::Right);
        save_side(&dir, &a, Side::Left).unwrap();
        save_side(&dir, &b, Side::Right).unwrap();
        save_side(&dir, &b, Side::Left).unwrap();
        assert_eq!((load_side(&dir, &a), load_side(&dir, &b)), (Side::Left, Side::Left));
        forget_side(&dir, &a).unwrap();
        assert_eq!((load_side(&dir, &a), load_side(&dir, &b)), (Side::Right, Side::Left));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn malformed_lines_keep_the_valid_ones_and_load_without_error() {
        let dir = scratch("junk");
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        let sides = format!("garbage\n{} left\n{} sideways\n\n", a.to_hex(), b.to_hex());
        std::fs::write(dir.join(SIDES_FILE), sides).unwrap();
        assert_eq!((load_side(&dir, &a), load_side(&dir, &b)), (Side::Left, Side::Right));
        // A later save still works on top of the junk.
        save_side(&dir, &b, Side::Left).unwrap();
        assert_eq!((load_side(&dir, &a), load_side(&dir, &b)), (Side::Left, Side::Left));
        let names = format!("junk\n{}\tOffice\nzz\tx\n", a.to_hex());
        std::fs::write(dir.join(NAMES_FILE), names).unwrap();
        assert_eq!(load_names(&dir), BTreeMap::from([(a, "Office".to_owned())]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_fails_the_save_and_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("ro");
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        save_side(&dir, &a, Side::Left).unwrap();
        assert!(learn_name(&dir, &mut BTreeMap::new(), a, "Old").unwrap());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root ignores directory permissions, so only assert where the folder really is read-only.
        if std::fs::File::create(dir.join("probe")).is_err() {
            assert!(matches!(save_side(&dir, &b, Side::Left), Err(NetError::Io(_))));
            assert!(learn_name(&dir, &mut BTreeMap::new(), a, "New").is_err());
            assert_eq!(load_side(&dir, &a), Side::Left);
            assert_eq!(load_names(&dir), BTreeMap::from([(a, "Old".to_owned())]));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
