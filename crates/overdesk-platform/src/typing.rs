// SPDX-License-Identifier: AGPL-3.0-only
//! Typing a piece of text on this computer: the rules every adapter shares, pure and tested on
//! every OS. The adapters only send the keystrokes.

/// Most characters one call types; the rest is dropped.
pub(crate) const MAX_CHARS: usize = 64;

/// The part of `text` one call types: its first [`MAX_CHARS`] characters. Empty when it holds a
/// control character (`\n` and `\t` included): typing those would press keys and shortcuts, so the
/// whole text is refused. Enter and Tab come as keys of their own.
pub(crate) fn typed(text: &str) -> &str {
    if text.chars().any(char::is_control) {
        return "";
    }
    text.char_indices().nth(MAX_CHARS).map_or(text, |(end, _)| &text[..end])
}

/// `text` as UTF-16 units in chunks of at most `max` (at least 2), never cutting a surrogate pair.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn utf16_chunks(text: &str, max: usize) -> Vec<Vec<u16>> {
    let mut out: Vec<Vec<u16>> = Vec::new();
    let mut buf = [0u16; 2];
    for c in text.chars() {
        let units = c.encode_utf16(&mut buf);
        match out.last_mut() {
            Some(last) if last.len() + units.len() <= max => last.extend_from_slice(units),
            _ => out.push(units.to_vec()),
        }
    }
    out
}

#[cfg(test)]
mod tests;
