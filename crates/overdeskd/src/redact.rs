// SPDX-License-Identifier: AGPL-3.0-only
//! Debug output that never shows what the user typed or copied.

use overdesk_core::engine::{Action, Event, Inject, Local};
use overdesk_proto::Control;

/// What replaces anything not known to be safe to print.
const REDACTED: &str = "<redacted>";

/// Text that is safe to print; its `Debug` is the text itself.
pub struct Shown(String);

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The variant name at the start of `debug` output: what is safe to print about a hidden value.
fn variant_of(debug: &str) -> &str {
    debug
        .split_once(|c: char| !c.is_alphanumeric() && c != '_')
        .map_or(debug, |(name, _)| name)
}

/// `value` hidden, except the name of its variant.
fn hidden(value: &impl std::fmt::Debug) -> String {
    format!("{}({REDACTED})", variant_of(&format!("{value:?}")))
}

/// `msg` for printing. An allow-list: only pointer and focus messages show; keys show only their
/// name, and everything else (clipboard, text, names, leases, future variants) is hidden.
fn show_control(msg: &Control) -> String {
    match msg {
        Control::Focus { .. }
        | Control::Button { .. }
        | Control::Scroll { .. }
        | Control::Gesture { .. }
        | Control::ClipGet { .. }
        | Control::ClipCancel { .. } => format!("{msg:?}"),
        Control::Key { .. } => "Key".into(),
        _ => hidden(msg),
    }
}

/// `event` for printing: `OVERDESK_DEBUG` output ends up in logs and screenshots, and passwords
/// go through keys, so a key shows neither its code nor whether it is a press (that leaks length).
pub(crate) fn redact_event(event: &Event) -> Shown {
    Shown(match event {
        Event::Local(Local::Move { .. })
        | Event::Local(Local::Button { .. })
        | Event::Local(Local::Scroll { .. })
        | Event::Local(Local::Gesture { .. })
        | Event::Escape
        | Event::PeerMotion(_)
        | Event::PeerLost => format!("{event:?}"),
        Event::Local(Local::Key { .. }) => "LocalKey".into(),
        Event::Peer(msg) => format!("Peer({})", show_control(msg)),
    })
}

/// `action` for printing (see `redact_event`).
pub fn redact_action(action: &Action) -> Shown {
    Shown(match action {
        Action::Send(msg) => format!("Send({})", show_control(msg)),
        Action::SendMotion(_)
        | Action::Swallow(_)
        | Action::Inject(Inject::Move { .. } | Inject::MoveBy { .. })
        | Action::Inject(Inject::Button { .. })
        | Action::Inject(Inject::Scroll { .. })
        | Action::Inject(Inject::Gesture { .. })
        | Action::Inject(Inject::ReleaseAll) => format!("{action:?}"),
        Action::Inject(Inject::Key { .. }) => "InjectKey".into(),
        Action::Inject(Inject::Text { .. }) => format!("InjectText({REDACTED})"),
    })
}

#[cfg(test)]
mod tests;
