use super::*;

const KEY: PairKey = PairKey::from_bytes([7; 32]);
const ME: Fingerprint = [1; 32];

#[test]
fn a_name_is_a_valid_server_name_that_differs_by_day_key_and_listener() {
    let name = dial_name(&KEY, &ME, 5);
    assert!(rustls::pki_types::ServerName::try_from(name.as_str()).is_ok());
    assert!(name.len() <= 63, "one DNS label");
    assert_eq!(name, dial_name(&KEY, &ME, 5));
    assert_ne!(name, dial_name(&KEY, &ME, 6));
    assert_ne!(name, dial_name(&PairKey::from_bytes([8; 32]), &ME, 5));
    assert_ne!(name, dial_name(&KEY, &[2; 32], 5));
}

#[test]
fn a_listener_knows_the_names_of_a_day_either_side_and_only_of_keyed_pins() {
    let pins = PinMap::from([([9; 32], Some(KEY)), ([8; 32], None)]);
    let mut names = DialNames::default();
    for day in [4, 5, 6] {
        assert!(names.knows(5, &ME, &pins, &dial_name(&KEY, &ME, day)), "day {day}");
    }
    assert!(!names.knows(5, &ME, &pins, &dial_name(&KEY, &ME, 7)), "two days off");
    assert!(!names.knows(5, &ME, &pins, "overdesk"));
    assert!(
        !names.knows(5, &ME, &PinMap::new(), &dial_name(&KEY, &ME, 5)),
        "forgotten"
    );
    assert!(
        !names.knows(5, &[2; 32], &pins, &dial_name(&KEY, &ME, 5)),
        "for another listener"
    );
    assert!(names.knows(6, &ME, &pins, &dial_name(&KEY, &ME, 7)), "the day moved on");
}

#[test]
fn a_gate_is_open_until_a_hook_is_set_once_and_never_shows_the_hook() {
    let gate = Gate::default();
    assert!(gate.allows("anything"));
    assert!(gate.set(|name| name == "paired"));
    assert!(!gate.set(|_| true), "a second hook is refused");
    assert!(gate.allows("paired") && !gate.allows("stranger"));
    assert_eq!(format!("{gate:?}"), "Gate(..)");
}
