use super::*;

use crate::testing::scratch;

#[test]
fn peers_round_trip_and_survive_hostile_input() {
    let (a, b) = (PeerId([0xab; 16]), PeerId([1; 16]));
    let full = Known {
        name: "Office PC".into(),
        os: Some(Os::Windows),
        side: Some(Side::Left),
        ..Known::default()
    };
    let peers = BTreeMap::from([(a, full.clone()), (b, Known::default())]);
    // A peer with nothing known is not written; the rest comes back as it was.
    assert_eq!(parse_peers(&render_peers(&peers)), BTreeMap::from([(a, full)]));
    let key = a.to_hex();
    let text = format!(
        "zz\tx\n{}\tshort\n{key}\ta\rb\x1bc \tbeos\tsideways\nno tab here\n",
        &key[2..]
    );
    let got = parse_peers(&text);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[&a],
        Known {
            name: "abc".into(),
            os: None,
            ..Known::default()
        }
    );
    assert_eq!(
        sanitize_name("a\u{202e}b"),
        "ab",
        "direction overrides are invisible characters"
    );
}

#[test]
fn one_write_round_trips() {
    let dir = scratch("peers-roundtrip");
    let a = PeerId([1; 16]);
    let peers = BTreeMap::from([(
        a,
        Known {
            name: "Desk".into(),
            os: Some(Os::Linux),
            side: Some(Side::Left),
            address: Some("192.168.1.7:4433".parse().unwrap()),
            ..Known::default()
        },
    )]);
    write_peers(&dir, &peers).unwrap();
    assert_eq!(load_peers(&dir).unwrap(), peers);
    assert_eq!(
        load_names_oses(&dir).unwrap(),
        (BTreeMap::from([(a, "Desk".into())]), BTreeMap::from([(a, Os::Linux)]))
    );
    assert_eq!(
        load_addresses(&dir).unwrap(),
        BTreeMap::from([(a, "192.168.1.7:4433".parse().unwrap())])
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pro_writes_keep_the_sides_and_drop_the_forgotten() {
    let dir = scratch("peers-pro");
    let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
    let side = Known {
        side: Some(Side::Left),
        ..Known::default()
    };
    write_peers(&dir, &BTreeMap::from([(a, side.clone()), (b, side)])).unwrap();
    write_names_oses(
        &dir,
        &BTreeMap::from([(a, "Desk".into())]),
        &BTreeMap::from([(a, Os::MacOs)]),
    )
    .unwrap();
    let peers = load_peers(&dir).unwrap();
    assert_eq!(peers.len(), 1, "a computer in neither map is gone");
    assert_eq!(
        peers[&a],
        Known {
            name: "Desk".into(),
            os: Some(Os::MacOs),
            side: Some(Side::Left),
            ..Known::default()
        }
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_missing_file_is_empty_but_an_unreadable_one_is_an_error_and_is_never_written_over() {
    let dir = scratch("peers-unreadable");
    assert_eq!(load_peers(&dir).unwrap(), BTreeMap::new(), "nothing saved yet");
    // A directory where the file should be: reading it fails, as a locked or too-large file does.
    std::fs::create_dir(dir.join(PEERS_FILE)).unwrap();
    assert!(load_peers(&dir).is_err());
    assert!(load_names_oses(&dir).is_err());
    assert!(load_addresses(&dir).is_err());
    let named = BTreeMap::from([(PeerId([1; 16]), "Desk".to_owned())]);
    assert!(write_names_oses(&dir, &named, &BTreeMap::new()).is_err());
    std::fs::remove_dir(dir.join(PEERS_FILE)).unwrap();
    std::fs::write(dir.join(PEERS_FILE), vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
    assert!(load_peers(&dir).is_err(), "too large is an error, not a truncation");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_read_only_folder_fails_the_save_and_keeps_the_old_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("peers-ro");
    let a = PeerId([1; 16]);
    let old = BTreeMap::from([(
        a,
        Known {
            name: "Old".into(),
            ..Known::default()
        },
    )]);
    write_peers(&dir, &old).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Root ignores directory permissions, so only assert where the folder really is read-only.
    if std::fs::File::create(dir.join("probe")).is_err() {
        let new = BTreeMap::from([(
            a,
            Known {
                name: "New".into(),
                ..Known::default()
            },
        )]);
        assert!(matches!(write_peers(&dir, &new), Err(NetError::Io(_))));
        assert_eq!(load_peers(&dir).unwrap(), old);
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// What the build before placements did with a line: its first four fields and nothing else.
fn old_read(line: &str) -> (String, String, Option<Os>, Option<Side>) {
    let mut f = line.split('\t');
    let id = f.next().unwrap().to_owned();
    let name = f.next().unwrap_or("").to_owned();
    let os = f.next().and_then(|s| Os::from_id(s.trim()));
    let side = f.next().and_then(|s| s.trim().parse().ok());
    (id, name, os, side)
}

#[test]
fn an_old_file_reads_as_its_side_and_is_not_rewritten_by_reading() {
    let dir = scratch("peers-old");
    let a = PeerId([1; 16]);
    let old = format!("{}\tDesk\twindows\tabove\n", a.to_hex());
    std::fs::write(dir.join(PEERS_FILE), &old).unwrap();
    let got = &load_peers(&dir).unwrap()[&a];
    assert_eq!(
        (got.side, got.placement, got.monitors.is_empty(), got.last, got.address),
        (Some(Side::Above), None, true, 0, None)
    );
    assert_eq!(
        got.arrangement(),
        Arrangement::Side(Side::Above),
        "a side word maps through from_side"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(PEERS_FILE)).unwrap(),
        old,
        "reading writes nothing"
    );
    // Nothing known at all still means the right.
    assert_eq!(Known::default().arrangement(), Arrangement::Side(Side::Right));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_new_line_round_trips_and_an_older_build_still_reads_its_side_word() {
    let a = PeerId([3; 16]);
    let placement = Placement {
        mine: 1,
        side: Side::Below,
        theirs: 0,
        offset: -120,
    };
    let known = Known {
        name: "Studio".into(),
        os: Some(Os::MacOs),
        // The word an older build wrote earlier is superseded by the placement's.
        side: Some(Side::Left),
        placement: Some(placement),
        monitors: vec![rect(0, 0, 1440, 900), rect(1440, 100, 800, 600)],
        last: 7,
        address: Some("192.168.1.20:4711".parse().unwrap()),
    };
    let text = render_peers(&BTreeMap::from([(a, known.clone())]));
    assert_eq!(
        text,
        format!(
            "{}\tStudio\tmacos\tbelow\t1:below:0:-120\t0,0,1440,900;1440,100,800,600\t7\t192.168.1.20:4711\tpx\n",
            a.to_hex()
        )
    );
    let back = &parse_peers(&text)[&a];
    assert_eq!(
        back,
        &Known {
            side: Some(Side::Below),
            ..known
        }
    );
    assert_eq!(back.arrangement(), Arrangement::Saved(placement));
    assert_eq!(
        old_read(text.trim_end()),
        (a.to_hex(), "Studio".to_owned(), Some(Os::MacOs), Some(Side::Below)),
        "the first four fields are the old format's"
    );
}

#[test]
fn bad_placements_and_monitors_read_as_nothing() {
    let a = PeerId([4; 16]);
    let line = |placement: &str, monitors: &str, last: &str| {
        format!(
            "{}\tn\tlinux\tleft\t{placement}\t{monitors}\t{last}\t\tpx\n",
            a.to_hex()
        )
    };
    for bad in [
        "",
        "1:below:0",
        "1:sideways:0:5",
        "300:left:0:0",
        "-1:left:0:0",
        "1:left:0:x",
        "1:left:0:5:9",
        "a:b:c:d",
    ] {
        let k = &parse_peers(&line(bad, "", ""))[&a];
        assert_eq!(k.placement, None, "{bad:?}");
        assert_eq!(
            k.arrangement(),
            Arrangement::Side(Side::Left),
            "{bad:?} falls back to the side word"
        );
    }
    let sixteen = |n: usize| {
        (0..n)
            .map(|i| format!("{},0,10,10", i * 10))
            .collect::<Vec<_>>()
            .join(";")
    };
    assert_eq!(parse_peers(&line("", &sixteen(16), ""))[&a].monitors.len(), 16);
    for bad in [
        sixteen(17).as_str(),
        "0,0,10",
        "0,0,10,10,1",
        "0,0,0,10",
        "0,0,10,x",
        "0,0,10,10;5,5,10,10",
        "0,0,99999999999,10",
        "-5,-5,10,10;;",
    ] {
        let k = &parse_peers(&line("", bad, "x"))[&a];
        // A set that is not usable is dropped whole; one that only needs moving is moved to the origin.
        assert!(
            k.monitors.is_empty() || k.monitors == [rect(0, 0, 10, 10)],
            "{bad:?}: {:?}",
            k.monitors
        );
        assert_eq!(k.last, 0);
    }
    assert!(
        parse_peers(&line("", "0,0,10,10;5,5,10,10", ""))[&a]
            .monitors
            .is_empty(),
        "overlap"
    );
    for bad in ["x", "1.2.3.4", "1.2.3.4:99999", "[::1]:5"] {
        assert_eq!(
            parse_peers(&format!("{}\tn\tlinux\tleft\t\t\t1\t{bad}\tpx\n", a.to_hex()))[&a].address,
            None,
            "{bad:?}"
        );
    }
}

#[test]
fn a_pro_write_keeps_the_placement_monitors_and_rank() {
    let dir = scratch("peers-pro-keeps");
    let a = PeerId([5; 16]);
    let known = Known {
        name: "Old".into(),
        os: Some(Os::Linux),
        placement: Some(Placement {
            mine: 0,
            side: Side::Above,
            theirs: 0,
            offset: 3,
        }),
        monitors: vec![rect(0, 0, 100, 100)],
        last: 2,
        ..Known::default()
    };
    write_peers(&dir, &BTreeMap::from([(a, known.clone())])).unwrap();
    write_names_oses(&dir, &BTreeMap::from([(a, "New".into())]), &BTreeMap::new()).unwrap();
    let got = &load_peers(&dir).unwrap()[&a];
    assert_eq!((got.name.as_str(), got.os), ("New", None));
    assert_eq!(
        (got.placement, &got.monitors, got.last),
        (known.placement, &known.monitors, 2)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_pro_address_save_keeps_the_rest_and_brings_no_one_back() {
    let dir = scratch("peers-pro-address");
    let (a, b, gone) = (PeerId([6; 16]), PeerId([7; 16]), PeerId([8; 16]));
    let known = Known {
        name: "Desk".into(),
        os: Some(Os::Linux),
        monitors: vec![rect(0, 0, 100, 100)],
        last: 3,
        address: Some("10.0.0.1:4433".parse().unwrap()),
        ..Known::default()
    };
    let other = Known {
        name: "Other".into(),
        ..Known::default()
    };
    write_peers(&dir, &BTreeMap::from([(a, known.clone()), (b, other.clone())])).unwrap();
    let at: SocketAddrV4 = "10.0.0.2:4433".parse().unwrap();
    save_address(&dir, a, at).unwrap();
    save_address(&dir, gone, at).unwrap();
    let want = Known {
        address: Some(at),
        ..known
    };
    assert_eq!(load_peers(&dir).unwrap(), BTreeMap::from([(a, want), (b, other)]));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_line_from_before_native_pixels_keeps_its_monitor_pair_but_not_its_numbers() {
    let a = PeerId([9; 16]);
    let old = format!(
        "{}\tLaptop\twindows\tleft\t0:left:1:300\t0,0,1536,864\t3\t192.168.1.5:4711\n",
        a.to_hex()
    );
    let k = &parse_peers(&old)[&a];
    let level = Placement {
        mine: 0,
        side: Side::Left,
        theirs: 1,
        offset: 0,
    };
    assert_eq!(
        k.arrangement(),
        Arrangement::Saved(level),
        "the offset was in the old unit"
    );
    assert!(
        k.monitors.is_empty(),
        "sizes in the old unit are learned again on connect"
    );
    assert_eq!((k.name.as_str(), k.last), ("Laptop", 3), "the rest is unit-free");
    // Written back with the marker, it reads as it is.
    assert_eq!(&parse_peers(&render_peers(&BTreeMap::from([(a, k.clone())])))[&a], k);
}
