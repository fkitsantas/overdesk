use super::*;

/// A fresh, empty folder for one test, named for it and this process.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("overdesk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn peers_round_trip_and_survive_hostile_input() {
    let (a, b) = (PeerId([0xab; 16]), PeerId([1; 16]));
    let full = Known {
        name: "Office PC".into(),
        os: Some(Os::Windows),
        side: Some(Side::Left),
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
            side: None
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
        },
    )]);
    write_peers(&dir, &peers).unwrap();
    assert_eq!(load_peers(&dir).unwrap(), peers);
    assert_eq!(
        load_side(&dir, &PeerId([2; 16])),
        Side::Right,
        "unknown reads as the default"
    );
    assert_eq!(
        (load_names(&dir)[&a].as_str(), load_oses(&dir)[&a]),
        ("Desk", Os::Linux)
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
            side: Some(Side::Left)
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
    assert!(load_names(&dir).is_empty(), "a viewer shows nothing");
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
