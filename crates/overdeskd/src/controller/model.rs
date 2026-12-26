// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's vocabulary: what the UI sends ([`Command`]), what it renders ([`AppState`]),
//! and the plain data in between.

use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::Arc;

use overdesk_core::arrange::{Block, Placement};
pub use overdesk_core::arrange::{Side, UnknownSide};
use overdesk_core::engine::Mode;
use overdesk_net::session::Me;
use overdesk_proto::{Os, PeerId, Rect};

use crate::Admit;

/// What the controller needs to start: where to keep state, where to listen, and who
/// this device is.
pub struct Config {
    /// The folder that holds this device's identity and its pinned peers.
    pub store_dir: PathBuf,
    /// The address to accept incoming connections on.
    pub listen: SocketAddrV4,
    /// This device's name, operating system and screen size, sent to every peer.
    pub me: Me,
    /// Whether to announce this device on the local network and list the others.
    pub discovery: bool,
    /// A generic hook that vets each peer after `Hello` and before the Desk (see [`Admit`]); `None`
    /// admits every pinned peer. Which `FEATURE_*` bits are announced is `me.features`. The Pro
    /// controller does not use this: it vets peers its own way.
    pub admit: Option<Arc<dyn Admit>>,
}

/// Where the controller is in its connection lifecycle; the UI picks its screen from this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Not connected and not trying to; ready for a [`Command::Connect`].
    Idle,
    /// Dialing another device.
    Connecting {
        /// The host being dialed, as text for the screen.
        host: String,
        /// The other device dialed us. Its identity is unknown until the handshake, so the screen
        /// must not borrow a name from discovery for `host`.
        inbound: bool,
    },
    /// Show `code`; the user answers with [`Command::Answer`].
    Pairing {
        /// The other device, by IP address (it has not introduced itself yet).
        peer: String,
        /// The six-digit code both screens must show.
        code: u32,
    },
    /// A session is running.
    Connected {
        /// The connected peer.
        peer: PeerView,
        /// Where the cursor is: on this device, driving the peer, or driven by it.
        mode: Mode,
    },
    /// The session ended because the peer went away; input is back on this device.
    Lost {
        /// The device name of the peer that was lost.
        peer: String,
    },
    /// Connecting, pairing or setting up the Desk failed, with a message for people.
    Error(String),
}

/// A connected peer, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerView {
    /// The peer's id.
    pub id: PeerId,
    /// The peer's device name.
    pub name: String,
    /// The peer's operating system.
    pub os: Os,
    /// The `FEATURE_*` bits the peer announced (a Mac says which pointing devices it has).
    pub features: u64,
}

/// One computer on the desk: its name and its monitors, rigid, as the UI draws them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockView {
    /// The computer's id.
    pub id: PeerId,
    /// The computer's name as shown.
    pub name: String,
    /// Its operating system, if known.
    pub os: Option<Os>,
    /// Its monitors in desk coordinates: this computer's own start at the origin, the other's are
    /// where they sit against them. At least one, at most 16, and none overlap.
    pub monitors: Vec<Rect>,
    /// Whether a session with it is running, so a move goes to it at once. A computer that is not
    /// online is drawn dimmed at its saved place, and moving it only saves the place.
    pub online: bool,
    /// Where it sits against this computer's monitors, in the canonical form
    /// ([`Placement::of`]); `None` for this computer itself.
    pub placement: Option<Placement>,
}

/// The desk the UI draws: this computer and at most one other. Always in this computer's frame: its
/// monitors keep the places the OS gave them, so the UI may hand them straight to
/// [`overdesk_core::arrange::Block::new`] and [`Placement::snap`] together with the other's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskView {
    /// This computer.
    pub me: BlockView,
    /// The other computer: the connected one, else (while idle) the one picked with
    /// [`Command::ShowDesk`], else the most recently connected one that has monitors saved. `None`
    /// when no paired computer has ever been connected.
    pub other: Option<BlockView>,
}

impl BlockView {
    /// A computer with `block` moved by `at`.
    pub(super) fn new(
        (id, name, os): (PeerId, String, Option<Os>),
        block: &Block,
        at: (i32, i32),
        online: bool,
        placement: Option<Placement>,
    ) -> Self {
        let moved = |r: &Rect| Rect {
            x: r.x.saturating_add(at.0),
            y: r.y.saturating_add(at.1),
            ..*r
        };
        Self {
            id,
            name,
            os,
            monitors: block.monitors().iter().map(moved).collect(),
            online,
            placement,
        }
    }
}

/// Another Overdesk computer seen on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyDevice {
    /// The device's name.
    pub name: String,
    /// The device's operating system.
    pub os: Os,
    /// Where to dial it; pass it to [`Command::Connect`].
    ///
    /// Only a hint: it comes from an unauthenticated announcement and is verified by the
    /// handshake when connecting (see `Command::Connect`'s `expect`).
    pub address: SocketAddrV4,
    /// The id the device announced; pass it as `expect` when connecting to a paired one.
    pub id: PeerId,
    /// Whether a pinned device has this id. Display only: the id is unauthenticated, so
    /// trust comes from the handshake, never from this flag.
    pub paired: bool,
}

/// A device this one is paired with, listed even when it cannot be reached now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    /// The device's id; pass it to [`Command::Forget`].
    pub id: PeerId,
    /// Its name as last heard (kept across restarts), or "A paired computer" ("A paired Mac" when its
    /// system is known) if none is saved.
    pub name: String,
    /// Whether it is in the nearby list now.
    pub online: bool,
    /// Its OS, as it said over an authenticated link (kept across restarts, so known while it is
    /// away), else as it announced on the network; `None` if neither has been heard.
    pub os: Option<Os>,
}

/// Everything the UI shows, published by the controller after every change.
/// The UI renders it and holds no connection state of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppState {
    /// This device's name.
    pub name: String,
    /// This device's operating system.
    pub os: Os,
    /// Where other devices can reach this one.
    pub address: Option<SocketAddrV4>,
    /// The current connection lifecycle phase.
    pub phase: Phase,
    /// The desk: while connected, the live one; otherwise the computer chosen as in [`DeskView::other`]
    /// at its saved place. `None` only until the controller first publishes it, or when this computer's monitors
    /// make no valid block; with no computer to show it is [`DeskView::other`] that is `None`.
    pub desk: Option<DeskView>,
    /// Whether unknown devices may currently start pairing with this one.
    pub pairing_open: bool,
    /// Other Overdesk computers on the network, sorted by name.
    pub nearby: Vec<NearbyDevice>,
    /// Every paired device, sorted by name, whether or not it is nearby or connected, so one
    /// that is switched off can still be forgotten ([`Command::Forget`]).
    pub paired: Vec<PairedDevice>,
    /// A problem worth telling the user that doesn't end the session; the UI shows it
    /// until dismissed.
    pub notice: Option<String>,
}

impl AppState {
    /// A fresh state for a device called `name` running `os`: idle, nothing nearby or paired.
    pub fn new(name: String, os: Os) -> Self {
        Self {
            name,
            os,
            address: None,
            phase: Phase::Idle,
            desk: None,
            pairing_open: false,
            nearby: Vec::new(),
            paired: Vec::new(),
            notice: None,
        }
    }
}

/// What the UI asks the controller to do. Commands are the controller's only input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Dial another device and, once trusted, share a Desk with it.
    Connect {
        /// The other device's address.
        address: SocketAddrV4,
        /// Where the other device's screen sits relative to this one, as the dialer authors the Desk;
        /// `None` for the placement saved for the computer that answers (the right if nothing is saved).
        side: Option<Side>,
        /// The device this must turn out to be. The UI sets it when the user picked a
        /// nearby device shown as paired: mDNS is unauthenticated, so the dialed peer's
        /// fingerprint must match this id *and* be pinned, or the link is dropped.
        /// `None` means a first pairing or a typed address; the code check protects those.
        expect: Option<PeerId>,
    },
    /// The user's answer to the pairing code `code`. Ignored if that code is no longer the
    /// one being asked about (a stale click must not confirm a newer pairing).
    Answer {
        /// The code the user was looking at.
        code: u32,
        /// `true` if both screens show it.
        matches: bool,
    },
    /// End the current session or attempt, or dismiss a result, and return to idle.
    Disconnect,
    /// Ends everything with a goodbye, before the process ends or is replaced; said once. With one session this
    /// does what [`Command::Disconnect`] does, and stops automatic reconnecting even when nothing was live.
    Quit,
    /// Clears the [`AppState::notice`].
    DismissNotice,
    /// Forgets a paired device: any session with it ends, it is unpinned and it is not reconnected until paired again. Naming a device that is not paired removes nothing, though an attempt aimed at no known device ends.
    Forget(PeerId),
    /// Moves a paired computer on the desk to `placement`, which must fit the two computers' monitors
    /// (what [`Placement::snap`] and [`Placement::step`] make does). While a session with it runs the
    /// new Desk is sent and applied on both; otherwise the place is saved, and is offered to the
    /// computer when it next connects. Ignored for a computer that is not paired, whose monitors are
    /// not known yet, or for a placement that does not fit.
    Arrange {
        /// The computer to move.
        peer: PeerId,
        /// Where it goes.
        placement: Placement,
    },
    /// Chooses which paired computer the idle desk shows (`None`: back to the most recent). Has no
    /// effect on a session in progress.
    ShowDesk(Option<PeerId>),
    /// Opens (for [`PAIRING_WINDOW`]) or closes pairing for devices that dial in.
    AllowPairing(bool),
}

/// How long "Pair a device" stays open for incoming devices.
pub const PAIRING_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

/// Why the controller could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The settings folder could not be opened, or the identity could not be loaded.
    #[error("Couldn't open the settings folder. {0}")]
    Store(String),
    /// The listening socket could not be bound.
    #[error("Couldn't listen for other devices. {0}")]
    Bind(String),
    /// The screen layout could not be set up (the monitors, or a saved arrangement that no longer fits).
    #[error("Couldn't set up the screen layout. {0}")]
    Layout(String),
    /// Input capture or injection could not start (not allowed by the system, or the OS refused).
    #[cfg(any(target_os = "macos", windows, free_unix))]
    #[error("Couldn't start keyboard and mouse sharing. {0}")]
    Input(#[from] crate::native::StartError),
}

/// Whether a Disconnect in `phase` ends a live attempt (and so means "do not redial"),
/// as opposed to dismissing a finished one.
pub fn ends_attempt(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Connecting { .. } | Phase::Pairing { .. } | Phase::Connected { .. }
    )
}

#[cfg(test)]
mod tests;
