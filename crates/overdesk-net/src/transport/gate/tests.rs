use super::*;

use std::net::IpAddr;

const KEY: PairKey = PairKey::from_bytes([7; 32]);
const ME: Fingerprint = [1; 32];

const NO_ADDRESS_FOR_TEST: SocketAddr = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0);
const AT: SocketAddr = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 7)), 4000);

/// The name for an IPv4 address `to`.
fn dial_name(key: &PairKey, listener: &Fingerprint, to: SocketAddr, day: u32) -> String {
    let SocketAddr::V4(to) = to else {
        panic!("tests dial IPv4")
    };
    super::dial_name(key, listener, &to.ip().octets(), to.port(), day)
}

#[test]
fn a_name_is_a_valid_server_name_that_differs_by_day_key_listener_and_address() {
    let name = dial_name(&KEY, &ME, AT, 5);
    assert!(rustls::pki_types::ServerName::try_from(name.as_str()).is_ok());
    assert!(name.len() <= 63, "one DNS label");
    assert_eq!(name, dial_name(&KEY, &ME, AT, 5));
    assert_ne!(name, dial_name(&KEY, &ME, AT, 6));
    assert_ne!(name, dial_name(&PairKey::from_bytes([8; 32]), &ME, AT, 5));
    assert_ne!(name, dial_name(&KEY, &[2; 32], AT, 5));
    assert_ne!(
        name,
        dial_name(&KEY, &ME, "192.168.1.8:4000".parse().unwrap(), 5),
        "another IP"
    );
    assert_ne!(
        name,
        dial_name(&KEY, &ME, "192.168.1.7:4001".parse().unwrap(), 5),
        "another port"
    );
}

#[test]
fn a_listener_knows_the_names_of_a_day_either_side_for_its_own_address_and_only_of_keyed_pins() {
    let pins = PinMap::from([([9; 32], Some(KEY)), ([8; 32], None)]);
    for day in [4, 5, 6] {
        assert!(knows_v4(5, &ME, AT, &pins, &dial_name(&KEY, &ME, AT, day)), "day {day}");
    }
    assert!(
        !knows_v4(5, &ME, AT, &pins, &dial_name(&KEY, &ME, AT, 7)),
        "two days off"
    );
    assert!(!knows_v4(5, &ME, AT, &pins, "overdesk"));
    assert!(
        !knows_v4(5, &ME, AT, &PinMap::new(), &dial_name(&KEY, &ME, AT, 5)),
        "forgotten"
    );
    assert!(
        !knows_v4(5, &[2; 32], AT, &pins, &dial_name(&KEY, &ME, AT, 5)),
        "for another listener"
    );
    let elsewhere: SocketAddr = "192.168.1.9:4000".parse().unwrap();
    assert!(
        !knows_v4(5, &ME, elsewhere, &pins, &dial_name(&KEY, &ME, AT, 5)),
        "a name made for another address is refused the same day"
    );
    let v6: SocketAddr = "[::1]:4000".parse().unwrap();
    assert!(
        !knows_v4(5, &ME, v6, &pins, &dial_name(&KEY, &ME, AT, 5)),
        "an address of another family is never known"
    );
}

#[test]
fn a_gate_is_closed_until_a_hook_is_set_once_and_never_shows_the_hook() {
    let gate = Gate::default();
    assert!(!gate.allows("anything", AT), "no hook, no real certificate");
    assert!(gate.set(|name, to| name == "paired" && to == AT));
    assert!(!gate.set(|_, _| true), "a second hook is refused");
    assert!(gate.allows("paired", AT) && !gate.allows("stranger", AT));
    assert!(!gate.allows("paired", NO_ADDRESS_FOR_TEST));
    assert_eq!(format!("{gate:?}"), "Gate(..)");
}

#[test]
fn names_compare_by_every_byte_and_their_length() {
    assert!(same(b"t0011", b"t0011"));
    assert!(!same(b"t0011", b"t0012") && !same(b"t0011", b"u0011"));
    assert!(!same(b"t001", b"t0011") && !same(b"", b"t"));
    assert!(same(b"", b""));
}

/// The name is what a dialer sends to a device of another version, so its bytes are fixed.
#[test]
fn the_name_is_pinned() {
    let name = "te3202a85fdc413ccd8d6aaa5aeb7a6cb";
    assert_eq!(super::dial_name(&KEY, &ME, &[192, 168, 1, 7], 4000, 5), name);
    assert_eq!(
        dial_name(&KEY, &ME, AT, 5),
        name,
        "the IPv4 helper makes the same bytes"
    );
}

#[test]
fn a_decoy_is_kept_for_a_day_and_address_and_made_again_on_another_network() {
    let real = Identity::generate().and_then(|id| id.resolver()).unwrap();
    let gated = Gated::new(real, Arc::default());
    let here = gated.decoy(5, AT.ip()).unwrap();
    let mapped: IpAddr = "::ffff:192.168.1.7".parse().unwrap();
    assert!(
        Arc::ptr_eq(&here, &gated.decoy(5, mapped).unwrap()),
        "same day, same address"
    );
    let elsewhere = gated.decoy(5, "10.0.0.7".parse().unwrap()).unwrap();
    assert!(!Arc::ptr_eq(&here, &elsewhere), "another network");
    assert!(
        !Arc::ptr_eq(&elsewhere, &gated.decoy(6, "10.0.0.7".parse().unwrap()).unwrap()),
        "another day"
    );
}
