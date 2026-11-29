// SPDX-License-Identifier: AGPL-3.0-only
//! Debug output that never shows what the user typed or copied.

use overdesk_core::engine::{Action, Event};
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
        _ => REDACTED.into(),
    }
}

/// `event` for printing: `OVERDESK_DEBUG` output ends up in logs and screenshots, and passwords
/// go through keys, so a key shows neither its code nor whether it is a press (that leaks length).
pub(crate) fn redact_event(event: &Event) -> Shown {
    Shown(match event {
        Event::LocalMove { .. }
        | Event::LocalButton { .. }
        | Event::LocalScroll { .. }
        | Event::LocalGesture { .. }
        | Event::Escape
        | Event::PeerMotion(_)
        | Event::PeerLost => format!("{event:?}"),
        Event::LocalKey { .. } => "LocalKey".into(),
        Event::Peer(msg) => format!("Peer({})", show_control(msg)),
    })
}

/// `action` for printing (see `redact_event`).
pub fn redact_action(action: &Action) -> Shown {
    Shown(match action {
        Action::Send(msg) => format!("Send({})", show_control(msg)),
        Action::SendMotion(_)
        | Action::Swallow(_)
        | Action::InjectMove { .. }
        | Action::InjectButton { .. }
        | Action::InjectScroll { .. }
        | Action::InjectGesture { .. }
        | Action::ReleaseAll => format!("{action:?}"),
        Action::InjectKey { .. } => "InjectKey".into(),
        _ => REDACTED.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_shows_only_what_is_known_safe() {
        let secret = "hunter2";
        let key = || Control::Key {
            code: 4242,
            pressed: true,
        };
        let shown = format!(
            "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
            redact_event(&Event::Peer(Control::Clipboard { text: secret.into() })),
            redact_event(&Event::Peer(Control::KeyText {
                code: 4242,
                text: secret.into()
            })),
            redact_event(&Event::Peer(Control::Lease(secret.into()))),
            redact_event(&Event::LocalKey {
                code: 4242,
                pressed: true
            }),
            redact_action(&Action::InjectText { text: secret.into() }),
            redact_action(&Action::InjectKey {
                code: 4242,
                pressed: true
            }),
            redact_action(&Action::Send(key())),
        );
        assert!(
            !shown.contains(secret) && !shown.contains("4242") && !shown.contains("pressed"),
            "{shown}"
        );
        assert!(format!("{:?}", redact_event(&Event::Escape)).contains("Escape"));
    }
}
