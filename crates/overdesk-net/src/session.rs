// SPDX-License-Identifier: AGPL-3.0-only
//! What runs on a fresh link: pairing for unknown peers, `Hello` for trusted ones.
//! An untrusted link only ever decodes `Pairing`, never `Control`.

use overdesk_proto::{Control, MAX_SCREEN_SIDE, Os, PROTOCOL_VERSION, Pairing, PeerId, Rect};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::pairing::{Dialer, Fingerprint, Listener, Nonce, PairError, PairKey, peer_id};
use crate::text::sanitize_name;
use crate::transport::{CloseReason, Link, NetError, Role};

/// Errors from the session handshakes run on a fresh link: pairing and `Hello`.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// The transport failed: the link closed, a frame was rejected, or the link is not
    /// trusted.
    #[error(transparent)]
    Net(#[from] NetError),
    /// The peer broke the pairing protocol: a message out of order, or a reveal that
    /// does not match its commitment. Treat it as a possible attack.
    #[error("pairing protocol: {0}")]
    Pairing(#[from] PairError),
    /// The exchange completed but at least one user rejected the code, or the peer hung up after
    /// its verdict while ours was still being asked. Nothing is pinned.
    #[error("pairing declined")]
    Declined,
    /// The peer hung up on purpose, with no verdict, while its code was on this screen, so nobody
    /// answered. Its address, not the user, is to blame.
    #[error("the peer hung up while the code was shown")]
    PeerGone,
    /// The peer's `Hello` names a protocol version other than ours.
    #[error("peer speaks protocol {theirs}, we speak {ours}")]
    VersionMismatch {
        /// The version this build speaks.
        ours: u16,
        /// The version the peer announced.
        theirs: u16,
        /// The peer's device name, made safe with [`sanitize_name`], so the notice can say which computer to update.
        name: String,
    },
    /// The peer's answer to our [`Control::Monitors`] was another message.
    #[error("expected Monitors")]
    NoMonitors,
    /// The peer id in the peer's `Hello` is not derived from the certificate it
    /// authenticated with, so it is trying to pass as another device.
    #[error("peer's Hello claims an id that does not match its certificate")]
    IdentityMismatch,
    /// The first control message from the peer was not `Hello`.
    #[error("expected Hello")]
    NoHello,
    /// Our own screen size is outside `1..=MAX_SCREEN_SIDE`, so no peer would accept it.
    #[error("this screen's size {width}x{height} cannot be announced")]
    OwnScreen {
        /// Our width.
        width: u32,
        /// Our height.
        height: u32,
    },
    /// Pairing or the `Hello` exchange did not finish within its time limit.
    #[error("handshake timed out")]
    TimedOut,
    /// The peer's `Hello` announces a screen whose width or height is outside 1..=65535.
    #[error("peer's Hello announces an impossible screen size {width}x{height}")]
    BadScreen {
        /// Announced width.
        width: u32,
        /// Announced height.
        height: u32,
    },
}

/// Covers the whole exchange including the user's answer, so a silent or stalled peer
/// cannot hold a connection (and a prompt) open; keep-alives defeat the idle timeout.
pub(crate) const PAIRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Limit on the code exchange (commit, nonce, reveal), which needs no human: a stranger that
/// completes TLS and then stalls must not hold the single pairing slot for [`PAIRING_TIMEOUT`].
/// Only the user's confirmation after it gets the long limit.
pub(crate) const EXCHANGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a user who declined waits for the peer to hang up, so the pairing slot frees quickly.
const DECLINE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Pause before a listener answers a stranger's commitment with its nonce, so a relay that only
/// wants to see codes cannot try many in a second.
const NONCE_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// 32 bytes from the operating system's CSPRNG, for one pairing attempt.
///
/// # Errors
///
/// Returns [`NetError::Io`] if the system RNG cannot be read; pairing never falls back
/// to a weaker source.
fn fresh_nonce() -> Result<Nonce, SessionError> {
    crate::secrets::random().ok_or_else(|| NetError::Io("system RNG unavailable".into()).into())
}

/// What a confirmed pairing leaves to keep: the peer to pin and the secret only the two devices share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paired {
    /// The peer's certificate fingerprint, to pin.
    pub fingerprint: Fingerprint,
    /// The pairing's key, to keep beside the pin (see [`PairKey`]).
    pub key: PairKey,
}

/// Runs the 6-digit pairing. `confirm` shows the code and returns the user's answer.
/// Returns the peer to pin (see [`Paired`]), only if both users confirmed. Protocol
/// failures close the link. A clean decline does not, because closing at once could discard our
/// `Reject` before the peer reads it: it waits up to `DECLINE_WAIT` for the peer to hang up, and
/// the caller drops the link.
///
/// The link is not trusted by this call: the caller pins the returned fingerprint and
/// then calls [`Link::trust`].
///
/// # Errors
///
/// Returns [`SessionError::Declined`] if either user rejects the code (or the peer hangs up after
/// its verdict while ours is asked),
/// [`SessionError::Pairing`] if the peer breaks the protocol (`Dangling` when a dialer saw the
/// code and then went silent or answered with anything but a reveal: a timeout, a connection that
/// ended without a close reason, a message out of order, or a frame that cannot be read),
/// `SessionError::TimedOut` after `PAIRING_TIMEOUT` overall or `EXCHANGE_TIMEOUT` for the
/// code exchange before the user is asked, and `SessionError::Net` if
/// the link fails.
pub async fn pair(link: &mut Link, confirm: impl AsyncFnOnce(u32) -> bool) -> Result<Paired, SessionError> {
    pair_timed(link, confirm, EXCHANGE_TIMEOUT, PAIRING_TIMEOUT).await
}

/// [`pair`] with explicit limits, for the tests.
///
/// # Errors
///
/// As for [`pair`], with [`SessionError::TimedOut`] after either limit.
#[cfg(any(test, feature = "test-keystore"))]
#[doc(hidden)]
pub async fn pair_with_limits(
    link: &mut Link,
    confirm: impl AsyncFnOnce(u32) -> bool,
    exchange: std::time::Duration,
    limit: std::time::Duration,
) -> Result<Paired, SessionError> {
    pair_timed(link, confirm, exchange, limit).await
}

/// [`pair`] with explicit limits: `exchange` for everything before the user is asked, `limit`
/// for the whole call including the user's answer.
async fn pair_timed(
    link: &mut Link,
    confirm: impl AsyncFnOnce(u32) -> bool,
    exchange: std::time::Duration,
    limit: std::time::Duration,
) -> Result<Paired, SessionError> {
    let result = tokio::time::timeout(limit, pair_inner(link, confirm, exchange))
        .await
        .unwrap_or(Err(SessionError::TimedOut));
    // Close on every failure except a decline, whose `Reject` must still reach the peer.
    if matches!(result, Err(ref e) if !matches!(e, SessionError::Declined)) {
        link.close(CloseReason::PairingFailed);
    }
    result
}

/// The pairing exchange itself, without the time limit or close-on-failure handling.
/// Both sides always send their own verdict and wait for the peer's, so neither pins
/// unless both users confirmed.
///
/// # Errors
///
/// As for [`pair`], except [`SessionError::TimedOut`].
async fn pair_inner(
    link: &mut Link,
    confirm: impl AsyncFnOnce(u32) -> bool,
    exchange: std::time::Duration,
) -> Result<Paired, SessionError> {
    let peer_fp = link.peer_fingerprint();
    let nonce = fresh_nonce()?;
    let sent_nonce = AtomicBool::new(false);
    let (code, key) = match tokio::time::timeout(exchange, exchange_code(link, nonce, &sent_nonce))
        .await
        .unwrap_or(Err(SessionError::TimedOut))
    {
        // The dialer has seen the code: going silent or sending anything but a reveal is a probe, not
        // a fault (an honest dialer reveals at once). A deliberate leave or a refusal is the peer
        // saying why, and it keeps its own error.
        Err(
            SessionError::TimedOut
            | SessionError::Pairing(PairError::Unexpected)
            | SessionError::Net(NetError::Closed(_) | NetError::Frame(_)),
        ) if sent_nonce.load(Relaxed) => {
            return Err(PairError::Dangling.into());
        }
        r => r?,
    };
    // A peer that declines hangs up soon after: the prompt here ends then instead of waiting for this user.
    let ok = tokio::select! {
        ok = confirm(code) => ok,
        () = link.gone() => return Err(hung_up(link).await),
    };
    link.send_pairing(&if ok { Pairing::Confirm } else { Pairing::Reject })
        .await?;
    if !ok {
        // The caller drops the link next, which discards a `Reject` not sent yet. A peer that read it hangs
        // up; its `Confirm` proves nothing, as it may have been here before. Its user may take their time.
        let _ = tokio::time::timeout(DECLINE_WAIT, link.gone()).await;
        return Err(SessionError::Declined);
    }
    let theirs = link.recv_pairing().await?;
    if theirs == Pairing::Confirm {
        Ok(Paired {
            fingerprint: peer_fp,
            key,
        })
    } else {
        Err(SessionError::Declined)
    }
}

/// Why the peer is gone while our user was being asked. Its verdict may have been sent before it hung
/// up and is still readable then: either one is a [`SessionError::Declined`] (an honest dialer that
/// confirmed and then gave up waiting, by its cancel or its own time limit, is no attacker). A
/// connection that ended without a close reason (a network blip) or the peer's own pairing time limit
/// stays a [`SessionError::Net`]; only another deliberate hang-up with no verdict is
/// [`SessionError::PeerGone`].
async fn hung_up(link: &mut Link) -> SessionError {
    match link.recv_pairing().await {
        Ok(Pairing::Reject | Pairing::Confirm) => SessionError::Declined,
        Err(e @ (NetError::Closed(_) | NetError::Refused(CloseReason::PairingFailed))) => e.into(),
        _ => SessionError::PeerGone,
    }
}

/// The commit, nonce and reveal messages, ending with the code both users are shown and the key.
///
/// # Errors
///
/// [`SessionError::Pairing`] for a broken protocol, [`SessionError::Net`] if the link fails.
/// `sent_nonce` is set once a listener's nonce (and so the code) has gone out.
///
/// The listener hashes its real certificate's fingerprint. A link it served the decoy certificate on
/// (pairing opened mid-handshake) so shows two different codes and fails safely.
async fn exchange_code(link: &mut Link, nonce: Nonce, sent_nonce: &AtomicBool) -> Result<(u32, PairKey), SessionError> {
    let (my_fp, peer_fp) = (link.local_fingerprint(), link.peer_fingerprint());
    Ok(match link.role() {
        Role::Dialer => {
            let (d, commit) = Dialer::new(nonce, my_fp, peer_fp);
            link.send_pairing(&commit).await?;
            let (reveal, code, key) = d.on_nonce(&link.recv_pairing().await?)?;
            link.send_pairing(&reveal).await?;
            (code, key)
        }
        Role::Listener => {
            // The fingerprints are passed in role order, so both sides hash the same input.
            let (l, reply) = Listener::new(nonce, peer_fp, my_fp).on_commit(&link.recv_pairing().await?)?;
            tokio::time::sleep(NONCE_DELAY).await;
            link.send_pairing(&reply).await?;
            sent_nonce.store(true, Relaxed);
            l.on_reveal(&link.recv_pairing().await?)?
        }
    })
}

/// What we announce in `Hello`.
#[derive(Debug, Clone)]
pub struct Me {
    /// Human-readable device name shown to the peer's user.
    pub name: String,
    /// Operating system of this device, so the peer can map keys and shortcuts.
    pub os: Os,
    /// Width of this device's screen in pixels.
    pub width: u32,
    /// Height of this device's screen in pixels.
    pub height: u32,
    /// `FEATURE_*` bits this device announces in `Hello`.
    pub features: u64,
}

impl Me {
    /// A device announcing no `FEATURE_*` bits; set [`Me::features`] after for any it has.
    #[must_use]
    pub fn new(name: impl Into<String>, os: Os, width: u32, height: u32) -> Self {
        Self {
            name: name.into(),
            os,
            width,
            height,
            features: 0,
        }
    }
}

/// What a peer announced in its `Hello`, after the checks of [`hello`]: its id matches its
/// certificate, its screen size is sane and its name is safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerHello {
    /// The peer's id.
    pub id: PeerId,
    /// The peer's device name, made safe with [`sanitize_name`].
    pub name: String,
    /// The peer's operating system.
    pub os: Os,
    /// The peer's screen width in pixels, within `1..=MAX_SCREEN_SIDE`.
    pub width: u32,
    /// The peer's screen height in pixels, within `1..=MAX_SCREEN_SIDE`.
    pub height: u32,
    /// The `FEATURE_*` bits the peer announced.
    pub features: u64,
    /// The peer's monitors as it announced them in [`monitors`], unchecked beyond the decode cap;
    /// empty from [`hello`] alone.
    pub monitors: Vec<Rect>,
}

/// Whether `side` is a width or height a `Hello` may carry.
fn side_ok(side: u32) -> bool {
    (1..=MAX_SCREEN_SIDE).contains(&side)
}

/// Limit on the whole `Hello` exchange, so a peer that completes pairing but never answers
/// cannot hold the link open.
pub(crate) const HELLO_TIMEOUT: std::time::Duration = crate::transport::SETUP_TIMEOUT;

/// Exchanges `Hello` with a trusted peer. Returns the peer's [`PeerHello`], whose `name` has been
/// made safe to show with `sanitize_name`. Bounded by `HELLO_TIMEOUT`; on timeout the
/// link is closed.
///
/// The peer id we announce is derived from our certificate, and the peer's is checked
/// against the certificate it authenticated with, so a pinned device cannot claim to be
/// another one.
///
/// # Errors
///
/// Returns [`SessionError::Net`] if the link is untrusted or fails,
/// [`SessionError::NoHello`] if the peer's first message is not `Hello`,
/// [`SessionError::VersionMismatch`] for another protocol version,
/// [`SessionError::OwnScreen`] if our own screen size is impossible, and
/// [`SessionError::IdentityMismatch`] for a forged peer id, [`SessionError::BadScreen`]
/// for a width or height outside 1..=65535, and [`SessionError::TimedOut`].
pub async fn hello(link: &mut Link, me: &Me) -> Result<PeerHello, SessionError> {
    hello_timed(link, me, HELLO_TIMEOUT).await
}

/// [`hello`] with an explicit time limit, for the tests.
///
/// # Errors
///
/// As for [`hello`], with [`SessionError::TimedOut`] after `limit`.
#[cfg(any(test, feature = "test-keystore"))]
#[doc(hidden)]
pub async fn hello_with_timeout(
    link: &mut Link,
    me: &Me,
    limit: std::time::Duration,
) -> Result<PeerHello, SessionError> {
    hello_timed(link, me, limit).await
}

/// [`hello`] with an explicit time limit.
async fn hello_timed(link: &mut Link, me: &Me, limit: std::time::Duration) -> Result<PeerHello, SessionError> {
    let r = tokio::time::timeout(limit, hello_inner(link, me))
        .await
        .unwrap_or(Err(SessionError::TimedOut));
    if matches!(r, Err(SessionError::TimedOut)) {
        link.close(CloseReason::HelloTimedOut);
    }
    r
}

/// The `Hello` exchange without the time limit.
async fn hello_inner(link: &mut Link, me: &Me) -> Result<PeerHello, SessionError> {
    if !side_ok(me.width) || !side_ok(me.height) {
        return Err(SessionError::OwnScreen {
            width: me.width,
            height: me.height,
        });
    }
    link.send_control(&Control::Hello {
        version: PROTOCOL_VERSION,
        peer: peer_id(&link.local_fingerprint()),
        name: me.name.clone(),
        os: me.os,
        width: me.width,
        height: me.height,
        features: me.features,
    })
    .await?;
    let Control::Hello {
        version,
        peer,
        name,
        os,
        width,
        height,
        features,
    } = link.recv_control().await?
    else {
        return Err(SessionError::NoHello);
    };
    if version != PROTOCOL_VERSION {
        return Err(SessionError::VersionMismatch {
            ours: PROTOCOL_VERSION,
            theirs: version,
            name: sanitize_name(&name),
        });
    }
    if peer != peer_id(&link.peer_fingerprint()) {
        return Err(SessionError::IdentityMismatch);
    }
    if !side_ok(width) || !side_ok(height) {
        return Err(SessionError::BadScreen { width, height });
    }
    Ok(PeerHello {
        id: peer,
        name: sanitize_name(&name),
        os,
        width,
        height,
        features,
        monitors: Vec::new(),
    })
}

/// Limit on the [`monitors`] exchange, so a peer that says `Hello` and then nothing cannot hold the link.
pub(crate) const MONITORS_TIMEOUT: std::time::Duration = crate::transport::SETUP_TIMEOUT;

/// Sends `mine` as [`Control::Monitors`] and returns the peer's list, which the decode caps at
/// [`overdesk_proto::MAX_MONITORS`] entries. Both sides send first, so neither waits on the other.
/// Bounded by `MONITORS_TIMEOUT`; on timeout the link is closed. Every version 2 peer does this right
/// after [`hello`].
///
/// # Errors
///
/// [`SessionError::Net`] if the link fails or the list is too long to decode, [`SessionError::NoMonitors`]
/// for any other message, [`SessionError::TimedOut`].
pub async fn monitors(link: &mut Link, mine: &[Rect]) -> Result<Vec<Rect>, SessionError> {
    monitors_timed(link, mine, MONITORS_TIMEOUT).await
}

/// [`monitors`] with an explicit time limit, for the tests.
///
/// # Errors
///
/// As for [`monitors`], with [`SessionError::TimedOut`] after `limit`.
#[cfg(any(test, feature = "test-keystore"))]
#[doc(hidden)]
pub async fn monitors_with_timeout(
    link: &mut Link,
    mine: &[Rect],
    limit: std::time::Duration,
) -> Result<Vec<Rect>, SessionError> {
    monitors_timed(link, mine, limit).await
}

/// [`monitors`] with an explicit time limit.
async fn monitors_timed(link: &mut Link, mine: &[Rect], limit: std::time::Duration) -> Result<Vec<Rect>, SessionError> {
    let exchange = async {
        link.send_control(&Control::Monitors { list: mine.to_vec() }).await?;
        match link.recv_control().await? {
            Control::Monitors { list } => Ok(list),
            _ => Err(SessionError::NoMonitors),
        }
    };
    let r = tokio::time::timeout(limit, exchange)
        .await
        .unwrap_or(Err(SessionError::TimedOut));
    if matches!(r, Err(SessionError::TimedOut)) {
        link.close(CloseReason::HelloTimedOut);
    }
    r
}

#[cfg(test)]
mod tests;
