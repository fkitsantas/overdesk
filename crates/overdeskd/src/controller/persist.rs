// SPDX-License-Identifier: AGPL-3.0-only
//! The one small file in the store folder that remembers each paired computer: its name, its OS
//! and which side its screen is on.

use std::collections::BTreeMap;
use std::path::Path;

use overdesk_proto::{Os, PeerId, log};

use overdesk_net::store::{read_capped, write_private};
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::NetError;

use super::Side;

/// The file in the store folder with one line per paired computer: hex id, name, OS id and side,
/// separated by tabs. A field that is not known yet is empty.
pub const PEERS_FILE: &str = "peers.txt";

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

/// Largest store file read: a desk has a handful of computers, so more is not ours.
const MAX_BYTES: u64 = 64 * 1024;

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

/// The text of [`PEERS_FILE`] for `peers`; a peer with nothing known is left out. Names are already
/// safe (made so where they are learned and read).
fn render_peers(peers: &BTreeMap<PeerId, Known>) -> String {
    peers
        .iter()
        .filter(|(_, k)| !k.name.is_empty() || k.os.is_some() || k.side.is_some())
        .map(|(id, k)| {
            let (os, side) = (k.os.map_or("", Os::id), k.side.map_or("", Side::as_str));
            format!("{}\t{}\t{os}\t{side}\n", id.to_hex(), k.name)
        })
        .collect()
}

/// What is remembered: empty if there is no file yet.
///
/// # Errors
///
/// [`NetError::Io`] if the file exists but cannot be read (a virus scanner holding it, no
/// permission, too large). Never read that as empty and save: the next write would erase what is
/// there.
pub fn load_peers(dir: &Path) -> Result<BTreeMap<PeerId, Known>, NetError> {
    let bytes = read_capped(&dir.join(PEERS_FILE), MAX_BYTES)?.unwrap_or_default();
    Ok(parse_peers(&String::from_utf8_lossy(&bytes)))
}

/// [`load_peers`] for a reader that only shows what is saved: empty, with a line in the log, if the
/// file is unreadable.
fn load_or_empty(dir: &Path) -> BTreeMap<PeerId, Known> {
    load_peers(dir).unwrap_or_else(|e| {
        log::warn(format_args!("could not read the saved computers: {e}"));
        BTreeMap::new()
    })
}

/// Saves `peers` in one atomic write.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written.
pub fn write_peers(dir: &Path, peers: &BTreeMap<PeerId, Known>) -> Result<(), NetError> {
    write_private(&dir.join(PEERS_FILE), render_peers(peers).as_bytes())
}

/// The saved side of `peer`'s screen, `Right` if none was saved or the file is unreadable.
pub(super) fn load_side(dir: &Path, peer: &PeerId) -> Side {
    load_or_empty(dir).get(peer).and_then(|k| k.side).unwrap_or(Side::Right)
}

/// The saved names, empty if nothing is saved or the file is unreadable. For Overdesk Pro.
#[doc(hidden)]
pub fn load_names(dir: &Path) -> BTreeMap<PeerId, String> {
    load_or_empty(dir)
        .into_iter()
        .filter(|(_, k)| !k.name.is_empty())
        .map(|(id, k)| (id, k.name))
        .collect()
}

/// The saved OSes, empty if nothing is saved or the file is unreadable. For Overdesk Pro.
#[doc(hidden)]
pub fn load_oses(dir: &Path) -> BTreeMap<PeerId, Os> {
    load_or_empty(dir)
        .into_iter()
        .filter_map(|(id, k)| Some((id, k.os?)))
        .collect()
}

/// Saves `names` and `oses` as the whole of what is known of each computer, keeping the sides
/// already saved, and drops a computer in neither. For Overdesk Pro, which keeps its own maps.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written, or if the saved sides cannot be read (nothing is
/// written then, so they are not lost).
#[doc(hidden)]
pub fn write_names_oses(
    dir: &Path,
    names: &BTreeMap<PeerId, String>,
    oses: &BTreeMap<PeerId, Os>,
) -> Result<(), NetError> {
    let old = load_peers(dir)?;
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
mod tests;
