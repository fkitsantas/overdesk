use super::*;

#[test]
fn a_peer_id_round_trips() {
    let id = crate::PeerId([0xab; 16]);
    assert_eq!(crate::PeerId::from_hex(&id.to_hex()), Some(id));
    assert_eq!(crate::PeerId::from_hex("ab"), None);
}

#[test]
fn unhex_accepts_only_hex_digits() {
    assert_eq!(unhex::<2>("0aFf"), Some([0x0a, 0xff]));
    assert_eq!(unhex::<2>("+a+f"), None, "a sign is not a digit");
    assert_eq!(unhex::<2>("0aé"), None);
    assert_eq!(unhex::<2>("0a"), None);
    assert_eq!(unhex_vec("0aFf00"), Some(vec![0x0a, 0xff, 0]));
    assert_eq!(unhex_vec("0aF"), None);
    assert_eq!(unhex_vec("+a"), None);
    assert_eq!(unhex_vec("zz"), None);
    assert_eq!(unhex_vec("é"), None);
    assert_eq!(unhex_vec(""), Some(vec![]));
}

#[test]
fn percent_encoding_keeps_unreserved_escapes_utf8_bytes_and_cuts_by_characters() {
    assert_eq!(percent_encode("aZ9-._~", usize::MAX), "aZ9-._~");
    assert_eq!(percent_encode("a&h=0#é ", usize::MAX), "a%26h%3D0%23%C3%A9%20");
    assert_eq!(
        percent_encode("éé", 1),
        "%C3%A9",
        "cut at a character, never mid-character"
    );
}
