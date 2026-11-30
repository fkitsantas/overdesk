// SPDX-License-Identifier: AGPL-3.0-only
//! Text that came from the network, made safe to show.

/// Longest device name kept, in characters; longer names are truncated.
const MAX_NAME_CHARS: usize = 64;

/// Removes control, invisible and direction-changing characters from a peer-supplied
/// device name, trims surrounding whitespace and keeps at most 64 characters; discovery uses it for
/// announced names too. A name of only spaces comes back empty, which callers treat as invalid.
pub fn sanitize_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !overdesk_proto::is_invisible(*c))
        .take(MAX_NAME_CHARS)
        .collect();
    kept.trim().to_owned()
}
