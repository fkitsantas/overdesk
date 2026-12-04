// SPDX-License-Identifier: AGPL-3.0-only
//! Becoming a session: trusting a pinned peer, exchanging `Hello` and agreeing on a Desk.

use std::time::Duration;

use overdesk_core::arrange::{Block, PlaceError, Placement, Side, desk_for};
use overdesk_core::engine::Engine;
use overdesk_core::{LayoutError, check_rect, desk_sides};
use overdesk_net::pairing::{Fingerprint, peer_id};
use overdesk_net::session::{Me, PeerHello, SessionError, hello};
use overdesk_net::transport::{CloseReason, Link, LinkRx, LinkTx, Role, SETUP_TIMEOUT};
use overdesk_proto::{Control, Desk, FEATURE_ARRANGE, Os, PeerId, Rect, log};

use crate::rearrange::MAX_VERSION_JUMP;

/// Why a connection could not become a running session.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The secure link, the trust check or the `Hello` exchange failed.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// The agreed Desk cannot be laid out on this device.
    #[error("the Desk cannot be laid out: {0}")]
    Layout(#[from] LayoutError),
    /// The dialer's Desk was not written by the dialer, or a computer's monitors are not as its owner announced them.
    #[error("peer sent a Desk that does not match its monitors")]
    DeskMismatch,
    /// The two computers' monitors in the Desk do not touch, so the cursor could not cross.
    #[error("peer sent a Desk whose computers do not touch")]
    DeskApart,
    /// The peer sent a Desk whose version is far ahead of ours, which would make every edit of ours lose.
    #[error("peer sent a Desk whose version jumps too far ahead")]
    DeskJump,
    /// The peer's monitors are not a usable set (none, too many, overlapping) or not the box its `Hello` announced.
    #[error("peer announced monitors that do not fit its screen")]
    BadMonitors,
    /// The peer is a version of Overdesk that cannot arrange monitors; its user must update it.
    #[error("Update Overdesk on {name}")]
    NeedsUpdate {
        /// The peer's device name, made safe to show.
        name: String,
    },
    /// The peer sent a control message other than the one this step expects.
    #[error("unexpected message from the peer")]
    UnexpectedMessage,
    /// The peer is an Android TV, which only Overdesk Pro may share a Desk with.
    #[error("Android TV needs Overdesk Pro")]
    NeedsPro,
    /// The embedder's [`Admit`] hook turned the peer away, and the link was closed with this reason.
    #[error("peer refused: {0}")]
    Refused(CloseReason),
}

/// The future an [`Admit`] hook returns.
pub type AdmitFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CloseReason>> + Send + 'a>>;

/// A generic hook an embedder may give the controller to vet a peer after `Hello` and before the
/// Desk is agreed. It gets the link, to exchange one message each way if it needs to, who the peer
/// said it is, and the peer's pinned certificate fingerprint. `Err(reason)` refuses the peer: the link
/// is closed with that [`CloseReason`], and the controller shows its own sentence for it as a notice. The open core
/// attaches no meaning to any of it; without a hook every pinned peer is admitted, as before.
pub trait Admit: Send + Sync {
    /// Vets `peer`, whose certificate has `fingerprint`, on `link`.
    fn admit<'a>(&'a self, link: &'a mut Link, peer: &'a PeerHello, fingerprint: &'a Fingerprint) -> AdmitFuture<'a>;
}

/// Where the dialer puts the other computer when it authors the first Desk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrangement {
    /// On this side, the monitors facing out lined up by their tops or lefts (a command line or a first pairing).
    Side(Side),
    /// As saved from an earlier session. It is read as the one canonical placement of the two
    /// computers' monitors as they are now; if it no longer fits them (a monitor was added or
    /// removed), the other computer goes to the right.
    Saved(Placement),
}

impl From<Side> for Arrangement {
    fn from(side: Side) -> Self {
        Self::Side(side)
    }
}

impl Arrangement {
    /// The placement of `theirs` against `mine` this asks for, always a valid one.
    pub fn resolve(self, mine: &Block, theirs: &Block) -> Placement {
        match self {
            Self::Side(side) => Placement::from_side(side, mine, theirs),
            Self::Saved(saved) => saved
                .origin(mine, theirs)
                .ok()
                .and_then(|at| Placement::of(mine, theirs, at))
                .unwrap_or_else(|| Placement::from_side(Side::Right, mine, theirs)),
        }
    }
}

/// A Desk read from this computer's side: both computers' monitors, each moved to its own origin,
/// and where the peer's box lies against ours.
pub(crate) struct Seen {
    /// This computer's monitors.
    pub(crate) mine: Block,
    /// The peer's monitors.
    pub(crate) theirs: Block,
    /// The peer's top-left corner, in coordinates where ours is the origin.
    pub(crate) at: (i32, i32),
}

impl Seen {
    /// Reads `desk`; `None` unless it is this computer and `peer` with usable monitors.
    pub(crate) fn of(desk: &Desk, me: PeerId, peer: PeerId) -> Option<Self> {
        let (mine, theirs) = desk_sides(desk, me, peer).ok()?;
        let origin = |rects: &[Rect]| {
            rects
                .iter()
                .fold((i32::MAX, i32::MAX), |o, r| (o.0.min(r.x), o.1.min(r.y)))
        };
        let (m, t) = (origin(&mine), origin(&theirs));
        let at = (t.0.checked_sub(m.0)?, t.1.checked_sub(m.1)?);
        Some(Self {
            mine: Block::new(mine).ok()?,
            theirs: Block::new(theirs).ok()?,
            at,
        })
    }

    /// The canonical placement that explains where the peer sits.
    pub(crate) fn placement(&self) -> Option<Placement> {
        Placement::of(&self.mine, &self.theirs, self.at)
    }
}

/// A trusted, introduced peer with a shared Desk, ready to run.
pub struct Session {
    /// The cursor-routing engine for this device, built from the agreed Desk.
    pub engine: Engine,
    /// The sending half of the link: control messages and motion datagrams.
    pub tx: LinkTx,
    /// The receiving half of the link, read by the session's helper tasks.
    pub rx: LinkRx,
    /// This device's id, derived from its certificate fingerprint.
    pub me: PeerId,
    /// The peer's id, as it introduced itself in `Hello`.
    pub peer: PeerId,
    /// The peer's human-readable device name, shown in the UI.
    pub peer_name: String,
    /// The peer's operating system, which decides how keys are translated.
    pub peer_os: Os,
    /// The `FEATURE_*` bits the peer announced.
    pub peer_features: u64,
    /// The shared Desk both devices agreed on for this session.
    pub desk: Desk,
}

/// This device's monitors as announced: `monitors` (box-relative), or the whole `me` screen when empty.
fn own_block(me: &Me, monitors: Vec<Rect>) -> Result<Block, DaemonError> {
    let list = if monitors.is_empty() {
        vec![Rect::whole(me.width, me.height)]
    } else {
        monitors
    };
    Block::new(list).map_err(place_error)
}

/// Where a [`PlaceError`] is a [`DaemonError`]: a geometry fault as itself, a bad monitor list as [`DaemonError::BadMonitors`].
fn place_error(e: PlaceError) -> DaemonError {
    match e {
        PlaceError::Layout(l) => l.into(),
        _ => DaemonError::BadMonitors,
    }
}

/// The width and height of the box around `block`, which is at the origin.
fn box_size(block: &Block) -> (u32, u32) {
    let far = |edge: fn(&Rect) -> i64| u32::try_from(block.monitors().iter().map(edge).max().unwrap_or(0)).unwrap_or(0);
    (far(Rect::right), far(Rect::bottom))
}

/// Trusts a pinned peer, exchanges `Hello`, and then each side's monitors; nothing else is sent, so
/// the caller decides what Desk (if any) follows. The link stays whole.
///
/// Every device announces `FEATURE_ARRANGE` here, and the Hello size is the box around `monitors`
/// (the whole screen when empty), so the two cannot disagree. A peer without the bit, or that is
/// on another protocol version, is turned away naming its device. Pro and the Android TV come through
/// here too, so there is one rule and no exception.
///
/// # Errors
///
/// [`DaemonError::NeedsUpdate`] for a peer without the bit, [`DaemonError::BadMonitors`] when its monitors
/// are not a valid set or do not make the box its `Hello` announced, and the session and layout errors.
#[doc(hidden)]
pub async fn introduce(
    link: &mut Link,
    pinned: impl Fn(&Fingerprint) -> bool,
    me: &Me,
) -> Result<PeerHello, DaemonError> {
    introduce_with(link, pinned, me, Vec::new()).await
}

/// [`introduce`] announcing `monitors` (empty: the whole screen).
#[doc(hidden)]
pub async fn introduce_with(
    link: &mut Link,
    pinned: impl Fn(&Fingerprint) -> bool,
    me: &Me,
    monitors: Vec<Rect>,
) -> Result<PeerHello, DaemonError> {
    let mine = own_block(me, monitors)?;
    let (width, height) = box_size(&mine);
    let me = Me {
        width,
        height,
        features: me.features | FEATURE_ARRANGE,
        ..me.clone()
    };
    link.trust(pinned).map_err(SessionError::from)?;
    let mut peer = hello(link, &me).await?;
    // Version, OS, screen and features only: nothing the peer typed or copied is ever in a Hello.
    log::info(format_args!(
        "peer introduced: {} \"{}\", {}, screen {}x{}, protocol v{}, features {:#x}",
        log::short_id(&peer.id),
        peer.name,
        peer.os.id(),
        peer.width,
        peer.height,
        overdesk_proto::PROTOCOL_VERSION,
        peer.features
    ));
    if peer.features & FEATURE_ARRANGE == 0 {
        link.close(CloseReason::Other);
        return Err(DaemonError::NeedsUpdate { name: peer.name });
    }
    let list = overdesk_net::session::monitors(link, mine.monitors()).await?;
    let theirs = Block::new(list).map_err(place_error)?;
    if box_size(&theirs) != (peer.width, peer.height) {
        return Err(DaemonError::BadMonitors);
    }
    peer.monitors = theirs.monitors().to_vec();
    Ok(peer)
}

/// How long [`establish`] may take in all once the link is up (the `Hello` exchange and the Desk).
const ESTABLISH_TIMEOUT: Duration = Duration::from_secs(SETUP_TIMEOUT.as_secs() * 2);

/// Trusts a pinned peer, exchanges `Hello` and monitors (see [`introduce`]), refuses an Android TV peer
/// (a Pro feature), agrees on one Desk (the dialer authors it from `place`, a side or a saved placement; the listener validates it
/// with `adopt_desk`, which checks every rule of a Desk), and splits the link. A peer that stalls (say, never sends the Desk) ends it with [`SessionError::TimedOut`]
/// after twice [`SETUP_TIMEOUT`]. With an embedder's [`Admit`] hook, it runs after `Hello` and
/// before anything else is decided about the peer (the time limit covers it); a refusal is
/// [`DaemonError::Refused`]. `monitors` are this device's real monitors, box-relative, as announced to
/// the peer; empty means the screen is one monitor.
pub async fn establish(
    link: Link,
    pinned: impl Fn(&Fingerprint) -> bool,
    me: &Me,
    place: impl Into<Arrangement>,
    admit: Option<&dyn Admit>,
    monitors: Vec<Rect>,
) -> Result<Session, DaemonError> {
    tokio::time::timeout(
        ESTABLISH_TIMEOUT,
        establish_inner(link, pinned, me, place.into(), admit, monitors),
    )
    .await
    .unwrap_or(Err(SessionError::TimedOut.into()))
}

/// [`establish`] without the time limit.
async fn establish_inner(
    mut link: Link,
    pinned: impl Fn(&Fingerprint) -> bool,
    me: &Me,
    place: Arrangement,
    admit: Option<&dyn Admit>,
    monitors: Vec<Rect>,
) -> Result<Session, DaemonError> {
    let peer = introduce_with(&mut link, pinned, me, monitors.clone()).await?;
    if let Some(admit) = admit {
        let fingerprint = link.peer_fingerprint();
        if let Err(why) = admit.admit(&mut link, &peer, &fingerprint).await {
            link.close(why);
            return Err(DaemonError::Refused(why));
        }
    }
    // An Android TV is not shared a Desk with in this edition.
    if peer.os == Os::Android {
        link.close(CloseReason::NeedsPro);
        return Err(DaemonError::NeedsPro);
    }
    let mine = peer_id(&link.local_fingerprint());
    let (ours, theirs) = (
        own_block(me, monitors)?,
        Block::new(peer.monitors.clone()).map_err(place_error)?,
    );
    let desk = match link.role() {
        Role::Dialer => {
            let placement = place.resolve(&ours, &theirs);
            let desk = desk_for(mine, peer.id, &ours, &theirs, placement, None).map_err(place_error)?;
            link.send_control(&Control::Desk(desk.clone()))
                .await
                .map_err(SessionError::from)?;
            desk
        }
        Role::Listener => {
            let Control::Desk(incoming) = link.recv_control().await.map_err(SessionError::from)? else {
                return Err(DaemonError::UnexpectedMessage);
            };
            // An honest dialer authors version 1; a counter near the top would make every later Desk of ours lose.
            if incoming.version > MAX_VERSION_JUMP {
                return Err(DaemonError::DeskJump);
            }
            adopt_desk(incoming, (mine, &ours), (peer.id, &theirs))?
        }
    };
    let engine = Engine::new((mine, me.os), (peer.id, peer.os), &desk)?;
    let (tx, rx) = link.split().map_err(SessionError::from)?;
    Ok(Session {
        engine,
        tx,
        rx,
        me: mine,
        peer: peer.id,
        peer_name: peer.name,
        peer_os: peer.os,
        peer_features: peer.features,
        desk,
    })
}

/// A Desk from `peer` that this device may adopt, or why not. Everything is checked, in this order:
/// the author is the peer; the screens are only this device's and the peer's; every screen is within
/// bounds; each computer's monitors are exactly as it announced them (`(id, block)` each; rigid, only
/// the box's place is the author's to choose); the two computers do not overlap; and a monitor of one
/// touches a monitor of the other, so the cursor can cross.
///
/// # Errors
///
/// [`DaemonError::DeskMismatch`] for the author or a reshaped computer, [`DaemonError::Layout`] for a third
/// computer, bounds or an overlap, [`DaemonError::DeskApart`] for computers that do not touch.
pub(crate) fn adopt_desk(incoming: Desk, me: (PeerId, &Block), peer: (PeerId, &Block)) -> Result<Desk, DaemonError> {
    if incoming.author != peer.0 {
        return Err(DaemonError::DeskMismatch);
    }
    let (mine, theirs) = desk_sides(&incoming, me.0, peer.0)?;
    mine.iter().chain(&theirs).try_for_each(check_rect)?;
    let rigid = |rects: &[Rect], block: &Block| Block::new(rects.to_vec()).is_ok_and(|b| b == *block);
    if !(rigid(&mine, me.1) && rigid(&theirs, peer.1)) {
        return Err(DaemonError::DeskMismatch);
    }
    if mine.iter().any(|a| theirs.iter().any(|b| a.overlaps(b))) {
        return Err(LayoutError::Overlap.into());
    }
    let touch = |a: &Rect, b: &Rect| {
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .any(|&(x, y)| a.adjacent(b, x, y))
    };
    if mine.iter().any(|a| theirs.iter().any(|b| touch(a, b))) {
        Ok(incoming)
    } else {
        Err(DaemonError::DeskApart)
    }
}

#[cfg(test)]
mod tests;
