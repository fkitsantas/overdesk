// SPDX-License-Identifier: AGPL-3.0-only
//! Reads the text setup that Synergy, Deskflow, Barrier and Input Leap keep for a shared desk, to pre-arrange
//! Overdesk's. Only the plain format those programs document is read (sections `screens`, `aliases`, `links`
//! between `section: name` and `end`, one `direction = screen` per link); no protocol is spoken and nothing is
//! kept but names and sides. The file is untrusted: it is capped, never trusted to be text, and every fault is
//! an error with a line number, never a panic.

use std::fmt;

use crate::arrange::Side;

/// The most bytes read from a setup file; real ones are a few hundred.
pub const MAX_BYTES: usize = 128 * 1024;

/// The most bytes in a screen or alias name; a name is copied into every alias and link that uses it.
pub const MAX_NAME_BYTES: usize = 255;

/// The most screens read from a setup file.
pub const MAX_SCREENS: usize = 64;

/// The most aliases, and the most links, read from a setup file.
pub const MAX_ENTRIES: usize = 1024;

/// Why a setup file could not be read.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The file is longer than [`MAX_BYTES`].
    TooBig,
    /// The file is not UTF-8 text.
    NotText,
    /// A line, counted from 1, is not in the documented format or goes past a limit on names or entries.
    Malformed(usize),
    /// No screen is named in the file.
    NoScreens,
}

/// A plain sentence for a person.
impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooBig => write!(f, "The file is too big to be a setup file."),
            Self::NotText => f.write_str("The file is not a text file."),
            Self::Malformed(n) => write!(f, "Line {n} is not in the format of a setup file."),
            Self::NoScreens => f.write_str("The file names no screens."),
        }
    }
}

impl std::error::Error for ImportError {}

/// One link: the screen `to` lies on `side` of the screen `from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The screen the link is set on.
    pub from: String,
    /// Where `to` lies, seen from `from`.
    pub side: Side,
    /// The screen on that side.
    pub to: String,
}

/// A setup: its screens, their other names, and the links between them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// The screens, in file order.
    pub screens: Vec<String>,
    /// Pairs of (other name, screen).
    pub aliases: Vec<(String, String)>,
    /// The links, in file order.
    pub links: Vec<Link>,
}

/// What matching a setup to this computer and another found.
#[derive(Debug, PartialEq, Eq)]
pub struct Matched {
    /// Where the other computer sits, seen from this one.
    pub side: Side,
    /// The screens of the setup that were neither of the two, which are left out.
    pub ignored: Vec<String>,
}

/// Why a setup does not fit this computer and the other.
#[derive(Debug, PartialEq, Eq)]
pub enum NoMatch {
    /// No screen or alias is named like this computer.
    NoMe,
    /// No screen or alias is named like the other computer.
    NoOther,
    /// Both are named but no link joins them.
    NoLink,
}

/// Which side of the screen `name` a link in the file means; `None` for any other word.
fn direction(word: &str) -> Option<Side> {
    Some(match word.to_ascii_lowercase().as_str() {
        "left" => Side::Left,
        "right" => Side::Right,
        "up" => Side::Above,
        "down" => Side::Below,
        _ => return None,
    })
}

/// `name` without a trailing `(from,to)` percentage range, trimmed.
fn bare(name: &str) -> &str {
    name.split('(').next().unwrap_or("").trim()
}

/// `line` up to a comment: a `#` that starts it or follows a blank, so one inside a value stays.
fn uncommented(line: &str) -> &str {
    let cut = line
        .char_indices()
        .find(|&(i, c)| c == '#' && line[..i].chars().next_back().is_none_or(char::is_whitespace));
    cut.map_or(line, |(i, _)| &line[..i])
}

/// The opposite side.
const fn facing(s: Side) -> Side {
    match s {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
        Side::Above => Side::Below,
        Side::Below => Side::Above,
    }
}

/// Reads a setup file's bytes.
///
/// # Errors
/// [`ImportError`] when the file is too long, is not text, has a line outside the format, or names no screen.
/// Sections other than screens, aliases and links, and the options inside screens, are skipped.
pub fn parse(bytes: &[u8]) -> Result<Setup, ImportError> {
    if bytes.len() > MAX_BYTES {
        return Err(ImportError::TooBig);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ImportError::NotText)?;
    // Windows editors prefix a byte order mark; it is not part of the first line.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut setup = Setup::default();
    // The open section's name, and the screen whose block of lines is open in it.
    let mut section: Option<&str> = None;
    let mut block: Option<String> = None;
    for (i, raw) in text.lines().enumerate() {
        let (n, line) = (i + 1, uncommented(raw).trim());
        if line.is_empty() {
            continue;
        }
        let Some(open) = section else {
            let rest = line.strip_prefix("section:").ok_or(ImportError::Malformed(n))?;
            section = Some(rest.trim());
            block = None;
            continue;
        };
        if line == "end" {
            section = None;
            continue;
        }
        let known = matches!(open, "screens" | "aliases" | "links");
        if let Some(name) = line.strip_suffix(':').filter(|_| known) {
            let name = name.trim();
            if name.is_empty() || name.len() > MAX_NAME_BYTES {
                return Err(ImportError::Malformed(n));
            }
            if open == "screens" {
                if setup.screens.len() == MAX_SCREENS {
                    return Err(ImportError::Malformed(n));
                }
                setup.screens.push(name.to_owned());
            }
            block = Some(name.to_owned());
            continue;
        }
        match (open, &block) {
            ("aliases", Some(screen)) => {
                if line.len() > MAX_NAME_BYTES || setup.aliases.len() == MAX_ENTRIES {
                    return Err(ImportError::Malformed(n));
                }
                setup.aliases.push((line.to_owned(), screen.clone()));
            }
            ("aliases" | "links", None) => return Err(ImportError::Malformed(n)),
            ("links", Some(from)) => {
                let (key, to) = line.split_once('=').ok_or(ImportError::Malformed(n))?;
                let side = direction(bare(key)).ok_or(ImportError::Malformed(n))?;
                let to = bare(to);
                if to.is_empty() || to.len() > MAX_NAME_BYTES || setup.links.len() == MAX_ENTRIES {
                    return Err(ImportError::Malformed(n));
                }
                setup.links.push(Link {
                    from: from.clone(),
                    side,
                    to: to.to_owned(),
                });
            }
            _ => {} // options and unknown sections
        }
    }
    if section.is_some() {
        return Err(ImportError::Malformed(text.lines().count()));
    }
    if setup.screens.is_empty() {
        return Err(ImportError::NoScreens);
    }
    Ok(setup)
}

impl Setup {
    /// The screen that `name` is, by name or alias, ignoring case; `name` itself when the file does not know it.
    fn screen_of<'a>(&'a self, name: &'a str) -> &'a str {
        let known = |s: &&String| s.eq_ignore_ascii_case(name);
        let by_name = self.screens.iter().find(known);
        let by_alias = || self.aliases.iter().find(|(a, _)| a.eq_ignore_ascii_case(name));
        by_name
            .map(String::as_str)
            .or_else(|| by_alias().map(|a| a.1.as_str()))
            .unwrap_or(name)
    }

    /// Where `other` sits seen from `me`, by the names (or aliases) of the two computers, ignoring case. A link
    /// set on either screen counts. Every other screen of the file is reported as ignored.
    ///
    /// # Errors
    /// [`NoMatch`] when a name is not in the file or no link joins the two.
    pub fn place(&self, me: &str, other: &str) -> Result<Matched, NoMatch> {
        let in_file = |n: &str| {
            self.screens.iter().any(|s| s.eq_ignore_ascii_case(n))
                || self.aliases.iter().any(|(a, _)| a.eq_ignore_ascii_case(n))
        };
        if !in_file(me) {
            return Err(NoMatch::NoMe);
        }
        if !in_file(other) {
            return Err(NoMatch::NoOther);
        }
        let (me_s, other_s) = (self.screen_of(me), self.screen_of(other));
        // A link set on this computer wins over one turned round from the other's.
        let joins = |from: &str, to: &str, l: &Link| {
            self.screen_of(&l.from).eq_ignore_ascii_case(from) && self.screen_of(&l.to).eq_ignore_ascii_case(to)
        };
        let side = (self.links.iter())
            .find(|l| joins(me_s, other_s, l))
            .map(|l| l.side)
            .or_else(|| {
                self.links
                    .iter()
                    .find(|l| joins(other_s, me_s, l))
                    .map(|l| facing(l.side))
            });
        let ignored = self
            .screens
            .iter()
            .filter(|s| !s.eq_ignore_ascii_case(me_s) && !s.eq_ignore_ascii_case(other_s))
            .cloned()
            .collect();
        side.map(|side| Matched { side, ignored }).ok_or(NoMatch::NoLink)
    }
}

#[cfg(test)]
mod tests;
