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
        .filter(|c| !overdesk_proto::is_unsafe_char(*c))
        .take(max)
        .collect();
    kept.trim().to_owned()
}

#[cfg(test)]
mod tests;
