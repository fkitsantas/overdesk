#![no_main]
//! Any bytes into the two wire decoders: no panic, and what decodes re-encodes and decodes equal.
use libfuzzer_sys::fuzz_target;
use overdesk_proto::{Control, LEN_PREFIX, MAX_FRAME_LEN, Pairing, decode_payload, encode_frame};

/// Decodes `data` as `T`; on success the re-encoded frame is within the cap, its prefix is its
/// payload length, and its payload decodes to the same message.
fn check<T>(data: &[u8])
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let Ok(m) = decode_payload::<T>(data) else { return };
    let frame = encode_frame(&m).expect("a decoded message re-encodes");
    let len = u32::from_be_bytes(frame[..LEN_PREFIX].try_into().unwrap()) as usize;
    assert_eq!(len, frame.len() - LEN_PREFIX);
    assert!(len <= MAX_FRAME_LEN);
    assert_eq!(decode_payload::<T>(&frame[LEN_PREFIX..]).unwrap(), m);
}

fuzz_target!(|data: &[u8]| {
    check::<Control>(data);
    check::<Pairing>(data);
});
