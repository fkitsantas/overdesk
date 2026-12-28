use super::*;
use std::time::Duration;

const HEX: &str = "000102030405060708090a0b0c0d0e0f";
const V4: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 7);

fn txt<'a>(id: &'a str, name: &'a str, os: &'a str, v: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![("id", id), ("name", name), ("os", os), ("v", v)]
}

fn good() -> Vec<(&'static str, &'static str)> {
    txt(HEX, "Studio Mac", "macos", "3")
}

#[test]
fn valid_input_parses() {
    let n = parse(&good(), &[V4], 4433).expect("valid");
    assert_eq!(n.id, PeerId(std::array::from_fn(|i| i as u8)));
    assert_eq!(n.name, "Studio Mac");
    assert_eq!(n.os, Os::MacOs);
    assert_eq!(n.address, SocketAddrV4::new(V4, 4433));
}

#[test]
fn a_flood_of_addresses_is_cut_to_a_fresh_random_choice_each_time() {
    let flood: Vec<Ipv4Addr> = (0..200u8).map(|n| Ipv4Addr::new(10, 0, 0, n)).collect();
    let real = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 199), 9);
    let mut real_kept = false;
    // The highest is never among the lowest 64; with a fresh choice it is missed 50 times in about 1 in 10^8 runs.
    for _ in 0..50 {
        let n = parse(&good(), &flood, 9).unwrap();
        assert_eq!(n.addresses.len(), MAX_ANNOUNCED_ADDRESSES);
        assert!(n.addresses.is_sorted(), "still in the order to dial");
        real_kept |= n.addresses.contains(&real);
    }
    assert!(real_kept, "no fixed order decides which addresses stay");
}

#[test]
fn the_dialed_address_does_not_depend_on_announcement_order() {
    let (a, b, ll) = (V4, Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(169, 254, 1, 1));
    let at = |ip| SocketAddrV4::new(ip, 9);
    for order in [[a, b, ll, b], [ll, b, a, a], [b, ll, a, ll]] {
        let n = parse(&good(), &on_our_lan(&order, &[]), 9).unwrap();
        assert_eq!(n.address, at(b));
        assert_eq!(
            n.addresses,
            [at(b), at(a), at(ll)],
            "every one, once, in the order to dial"
        );
    }
}

#[test]
fn a_replaced_stream_is_read_first_and_only_its_disconnect_ends_it() {
    let (old_tx, old) = flume::unbounded();
    let (new_tx, new) = flume::unbounded();
    let (mut stale, mut later) = (Some(old), None);
    let soon = || Instant::now() + Duration::from_secs(10);
    old_tx.send(1).unwrap();
    new_tx.send(2).unwrap();
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(1)));
    // Quiet but still connected: the current stream is read after the short wait, the old one kept.
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(2)));
    assert!(stale.is_some() && later.is_none());
    assert_eq!(next_event(&mut stale, &new, Instant::now(), &mut later), Ok(None));
    // A current event parked behind a stale one still yields to every further stale one.
    later = Some(10);
    old_tx.send(12).unwrap();
    old_tx.send(13).unwrap();
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(12)));
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(13)));
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(10)));
    drop(old_tx);
    new_tx.send(3).unwrap();
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Ok(Some(3)));
    assert!(stale.is_none());
    drop(new_tx);
    assert_eq!(next_event(&mut stale, &new, soon(), &mut later), Err(()));
}

#[test]
fn a_full_queue_drops_a_lossy_change_but_never_another() {
    let (tx, rx) = mpsc::sync_channel(1);
    assert!(forward_with(&tx, 1, true));
    assert!(forward_with(&tx, 2, true), "dropped, not an error");
    let sender = std::thread::spawn(move || forward_with(&tx, 3, false));
    std::thread::sleep(Duration::from_millis(50)); // so that a drop would have happened by now
    assert_eq!(rx.recv(), Ok(1));
    assert_eq!(rx.recv(), Ok(3), "waited for room");
    assert!(sender.join().unwrap());
    let (tx, rx) = mpsc::sync_channel(1);
    drop(rx);
    assert!(
        !forward_with(&tx, 1, true) && !forward_with(&tx, 1, false),
        "receiver gone"
    );
}

#[test]
fn bad_ids_are_rejected() {
    for bad in [
        "",
        "00",
        &HEX[..31],
        &format!("{HEX}0"),
        "zz0102030405060708090a0b0c0d0e0f",
        "é0102030405060708090a0b0c0d0e0",
    ] {
        assert!(parse(&txt(bad, "n", "linux", "3"), &[V4], 1).is_none(), "{bad:?}");
    }
}

#[test]
fn overlong_name_is_truncated_to_64_chars() {
    let long = "é".repeat(200);
    let n = parse(&txt(HEX, &long, "linux", "3"), &[V4], 1).expect("truncated, not rejected");
    assert_eq!(n.name.chars().count(), 64);
}

#[test]
fn control_chars_are_stripped_and_a_missing_or_empty_name_is_unnamed() {
    assert_eq!(
        parse(&txt(HEX, "a\nb\u{7}", "linux", "3"), &[V4], 1).unwrap().name,
        "ab"
    );
    assert_eq!(parse(&txt(HEX, "\n\t", "linux", "3"), &[V4], 1).unwrap().name, "");
    let mut t = good();
    t.remove(1);
    assert_eq!(
        parse(&t, &[V4], 1).unwrap().name,
        "",
        "a closed pairing window announces no name"
    );
}

#[test]
fn invisible_and_direction_changing_characters_are_stripped() {
    // "Work PC" with a right-to-left override, zero-width space and BOM hidden inside.
    let sneaky = "Work\u{202E}\u{200B} PC\u{FEFF}\u{2028}";
    assert_eq!(
        parse(&txt(HEX, sneaky, "linux", "3"), &[V4], 1).unwrap().name,
        "Work PC"
    );
    assert_eq!(
        parse(&txt(HEX, "\u{200D}\u{2066}", "linux", "3"), &[V4], 1)
            .unwrap()
            .name,
        ""
    );
}

#[test]
fn unknown_os_is_rejected() {
    assert!(parse(&txt(HEX, "n", "beos", "3"), &[V4], 1).is_none());
    assert!(parse(&txt(HEX, "n", "MacOS", "3"), &[V4], 1).is_none());
}

#[test]
fn an_announcement_is_checked_without_any_address() {
    let a = parse_txt(&txt(HEX, "a\nb", "linux", "3")).unwrap();
    assert_eq!((a.name.as_str(), a.os), ("ab", Os::Linux));
    assert!(parse_txt(&txt(HEX, "n", "beos", "3")).is_none());
    assert!(parse_txt(&txt(HEX, "n", "linux", "2")).is_none());
    assert!(parse_txt(&txt("zz", "n", "linux", "3")).is_none());
}

#[test]
fn wrong_or_garbled_version_is_rejected() {
    assert!(parse(&txt(HEX, "n", "linux", "2"), &[V4], 1).is_none());
    assert!(parse(&txt(HEX, "n", "linux", "x"), &[V4], 1).is_none());
}

#[test]
fn missing_keys_are_rejected() {
    for skip in [0, 2, 3] {
        let mut t = good();
        t.remove(skip);
        assert!(parse(&t, &[V4], 1).is_none(), "missing key {skip}");
    }
}

#[test]
fn no_addresses_is_rejected() {
    assert!(parse(&good(), &[], 1).is_none());
}

#[test]
fn port_zero_and_loopback_unspecified_or_multicast_addresses_are_rejected() {
    assert!(parse(&good(), &[V4], 0).is_none());
    for bad in ["127.0.0.1", "0.0.0.0", "224.0.0.251"] {
        let bad: Vec<Ipv4Addr> = ipv4_only([bad.parse::<IpAddr>().unwrap()]);
        assert!(parse(&good(), &bad, 9).is_none(), "{bad:?}");
        // A usable address next to a bad one still wins.
        let both: Vec<Ipv4Addr> = bad.into_iter().chain([V4]).collect();
        assert_eq!(*parse(&good(), &both, 9).unwrap().address.ip(), V4);
    }
}

#[test]
fn routable_beats_link_local_but_link_local_beats_nothing() {
    let ll = Ipv4Addr::new(169, 254, 3, 4);
    assert_eq!(*parse(&good(), &[ll, V4], 9).unwrap().address.ip(), V4);
    assert_eq!(*parse(&good(), &[ll], 9).unwrap().address.ip(), ll);
}

#[test]
fn announced_ipv6_addresses_are_dropped() {
    let all = ["fe80::1", "2001:db8::1", "::ffff:192.168.1.7", "192.168.1.7"].map(|a| a.parse::<IpAddr>().unwrap());
    assert_eq!(ipv4_only(all), vec![V4]);
    assert!(parse(&good(), &ipv4_only(["2001:db8::1".parse::<IpAddr>().unwrap()]), 9).is_none());
}

#[test]
fn advertised_name_is_clamped_on_a_char_boundary() {
    assert_eq!(clamp_name("short"), "short");
    let long = "é".repeat(200); // 400 bytes
    let c = clamp_name(&long);
    assert!(c.len() <= MAX_ADVERTISED_NAME_BYTES && c.len() >= MAX_ADVERTISED_NAME_BYTES - 1);
    assert!(c.chars().all(|ch| ch == 'é'));
    assert_eq!(clamp_name(&"x".repeat(300)).len(), MAX_ADVERTISED_NAME_BYTES);
    let euros = "€".repeat(200); // three bytes each: the limit falls inside one
    let c = clamp_name(&euros);
    assert!(c.len() <= MAX_ADVERTISED_NAME_BYTES && c.len() + 3 > MAX_ADVERTISED_NAME_BYTES);
    assert!(c.chars().all(|ch| ch == '€'));
    let shifted = format!("a{euros}"); // the limit now falls one byte into a character
    assert_eq!(clamp_name(&shifted).len(), 1 + 79 * 3);
}

#[test]
#[ignore = "starts the shared engine on the real LAN"]
fn two_starts_share_one_engine() {
    let _one = ENGINE.relock();
    let (a, b) = (Mdns::start().expect("engine"), Mdns::start().expect("engine"));
    assert!(Arc::ptr_eq(&a.0, &b.0));
}

#[test]
#[ignore = "announces on the real LAN"]
fn an_advertiser_announces_one_instance_per_paired_peer_and_a_random_one_while_pairable() {
    let _one = ENGINE.relock();
    let (a, key) = ([1; 32], PairKey::from_bytes([9; 32]));
    let mdns = Mdns::start().expect("engine");
    let adv = Advertiser::start(&mdns, &a, "Loopback Test", Os::Linux, 4433);
    let own = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            // Live announcements only: a withdrawn one stays listed until its goodbye has looped back.
            let ids: Vec<PeerId> = mdns
                .0
                .own
                .relock()
                .iter()
                .filter(|(_, until)| until.is_none())
                .map(|(id, _)| *id)
                .collect();
            if ids.len() == n {
                return ids;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("never reached {n} announcements");
    };
    own(0);
    let pairable = adv.pairable();
    pairable.set(false); // already closed
    pairable.keys([key]);
    pairable.keys([key]); // already announced
    assert_eq!(own(1), [rid::rid(&key, &a, rid::today())]);
    pairable.set(true);
    let first = own(2)
        .into_iter()
        .find(|id| *id != rid::rid(&key, &a, rid::today()))
        .unwrap();
    pairable.set(false);
    own(1);
    pairable.set(true);
    assert!(!own(2).contains(&first), "a new window, a new random id");
    pairable.keys([]);
    pairable.set(false);
    own(0);
}

/// The tests that start the daemon share one engine and its set of own ids: one at a time.
static ENGINE: Mutex<()> = Mutex::new(());

/// Announces `id` as `name` at `addr` through `mdns`'s daemon, as another device would; the instance name.
fn announce(mdns: &Mdns, id: PeerId, name: &str, addr: Ipv4Addr) -> String {
    announce_on(&mdns.daemon(), id, name, addr)
}

/// [`announce`] through any daemon.
fn announce_on(daemon: &ServiceDaemon, id: PeerId, name: &str, addr: Ipv4Addr) -> String {
    let hex = id.to_hex();
    let txt = [("id", hex.as_str()), ("os", "linux"), ("v", "3"), ("name", name)];
    let info = ServiceInfo::new(
        SERVICE,
        &hex,
        &format!("{hex}.local."),
        addr.to_string(),
        4433,
        &txt[..],
    )
    .unwrap();
    let full = info.get_fullname().to_owned();
    daemon.register(info).unwrap();
    full
}

#[test]
#[ignore = "needs a LAN, and announces a fake neighbour on it"]
fn a_browser_reports_a_neighbour_and_its_removal_but_never_our_own_announcements() {
    let _one = ENGINE.relock();
    let &(ours, prefix) = own_subnets()
        .iter()
        .find(|(_, p)| *p <= 30)
        .expect("a LAN with room for a neighbour");
    let neighbour = Ipv4Addr::from(u32::from(ours) ^ (1 << (31 - prefix)));
    let mdns = Mdns::start().expect("engine");
    let (browser, rx) = Browser::start(&mdns).expect("browse");
    assert!(
        matches!(Browser::start(&mdns), Err(DiscoveryError::BrowserRunning)),
        "one browser at a time, and the refusal leaves the first running"
    );
    let (ourselves, other) = (PeerId([0x5e; 16]), PeerId([0x7f; 16]));
    mdns.0.own.relock().insert(ourselves, None);
    assert!(mdns.is_own(&ourselves) && !mdns.is_own(&other));
    announce(&mdns, ourselves, "Ourselves", neighbour);
    let full = announce(&mdns, other, "Neighbour", neighbour);
    // Everything heard up to the change awaited; none of it may be about ourselves.
    let hear = |until: &dyn Fn(&Change) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.checked_duration_since(Instant::now()).expect("never heard it");
            let change = rx.recv_timeout(left).expect("never heard it");
            assert!(
                !matches!(&change, Change::Found(n) if n.id == ourselves) && change != Change::Lost(ourselves),
                "heard our own announcement: {change:?}"
            );
            if until(&change) {
                return change;
            }
        }
    };
    let Change::Found(seen) = hear(&|c| matches!(c, Change::Found(n) if n.id == other)) else {
        unreachable!()
    };
    assert_eq!(
        (seen.name.as_str(), seen.os, seen.address),
        ("Neighbour", Os::Linux, SocketAddrV4::new(neighbour, 4433))
    );
    mdns.daemon().unregister(&full).unwrap();
    hear(&|c| *c == Change::Lost(other));
    drop(browser);
    // A browser whose receiver is gone stops listening at the next sighting, and lets go of the engine's state.
    let (_browser, rx) = Browser::start(&mdns).expect("dropping the browser freed the engine for the next");
    drop(rx);
    let sharing = Arc::strong_count(&mdns.0);
    announce(&mdns, PeerId([0x7e; 16]), "Another", neighbour);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Arc::strong_count(&mdns.0) >= sharing && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(Arc::strong_count(&mdns.0) < sharing, "the listener thread ended");
    mdns.0.own.relock().remove(&ourselves);
}

fn lan() -> Vec<Subnet> {
    vec![(Ipv4Addr::new(192, 168, 1, 20), 24)]
}

#[test]
fn a_tunnel_address_loses_to_one_on_our_lan() {
    // Dialed second, the tunnel address starts only after the LAN one has had its head start.
    let tunnel = Ipv4Addr::new(10, 8, 0, 3);
    assert_eq!(on_our_lan(&[tunnel, V4], &lan()), vec![V4, tunnel]);
    let n = parse(&good(), &on_our_lan(&[tunnel, V4], &lan()), 9).unwrap();
    assert_eq!(n.addresses, [SocketAddrV4::new(V4, 9), SocketAddrV4::new(tunnel, 9)]);
}

#[test]
fn a_forged_address_on_our_subnet_does_not_hide_a_relayed_one() {
    let (forged, relayed) = (Ipv4Addr::new(192, 168, 1, 66), Ipv4Addr::new(10, 0, 2, 5));
    let ll = Ipv4Addr::new(169, 254, 0, 1);
    let n = parse(&good(), &on_our_lan(&[ll, relayed, forged], &lan()), 9).unwrap();
    let at = |ip| SocketAddrV4::new(ip, 9);
    assert_eq!(
        n.addresses,
        [at(forged), at(relayed), at(ll)],
        "a forged one costs one dial"
    );
}

#[test]
fn a_flood_keeps_the_addresses_on_our_subnet_first() {
    let near = (0..100u8).map(|n| Ipv4Addr::new(192, 168, 1, n + 100));
    let flood: Vec<Ipv4Addr> = near.chain((0..100u8).map(|n| Ipv4Addr::new(10, 0, 0, n))).collect();
    let n = parse(&good(), &on_our_lan(&flood, &lan()), 9).unwrap();
    let is_near = |a: &SocketAddrV4| same_subnet(*a.ip(), lan()[0]);
    let far = n
        .addresses
        .iter()
        .position(|a| !is_near(a))
        .expect("about half are off our subnet");
    assert!(
        far > 0 && !n.addresses[far..].iter().any(is_near),
        "the near ones kept still come first"
    );
}

#[test]
fn without_a_shared_subnet_only_local_ranges_stay() {
    let (a, b) = (Ipv4Addr::new(10, 8, 0, 3), Ipv4Addr::new(100, 64, 0, 9));
    assert_eq!(on_our_lan(&[a, b], &lan()), vec![a, b]);
    assert_eq!(on_our_lan(&[a, b], &[]), vec![a, b], "interfaces unreadable");
    for (ip, ok) in [
        ([100, 127, 0, 1], true),
        ([100, 128, 0, 1], false),
        ([172, 32, 0, 1], false),
        ([8, 8, 8, 8], false),
    ] {
        assert_eq!(!on_our_lan(&[Ipv4Addr::from(ip)], &[]).is_empty(), ok, "{ip:?}");
    }
}

#[test]
fn our_own_addresses_are_never_dialed() {
    let own = lan();
    assert!(on_our_lan(&[own[0].0], &own).is_empty(), "same subnet, but it is us");
    assert_eq!(
        on_our_lan(&[own[0].0, Ipv4Addr::new(192, 168, 1, 21)], &own),
        vec![Ipv4Addr::new(192, 168, 1, 21)]
    );
    let ll = Ipv4Addr::new(169, 254, 3, 3);
    assert!(on_our_lan(&[ll], &[(ll, 16)]).is_empty(), "our own link-local address");
}

#[test]
fn our_own_tunnel_address_is_never_dialed_and_makes_nothing_near() {
    // A tunnel arrives from own_subnets as its address alone (/32).
    let tunnel = Ipv4Addr::new(100, 101, 2, 3);
    let own = vec![lan()[0], (tunnel, 32)];
    assert!(
        on_our_lan(&[tunnel], &own).is_empty(),
        "a forged announcement of our VPN address"
    );
    let (peer, other) = (Ipv4Addr::new(100, 101, 2, 4), Ipv4Addr::new(10, 9, 9, 9));
    assert_eq!(
        on_our_lan(&[tunnel, peer, other], &own),
        vec![other, peer],
        "only the local-range ones, lowest first"
    );
}

#[test]
fn a_public_address_off_our_subnets_is_never_dialed() {
    let public = Ipv4Addr::new(8, 8, 8, 8);
    assert!(on_our_lan(&[public], &lan()).is_empty());
    assert!(on_our_lan(&[public], &[]).is_empty());
    // A public subnet we are actually on is fine.
    assert_eq!(on_our_lan(&[public], &[(Ipv4Addr::new(8, 8, 8, 1), 24)]), vec![public]);
}

#[test]
fn a_subnet_matches_by_prefix_and_link_local_never_does() {
    let ll = Ipv4Addr::new(169, 254, 1, 1);
    let other = Ipv4Addr::new(169, 254, 9, 9);
    assert_eq!(
        on_our_lan(&[other, V4], &[(ll, 16)]),
        vec![other, V4],
        "169.254 is on every link; V4 is a local range"
    );
    assert!(same_subnet(V4, (V4, 32)));
    assert!(!same_subnet(V4, (Ipv4Addr::new(192, 168, 2, 7), 24)));
    // A /0 is near nothing, so a forged announcement cannot aim a dial at a public address.
    assert!(!same_subnet(V4, (V4, 0)) && !same_subnet(V4, (Ipv4Addr::new(10, 0, 0, 1), 0)));
    let public = Ipv4Addr::new(8, 8, 8, 8);
    assert!(on_our_lan(&[public], &[(Ipv4Addr::new(10, 0, 0, 1), 0)]).is_empty());
}

#[test]
fn vpn_adapters_are_recognised_by_name() {
    for t in [
        "utun4",
        "tun0",
        "tap0",
        "wg0",
        "ppp0",
        "ipsec0",
        "tailscale0",
        "zt5u4",
        "gpd0",
        "WireGuard Tunnel",
        "ProtonVPN",
        "NordLynx",
    ] {
        assert!(tunnel_name(t), "{t}");
    }
    for l in [
        "en0", "eth0", "wlan0", "wlp3s0", "Ethernet", "Wi-Fi", "bridge0", "docker0",
    ] {
        assert!(!tunnel_name(l), "{l}");
    }
}

#[test]
fn windows_adapters_are_tunnels_by_type_or_description() {
    for (t, d) in [
        (IF_TYPE_PPP, "RAS Async Adapter"),
        (IF_TYPE_TUNNEL, "Teredo Tunneling Pseudo-Interface"),
        (IF_TYPE_PROP_VIRTUAL, "Anything"),
        (6, "WireGuard Tunnel"),
        (6, "Wintun Userspace Tunnel"),
        (6, "TAP-Windows Adapter V9"),
        (6, "OpenVPN Data Channel Offload"),
        (6, "Cisco AnyConnect Secure Mobility Client Virtual Miniport Adapter"),
        (6, "PANGP Virtual Ethernet Adapter Secure"),
        (6, "Fortinet Virtual Ethernet Adapter (NDIS 6.30)"),
        (6, "NordLynx Tunnel"),
        (6, "Tailscale Tunnel"),
        (6, "ZeroTier Virtual Port"),
        (6, "Acme VPN Client"),
    ] {
        assert!(tunnel_adapter(t, d), "{t} {d}");
    }
    for (t, d) in [
        (6, "Intel(R) Ethernet Connection I219-V"),
        (71, "Intel(R) Wi-Fi 6 AX201 160MHz"),
    ] {
        assert!(!tunnel_adapter(t, d), "{t} {d}");
    }
}

#[test]
fn an_announcement_the_daemon_refuses_is_not_kept_as_ours() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    mdns.daemon()
        .shutdown()
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let mut live = Live {
        ann: Announcement {
            fp: [1; 32],
            name: "n".into(),
            os: Os::Linux,
            port: 4433,
        },
        mdns: mdns.clone(),
        keys: BTreeSet::from([PairKey::from_bytes([9; 32])]),
        pairing: crate::secrets::random().map(PeerId),
        up: BTreeMap::new(),
        on: 0,
    };
    let (_, again) = live.sync();
    assert!(!again, "a daemon that is gone is not asked again every second");
    assert!(live.up.is_empty());
    assert!(
        mdns.0.own.relock().is_empty(),
        "a failed announcement is not listed as ours"
    );
}

#[test]
fn only_the_first_max_announced_paired_peers_are_announced() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let keys: BTreeSet<PairKey> = (0..70u8).map(|i| PairKey::from_bytes([i; 32])).collect();
    let mut live = Live {
        ann: Announcement {
            fp: [1; 32],
            name: "n".into(),
            os: Os::Linux,
            port: 4433,
        },
        mdns: mdns.clone(),
        keys: keys.clone(),
        pairing: None,
        up: BTreeMap::new(),
        on: 0,
    };
    // A full daemon queue asks for another try; each one registers more.
    for _ in 0..50 {
        if !live.sync().1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let want: BTreeSet<PeerId> = keys
        .iter()
        .take(64)
        .map(|k| rid::rid(k, &live.ann.fp, rid::today()))
        .collect();
    assert_eq!(live.up.keys().copied().collect::<BTreeSet<_>>(), want);
    assert_eq!(want.len(), 64);
    mdns.0.own.relock().clear();
}

#[test]
fn a_browser_cannot_start_on_a_daemon_that_is_shut_down_and_frees_its_slot() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    mdns.daemon()
        .shutdown()
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert!(matches!(Browser::start(&mdns), Err(DiscoveryError::Mdns(_))));
    assert!(!mdns.0.browsing.load(SeqCst), "the refusal frees the browser slot");
}

#[test]
fn the_network_watch_ends_once_it_is_told_to_stop() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    watch_network(&mdns, tx, || (), Arc::new(AtomicBool::new(true))).unwrap();
    // Any daemon event wakes the watch, which sees the flag and ends, dropping its sender. Taking the loopback
    // interface away always sends one (an announcement needs a network that carries it).
    mdns.daemon().disable_interface(IfKind::LoopbackV4).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

/// A made-up id.
fn id(i: u16) -> PeerId {
    let mut id = [0u8; 16];
    id[..2].copy_from_slice(&i.to_be_bytes());
    PeerId(id)
}

#[test]
fn every_goodbye_is_held_until_its_grace_and_dropped_when_the_device_announces() {
    let (a, b, now) = (id(1), id(2), Instant::now());
    let mut holds = Holds::default();
    assert_eq!(holds.next(), None, "nothing held, nothing to wake for");
    holds.hold(a, now); // an id never heard is held too
    holds.hold(a, now + GOODBYE_GRACE / 2);
    assert_eq!(
        holds.held[&a],
        now + GOODBYE_GRACE,
        "a repeat keeps the earlier deadline"
    );
    holds.hold(b, now);
    holds.present(&b);
    assert!(holds.due(now + GOODBYE_GRACE - Duration::from_millis(1)).is_empty());
    assert_eq!(
        holds.due(now + GOODBYE_GRACE),
        vec![a],
        "only the unanswered one is reported"
    );
    assert!(holds.due(now + GOODBYE_GRACE * 9).is_empty(), "reported once");
}

#[test]
fn a_full_set_of_holds_ignores_a_further_goodbye_and_made_up_announcements_cancel_nothing() {
    let (real, now, mut holds) = (id(0xffff), Instant::now(), Holds::default());
    holds.hold(real, now);
    for i in 0..MAX_HELD as u16 - 1 {
        holds.hold(id(i), now);
    }
    holds.hold(id(5000), now);
    assert_eq!(holds.held.len(), MAX_HELD, "ignored: neither held nor reported");
    for i in 6000..7000 {
        holds.present(&id(i)); // a flood of resolved made-up ids
    }
    assert!(
        holds.due(now + GOODBYE_GRACE - Duration::from_millis(1)).is_empty(),
        "nothing early"
    );
    assert_eq!(holds.held.len(), MAX_HELD);
    assert!(holds.due(now + GOODBYE_GRACE).contains(&real));
}

#[test]
fn the_devices_are_asked_again_once_per_interval_however_many_goodbyes_come() {
    let (now, mut holds) = (Instant::now(), Holds::default());
    assert!(!holds.ask(now), "nothing held, nothing to ask");
    holds.hold(id(1), now);
    assert_eq!(holds.next(), Some(now), "asks at once the first time");
    assert!(holds.ask(now));
    assert!(!holds.ask(now), "once");
    // More goodbyes inside the interval share one later query, which comes after each of them.
    let soon = now + ASK_GAP / 4;
    holds.hold(id(2), soon);
    holds.hold(id(3), soon + ASK_GAP / 4);
    assert_eq!(holds.ask_at, Some(now + ASK_GAP));
    assert!(!holds.ask(now + ASK_GAP / 2));
    assert!(holds.ask(now + ASK_GAP));
    assert!(!holds.ask(now + ASK_GAP * 5), "nothing more is pending");
    // A goodbye long after the last query asks at once.
    holds.hold(id(4), now + ASK_GAP * 9);
    assert!(holds.ask(now + ASK_GAP * 9));
    // Nothing left held: a pending query is dropped.
    holds.hold(id(5), now + ASK_GAP * 9);
    holds.present(&id(5));
    holds.present(&id(4));
    holds.present(&id(1));
    holds.present(&id(2));
    holds.present(&id(3));
    assert!(!holds.ask(now + ASK_GAP * 20) && holds.next().is_none());
}

#[test]
fn a_query_that_could_not_be_sent_is_asked_again_before_the_goodbye_falls_due() {
    let (now, mut holds) = (Instant::now(), Holds::default());
    holds.hold(id(1), now);
    assert!(holds.ask(now));
    holds.ask_at = Some(now + ASK_GAP);
    assert!(!holds.ask(now), "not in a busy loop");
    assert!(ASK_GAP < GOODBYE_GRACE && holds.next() == Some(now + ASK_GAP));
    assert!(holds.ask(now + ASK_GAP));
}

#[test]
fn a_browser_that_dropped_never_browses_again() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let gate = BrowseGate::default();
    assert!(
        matches!(gate.rebrowse(&mdns.daemon()), Ok(Some(_))),
        "a live browser may ask again"
    );
    gate.close(&mdns.daemon());
    // The old thread cannot take the querier from whoever browses next: it is refused after the close,
    // and close and browse never interleave (one lock), so there is no window between them.
    assert!(matches!(gate.rebrowse(&mdns.daemon()), Ok(None)));
    assert!(gate.flag().load(SeqCst));
}

/// Runs [`forward_browse`] on `events` with `mdns`'s daemon; every event `map` turns into a text is passed on,
/// and a device reported gone as its hex id.
fn forwarded(
    mdns: &Mdns,
    events: mdns_sd::Receiver<ServiceEvent>,
    map: fn(ServiceEvent) -> Option<String>,
) -> (Arc<BrowseGate>, mpsc::Receiver<String>) {
    let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
    let gate = Arc::new(BrowseGate::default());
    forward_browse(mdns.clone(), gate.clone(), events, tx, |_| false, |id| id.to_hex(), map);
    (gate, rx)
}

#[test]
fn a_stream_the_daemon_closed_is_browsed_again_until_the_browser_drops_or_the_daemon_ends() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let started = |e| matches!(e, ServiceEvent::SearchStarted(_)).then(|| "started".to_owned());
    let wait = Duration::from_secs(10);
    let ended = Err(mpsc::RecvTimeoutError::Disconnected);
    // A stream whose sender is gone, as mdns-sd leaves one that overflowed.
    let (gate, rx) = forwarded(&mdns, flume::bounded(1).1, started);
    assert_eq!(rx.recv_timeout(wait).as_deref(), Ok("started"), "browsing again");
    gate.close(&mdns.daemon());
    while rx.recv_timeout(wait).is_ok() {}
    assert_eq!(rx.recv_timeout(wait), ended, "the browser dropped, so the thread ended");
    // A daemon that is gone is not asked for ever.
    let gone = mdns.daemon().shutdown().unwrap();
    gone.recv_timeout(wait).unwrap();
    let (_gate, rx) = forwarded(&mdns, flume::bounded(1).1, started);
    assert_eq!(rx.recv_timeout(wait), ended);
}

#[test]
fn a_browse_started_over_gives_every_held_goodbye_its_full_grace_again() {
    let (a, now) = (id(1), Instant::now());
    let mut holds = Holds::default();
    holds.hold(a, now);
    let later = now + GOODBYE_GRACE - Duration::from_millis(1);
    holds.restarted(later);
    assert!(!holds.ask(later), "the new browse was the query");
    assert!(
        holds.due(now + GOODBYE_GRACE).is_empty(),
        "its answer may have been lost"
    );
    assert_eq!(holds.due(later + GOODBYE_GRACE), [a]);
}

#[test]
fn after_a_browse_started_over_a_silent_device_is_lost_and_an_answering_one_is_kept() {
    let _one = ENGINE.relock();
    let (mdns, at) = loopback_engine();
    let (tx, events) = flume::unbounded();
    let (gate, rx) = forwarded(&mdns, events, |e| match e {
        ServiceEvent::ServiceResolved(svc) => Some(svc.fullname),
        _ => None,
    });
    // The lower id is the answering one: goodbyes fall due in id order, so dropping it would be seen first.
    let (answering, silent) = (id(1).to_hex(), id(2).to_hex());
    let wait = Duration::from_secs(10);
    for hex in [&answering, &silent] {
        let txt = [("id", hex.as_str())];
        let info = ServiceInfo::new(SERVICE, hex, "pc.local.", "192.0.2.1", 4433, &txt[..]).unwrap();
        let svc = Box::new(info.as_resolved_service());
        tx.send(ServiceEvent::ServiceResolved(svc)).unwrap();
        assert_eq!(rx.recv_timeout(wait), Ok(format!("{hex}.{SERVICE}")));
    }
    drop(tx); // the stream closes, as on an overflow or a replaced daemon
    let sender = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let deadline = Instant::now() + ASK_GAP + DOUBT_GRACE + wait;
    loop {
        sender.send_to(&forged_announcement(&answering), at).unwrap();
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(heard) if heard == silent => break,
            Ok(heard) => assert_ne!(heard, answering, "a device that answers was reported gone"),
            Err(_) => assert!(Instant::now() < deadline, "the silent device was never reported gone"),
        }
    }
    gate.close(&mdns.daemon());
}

#[test]
fn a_device_is_found_and_lost_by_one_id_or_not_at_all() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let (tx, events) = flume::unbounded();
    let resolved = |e| match e {
        ServiceEvent::ServiceResolved(svc) => Some(svc.fullname),
        _ => None,
    };
    let (gate, rx) = forwarded(&mdns, events, resolved);
    let (honest, renamed) = (id(1).to_hex(), format!("{} (2)", id(2).to_hex()));
    let announce = |instance: &str, txt_id: PeerId| {
        let hex = txt_id.to_hex();
        let txt = [("id", hex.as_str())];
        let info = ServiceInfo::new(SERVICE, instance, "pc.local.", "192.0.2.1", 4433, &txt[..]).unwrap();
        let svc = Box::new(info.as_resolved_service());
        tx.send(ServiceEvent::ServiceResolved(svc)).unwrap();
    };
    // Names nobody, then names someone else: neither could ever be reported gone.
    announce("x", id(3));
    announce(&id(4).to_hex(), id(5));
    announce(&honest, id(1));
    announce(&renamed, id(2));
    let wait = Duration::from_secs(10);
    for instance in [&honest, &renamed] {
        assert_eq!(rx.recv_timeout(wait), Ok(format!("{instance}.{SERVICE}")));
    }
    let full = format!("{renamed}.{SERVICE}");
    tx.send(ServiceEvent::ServiceRemoved(SERVICE.into(), full)).unwrap();
    assert_eq!(
        rx.recv_timeout(wait),
        Ok(id(2).to_hex()),
        "gone under the id it was found by"
    );
    gate.close(&mdns.daemon());
}

#[test]
fn a_device_heard_while_the_queue_is_full_is_still_reported() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let (tx, events) = flume::unbounded();
    let (gate, rx) = forwarded(&mdns, events, |e| match e {
        ServiceEvent::ServiceResolved(svc) => Some(svc.fullname),
        _ => None,
    });
    let ids: Vec<String> = (0..=EVENT_QUEUE as u16).map(|i| id(i).to_hex()).collect();
    for hex in &ids {
        let txt = [("id", hex.as_str())];
        let info = ServiceInfo::new(SERVICE, hex, "pc.local.", "192.0.2.1", 4433, &txt[..]).unwrap();
        let svc = Box::new(info.as_resolved_service());
        tx.send(ServiceEvent::ServiceResolved(svc)).unwrap();
    }
    // Nothing is read until the thread has taken the last one, for which the queue has no room.
    let wait = Duration::from_secs(10);
    let deadline = Instant::now() + wait;
    while !tx.is_empty() {
        assert!(Instant::now() < deadline, "the thread stopped taking events");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50)); // so that a drop would have happened by now
    for hex in &ids {
        assert_eq!(rx.recv_timeout(wait), Ok(format!("{hex}.{SERVICE}")));
    }
    gate.close(&mdns.daemon());
}

#[test]
fn more_than_the_most_distinct_instances_empties_the_cache_by_browsing_again() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let (tx, events) = flume::unbounded();
    let (gate, rx) = forwarded(&mdns, events, |e| match e {
        ServiceEvent::ServiceResolved(svc) => Some(svc.fullname),
        ServiceEvent::SearchStarted(_) => Some("started".to_owned()),
        _ => None,
    });
    let wait = Duration::from_secs(10);
    let announce = |n: usize| {
        let name = format!("made-up-{n}");
        let info = ServiceInfo::new(SERVICE, &name, "pc.local.", "192.0.2.1", 4433, &[("id", "x")][..]).unwrap();
        tx.send(ServiceEvent::ServiceResolved(Box::new(info.as_resolved_service())))
            .unwrap();
    };
    // Exactly the most is no flood: the browse is not started again.
    (0..MAX_INSTANCES).for_each(announce);
    // Made-up names with no matching id are dropped, so nothing is forwarded; the count still ran.
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    announce(MAX_INSTANCES);
    assert_eq!(rx.recv_timeout(wait).as_deref(), Ok("started"), "browsing again");
    gate.close(&mdns.daemon());
}

#[test]
fn a_date_that_jumped_asks_for_a_new_browse_until_one_went_out_but_a_midnight_does_not() {
    let mut holds = Holds::default();
    assert!(!holds.jumped(100), "the first look");
    assert!(
        !holds.jumped(101) && !holds.jumped(102),
        "each midnight is a day from the last"
    );
    for corrected in [104, 102, 20_000] {
        assert!(holds.jumped(corrected));
        assert!(holds.jumped(corrected), "no browse went out yet");
        holds.day = Some(corrected);
        assert!(!holds.jumped(corrected));
    }
}

/// The dotted `name` as a DNS message spells it.
fn dns_name(name: &str) -> Vec<u8> {
    let labels = name.trim_end_matches('.').split('.');
    let mut out: Vec<u8> = labels
        .flat_map(|l| [&[l.len() as u8][..], l.as_bytes()].concat())
        .collect();
    out.push(0);
    out
}

/// An unsigned mDNS response with `records` (owner, type, data), all living `ttl` seconds.
fn dns_response(ttl: u32, records: &[(&str, u8, Vec<u8>)]) -> Vec<u8> {
    let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, records.len() as u8, 0, 0, 0, 0];
    for (owner, kind, data) in records {
        packet.extend(dns_name(owner));
        packet.extend([0, *kind, 0, 1]);
        packet.extend(ttl.to_be_bytes());
        packet.extend((data.len() as u16).to_be_bytes());
        packet.extend(data);
    }
    packet
}

/// An unsigned goodbye (a TTL-0 PTR) for `hex`, as any host on the LAN could send it.
fn forged_goodbye(hex: &str) -> Vec<u8> {
    dns_response(0, &[(SERVICE, 12, dns_name(&format!("{hex}.{SERVICE}")))])
}

/// An unsigned announcement of `hex`, complete enough to be resolved, that lives for days.
fn forged_announcement(hex: &str) -> Vec<u8> {
    announcement(hex, "pc.local", Ipv4Addr::new(192, 0, 2, 1), &[])
}

/// An unsigned announcement of `hex` at `ip` on the host `host`, with the `more` TXT entries besides its id.
fn announcement(hex: &str, host: &str, ip: Ipv4Addr, more: &[String]) -> Vec<u8> {
    let full = format!("{hex}.{SERVICE}");
    let srv = [&[0, 0, 0, 0, 0x11, 0x51][..], &dns_name(host)].concat();
    let txt = std::iter::once(&format!("id={hex}"))
        .chain(more)
        .flat_map(|e| [&[e.len() as u8][..], e.as_bytes()].concat())
        .collect();
    let records = [
        (SERVICE, 12, dns_name(&full)),
        (&full, 33, srv),
        (&full, 16, txt),
        (host, 1, ip.octets().to_vec()),
    ];
    dns_response(400_000, &records)
}

/// An engine of its own that hears nothing but this computer's loopback, and the address it hears it at.
fn loopback_engine() -> (Mdns, SocketAddrV4) {
    let (daemon, at) = loopback_daemon();
    let engine = Engine {
        daemon: Mutex::new(daemon),
        prepared: Default::default(),
        replacements: Default::default(),
        stopping: Default::default(),
        browsing: Default::default(),
        own: Default::default(),
    };
    (Mdns(Arc::new(engine)), at)
}

/// The daemon of a [`loopback_engine`].
fn loopback_daemon() -> (ServiceDaemon, SocketAddrV4) {
    // The port was free a moment ago; if somebody took it meanwhile, another one is tried.
    let (daemon, port) = (0..20)
        .find_map(|_| {
            let free = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = free.local_addr().unwrap().port();
            drop(free);
            Some((ServiceDaemon::new_with_port(port).ok()?, port))
        })
        .expect("a free port");
    daemon.disable_interface(IfKind::All).unwrap();
    daemon.enable_interface(IfKind::LoopbackV4).unwrap();
    (daemon, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

#[test]
fn the_browser_reports_no_device_at_an_address_off_our_lan() {
    let (mdns, at) = loopback_engine();
    let (_browser, rx) = Browser::start(&mdns).expect("browse");
    let sender = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let txt = [format!("os={}", Os::Windows.id()), format!("v={PROTOCOL_VERSION}")];
    let (public, private) = (PeerId([0x11; 16]), PeerId([0x22; 16]));
    let far = announcement(&public.to_hex(), "far.local", Ipv4Addr::new(192, 0, 2, 1), &txt);
    let near = announcement(&private.to_hex(), "near.local", Ipv4Addr::new(10, 255, 254, 253), &txt);
    // Sent again until heard, the public one first each time; the daemon ignores a device while no browse is live.
    let deadline = Instant::now() + Duration::from_secs(20);
    let heard = loop {
        sender.send_to(&far, at).unwrap();
        sender.send_to(&near, at).unwrap();
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Change::Found(heard)) => break heard,
            _ => assert!(Instant::now() < deadline, "never heard the device on our LAN"),
        }
    };
    assert_eq!(heard.id, private);
}

#[test]
fn a_cache_too_full_to_replay_is_emptied_so_that_new_devices_are_heard_again() {
    let (mdns, at) = loopback_engine();
    let sender = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let wait = Duration::from_secs(10);
    // A stranger fills the cache and leaves. Each one is awaited, so that no datagram is lost.
    let events = mdns.daemon().browse(SERVICE).unwrap();
    while !matches!(events.recv_timeout(wait).unwrap(), ServiceEvent::SearchStarted(_)) {}
    for i in 0..1000 {
        sender.send_to(&forged_announcement(&id(i).to_hex()), at).unwrap();
        while !matches!(events.recv_timeout(wait).unwrap(), ServiceEvent::ServiceResolved(_)) {}
    }
    // The flood check goes by the daemon's own names for its counts.
    let counts = mdns.daemon().get_metrics().unwrap().recv_timeout(wait).unwrap();
    assert!(cached_records(&counts) >= 1000, "{counts:?}");
    assert!(held_timers(&counts) > 0, "{counts:?}");
    // Nobody reads this one, so the replay closes it.
    let unread = mdns.daemon().browse(SERVICE).unwrap();
    let deadline = Instant::now() + wait;
    while !unread.is_disconnected() {
        assert!(Instant::now() < deadline, "the cache is not full enough to overflow");
        std::thread::sleep(Duration::from_millis(5));
    }
    // A consumer that takes its time over every device, as the app does.
    let newcomer = id(u16::MAX).to_hex();
    let (gate, rx) = forwarded(&mdns, unread, |e| match e {
        ServiceEvent::ServiceResolved(svc) => {
            std::thread::sleep(Duration::from_millis(1));
            svc.fullname.starts_with(&id(u16::MAX).to_hex()).then_some(svc.fullname)
        }
        _ => None,
    });
    // Announced again and again: the daemon ignores a device while no browse is live.
    let deadline = Instant::now() + Duration::from_secs(20);
    let heard = loop {
        sender.send_to(&forged_announcement(&newcomer), at).unwrap();
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(heard) => break heard,
            Err(e) => assert!(Instant::now() < deadline, "never heard the newcomer: {e}"),
        }
    };
    assert_eq!(heard, format!("{newcomer}.{SERVICE}"));
    // What the stranger left is gone from the cache, not only from the stream.
    let cached = mdns.daemon().browse_cache(SERVICE).unwrap();
    let left = std::iter::from_fn(|| cached.recv_timeout(wait).ok())
        .take_while(|e| !matches!(e, ServiceEvent::SearchStopped(_)))
        .filter(|e| matches!(e, ServiceEvent::ServiceResolved(_)))
        .count();
    assert_eq!(left, 1, "only the newcomer");
    gate.close(&mdns.daemon());
}

#[test]
#[ignore = "needs a LAN, and announces a fake neighbour on it"]
fn a_forged_goodbye_does_not_remove_a_device_that_is_still_there() {
    let _one = ENGINE.relock();
    let &(ours, prefix) = own_subnets()
        .iter()
        .find(|(_, p)| *p <= 30)
        .expect("a LAN with room for a neighbour");
    let neighbour = Ipv4Addr::from(u32::from(ours) ^ (1 << (31 - prefix)));
    let mdns = Mdns::start().expect("engine");
    let (_browser, rx) = Browser::start(&mdns).expect("browse");
    let other = PeerId([0x6d; 16]);
    let neighbours = Mdns::start().map(|_| ServiceDaemon::new().unwrap()).unwrap();
    neighbours.set_multicast_loop_v4(true).unwrap();
    let full = announce_on(&neighbours, other, "Neighbour", neighbour);
    let wait = |until: &dyn Fn(&Change) -> bool, secs: u64| {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(change) if until(&change) => return Some(change),
                _ => {}
            }
        }
        None
    };
    assert!(wait(&|c| matches!(c, Change::Found(n) if n.id == other), 10).is_some());
    let sock = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
    // Bound to the LAN address too: a VPN that routes 224/4 through its tunnel refuses the send otherwise.
    sock.bind(&SocketAddrV4::new(ours, 0).into()).unwrap();
    sock.set_multicast_if_v4(&ours).unwrap();
    sock.send_to(
        &forged_goodbye(&other.to_hex()),
        &SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353).into(),
    )
    .unwrap();
    assert_eq!(
        wait(&|c| *c == Change::Lost(other), 8),
        None,
        "the device answered, so the goodbye was not its own"
    );
    neighbours.unregister(&full).unwrap();
    assert!(
        wait(&|c| *c == Change::Lost(other), 10).is_some(),
        "a real goodbye still removes it"
    );
}

#[test]
fn a_withdrawn_announcement_is_still_ours_until_its_goodbye_has_looped_back() {
    let _one = ENGINE.relock();
    let (mdns, gone) = (loopback_engine().0, PeerId([0x3c; 16]));
    let mut live = Live {
        ann: Announcement {
            fp: [1; 32],
            name: "n".into(),
            os: Os::Linux,
            port: 4433,
        },
        mdns: mdns.clone(),
        keys: BTreeSet::new(),
        pairing: None,
        up: BTreeMap::from([(gone, "not.registered".into())]),
        on: 0,
    };
    mdns.0.own.relock().insert(gone, None);
    let (goodbyes, _) = live.sync();
    assert_eq!(goodbyes.len(), 1, "the one who ends waits for it");
    assert!(
        goodbyes[0].recv_timeout(Duration::from_secs(5)).is_ok(),
        "the daemon answers"
    );
    assert!(
        live.up.is_empty() && mdns.is_own(&gone),
        "our own goodbye must still be filtered"
    );
    mdns.0.own.relock().insert(gone, Some(Instant::now()));
    assert!(!mdns.is_own(&gone), "and forgotten once that time has passed");
    mdns.0.own.relock().clear();
}

#[test]
fn a_withdrawal_the_daemon_has_no_room_for_is_kept_for_a_retry_and_one_it_refuses_is_let_go() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let mut live = Live {
        ann: Announcement {
            fp: [1; 32],
            name: "n".into(),
            os: Os::Linux,
            port: 4433,
        },
        mdns: mdns.clone(),
        keys: BTreeSet::new(),
        pairing: None,
        up: BTreeMap::from([(id(1), format!("{HEX}.{SERVICE}"))]),
        on: 0,
    };
    mdns.0.own.relock().insert(id(1), None);
    let (sent, again) = live.sync_with(|_| Err(mdns_sd::Error::Again));
    assert!(again && sent.is_empty(), "a full queue is tried again soon");
    assert!(
        live.up.contains_key(&id(1)) && mdns.0.own.relock()[&id(1)].is_none(),
        "still announced"
    );
    let (sent, again) = live.sync_with(|_| Err(mdns_sd::Error::DaemonShutdown));
    assert!(!again && sent.is_empty(), "no other refusal passes with a retry");
    assert!(live.up.is_empty() && mdns.0.own.relock()[&id(1)].is_some(), "withdrawn");
    mdns.0.own.relock().clear();
}

#[test]
fn a_network_watch_the_daemon_refuses_ends_the_start_and_frees_the_browser_slot() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    let refused = Browser::start_watching(
        &mdns,
        || (),
        |_| (),
        |_| Ok(()),
        |_| None::<()>,
        |_, _, _, _| Err(mdns_sd::Error::Again),
    );
    assert!(matches!(refused, Err(DiscoveryError::Mdns(mdns_sd::Error::Again))));
    assert!(!mdns.0.browsing.load(SeqCst), "the refusal frees the browser slot");
    assert!(
        Browser::start(&mdns).is_ok(),
        "so the next start is not refused as running"
    );
}

#[test]
fn a_goodbye_whose_query_could_not_go_out_is_reported_after_its_grace_unless_nobody_listens() {
    let _one = ENGINE.relock();
    let mdns = loopback_engine().0;
    mdns.daemon()
        .shutdown()
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let removed = || ServiceEvent::ServiceRemoved(SERVICE.into(), format!("{HEX}.{SERVICE}"));
    let wait = GOODBYE_GRACE + Duration::from_secs(5);
    let (tx, events) = flume::unbounded();
    let (_gate, rx) = forwarded(&mdns, events, |_| None);
    tx.send(removed()).unwrap();
    assert_eq!(
        rx.recv_timeout(wait).as_deref(),
        Ok(HEX),
        "the daemon is gone, the goodbye still counts"
    );
    // With the receiver gone, the thread ends once the goodbye falls due, and lets go of its stream.
    let (tx, events) = flume::unbounded();
    drop(forwarded(&mdns, events, |_| None));
    tx.send(removed()).unwrap();
    let deadline = Instant::now() + wait;
    while !tx.is_disconnected() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(tx.is_disconnected(), "the thread ended");
}

#[test]
fn the_cache_is_over_its_cap_by_the_sum_of_every_kind_of_record() {
    let now = Instant::now();
    let due = |counts: &[(&str, i64)]| restart_due(Some(&metrics(counts)), &mut 0, None, now);
    let kinds = [
        "cached-ptr",
        "cached-srv",
        "cached-addr",
        "cached-txt",
        "cached-nsec",
        "cached-subtype",
    ];
    for kind in kinds {
        // The others stay at the cap: only this kind takes the sum over it.
        let other = if kind == "cached-ptr" {
            "cached-srv"
        } else {
            "cached-ptr"
        };
        assert!(due(&[(other, MAX_CACHED), (kind, 1)]), "{kind}");
    }
    let quiet = [
        ("cached-addr", MAX_CACHED),
        ("cache-refresh-addr", MAX_CACHED),
        ("respond", MAX_CACHED),
        ("timer", MAX_TIMERS),
    ];
    assert!(!due(&quiet), "only cached records count, and both caps are allowed");
    for over in [("cached-addr", MAX_CACHED + 1), ("timer", MAX_TIMERS + 1)] {
        let flooded = metrics(&[over]);
        let soon = now + PURGE_GAP - Duration::from_millis(1);
        assert!(!restart_due(Some(&flooded), &mut 0, Some(now), soon), "{over:?}");
        assert!(
            restart_due(Some(&flooded), &mut 0, Some(now), now + PURGE_GAP),
            "{over:?}"
        );
    }
}

/// A daemon's metrics with these counts.
fn metrics(counts: &[(&str, i64)]) -> HashMap<String, i64> {
    counts.iter().map(|(n, c)| ((*n).to_owned(), *c)).collect()
}

#[test]
fn a_daemon_that_does_not_answer_three_checks_in_a_row_counts_as_flooded() {
    let now = Instant::now();
    let (quiet, mut missed) = (metrics(&[]), 0);
    assert!(!restart_due(None, &mut missed, None, now));
    assert!(!restart_due(None, &mut missed, None, now));
    assert!(!restart_due(Some(&quiet), &mut missed, None, now));
    assert!(!restart_due(None, &mut missed, None, now), "an answer starts over");
    assert!(!restart_due(None, &mut missed, None, now));
    assert!(restart_due(None, &mut missed, None, now), "the third in a row");
    let soon = now + PURGE_GAP - Duration::from_millis(1);
    assert!(!restart_due(None, &mut missed, Some(now), soon), "rate-limited too");
    assert!(restart_due(None, &mut missed, Some(now), now + PURGE_GAP));
}

#[test]
fn a_replaced_daemon_is_browsed_and_watched_in_its_turn_with_the_same_selections() {
    let (mdns, _) = loopback_engine();
    let wait = Duration::from_secs(20);
    let prepared = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = prepared.clone();
    let (browser, rx) = Browser::start_with(
        &mdns,
        || "changed".to_owned(),
        |id| id.to_hex(),
        move |_| {
            count.fetch_add(1, SeqCst);
            Ok(())
        },
        |e| match e {
            ServiceEvent::ServiceResolved(svc) => Some(svc.fullname),
            _ => None,
        },
    )
    .expect("browse");
    let (daemon, at) = loopback_daemon();
    mdns.replace(|| Ok(daemon)).expect("replaced");
    assert_eq!(prepared.load(SeqCst), 2, "the browser's selections are made again");
    let sender = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let name = format!("{}.{SERVICE}", id(7).to_hex());
    let (mut heard, mut watched, mut up) = (false, false, true);
    let deadline = Instant::now() + wait;
    while !(heard && watched) {
        assert!(Instant::now() < deadline, "heard: {heard}, watched: {watched}");
        sender.send_to(&forged_announcement(&id(7).to_hex()), at).unwrap();
        // An address going and coming back, until the watch has moved over and says so.
        if !watched {
            up = !up;
            let daemon = mdns.daemon();
            if up {
                daemon.enable_interface(IfKind::LoopbackV4).unwrap();
            } else {
                daemon.disable_interface(IfKind::LoopbackV4).unwrap();
            }
        } else if !up {
            up = true;
            mdns.daemon().enable_interface(IfKind::LoopbackV4).unwrap();
        }
        while let Ok(change) = rx.recv_timeout(Duration::from_millis(200)) {
            heard |= change == name;
            watched |= change == "changed";
            if heard && watched {
                break;
            }
        }
    }
    drop(browser);
}

#[test]
fn announcements_are_registered_again_on_a_daemon_that_replaced_theirs() {
    let (mdns, _) = loopback_engine();
    let mut live = Live {
        ann: Announcement {
            fp: [1; 32],
            name: "Desk".into(),
            os: Os::Linux,
            port: 4433,
        },
        mdns: mdns.clone(),
        keys: BTreeSet::new(),
        pairing: Some(id(3)),
        up: BTreeMap::new(),
        on: 0,
    };
    let registered = |mdns: &Mdns| {
        let metrics = mdns.daemon().get_metrics().unwrap();
        let metrics = metrics.recv_timeout(Duration::from_secs(10)).unwrap();
        metrics.get("register").copied().unwrap_or(0)
    };
    live.sync();
    assert_eq!(registered(&mdns), 1);
    let (daemon, _) = loopback_daemon();
    mdns.replace(|| Ok(daemon)).expect("replaced");
    live.sync();
    assert_eq!(registered(&mdns), 1, "the new daemon has it too");
}

#[test]
fn no_daemon_is_replaced_while_the_one_replaced_before_it_has_not_stopped() {
    let (mdns, _) = loopback_engine();
    let (still, running) = flume::bounded(1);
    *mdns.0.stopping.relock() = Some(running);
    let (daemon, _) = loopback_daemon();
    assert!(
        matches!(mdns.replace(|| Ok(daemon)), Err(mdns_sd::Error::Again)),
        "one left behind at most"
    );
    drop(still);
    let (daemon, _) = loopback_daemon();
    mdns.replace(|| Ok(daemon))
        .expect("the old one is gone, so a new one may come");
}
