// SPDX-License-Identifier: AGPL-3.0-only
//! The window's own form state: the address to dial, and Activate Pro while it waits for the browser.

use std::net::{Ipv4Addr, SocketAddrV4};

use iced::Task;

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

/// The licence row of the official build.
#[derive(Default)]
pub(super) enum Activation {
    /// Nothing started.
    #[default]
    Idle,
    /// Waiting for the browser; dropping this stops the wait.
    Waiting {
        /// The code the page shows.
        code: String,
        /// The page's address, always shown with a way to copy it: a browser that starts and then cannot open it
        /// (no default handler) reports nothing back, and the wait goes on.
        link: String,
        /// What a live line says of the last copy, the code or the link: each in its own words, so the second is said too.
        copied: Option<&'static str>,
        /// Aborts the wait when dropped.
        _wait: iced::task::Handle,
    },
    /// The last activation failed, with a sentence for the user, until the next attempt.
    Failed(String),
    /// Pro was activated in this run for this licence email (applies after a restart).
    Activated(String),
}

impl Activation {
    /// Waits for the licence of an Activate Pro that `started`: opens the browser page first.
    pub(super) fn start(&mut self, started: ActivationStart) -> Task<Message> {
        // No code means no page: the activation could not start, and its reason is already on the way.
        if started.code.is_empty() {
            *self = Self::Idle;
            return Task::perform(started.done, Message::Activated);
        }
        if let Err(e) = super::sys::open(&started.url) {
            overdesk_proto::log::warn(format_args!("the browser could not be opened: {e}"));
        }
        let (task, handle) = Task::perform(started.done, Message::Activated).abortable();
        // Replacing a wait drops it, which aborts it.
        *self = Self::Waiting {
            code: started.code,
            link: started.url,
            copied: None,
            _wait: handle.abort_on_drop(),
        };
        task
    }

    /// Notes that `text`, the code or the link, was copied.
    pub(super) fn copied(&mut self, text: &str) {
        if let Self::Waiting { code, copied, .. } = self {
            *copied = Some(if text == code { "Code copied" } else { "Link copied" });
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
            Ok(email) => Self::Activated(email),
            Err(e) => Self::Failed(e),
        };
    }
}

#[cfg(test)]
mod tests;
