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
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default()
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
        | Action::Inject(Inject::Move { .. })
        | Action::Inject(Inject::Button { .. })
        | Action::Inject(Inject::Scroll { .. })
        | Action::Inject(Inject::Gesture { .. })
        | Action::Inject(Inject::ReleaseAll) => format!("{action:?}"),
        Action::Inject(Inject::Key { .. }) => "InjectKey".into(),
        Action::Inject(Inject::Text { .. }) => format!("InjectText({REDACTED})"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use overdesk_proto::{ClipItem, ClipKind, Desk, DeskScreen, Os, PeerId};

    /// Text no real output contains.
    const SECRET: &str = "SENTINEL-s3cr3t";
    /// A key code whose digits (decimal and hex) no real output contains.
    const CODE: u32 = 7_654_321;

    /// Every message that can carry what the user typed, copied or named, as a (variant, message) pair.
    fn controls() -> Vec<(&'static str, Control)> {
        let peer = PeerId([0x5e; 16]);
        vec![
            (
                "Hello",
                Control::Hello {
                    version: 1,
                    peer,
                    name: SECRET.into(),
                    os: Os::Linux,
                    width: 1,
                    height: 1,
                    features: 0,
                },
            ),
            (
                "Key",
                Control::Key {
                    code: CODE,
                    pressed: true,
                },
            ),
            (
                "Desk",
                Control::Desk(Desk {
                    version: 1,
                    author: peer,
                    screens: vec![DeskScreen {
                        peer,
                        name: SECRET.into(),
                        x: 0,
                        y: 0,
                        w: 1,
                        h: 1,
                    }],
                }),
            ),
            ("Clipboard", Control::Clipboard { text: SECRET.into() }),
            (
                "ClipOffer",
                Control::ClipOffer {
                    id: [1; 16],
                    kind: ClipKind::Files,
                    items: vec![ClipItem {
                        name: SECRET.into(),
                        size: 1,
                    }],
                },
            ),
            (
                "KeyText",
                Control::KeyText {
                    code: CODE,
                    text: SECRET.into(),
                },
            ),
            ("Lease", Control::Lease(SECRET.into())),
        ]
    }

    /// Asserts `shown` has `variant` but neither the secret text nor the key code.
    fn assert_safe(shown: &Shown, variant: &str) {
        let out = format!("{shown:?}");
        assert!(out.contains(variant), "{variant} is named: {out}");
        let code = [CODE.to_string(), format!("{CODE:x}"), format!("{CODE:X}")];
        assert!(
            !out.contains(SECRET) && code.iter().all(|c| !out.contains(c.as_str())) && !out.contains("pressed"),
            "{variant} leaks: {out}"
        );
    }

    #[test]
    fn no_event_or_action_shows_what_the_user_typed_copied_or_named() {
        for (name, msg) in controls() {
            assert_safe(&redact_event(&Event::Peer(msg.clone())), "Peer");
            assert_safe(&redact_event(&Event::Peer(msg.clone())), name);
            assert_safe(&redact_action(&Action::Send(msg)), "Send");
        }
        for pressed in [true, false] {
            assert_safe(
                &redact_event(&Event::Local(Local::Key { code: CODE, pressed })),
                "LocalKey",
            );
            assert_safe(
                &redact_action(&Action::Inject(Inject::Key { code: CODE, pressed })),
                "InjectKey",
            );
        }
        assert_safe(
            &redact_action(&Action::Inject(Inject::Text { text: SECRET.into() })),
            "InjectText",
        );
    }

    #[test]
    fn pointer_and_focus_messages_stay_readable() {
        assert!(format!("{:?}", redact_event(&Event::Escape)).contains("Escape"));
        let focus = Control::Focus {
            peer: PeerId([1; 16]),
            x: 12,
            y: 34,
            seq: 5,
        };
        assert!(format!("{:?}", redact_action(&Action::Send(focus))).contains("Focus"));
    }
}
