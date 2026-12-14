// SPDX-License-Identifier: AGPL-3.0-only
//! Device identity and the 6-digit pairing exchange (ARCHITECTURE §7).
//!
//! Commit-then-reveal: the dialer commits to a fresh nonce before it sees the
//! listener's, so a man in the middle cannot grind keys or nonces until both screens
//! show the same code; it gets one guess in a million per attempt. The code also binds
//! both certificate fingerprints: each side hashes its own real one and the peer's as seen
//! on this connection, so a listener that served the decoy certificate (see
//! `transport::gate`) shows a different code and the pairing fails safely.

use aws_lc_rs::digest::{Context, SHA256};
use overdesk_proto::{Pairing, PeerId};

/// SHA-256 of a device certificate's DER encoding. This is the value that is pinned
/// after pairing and compared on every later connection; anyone holding the matching
/// private key is treated as that device.
pub type Fingerprint = [u8; 32];
/// 32 random bytes contributed by one side to a single pairing attempt. Must come from
/// a cryptographically secure RNG and must never be reused across attempts.
pub type Nonce = [u8; 32];

/// A secret both devices of one pairing derived from the exchange, which nobody who only saw the
/// certificates can compute. It is kept beside the pin and keys the rotating ids the pair announces
/// under (see `discovery::rid`); forgetting the peer deletes it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PairKey([u8; 32]);

impl PairKey {
    /// The key made of `bytes`, as read back from the store.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The key's bytes, for the store and for keying a hash.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for PairKey {
    /// Never prints the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairKey(..)")
    }
}

/// SHA-256 of a certificate's DER bytes.
pub fn fingerprint(cert_der: &[u8]) -> Fingerprint {
    sha256(&[cert_der])
}

/// SHA-256 over the concatenation of `parts` (fed in turn, not joined). Callers only pass a fixed-length domain
/// tag followed by fixed-length fields, so concatenation is unambiguous.
#[doc(hidden)] // for the Pro build, which hashes the same way
pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = Context::new(&SHA256);
    parts.iter().for_each(|p| ctx.update(p));
    ctx.finish().as_ref().try_into().expect("SHA-256 is 32 bytes")
}

/// Domain-separated so a commitment can never be reused as a code input.
fn commitment(nonce: &Nonce, dialer_fp: &Fingerprint) -> [u8; 32] {
    sha256(&[b"overdesk-pair-commit-v1", dialer_fp, nonce])
}

/// A device's stable id: the first 16 bytes of its certificate fingerprint.
pub fn peer_id(fp: &Fingerprint) -> PeerId {
    PeerId(fp[..16].try_into().expect("16 of 32 bytes"))
}

/// The pinned peer with permanent id `id` and its pairing key (none for a pin from before keys).
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn pin_of(pins: &crate::store::PinMap, id: PeerId) -> Option<(Fingerprint, Option<PairKey>)> {
    pins.iter()
        .find(|(fp, _)| peer_id(fp) == id)
        .map(|(fp, key)| (*fp, *key))
}

/// The code both users compare, `0..1_000_000`; display with `{:06}`.
pub fn code(dialer_nonce: &Nonce, listener_nonce: &Nonce, dialer_fp: &Fingerprint, listener_fp: &Fingerprint) -> u32 {
    let h = sha256(&[
        b"overdesk-pair-code-v1",
        dialer_fp,
        listener_fp,
        dialer_nonce,
        listener_nonce,
    ]);
    u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000
}

/// The key of this pairing. It hashes both nonces, which only the two devices (and nobody who merely
/// holds their certificates) saw inside the encrypted link, with both fingerprints in role order.
pub(crate) fn pair_key(
    dialer_nonce: &Nonce,
    listener_nonce: &Nonce,
    dialer_fp: &Fingerprint,
    listener_fp: &Fingerprint,
) -> PairKey {
    PairKey(sha256(&[
        b"overdesk-pair-key-v1",
        dialer_fp,
        listener_fp,
        dialer_nonce,
        listener_nonce,
    ]))
}

/// Protocol violations detected by the pairing state machines. Either one aborts the
/// attempt; neither reveals anything secret to the peer.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    /// The peer sent a message of the wrong kind for this step of the exchange.
    #[error("pairing message out of order")]
    Unexpected,
    /// The revealed nonce does not match the commitment.
    #[error("revealed nonce does not match the commitment")]
    BadReveal,
    /// The dialer committed and was sent our nonce, so it knows the code, but never revealed.
    /// An honest dialer reveals at once; a relay that only wants to see codes does not.
    #[error("the peer saw the code and never revealed its nonce")]
    Dangling,
}

/// The side that opened the connection, before the listener's nonce has arrived.
///
/// It committed to its nonce first and reveals it only after receiving the listener's,
/// so it cannot choose its nonce to steer the code. Each step consumes the state, so a
/// second nonce or a second reveal cannot be expressed.
pub(crate) struct Dialer {
    /// This side's secret nonce, hidden behind the commitment until the reveal.
    nonce: Nonce,
    /// This device's certificate fingerprint, as seen on this connection.
    dialer_fp: Fingerprint,
    /// The peer's certificate fingerprint, as seen on this connection.
    listener_fp: Fingerprint,
}

impl Dialer {
    /// Starts an attempt and returns the state together with the `Commit` message to
    /// send first.
    ///
    /// `nonce` must be fresh random bytes for every attempt.
    pub(crate) fn new(nonce: Nonce, dialer_fp: Fingerprint, listener_fp: Fingerprint) -> (Self, Pairing) {
        let commit = Pairing::Commit {
            digest: commitment(&nonce, &dialer_fp),
        };
        (
            Self {
                nonce,
                dialer_fp,
                listener_fp,
            },
            commit,
        )
    }

    /// Handles the listener's `Nonce`, returning the `Reveal` to send, the code to
    /// show and the pairing's key. The exchange is complete on this side.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::Unexpected`] if `msg` is not a `Nonce`.
    pub(crate) fn on_nonce(self, msg: &Pairing) -> Result<(Pairing, u32, PairKey), PairError> {
        let Pairing::Nonce { nonce: theirs } = msg else {
            return Err(PairError::Unexpected);
        };
        let shown = code(&self.nonce, theirs, &self.dialer_fp, &self.listener_fp);
        let key = pair_key(&self.nonce, theirs, &self.dialer_fp, &self.listener_fp);
        Ok((Pairing::Reveal { nonce: self.nonce }, shown, key))
    }
}

/// The side that accepted the connection, before the dialer's commitment has arrived.
///
/// It sends its nonce only after it holds the dialer's commitment, and checks the
/// reveal against that commitment before producing a code.
pub(crate) struct Listener {
    /// This side's nonce; sent in the clear once the commitment has arrived.
    nonce: Nonce,
    /// The peer's certificate fingerprint, as seen on this connection.
    dialer_fp: Fingerprint,
    /// This device's certificate fingerprint, as seen on this connection.
    listener_fp: Fingerprint,
}

/// The listener after it answered the dialer's `Commit`, waiting for the `Reveal`.
pub(crate) struct AwaitReveal {
    /// The listener this came from.
    listener: Listener,
    /// The dialer's commitment.
    commit: [u8; 32],
}

impl Listener {
    /// Starts an attempt that waits for the dialer's `Commit`.
    ///
    /// `nonce` must be fresh random bytes for every attempt.
    pub(crate) fn new(nonce: Nonce, dialer_fp: Fingerprint, listener_fp: Fingerprint) -> Self {
        Self {
            nonce,
            dialer_fp,
            listener_fp,
        }
    }

    /// Handles the dialer's `Commit`, returning the state that awaits the reveal and our
    /// `Nonce` to send.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::Unexpected`] if `msg` is not a `Commit`.
    pub(crate) fn on_commit(self, msg: &Pairing) -> Result<(AwaitReveal, Pairing), PairError> {
        let Pairing::Commit { digest } = msg else {
            return Err(PairError::Unexpected);
        };
        let reply = Pairing::Nonce { nonce: self.nonce };
        Ok((
            AwaitReveal {
                listener: self,
                commit: *digest,
            },
            reply,
        ))
    }
}

impl AwaitReveal {
    /// Handles the dialer's `Reveal`, returning the code to show and the pairing's key. Consumed either way,
    /// so a failed reveal cannot be retried on the same attempt.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::BadReveal`] if the revealed nonce does not open the
    /// commitment, and [`PairError::Unexpected`] if `msg` is not a `Reveal`.
    pub(crate) fn on_reveal(self, msg: &Pairing) -> Result<(u32, PairKey), PairError> {
        let Pairing::Reveal { nonce: theirs } = msg else {
            return Err(PairError::Unexpected);
        };
        let l = self.listener;
        // Not constant-time: the commitment is public, so timing leaks nothing secret.
        if commitment(theirs, &l.dialer_fp) != self.commit {
            return Err(PairError::BadReveal);
        }
        Ok((
            code(theirs, &l.nonce, &l.dialer_fp, &l.listener_fp),
            pair_key(theirs, &l.nonce, &l.dialer_fp, &l.listener_fp),
        ))
    }
}

#[cfg(test)]
mod tests;
