// SPDX-License-Identifier: AGPL-3.0-only
//! Typing a piece of text on this computer: the rules every adapter shares, pure and tested on
//! every OS. The adapters only send the keystrokes.

/// The part of `text` one call types: all of it when it is valid `KeyText`
/// ([`overdesk_proto::key_text_is_valid`]), else nothing. The wire rule is the one rule, so a caller
/// that skips the engine still cannot type control keys, shortcuts or hidden characters.
pub(crate) fn typed(text: &str) -> &str {
    if overdesk_proto::key_text_is_valid(text) {
        text
    } else {
        ""
    }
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
