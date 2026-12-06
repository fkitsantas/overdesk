use super::*;

#[test]
fn plain_text_is_typed_whole() {
    assert_eq!(typed("héllo €✓"), "héllo €✓");
}

#[test]
fn any_control_refuses_everything() {
    for bad in ["a\nb", "a\tb", "a\rb", "a\u{1b}b", "\u{0}", "ok\u{7f}", "x\u{85}"] {
        assert_eq!(typed(bad), "", "{bad:?}");
    }
}

#[test]
fn a_call_is_capped() {
    let long = "é".repeat(MAX_CHARS + 10);
    assert_eq!(typed(&long), "é".repeat(MAX_CHARS));
    let edge = "a".repeat(MAX_CHARS);
    assert_eq!(typed(&edge), edge, "exactly the cap is kept whole");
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
