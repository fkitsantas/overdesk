// SPDX-License-Identifier: AGPL-3.0-only
//! Typing a piece of text on this computer: the rules every adapter shares, pure and tested on
//! every OS. The adapters only send the keystrokes.

/// Most characters one call types. A peer's `KeyText` carries far fewer (the engine checks
/// its own cap), but other callers type longer pieces through the same injector. The number lives
/// in the wire crate so those callers can size their pieces to it.
pub(crate) const MAX_CHARS: usize = overdesk_proto::MAX_TYPED_CHARS;

/// The part of `text` one call types: all of it when it has at most [`MAX_CHARS`] characters and
/// each one passes the wire's `KeyText` rule ([`overdesk_proto::key_text_is_valid`]), else nothing.
/// So no caller can type control keys or hidden characters; modifiers the peer holds still apply,
/// as with its own key presses.
pub(crate) fn typed(text: &str) -> &str {
    let ok = |c: char| overdesk_proto::key_text_is_valid(c.encode_utf8(&mut [0; 4]));
    if text.chars().count() <= MAX_CHARS && text.chars().all(ok) {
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
