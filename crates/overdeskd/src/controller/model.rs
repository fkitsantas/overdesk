// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's vocabulary: what the UI sends ([`Command`]), what it renders ([`AppState`]),
//! and the plain data in between.

use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::Arc;

use overdesk_core::engine::Mode;
use overdesk_net::session::Me;
use overdesk_proto::{Os, PeerId};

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
    },
    /// Show `code`; the user answers with [`Command::AnswerCode`].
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

/// One screen of the shared Desk, named for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenView {
    /// The device name shown on the screen.
    pub name: String,
    /// The screen's left edge in Desk coordinates.
    pub x: i32,
    /// The screen's top edge in Desk coordinates.
    pub y: i32,
    /// The screen's width in pixels.
    pub w: u32,
    /// The screen's height in pixels.
    pub h: u32,
}

/// The two screens of a session: this device's and the peer's, side by side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskPair {
    /// This device's screen.
    pub me: ScreenView,
    /// The peer's screen.
    pub peer: ScreenView,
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
    /// Its name as last heard, or the start of its id if it has not been heard since this run began.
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
    /// The two screens of the session; `None` unless connected.
    pub desk: Option<DeskPair>,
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

/// Where the peer's screen sits relative to ours (the dialer decides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The peer's screen sits to the left of this device's screen.
    Left,
    /// The peer's screen sits to the right of this device's screen.
    Right,
}

impl Side {
    /// The word the side is saved as.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// The text was neither `left` nor `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownSide;

impl std::str::FromStr for Side {
    type Err = UnknownSide;

    fn from_str(s: &str) -> Result<Self, UnknownSide> {
        match s {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            _ => Err(UnknownSide),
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
        /// Where the other device's screen sits relative to this one.
        side: Side,
        /// The device this must turn out to be. The UI sets it when the user picked a
        /// nearby device shown as paired: mDNS is unauthenticated, so the dialed peer's
        /// fingerprint must match this id *and* be pinned, or the link is dropped.
        /// `None` means a first pairing or a typed address; the code check protects those.
        expect: Option<PeerId>,
    },
    /// The user's answer to whatever pairing code is showing: `true` if both screens match.
    /// Prefer [`Command::Answer`], which cannot land on a newer code than the one answered.
    AnswerCode(bool),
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
    /// Clears the [`AppState::notice`].
    DismissNotice,
    /// Forgets a paired device: any session with it ends, it is unpinned and it is not reconnected until paired again. Naming a device that is not paired is ignored.
    Forget(PeerId),
    /// Opens (for [`PAIRING_WINDOW`]) or closes pairing for devices that dial in.
    AllowPairing(bool),
}

/// How long "Pair a device" stays open for incoming devices.
pub const PAIRING_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

/// Why the controller could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The settings folder could not be opened, or the identity could not be loaded.
    #[error("could not open the settings folder: {0}")]
    Store(String),
    /// The listening socket could not be bound.
    #[error("could not listen for other devices: {0}")]
    Bind(String),
    /// The screen layout could not be set up (the monitors, or a saved arrangement that no longer fits).
    #[error("could not set up the screen layout: {0}")]
    Layout(String),
    /// Input capture or injection could not start (not allowed by the system, or the OS refused).
    #[cfg(any(target_os = "macos", windows, free_unix))]
    #[error("could not start keyboard and mouse sharing: {0}")]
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
mod tests {
    use super::*;

    #[test]
    fn a_side_round_trips_through_its_word() {
        for side in [Side::Left, Side::Right] {
            assert_eq!(side.as_str().parse(), Ok(side));
        }
        assert_eq!("up".parse::<Side>(), Err(UnknownSide));
    }

    #[test]
    fn only_a_live_attempt_counts_as_leaving() {
        let host = "10.0.0.1".to_owned();
        assert!(ends_attempt(&Phase::Connecting { host }));
        assert!(ends_attempt(&Phase::Pairing {
            peer: "x".into(),
            code: 1
        }));
        assert!(ends_attempt(&Phase::Connected {
            peer: PeerView {
                id: PeerId([0; 16]),
                name: String::new(),
                os: Os::Linux,
                features: 0,
            },
            mode: Mode::Local
        }));
        // Dismissing a finished attempt must not switch off auto-reconnect.
        assert!(!ends_attempt(&Phase::Idle));
        assert!(!ends_attempt(&Phase::Lost { peer: "x".into() }));
        assert!(!ends_attempt(&Phase::Error("x".into())));
    }
}
