// SPDX-License-Identifier: AGPL-3.0-only
//! Device identity and the 6-digit pairing exchange (ARCHITECTURE §7).
//!
//! Commit-then-reveal: the dialer commits to a fresh nonce before it sees the
//! listener's, so a man in the middle cannot grind keys or nonces until both screens
//! show the same code; it gets one guess in a million per attempt. The code also binds
//! both certificate fingerprints exactly as seen on this connection.

use overdesk_proto::{Pairing, PeerId};
use ring::digest::{Context, SHA256};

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
fn sha256(parts: &[&[u8]]) -> [u8; 32] {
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
mod tests {
    use super::*;

    const DFP: Fingerprint = [0xD1; 32];
    const LFP: Fingerprint = [0x11; 32];

    /// Runs a full exchange and returns (dialer code, listener code).
    fn run(dn: Nonce, ln: Nonce) -> (u32, u32) {
        let ((dcode, _), (lcode, _)) = run_keys(dn, ln);
        (dcode, lcode)
    }

    /// Runs a full exchange and returns (dialer code and key, listener code and key).
    fn run_keys(dn: Nonce, ln: Nonce) -> ((u32, PairKey), (u32, PairKey)) {
        let (d, commit) = Dialer::new(dn, DFP, LFP);
        let (l, nonce) = Listener::new(ln, DFP, LFP).on_commit(&commit).unwrap();
        let (reveal, dcode, dkey) = d.on_nonce(&nonce).unwrap();
        ((dcode, dkey), l.on_reveal(&reveal).unwrap())
    }

    #[test]
    fn both_sides_show_the_same_six_digit_code() {
        let (d, l) = run([1; 32], [2; 32]);
        assert_eq!(d, l);
        assert!(d < 1_000_000);
    }

    #[test]
    fn both_sides_derive_the_same_key_and_an_outsider_with_the_certificates_cannot() {
        let ((_, d), (_, l)) = run_keys([1; 32], [2; 32]);
        assert_eq!(d, l);
        assert_ne!(d, run_keys([3; 32], [2; 32]).0.1, "a new exchange, a new key");
        assert_ne!(d, run_keys([1; 32], [4; 32]).0.1);
        // Everything an outsider has: both fingerprints (every dialer is handed them), but no nonce.
        for guess in [[0; 32], DFP, LFP, [1; 32], [2; 32]] {
            assert_ne!(d, pair_key(&guess, &guess, &DFP, &LFP));
        }
        assert_ne!(
            pair_key(&[1; 32], &[2; 32], &DFP, &LFP),
            pair_key(&[1; 32], &[2; 32], &LFP, &DFP),
            "roles matter"
        );
        assert_eq!(format!("{d:?}"), "PairKey(..)", "the secret is never printed");
    }

    #[test]
    fn fresh_nonces_give_fresh_codes() {
        assert_ne!(run([1; 32], [2; 32]).0, run([3; 32], [2; 32]).0);
        assert_ne!(run([1; 32], [2; 32]).0, run([1; 32], [4; 32]).0);
    }

    #[test]
    fn code_binds_both_fingerprints_and_roles() {
        let base = code(&[1; 32], &[2; 32], &DFP, &LFP);
        assert_ne!(base, code(&[1; 32], &[2; 32], &[0xEE; 32], &LFP));
        assert_ne!(base, code(&[1; 32], &[2; 32], &DFP, &[0xEE; 32]));
        assert_ne!(base, code(&[1; 32], &[2; 32], &LFP, &DFP), "roles swapped");
    }

    #[test]
    fn reveal_not_matching_commit_is_rejected() {
        let (_d, commit) = Dialer::new([1; 32], DFP, LFP);
        let (l, _) = Listener::new([2; 32], DFP, LFP).on_commit(&commit).unwrap();
        assert_eq!(
            l.on_reveal(&Pairing::Reveal { nonce: [9; 32] }),
            Err(PairError::BadReveal)
        );
    }

    #[test]
    fn commit_made_for_another_dialer_fingerprint_is_rejected() {
        // A relay that replays a commit across connections cannot get it accepted.
        let (_d, commit) = Dialer::new([1; 32], [0xEE; 32], LFP);
        let (l, _) = Listener::new([2; 32], DFP, LFP).on_commit(&commit).unwrap();
        assert_eq!(
            l.on_reveal(&Pairing::Reveal { nonce: [1; 32] }),
            Err(PairError::BadReveal)
        );
    }

    #[test]
    fn wrong_kind_of_message_is_rejected_at_every_step() {
        let (d, commit) = Dialer::new([1; 32], DFP, LFP);
        let reveal = Pairing::Reveal { nonce: [1; 32] };
        assert!(matches!(
            Listener::new([2; 32], DFP, LFP).on_commit(&reveal),
            Err(PairError::Unexpected)
        ));
        assert_eq!(d.on_nonce(&commit).err(), Some(PairError::Unexpected));
        let (l, _) = Listener::new([2; 32], DFP, LFP).on_commit(&commit).unwrap();
        assert_eq!(l.on_reveal(&commit), Err(PairError::Unexpected));
    }

    #[test]
    fn peer_id_is_fingerprint_prefix() {
        let fp = fingerprint(b"certificate bytes");
        assert_eq!(fp, fingerprint(b"certificate bytes"));
        assert_ne!(fp, fingerprint(b"other certificate"));
        assert_eq!(peer_id(&fp).0, fp[..16]);
    }

    #[test]
    fn a_reveal_replayed_into_a_new_attempt_is_rejected() {
        let (_d, commit) = Dialer::new([1; 32], DFP, LFP);
        let (l, _) = Listener::new([2; 32], DFP, LFP).on_commit(&commit).unwrap();
        let reveal = Pairing::Reveal { nonce: [1; 32] };
        assert!(l.on_reveal(&reveal).is_ok());
        // `on_reveal` consumed the first attempt; the same reveal opens no other commitment.
        let (_d2, commit2) = Dialer::new([5; 32], DFP, LFP);
        let (l2, _) = Listener::new([6; 32], DFP, LFP).on_commit(&commit2).unwrap();
        assert_eq!(l2.on_reveal(&reveal), Err(PairError::BadReveal));
    }
}
