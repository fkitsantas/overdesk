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

/// The code and key are on the wire between versions, so their bytes are fixed.
#[test]
fn the_code_and_key_bytes_are_pinned() {
    let (dn, ln) = ([3; 32], [4; 32]);
    assert_eq!(code(&dn, &ln, &DFP, &LFP), 96915);
    assert_eq!(
        overdesk_proto::hex::hex(pair_key(&dn, &ln, &DFP, &LFP).as_bytes()),
        "b919ffa36521bf3acf6dfe0ecf16180310cc1b769480d4b7505c95c6c30bb8d2"
    );
}
