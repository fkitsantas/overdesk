use super::*;

#[test]
fn every_close_reason_round_trips_and_a_peers_words_are_other() {
    use CloseReason::Other;
    for (r, _) in CloseReason::TABLE {
        assert_eq!(CloseReason::from_code(r.code().as_bytes()), r);
    }
    // The wire texts are a protocol: an older peer reads these exact words, so they are pinned as literals.
    for (r, wire) in [
        (CloseReason::NotPaired, "not paired"),
        (CloseReason::Busy, "busy"),
        (CloseReason::NeedsPro, "needs pro"),
        (CloseReason::Leave, "bye"),
        (CloseReason::Disconnected, "disconnected"),
        (CloseReason::Forgotten, "forgotten"),
    ] {
        assert_eq!(r.code(), wire);
        assert_eq!(r.to_string(), wire);
        assert_eq!(CloseReason::from_code(wire.as_bytes()), r);
    }
    for words in [&b"Your bank needs you to click here."[..], b"", b"BYE", b"BUSY"] {
        assert_eq!(CloseReason::from_code(words), Other);
    }
}

#[test]
fn closed_reasons_are_made_safe_to_show() {
    assert_eq!(
        closed("bad\n\u{202e}reason\x1b[2J").to_string(),
        "connection closed: badreason[2J"
    );
    let long = closed("x".repeat(500)).to_string();
    assert_eq!(long.trim_start_matches("connection closed: ").chars().count(), 200);
}

#[test]
fn wrapped_errors_keep_their_text_under_their_kind() {
    assert!(matches!(tls("bad key"), NetError::Tls(t) if t == "bad key"));
    assert!(matches!(io(std::io::Error::other("no socket")), NetError::Io(t) if t == "no socket"));
}
