// SPDX-License-Identifier: AGPL-3.0-only
//! Typing a piece of text on this computer: the rules every adapter shares, pure and tested on
//! every OS. The adapters only send the keystrokes.

/// Most characters one call types; the rest is dropped.
pub(crate) const MAX_CHARS: usize = 64;

/// Overdesk code of Enter.
pub(crate) const RETURN_KEY: u32 = 0x28;
/// Overdesk code of Tab.
pub(crate) const TAB_KEY: u32 = 0x2B;

/// One step of typing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Characters typed as they are.
    Text(String),
    /// The Enter key, for `\n`.
    Return,
    /// The Tab key, for `\t`.
    Tab,
}

/// The steps that type `text`, at most [`MAX_CHARS`] characters of it. Empty when it holds a control
/// character other than `\n` and `\t`: typing those would press shortcuts, so the whole text is refused.
pub(crate) fn pieces(text: &str) -> Vec<Piece> {
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut run = String::new();
    for c in text.chars().take(MAX_CHARS) {
        let key = match c {
            '\n' => Piece::Return,
            '\t' => Piece::Tab,
            _ => {
                run.push(c);
                continue;
            }
        };
        if !run.is_empty() {
            out.push(Piece::Text(std::mem::take(&mut run)));
        }
        out.push(key);
    }
    if !run.is_empty() {
        out.push(Piece::Text(run));
    }
    out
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
