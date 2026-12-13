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
        ("Phone", Control::Phone(SECRET.into())),
    ]
}

/// Asserts `shown` has `variant` but neither the secret text (as text or as a byte list) nor the key code.
fn assert_safe(shown: &Shown, variant: &str) {
    let out = format!("{shown:?}");
    assert!(out.contains(variant), "{variant} is named: {out}");
    let code = [CODE.to_string(), format!("{CODE:x}"), format!("{CODE:X}")];
    assert!(
        !out.contains(SECRET)
            && !out.contains(&format!("{:?}", SECRET.as_bytes()))
            && code.iter().all(|c| !out.contains(c.as_str()))
            && !out.contains("pressed"),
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

#[test]
fn a_hidden_value_keeps_only_its_variant_name() {
    assert_eq!(variant_of("Clipboard { text: \"x\" }"), "Clipboard");
    assert_eq!(variant_of("Tuple(1)"), "Tuple");
    assert_eq!(
        variant_of("Unit"),
        "Unit",
        "a unit variant has no punctuation to cut at"
    );
    assert_eq!(variant_of(""), "");
}

#[test]
fn pointer_actions_and_swallowing_are_printed_as_they_are() {
    assert_eq!(format!("{:?}", redact_action(&Action::Swallow(true))), "Swallow(true)");
    assert_eq!(
        format!("{:?}", redact_action(&Action::Inject(Inject::Move { x: 3, y: 4 }))),
        "Inject(Move { x: 3, y: 4 })"
    );
    assert_eq!(
        format!("{:?}", redact_action(&Action::Inject(Inject::ReleaseAll))),
        "Inject(ReleaseAll)"
    );
}
