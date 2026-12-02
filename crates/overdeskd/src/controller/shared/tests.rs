use super::*;

#[test]
fn an_unreadable_peers_file_is_not_written_over_and_the_user_is_told_once() {
    let dir = std::env::temp_dir().join(format!("overdesk-shared-unreadable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(overdesk_net::store::Store::open(&dir).unwrap());
    let (fp, id) = ([4u8; 32], PeerId([4; 16]));
    store.pin(fp).unwrap();
    let junk = vec![b'x'; 70 * 1024]; // over the cap: unreadable, though it is there
    std::fs::write(dir.join(super::super::persist::PEERS_FILE), &junk).unwrap();
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me {
        name: "me".into(),
        os: Os::Linux,
        width: 1,
        height: 1,
        features: 0,
    };
    let loaded = super::super::persist::load_peers(&dir);
    let shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir.clone(), store),
        loaded,
        me,
        None,
        Arc::new(crate::testing::Silent),
    );
    assert!(
        rx.borrow()
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Couldn't read the saved names"))
    );
    shared.learn_peer(&fp, id, ("Desk", Os::Linux), None);
    assert_eq!(shared.peers.relock()[&id].name, "Desk", "still known for this run");
    assert_eq!(
        std::fs::read(dir.join(super::super::persist::PEERS_FILE)).unwrap(),
        junk,
        "but the file was left as it was"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_failing_peer_is_left_alone_longer_each_time_up_to_a_minute() {
    let secs = |n, floor| backoff(n, Duration::from_secs(floor)).as_secs();
    assert_eq!([1, 2, 3, 4, 5, 6, 99].map(|n| secs(n, 0)), [5, 10, 20, 40, 60, 60, 60]);
    assert_eq!(secs(1, 60), 60, "a wrong device is left alone for a minute at once");
}

#[test]
fn a_new_notice_joins_one_not_yet_read_instead_of_replacing_it() {
    let mut slot = None;
    assert!(add_notice(&mut slot, "One.".into()));
    assert!(add_notice(&mut slot, "Two.".into()));
    assert_eq!(slot.as_deref(), Some("One. Two."));
    assert!(!add_notice(&mut slot, "Two.".into()), "already shown");
    let long = "x".repeat(super::NOTICE_LIMIT);
    slot = Some(long);
    assert!(add_notice(&mut slot, "Late.".into()));
    assert_eq!(slot.as_deref(), Some("Late."), "a full slot is replaced, not grown");
}

/// A [`Shared`] on a fresh folder with its store, and a receiver of what it publishes.
fn fresh(
    name: &str,
) -> (
    Shared,
    watch::Receiver<AppState>,
    PathBuf,
    Arc<overdesk_net::store::Store>,
) {
    let dir = std::env::temp_dir().join(format!("overdesk-shared-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(overdesk_net::store::Store::open(&dir).unwrap());
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me {
        name: "me".into(),
        os: Os::Linux,
        width: 1,
        height: 1,
        features: 0,
    };
    let mut shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir.clone(), store.clone()),
        Ok(Default::default()),
        me,
        None,
        Arc::new(crate::testing::Silent),
    );
    shared.vpn = || false;
    (shared, rx, dir, store)
}

fn heard(id: u8, name: &str, port: u16) -> Nearby {
    Nearby {
        id: PeerId([id; 16]),
        name: name.into(),
        os: Os::Windows,
        address: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port),
        seen: 0,
    }
}

#[test]
fn unreadable_pins_trust_nobody_and_the_user_hears_it_once() {
    let (shared, _rx, dir, store) = fresh("pins-warn");
    store.pin([1; 32]).unwrap();
    std::fs::remove_file(dir.join("pins.txt")).unwrap();
    std::fs::create_dir(dir.join("pins.txt")).unwrap();
    let mut told = Vec::new();
    assert!(pins_or_warn(&shared.book, |t| told.push(t)).is_empty());
    assert_eq!(
        told,
        ["Couldn't read the list of paired computers, so none can connect."]
    );
    assert!(pins_or_warn(&shared.book, |t| told.push(t)).is_empty());
    assert_eq!(told.len(), 1, "told once per outage");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_named_stranger_is_listed_and_forgotten_when_it_leaves() {
    let (shared, rx, dir, _store) = fresh("on-change");
    // A stranger with no name announces nothing a user may see.
    shared.on_change(Change::Found(heard(7, "", 5000)));
    assert!(rx.borrow().nearby.is_empty());
    shared.on_change(Change::Found(heard(8, "Desk PC", 5001)));
    let listed: Vec<_> = rx
        .borrow()
        .nearby
        .iter()
        .map(|d| (d.name.clone(), d.paired, d.address.port()))
        .collect();
    assert_eq!(listed, [("Desk PC".to_string(), false, 5001)]);
    // The goodbye of a device we were told had left clears that mark, and takes it off the list.
    let id = rx.borrow().nearby[0].id;
    shared.left.relock().insert(id);
    shared.on_change(Change::Lost(id));
    assert!(!shared.left.relock().contains(&id));
    assert!(rx.borrow().nearby.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_change_of_our_own_addresses_wakes_the_redial() {
    let (shared, _rx, dir, _store) = fresh("network");
    shared.on_change(Change::NetworkChanged);
    tokio::time::timeout(Duration::from_secs(1), shared.network.notified())
        .await
        .expect("the redial loop was woken");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_dial_that_found_someone_else_drops_that_announcement_only_at_that_address() {
    let (shared, rx, dir, _store) = fresh("drop-found");
    shared.on_change(Change::Found(heard(8, "Desk PC", 5001)));
    let id = rx.borrow().nearby[0].id;
    let at = |port| std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
    shared.drop_found(id, at(9999));
    assert_eq!(rx.borrow().nearby.len(), 1, "an announcement elsewhere stays");
    shared.drop_found(id, at(5001));
    assert!(rx.borrow().nearby.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_forget_that_cannot_be_written_tells_the_user_to_try_again() {
    use std::os::unix::fs::PermissionsExt;
    let (shared, rx, dir, store) = fresh("forget-fails");
    let fp = [3; 32];
    store.pin(fp).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    shared.forget_files(peer_id(&fp));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        rx.borrow().notice.as_deref(),
        Some("Couldn't forget that computer. Try again.")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_peer_being_forgotten_is_untrusted_at_once_and_an_unpinned_peer_is_not_learned() {
    let (shared, _rx, dir, store) = fresh("forgetting");
    let (keep, going) = ([1; 32], [2; 32]);
    store.pin(keep).unwrap();
    store.pin(going).unwrap();
    shared.forgetting.relock().insert(peer_id(&going));
    assert_eq!(*shared.pins(), BTreeSet::from([keep]));
    assert_eq!(shared.pin_of(peer_id(&going)), None);
    assert_eq!(shared.pin_of(peer_id(&keep)).map(|p| p.0), Some(keep));
    let stranger = ([9; 32], PeerId([9; 16]));
    shared.learn_peer(&stranger.0, stranger.1, ("Nobody", Os::Linux), None);
    assert!(!shared.peers.relock().contains_key(&stranger.1));
    std::fs::remove_dir_all(dir).unwrap();
}
