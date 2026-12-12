// SPDX-License-Identifier: AGPL-3.0-only
//! What can go wrong on a link, and the reasons a device gives when it closes one on purpose.

use quinn::{Connection, ConnectionError};

use overdesk_proto::FrameError;

/// Errors raised by the transport layer. Every failure that can be caused by the peer
/// maps to a variant here rather than a panic, so a hostile peer can at most end its
/// own connection.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// The connection or stream ended, timed out, or was closed by either side; the
    /// string carries the underlying reason for logs.
    #[error("connection closed: {0}")]
    Closed(String),
    /// The peer closed the connection on purpose (see [`Closer::leave`](super::Closer::leave)), as opposed to
    /// being lost to a timeout or the network.
    #[error("peer disconnected")]
    PeerLeft,
    /// The peer closed the connection because it forgot this device (see [`Closer::forget`](super::Closer::forget)).
    /// Only meaningful on a link whose peer is pinned: anyone can send the reason.
    #[error("peer forgot this device")]
    Forgotten,
    /// The peer closed the connection with a reason of the protocol ([`CloseReason`]). The
    /// peer's own words are never kept: an unknown reason is [`CloseReason::Other`].
    #[error("closed by the peer: {0}")]
    Refused(CloseReason),
    /// A frame could not be encoded or decoded, or exceeded its size limit.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The TLS configuration could not be built, or the peer's certificate was missing
    /// or unusable.
    #[error("tls setup: {0}")]
    Tls(String),
    /// A local I/O failure: binding the socket, starting a dial, reading the system RNG
    /// or touching the on-disk store.
    #[error("io: {0}")]
    Io(String),
    /// The operating system's key store (the macOS Keychain, the Secret Service, DPAPI) could not
    /// read or keep this device's key, or the certificate is there without its key: the one identity
    /// failure a locked or denied key store can cause, apart from a plain [`NetError::Io`] on the folder.
    #[error("key store: {0}")]
    KeyStore(String),
    /// Control or motion on a link whose peer is not pinned.
    #[error("peer is not trusted")]
    Untrusted,
    /// A dial to a paired device was answered with a certificate other than the pinned one, so the
    /// handshake was aborted: the device did not recognise the dial, or another device answered.
    #[error("not the paired device")]
    NotThePairedDevice,
}

/// Wraps any displayable error as [`NetError::Tls`], for use with `map_err`.
pub(super) fn tls(e: impl std::fmt::Display) -> NetError {
    NetError::Tls(e.to_string())
}

/// Wraps any displayable error as [`NetError::Io`], for use with `map_err`.
///
/// Extension API used by Overdesk Pro; Overdesk Pro's endpoint shares it.
#[doc(hidden)]
pub fn io(e: impl std::fmt::Display) -> NetError {
    NetError::Io(e.to_string())
}

/// Wraps any displayable error as [`NetError::Closed`], for use with `map_err`. The text can
/// carry a reason the peer chose, so it is made safe to show like a peer's device name, but
/// keeps up to 200 characters so quinn's diagnostics survive.
///
/// Extension API used by Overdesk Pro; Overdesk Pro's endpoint shares it.
#[doc(hidden)]
pub fn closed(e: impl std::fmt::Display) -> NetError {
    NetError::Closed(crate::text::sanitize(&e.to_string(), 200))
}

/// Why this device closed a link on purpose, as the peer learns it. It crosses the wire as a
/// short fixed code (see `CloseReason::code`) and the peer's own text is never shown to the
/// user, so a hostile peer cannot put words on this device's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// The dialed device does not know this one and is not open to pairing.
    NotPaired,
    /// The device is busy with another connection.
    Busy,
    /// The device reached is not the one that was expected at that address.
    UnexpectedPeer,
    /// Pairing failed or broke the protocol.
    PairingFailed,
    /// The `Hello` exchange did not finish in time.
    HelloTimedOut,
    /// The device only works with a computer running Overdesk Pro.
    NeedsPro,
    /// The device has pairing open but is refusing it for a while after declined codes.
    PairingPaused,
    /// The device is quitting or disconnecting on purpose; the peer sees [`NetError::PeerLeft`].
    Leave,
    /// The user of a computer disconnected this phone, which must not dial again by itself; the phone
    /// sees [`NetError::Refused`]. Only for phones (Overdesk Pro sends it): a computer gets
    /// [`CloseReason::Leave`], because an older one reads this as [`CloseReason::Other`] and dials again.
    Disconnected,
    /// The device has unpaired the peer; the peer sees [`NetError::Forgotten`].
    Forgotten,
    /// Any other reason, including every code this build does not know.
    Other,
}

impl CloseReason {
    /// Every reason with its wire text, the one table `code`, `from_code` and the tests read;
    /// [`CloseReason::Other`] is last, the one `from_code` falls back to.
    const TABLE: [(CloseReason, &'static str); 11] = [
        (CloseReason::NotPaired, "not paired"),
        (CloseReason::Busy, "busy"),
        (CloseReason::UnexpectedPeer, "unexpected peer"),
        (CloseReason::PairingFailed, "pairing failed"),
        (CloseReason::HelloTimedOut, "hello timed out"),
        (CloseReason::NeedsPro, "needs pro"),
        (CloseReason::PairingPaused, "pairing paused"),
        (CloseReason::Leave, "bye"),
        (CloseReason::Disconnected, "disconnected"),
        (CloseReason::Forgotten, "forgotten"),
        (CloseReason::Other, "other"),
    ];

    /// The one place a reason becomes its wire text.
    pub(super) fn code(self) -> &'static str {
        Self::TABLE
            .iter()
            .find(|(r, _)| *r == self)
            .map_or("other", |&(_, c)| c)
    }

    /// Closes `conn` with this reason, the one way every link close is made.
    pub(super) fn close(self, conn: &Connection) {
        conn.close(0u32.into(), self.code().as_bytes());
    }

    /// The one place wire bytes become a reason; anything unknown is [`CloseReason::Other`].
    fn from_code(code: &[u8]) -> Self {
        Self::TABLE
            .iter()
            .find(|(_, c)| c.as_bytes() == code)
            .map_or(CloseReason::Other, |&(r, _)| r)
    }
}

impl std::fmt::Display for CloseReason {
    /// A short phrase for logs, not for the user.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

/// Like [`closed`], but recognises a deliberate close by the peer.
pub(super) fn closed_on(conn: &Connection, e: impl std::fmt::Display) -> NetError {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(c)) if !c.reason.is_empty() => {
            match CloseReason::from_code(&c.reason) {
                CloseReason::Leave => NetError::PeerLeft,
                CloseReason::Forgotten => NetError::Forgotten,
                r => NetError::Refused(r),
            }
        }
        _ => closed(e),
    }
}

#[cfg(test)]
mod tests;
