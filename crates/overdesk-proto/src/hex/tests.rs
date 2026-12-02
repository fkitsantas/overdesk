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
