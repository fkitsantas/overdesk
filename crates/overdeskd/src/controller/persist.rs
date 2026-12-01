// SPDX-License-Identifier: AGPL-3.0-only
//! The one small file in the store folder that remembers each paired computer: its name, its OS
//! and which side its screen is on.

use std::collections::BTreeMap;
use std::path::Path;

use overdesk_proto::{Os, PeerId, log};

use overdesk_net::store::write_private;
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::NetError;

use super::Side;

/// The file in the store folder with one line per paired computer: hex id, name, OS id and side,
/// separated by tabs. A field that is not known yet is empty.
pub const PEERS_FILE: &str = "peers.txt";

/// The files of older versions (names, OSes, sides), read once when [`PEERS_FILE`] is absent and
/// deleted after it has been written.
const LEGACY: [&str; 3] = ["names.txt", "oses.txt", "sides.txt"];

/// What is remembered of one paired computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Its name from an authenticated `Hello`; empty if never heard.
    pub name: String,
    /// Its OS from an authenticated `Hello`.
    pub os: Option<Os>,
    /// Which side its screen is on.
    pub side: Option<Side>,
}

/// The text of `path`, empty if it is missing; any other error is logged and read as empty.
fn read_or_empty(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            log::warn(format_args!("could not read a store file: {e}"));
            String::new()
        }
        Ok(text) => text,
    }
}

/// Reads [`PEERS_FILE`] text; malformed lines are skipped and names are made safe to show.
fn parse_peers(text: &str) -> BTreeMap<PeerId, Known> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let id = PeerId::from_hex(f.next()?)?;
            let name = sanitize_name(f.next().unwrap_or(""));
            let os = f.next().and_then(|s| Os::from_id(s.trim()));
            let side = f.next().and_then(|s| s.trim().parse().ok());
            Some((id, Known { name, os, side }))
        })
        .collect()
}

/// The text of [`PEERS_FILE`] for `peers`; a peer with nothing known is left out.
fn render_peers(peers: &BTreeMap<PeerId, Known>) -> String {
    peers
        .iter()
        .filter(|(_, k)| !k.name.is_empty() || k.os.is_some() || k.side.is_some())
        .map(|(id, k)| {
            let (os, side) = (k.os.map_or("", Os::id), k.side.map_or("", Side::as_str));
            format!("{}\t{}\t{os}\t{side}\n", id.to_hex(), sanitize_name(&k.name))
        })
        .collect()
}

/// What is remembered, empty if nothing is or the file is unreadable. A store from an older version
/// is read from its three files.
pub fn load_peers(dir: &Path) -> BTreeMap<PeerId, Known> {
    let path = dir.join(PEERS_FILE);
    if path.exists() {
        return parse_peers(&read_or_empty(&path));
    }
    let mut peers = BTreeMap::<PeerId, Known>::new();
    let [names, oses, sides] = LEGACY.map(|f| read_or_empty(&dir.join(f)));
    for (id, name) in tab_pairs(&names) {
        peers.entry(id).or_default().name = sanitize_name(name);
    }
    for (id, os) in tab_pairs(&oses) {
        peers.entry(id).or_default().os = Os::from_id(os.trim());
    }
    for l in sides.lines() {
        if let Some((id, side)) = l.split_once(' ')
            && let (Some(id), Ok(side)) = (PeerId::from_hex(id), side.parse())
        {
            peers.entry(id).or_default().side = Some(side);
        }
    }
    peers
}

/// The `hex-id<TAB>value` lines of an older file; malformed ones are skipped.
fn tab_pairs(text: &str) -> impl Iterator<Item = (PeerId, &str)> {
    text.lines().filter_map(|l| {
        let (id, v) = l.split_once('\t')?;
        Some((PeerId::from_hex(id)?, v))
    })
}

/// Saves `peers` in one atomic write, then deletes the files of older versions.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written; the older files are then left as they were.
pub fn write_peers(dir: &Path, peers: &BTreeMap<PeerId, Known>) -> Result<(), NetError> {
    write_private(&dir.join(PEERS_FILE), render_peers(peers).as_bytes())?;
    for f in LEGACY {
        let _ = std::fs::remove_file(dir.join(f));
    }
    Ok(())
}

/// The saved side of `peer`'s screen, `Right` if none was saved or the file is unreadable.
pub(super) fn load_side(dir: &Path, peer: &PeerId) -> Side {
    load_peers(dir).get(peer).and_then(|k| k.side).unwrap_or(Side::Right)
}

/// The saved names, empty if nothing is saved or the file is unreadable. For Overdesk Pro.
#[doc(hidden)]
pub fn load_names(dir: &Path) -> BTreeMap<PeerId, String> {
    load_peers(dir)
        .into_iter()
        .filter(|(_, k)| !k.name.is_empty())
        .map(|(id, k)| (id, k.name))
        .collect()
}

/// The saved OSes, empty if nothing is saved or the file is unreadable. For Overdesk Pro.
#[doc(hidden)]
pub fn load_oses(dir: &Path) -> BTreeMap<PeerId, Os> {
    load_peers(dir)
        .into_iter()
        .filter_map(|(id, k)| Some((id, k.os?)))
        .collect()
}

/// Saves `names` and `oses` as the whole of what is known of each computer, keeping the sides
/// already saved, and drops a computer in neither. For Overdesk Pro, which keeps its own maps.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written.
#[doc(hidden)]
pub fn write_names_oses(
    dir: &Path,
    names: &BTreeMap<PeerId, String>,
    oses: &BTreeMap<PeerId, Os>,
) -> Result<(), NetError> {
    let old = load_peers(dir);
    let peers = names
        .keys()
        .chain(oses.keys())
        .map(|id| {
            let known = Known {
                name: names.get(id).cloned().unwrap_or_default(),
                os: oses.get(id).copied(),
                side: old.get(id).and_then(|k| k.side),
            };
            (*id, known)
        })
        .collect();
    write_peers(dir, &peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty folder for one test, named for it and this process.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("overdesk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn peers_round_trip_and_survive_hostile_input() {
        let (a, b) = (PeerId([0xab; 16]), PeerId([1; 16]));
        let full = Known {
            name: "Office PC".into(),
            os: Some(Os::Windows),
            side: Some(Side::Left),
        };
        let peers = BTreeMap::from([(a, full.clone()), (b, Known::default())]);
        // A peer with nothing known is not written; the rest comes back as it was.
        assert_eq!(parse_peers(&render_peers(&peers)), BTreeMap::from([(a, full)]));
        let key = a.to_hex();
        let text = format!(
            "zz\tx\n{}\tshort\n{key}\ta\rb\x1bc \tbeos\tsideways\nno tab here\n",
            &key[2..]
        );
        let got = parse_peers(&text);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[&a],
            Known {
                name: "abc".into(),
                os: None,
                side: None
            }
        );
        assert_eq!(
            sanitize_name("a\u{202e}b"),
            "ab",
            "direction overrides are invisible characters"
        );
    }

    #[test]
    fn one_write_replaces_the_files_of_older_versions() {
        let dir = scratch("peers-migrate");
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        std::fs::write(dir.join("names.txt"), format!("junk\n{}\tOffice\nzz\tx\n", a.to_hex())).unwrap();
        std::fs::write(dir.join("oses.txt"), format!("{}\tlinux\n", a.to_hex())).unwrap();
        std::fs::write(
            dir.join("sides.txt"),
            format!("garbage\n{} left\n{} sideways\n", a.to_hex(), b.to_hex()),
        )
        .unwrap();
        let mut peers = load_peers(&dir);
        assert_eq!(
            peers[&a],
            Known {
                name: "Office".into(),
                os: Some(Os::Linux),
                side: Some(Side::Left)
            }
        );
        assert_eq!(load_side(&dir, &b), Side::Right, "an unknown side reads as the default");
        assert!(dir.join("names.txt").exists(), "reading leaves the old files");
        peers.get_mut(&a).unwrap().name = "Desk".into();
        write_peers(&dir, &peers).unwrap();
        assert!(
            LEGACY.iter().all(|f| !dir.join(f).exists()),
            "deleted after a successful write"
        );
        assert_eq!(load_peers(&dir), peers);
        assert_eq!(
            (load_names(&dir)[&a].as_str(), load_oses(&dir)[&a]),
            ("Desk", Os::Linux)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pro_writes_keep_the_sides_and_drop_the_forgotten() {
        let dir = scratch("peers-pro");
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        let side = Known {
            side: Some(Side::Left),
            ..Known::default()
        };
        write_peers(&dir, &BTreeMap::from([(a, side.clone()), (b, side)])).unwrap();
        write_names_oses(
            &dir,
            &BTreeMap::from([(a, "Desk".into())]),
            &BTreeMap::from([(a, Os::MacOs)]),
        )
        .unwrap();
        let peers = load_peers(&dir);
        assert_eq!(peers.len(), 1, "a computer in neither map is gone");
        assert_eq!(
            peers[&a],
            Known {
                name: "Desk".into(),
                os: Some(Os::MacOs),
                side: Some(Side::Left)
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_fails_the_save_and_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("peers-ro");
        let a = PeerId([1; 16]);
        let old = BTreeMap::from([(
            a,
            Known {
                name: "Old".into(),
                ..Known::default()
            },
        )]);
        write_peers(&dir, &old).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root ignores directory permissions, so only assert where the folder really is read-only.
        if std::fs::File::create(dir.join("probe")).is_err() {
            let new = BTreeMap::from([(
                a,
                Known {
                    name: "New".into(),
                    ..Known::default()
                },
            )]);
            assert!(matches!(write_peers(&dir, &new), Err(NetError::Io(_))));
            assert_eq!(load_peers(&dir), old);
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
