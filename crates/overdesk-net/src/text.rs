// SPDX-License-Identifier: AGPL-3.0-only
//! Text that came from the network, made safe to show.

/// Longest device name kept, in characters; longer names are truncated.
const MAX_NAME_CHARS: usize = 64;

/// Removes control, invisible and direction-changing characters from a peer-supplied
/// device name, trims surrounding whitespace and keeps at most 64 characters; discovery uses it for
/// announced names too. A name of only spaces comes back empty, which callers treat as invalid.
pub fn sanitize_name(name: &str) -> String {
    sanitize(name, MAX_NAME_CHARS)
}

/// [`sanitize_name`] with a limit of `max` characters, for longer text such as a transport error.
pub(crate) fn sanitize(text: &str, max: usize) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !c.is_control() && !overdesk_proto::is_invisible(*c))
        .take(max)
        .collect();
    kept.trim().to_owned()
}

#[cfg(test)]
mod tests {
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
}
