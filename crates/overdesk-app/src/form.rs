// SPDX-License-Identifier: AGPL-3.0-only
//! The window's own form state: the address to dial, and Activate Pro while it waits for the browser.

use std::net::{Ipv4Addr, SocketAddrV4};

use iced::Task;
use overdeskd::Side;

use super::sys::{lan_ip, parse_address};
use super::{Edition, Message};

/// The "Enter an address instead" fallback and the choice of side that goes with every connect.
pub(super) struct AddressForm {
    /// What the user has typed into the address field.
    pub(super) address: String,
    /// The Left / Right choice for the other device's screen.
    pub(super) side: Side,
    /// Whether the user picked `side`: until then a paired device keeps the side saved for it.
    pub(super) picked: bool,
    /// Whether the fallback is expanded.
    pub(super) open: bool,
    /// This computer's address on the local network, read when the fallback opens.
    pub(super) lan_ip: Option<Ipv4Addr>,
}

impl AddressForm {
    /// A closed form with nothing typed and the other screen on the right.
    pub(super) const fn new() -> Self {
        Self {
            address: String::new(),
            side: Side::Right,
            picked: false,
            open: false,
            lan_ip: None,
        }
    }

    /// The side to send when connecting to a paired device: the user's pick, else `None` for its saved side.
    pub(super) fn paired_side(&self) -> Option<Side> {
        self.picked.then_some(self.side)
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
        /// A problem that does not stop the wait: the browser would not open.
        note: Option<String>,
        /// Aborts the wait when dropped.
        _wait: iced::task::Handle,
    },
    /// The last activation failed, with a sentence for the user, until the next attempt.
    Failed(String),
    /// Pro was activated in this run for this licence email (applies after a restart).
    Activated(String),
}

impl Activation {
    /// Starts Activate Pro with `edition`: opens the browser page and waits for the licence.
    pub(super) fn start(&mut self, edition: &Edition) -> Task<Message> {
        let started = (edition.activate)();
        let note = super::sys::open(&started.url)
            .is_err()
            .then(|| format!("Couldn't open the browser. Open {} to activate.", started.url));
        let (task, handle) = Task::perform(started.done, Message::Activated).abortable();
        // Replacing a wait drops it, which aborts it.
        *self = Self::Waiting {
            code: started.code,
            note,
            _wait: handle.abort_on_drop(),
        };
        task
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
mod tests {
    use super::*;

    #[test]
    fn a_finished_activation_keeps_the_email_and_a_failed_one_the_reason() {
        let mut form = Activation::default();
        form.finish(Err("no Pro".into()));
        assert!(matches!(&form, Activation::Failed(e) if e == "no Pro"));
        form.finish(Ok("k@example.org".into()));
        assert!(matches!(&form, Activation::Activated(e) if e == "k@example.org"));
    }

    #[test]
    fn cancelling_stops_only_a_wait() {
        let mut form = Activation::Failed("x".into());
        form.cancel();
        assert!(
            matches!(form, Activation::Failed(_)),
            "an error stays until the next attempt"
        );
    }
}
