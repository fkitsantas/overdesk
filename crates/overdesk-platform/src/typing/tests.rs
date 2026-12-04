use super::*;

#[test]
fn plain_text_is_one_run() {
    assert_eq!(pieces("héllo €✓"), vec![Piece::Text("héllo €✓".into())]);
}

#[test]
fn newline_and_tab_become_keys() {
    assert_eq!(
        pieces("a\nb\tc\n"),
        vec![
            Piece::Text("a".into()),
            Piece::Return,
            Piece::Text("b".into()),
            Piece::Tab,
            Piece::Text("c".into()),
            Piece::Return,
        ]
    );
}

#[test]
fn any_other_control_refuses_everything() {
    for bad in ["a\rb", "a\u{1b}b", "\u{0}", "ok\u{7f}", "x\u{85}"] {
        assert!(pieces(bad).is_empty(), "{bad:?}");
    }
}

#[test]
fn a_call_is_capped() {
    let long = "é".repeat(MAX_CHARS + 10);
    assert_eq!(pieces(&long), vec![Piece::Text("é".repeat(MAX_CHARS))]);
    let edge = format!("{}\n", "a".repeat(MAX_CHARS));
    assert_eq!(
        pieces(&edge),
        vec![Piece::Text("a".repeat(MAX_CHARS))],
        "the newline is the 65th"
    );
}

#[test]
fn utf16_chunks_fill_and_never_split_a_pair() {
    let flat: Vec<u16> = "ab😀c€".encode_utf16().collect();
    assert_eq!(flat.len(), 6);
    let chunks = utf16_chunks("ab😀c€", 3);
    assert_eq!(
        chunks,
        vec![flat[0..2].to_vec(), flat[2..5].to_vec(), flat[5..6].to_vec()]
    );
    assert!(chunks.iter().all(|c| c.len() <= 3));
    assert_eq!(
        utf16_chunks("abcd", 20),
        vec!["abcd".encode_utf16().collect::<Vec<_>>()]
    );
    assert_eq!(utf16_chunks("😀😀", 2).len(), 2);
    assert!(utf16_chunks("", 20).is_empty());
}
