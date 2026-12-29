// SPDX-License-Identifier: AGPL-3.0-only
//! The window's own form state: the address to dial, and Activate Pro while it waits for the browser.

use std::net::{Ipv4Addr, SocketAddrV4};

use std::io::Read;

use iced::Task;
use overdeskd::controller::{Command, DeskView};
use overdeskd::synergy::{self, NoMatch, Setup};
use overdeskd::{Placement, Side};

use super::moves::{Moves, Seats};
use super::sys::{lan_ip, parse_address};
use super::{ActivationStart, Message};

/// The "Enter an address instead" fallback.
pub(super) struct AddressForm {
    /// What the user has typed into the address field.
    pub(super) address: String,
    /// Whether the fallback is expanded.
    pub(super) open: bool,
    /// This computer's address on the local network, read when the fallback opens.
    pub(super) lan_ip: Option<Ipv4Addr>,
    /// Whether an extension declined the text as typed; cleared by the next edit.
    pub(super) declined: bool,
}

impl AddressForm {
    /// A closed form with nothing typed.
    pub(super) const fn new() -> Self {
        Self {
            address: String::new(),
            open: false,
            lan_ip: None,
            declined: false,
        }
    }

    /// Expands or collapses the fallback.
    pub(super) fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.lan_ip = lan_ip(); // read when opened, not on every frame
        }
    }

    /// The address typed, if it is one that can be dialed.
    pub(super) fn target(&self) -> Option<SocketAddrV4> {
        parse_address(&self.address)
    }
}

/// "Import a Synergy, Deskflow, Barrier or Input Leap setup": the path typed, and what the last import said.
#[derive(Default)]
pub(super) struct ImportForm {
    /// The path of the setup file, as typed.
    pub(super) path: String,
    /// What the last import did or why it did not, shown in a live line until the next one.
    pub(super) said: String,
}

/// The first of `side` against any monitor of this computer where the other computer's first monitor fits.
fn fitting(desk: &DeskView, side: Side) -> Option<Placement> {
    let other = desk.other.as_ref()?;
    (0..desk.me.monitors.len())
        .filter_map(|mine| u8::try_from(mine).ok())
        .map(|mine| Placement {
            mine,
            side,
            theirs: 0,
            offset: 0,
        })
        .find(|&p| desk.place(other.id, p).is_some())
}

/// The words of a setup that did not fit.
const fn why(no: &NoMatch) -> &'static str {
    match no {
        NoMatch::NoMe => "No screen in the file has the name of this computer.",
        NoMatch::NoOther => "No screen in the file has the name of the other computer.",
        NoMatch::NoLink => "The file does not link this computer and the other one.",
    }
}

impl ImportForm {
    /// The typed path, when there is another computer to place and something is typed; else
    /// [`ImportForm::said`] says which is missing.
    pub(super) fn request(&mut self, desk: &DeskView) -> Option<String> {
        let path = self.path.trim().trim_matches('"');
        let missing = if desk.other.is_none() {
            "There is no other computer on the desk yet."
        } else if path.is_empty() {
            "Type the path of the setup file first."
        } else {
            return Some(path.to_owned());
        };
        missing.clone_into(&mut self.said);
        None
    }

    /// Arranges the desk's other computer on the side the setup in `file` (from [`read_file`]) gives, as the
    /// Move button would. The command to send, when it fits; what happened is in [`ImportForm::said`].
    pub(super) fn finish(
        &mut self,
        desk: &DeskView,
        me: &str,
        file: Result<Vec<u8>, String>,
        moves: &mut Moves,
    ) -> Option<Command> {
        let other = desk.other.as_ref()?;
        match file.and_then(|bytes| placed(&bytes, desk, me, &other.name)) {
            Ok((placement, said)) => {
                let command = moves.arranged(desk, other.id, placement);
                self.said = said;
                Some(command)
            }
            Err(e) => {
                self.said = e;
                None
            }
        }
    }
}

/// The bytes of the setup file at `path`, up to one over the parser's limit. It can block for as long as a
/// network share takes to give up, so it never runs on the window's thread.
pub(super) fn read_file(path: &str) -> Result<Vec<u8>, String> {
    // A pipe or device would never end; only a plain file is read.
    if !std::fs::metadata(path).map_err(unread)?.is_file() {
        return Err(unread("it is not a file"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(synergy::MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(unread)?;
    Ok(bytes)
}

/// The sentence for a setup file that could not be read.
pub(super) fn unread(why: impl std::fmt::Display) -> String {
    format!("The file could not be read: {why}.")
}

/// Where the setup in `bytes` puts `other`, and the sentence that says which names matched and which were left out.
fn placed(bytes: &[u8], desk: &DeskView, me: &str, other: &str) -> Result<(Placement, String), String> {
    let setup: Setup = synergy::parse(bytes).map_err(|e| e.to_string())?;
    let found = setup.place(me, other).map_err(|n| why(&n).to_owned())?;
    let placement = fitting(desk, found.side).ok_or("The other computer does not fit on that side of this one.")?;
    let mut said = format!("Matched {me} and {other}.");
    if !found.ignored.is_empty() {
        said += &format!(" Ignored: {}.", found.ignored.join(", "));
    }
    Ok((placement, said))
}

/// The licence row of the official build.
#[derive(Default)]
pub(super) enum Activation {
    /// Nothing started.
    #[default]
    Idle,
    /// Waiting for the browser; dropping this stops the wait.
    Waiting {
        /// The page's address, always shown with a way to copy it: a browser that starts and then cannot open it
        /// (no default handler) reports nothing back, and the wait goes on.
        link: String,
        /// Whether the link was copied, which a live line says.
        copied: bool,
        /// Whether a Cancel was refused because the licence is being saved: the row says so and Cancel is off.
        saving: bool,
        /// Aborts the wait when dropped.
        _wait: iced::task::Handle,
    },
    /// The last activation failed, with a sentence for the user, until the next attempt.
    Failed(String),
    /// Pro was activated in this run (applies after a restart).
    Activated,
}

impl Activation {
    /// Waits for the licence of an Activate Pro that `started`: opens the browser page first.
    pub(super) fn start(&mut self, started: ActivationStart) -> Task<Message> {
        // No page: the activation could not start, and its reason is already on the way.
        if started.url.is_empty() {
            *self = Self::Idle;
            return Task::perform(started.done, Message::Activated);
        }
        if let Err(e) = super::sys::open(&started.url) {
            overdesk_proto::log::warn(format_args!("the browser could not be opened: {e}"));
        }
        let (task, handle) = Task::perform(started.done, Message::Activated).abortable();
        // Replacing a wait drops it, which aborts it.
        *self = Self::Waiting {
            link: started.url,
            copied: false,
            saving: false,
            _wait: handle.abort_on_drop(),
        };
        task
    }

    /// Notes that the link was copied.
    pub(super) fn copied(&mut self) {
        if let Self::Waiting { copied, .. } = self {
            *copied = true;
        }
    }

    /// Notes that the licence is being saved, so the wait can no longer be cancelled.
    pub(super) fn saving(&mut self) {
        if let Self::Waiting { saving, .. } = self {
            *saving = true;
        }
    }

    /// Stops waiting (the browser page, if approved later, is simply never collected).
    pub(super) fn cancel(&mut self) {
        if matches!(self, Self::Waiting { .. }) {
            *self = Self::Idle;
        }
    }

    /// The wait ended with the licensed email or why not.
    pub(super) fn finish(&mut self, result: Result<String, String>) {
        *self = match result {
            Ok(_) => Self::Activated,
            Err(e) => Self::Failed(e),
        };
    }
}

#[cfg(test)]
mod tests;
