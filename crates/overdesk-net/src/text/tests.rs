use super::sanitize_name;

#[test]
fn hostile_names_are_made_safe_to_show() {
    for (input, want) in [
        ("Mac mini", "Mac mini"),
        ("   ", ""),
        ("", ""),
        ("a\0b", "ab"),
        ("a\u{202E}b\u{200B}c\u{2066}", "abc"),
        ("a\nb\tc\u{7f}", "abc"),
        ("  padded  ", "padded"),
        ("\u{1F600} emoji", "\u{1F600} emoji"),
    ] {
        assert_eq!(sanitize_name(input), want, "{input:?}");
    }
    assert_eq!(sanitize_name(&"x".repeat(1000)).chars().count(), 64);
    assert_eq!(sanitize_name(&"\u{1F600}".repeat(100)).chars().count(), 64);
}

#[test]
fn sanitising_is_idempotent_and_is_not_a_path_filter() {
    // Names are only ever displayed, never used as paths; these pass through unchanged.
    for name in ["..", "/etc/passwd", "C:\\x", "CON", "NUL"] {
        assert_eq!(sanitize_name(name), name);
        assert_eq!(sanitize_name(&sanitize_name(name)), name);
    }
    assert_eq!(sanitize_name("trailing. "), "trailing.");
}
