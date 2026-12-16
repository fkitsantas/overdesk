// SPDX-License-Identifier: AGPL-3.0-only
//! The one small file in the store folder that remembers each paired computer: its name, its OS,
//! where its screen sits against this one's, its last monitors (so an offline computer can be drawn
//! and moved), when it was last connected and where it was last reached.

use std::collections::BTreeMap;
use std::net::SocketAddrV4;
use std::path::Path;

use overdesk_core::arrange::{Block, Placement};
use overdesk_proto::{MAX_MONITORS, Os, PeerId, Rect};

use overdesk_net::store::{read_capped, write_private};
use overdesk_net::text::sanitize_name;
use overdesk_net::transport::NetError;

use super::Side;
use crate::Arrangement;

/// The file in the store folder with one line per paired computer, tab-separated and in this order:
/// hex id, name, OS id, side, placement, monitors, last, address, unit. A field that is not known yet is empty.
///
/// Only the first four existed in the first format, and a reader takes the fields it knows and ignores
/// any after them, so an older build still reads its side word from a newer file. The side is written
/// from the placement; a line with a side and no placement is an old one, and is read as the side
/// ([`Arrangement::Side`]) without being rewritten. The placement is `mine:side:theirs:offset` (see
/// [`Placement`]) and the monitors are `x,y,w,h` each, `;` between, box-relative; `last` counts up
/// from 1 with each computer that connects, so the highest is the most recent. The address is
/// `a.b.c.d:port`. The unit is [`UNIT`]: offsets and monitors are in native pixels. A line without it
/// is from a build that measured the Desk in DPI-independent units, whose numbers mean other sizes:
/// its offset is read as 0 (the same monitors still face each other, starting level) and its monitors
/// as unknown until the computer announces them again, so nothing is shifted by a stale number.
pub(super) const PEERS_FILE: &str = "peers.txt";

/// The last field of a line whose offset and monitors are native pixels (see [`PEERS_FILE`]).
const UNIT: &str = "px";

/// What is remembered of one paired computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Its name from an authenticated `Hello`; empty if never heard.
    pub name: String,
    /// Its OS from an authenticated `Hello`.
    pub os: Option<Os>,
    /// Which side its screen is on: what an older build wrote, still kept (and written, from the
    /// placement when there is one) so that a downgrade reads it.
    pub side: Option<Side>,
    /// Where its monitors sit against ours, as last agreed. Only the text is checked here; whether it
    /// fits the two computers' monitors as they are now is judged by [`Arrangement::resolve`].
    pub placement: Option<Placement>,
    /// Its monitors as last announced, box-relative; empty if never connected by a build that knows them.
    pub monitors: Vec<Rect>,
    /// 0 if it never connected since this was kept; else a rank among the computers, higher is later.
    pub last: u32,
    /// The address our last dial to it that started a session went to; tried first after a restart,
    /// before any announced one, which anyone on the network can forge.
    pub address: Option<SocketAddrV4>,
}

impl Known {
    /// What the dialer authors the Desk from: the saved placement, else the old side word, else the right.
    pub fn arrangement(&self) -> Arrangement {
        match (self.placement, self.side) {
            (Some(p), _) => Arrangement::Saved(p),
            (None, Some(side)) => Arrangement::Side(side),
            (None, None) => Arrangement::Side(Side::Right),
        }
    }

    /// Whether anything is known worth a line in the file.
    fn is_known(&self) -> bool {
        !self.name.is_empty() || self.os.is_some() || self.side.is_some() || self.placement.is_some()
    }
}

/// `mine:side:theirs:offset`, or `None` if it is not that.
fn parse_placement(text: &str) -> Option<Placement> {
    let mut f = text.trim().split(':');
    let p = Placement {
        mine: f.next()?.parse().ok()?,
        side: f.next()?.parse().ok()?,
        theirs: f.next()?.parse().ok()?,
        offset: f.next()?.parse().ok()?,
    };
    f.next().is_none().then_some(p)
}

/// `x,y,w,h;x,y,w,h`, as a valid block's monitors; empty if it is not that, or not a usable set.
fn parse_monitors(text: &str) -> Vec<Rect> {
    let rect = |t: &str| {
        let mut n = t.split(',').map(|v| v.trim().parse::<i64>().ok());
        let mut next = || n.next().flatten();
        let r = (next()?, next()?, next()?, next()?);
        n.next().is_none().then_some(())?;
        Some(Rect {
            x: i32::try_from(r.0).ok()?,
            y: i32::try_from(r.1).ok()?,
            w: u32::try_from(r.2).ok()?,
            h: u32::try_from(r.3).ok()?,
        })
    };
    let list: Option<Vec<Rect>> = text
        .split(';')
        .filter(|t| !t.trim().is_empty())
        .take(MAX_MONITORS + 1)
        .map(rect)
        .collect();
    list.and_then(|l| Block::new(l).ok())
        .map_or_else(Vec::new, |b| b.monitors().to_vec())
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
            let placement = f.next().and_then(parse_placement);
            let monitors = f.next().map(parse_monitors).unwrap_or_default();
            let last = f.next().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
            let address = f.next().and_then(|s| s.trim().parse().ok());
            // An older unit: the same monitor pair, but neither its offset nor its sizes.
            let (placement, monitors) = if f.next().is_some_and(|u| u.trim() == UNIT) {
                (placement, monitors)
            } else {
                (placement.map(|p| Placement { offset: 0, ..p }), Vec::new())
            };
            Some((
                id,
                Known {
                    name,
                    os,
                    side,
                    placement,
                    monitors,
                    last,
                    address,
                },
            ))
        })
        .collect()
}

/// The text of [`PEERS_FILE`] for `peers`; a peer with nothing known is left out. Names are already
/// safe (made so where they are learned and read).
fn render_peers(peers: &BTreeMap<PeerId, Known>) -> String {
    peers
        .iter()
        .filter(|(_, k)| k.is_known())
        .map(|(id, k)| {
            let os = k.os.map_or("", Os::id);
            let side = k.placement.map(|p| p.side).or(k.side).map_or("", Side::as_str);
            let placement = k.placement.map_or_else(String::new, |p| {
                format!("{}:{}:{}:{}", p.mine, p.side.as_str(), p.theirs, p.offset)
            });
            let monitors = k
                .monitors
                .iter()
                .map(|r| format!("{},{},{},{}", r.x, r.y, r.w, r.h))
                .collect::<Vec<_>>()
                .join(";");
            let address = k.address.map_or_else(String::new, |a| a.to_string());
            format!(
                "{}\t{}\t{os}\t{side}\t{placement}\t{monitors}\t{}\t{address}\t{UNIT}\n",
                id.to_hex(),
                k.name,
                k.last
            )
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
pub(super) fn load_peers(dir: &Path) -> Result<BTreeMap<PeerId, Known>, NetError> {
    let bytes = read_capped(&dir.join(PEERS_FILE), MAX_BYTES)?.unwrap_or_default();
    Ok(parse_peers(&String::from_utf8_lossy(&bytes)))
}

/// Saves `peers` in one atomic write.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written.
pub(super) fn write_peers(dir: &Path, peers: &BTreeMap<PeerId, Known>) -> Result<(), NetError> {
    write_private(&dir.join(PEERS_FILE), render_peers(peers).as_bytes())
}

/// The saved names and OSes, from one read of the file; empty if nothing is saved. For Overdesk Pro.
///
/// # Errors
///
/// As [`load_peers`]: a caller that goes on without them must not save over the file.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
#[expect(clippy::type_complexity, reason = "the two maps `write_names_oses` takes")]
pub fn load_names_oses(dir: &Path) -> Result<(BTreeMap<PeerId, String>, BTreeMap<PeerId, Os>), NetError> {
    let peers = load_peers(dir)?;
    let oses = peers.iter().filter_map(|(id, k)| Some((*id, k.os?))).collect();
    let names = peers
        .into_iter()
        .filter(|(_, k)| !k.name.is_empty())
        .map(|(id, k)| (id, k.name))
        .collect();
    Ok((names, oses))
}

/// The address each computer was last reached at, for Overdesk Pro to dial first after a restart: an
/// announcement may be forged, and a computer reached by a typed address is announced by nobody.
///
/// # Errors
///
/// As [`load_peers`].
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn load_addresses(dir: &Path) -> Result<BTreeMap<PeerId, SocketAddrV4>, NetError> {
    Ok(load_peers(dir)?
        .into_iter()
        .filter_map(|(id, k)| Some((id, k.address?)))
        .collect())
}

/// Saves `address` as where `id` was last reached, keeping every other field and line. A computer
/// with no line (not learned yet, or forgotten meanwhile) is not brought back, and an unchanged
/// address writes nothing. For Overdesk Pro.
///
/// # Errors
///
/// As [`write_names_oses`].
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn save_address(dir: &Path, id: PeerId, address: SocketAddrV4) -> Result<(), NetError> {
    let mut peers = load_peers(dir)?;
    match peers.get_mut(&id) {
        Some(k) if k.address != Some(address) => k.address = Some(address),
        _ => return Ok(()),
    }
    write_peers(dir, &peers)
}

/// Saves `names` and `oses` as the whole of what is known of each computer, keeping the rest
/// already saved (side, placement, monitors, rank, address), and drops a computer in neither. For Overdesk Pro, which keeps its own maps.
///
/// # Errors
///
/// [`NetError::Io`] if it cannot be written, or if the saved sides cannot be read (nothing is
/// written then, so they are not lost).
///
/// Extension API used by Overdesk Pro.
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
                ..old.get(id).cloned().unwrap_or_default()
            };
            (*id, known)
        })
        .collect();
    write_peers(dir, &peers)
}

#[cfg(test)]
mod tests;
