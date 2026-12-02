// SPDX-License-Identifier: AGPL-3.0-only
//! Lower-case hex for identifiers (fingerprints, peer ids, keys): the one encoding every crate uses.

use std::fmt::Write;

/// Lower-case hex of `bytes`: two characters per byte.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(2 * bytes.len()), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // writing to a String cannot fail
        s
    })
}

/// Inverse of [`hex`]. `None` for any length other than `2 * N` or a non-hex character
/// (so a malformed line never panics on a slice boundary).
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N {
        return None; // before allocating anything for a hostile long line
    }
    unhex_vec(s)?.try_into().ok()
}

/// Inverse of [`hex`] for any even length. `None` for an odd length or a non-hex character.
pub fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests;
