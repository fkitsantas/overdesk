#![no_main]
//! Motion datagrams and the sequence gate: round trip, and the gate against a plain model.
use libfuzzer_sys::fuzz_target;
use overdesk_proto::{SeqGate, decode_motion, encode_motion};

fuzz_target!(|data: &[u8]| {
    if let Some(m) = decode_motion(data) {
        // The encoding is canonical, so it may differ from odd-but-valid input; it must decode back.
        let enc = encode_motion(&m);
        assert_eq!(decode_motion(&enc), Some(m));
        assert!(enc.len() <= data.len());
    }
    // The same bytes as a run of sequence numbers against an i64 model of "ahead by 1..2^31".
    let mut gate = SeqGate::default();
    let mut last: Option<u32> = None;
    for c in data.chunks_exact(4) {
        let seq = u32::from_le_bytes(c.try_into().unwrap());
        let want = last.is_none_or(|l| {
            let d = (i64::from(seq) - i64::from(l)).rem_euclid(1 << 32);
            (1..1 << 31).contains(&d)
        });
        assert_eq!(gate.accept(seq), want);
        if want {
            last = Some(seq);
            assert!(!gate.accept(seq), "a duplicate is never accepted");
        }
    }
});
