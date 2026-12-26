use super::*;
use crate::controller::persist::load_peers;

#[test]
fn an_unreadable_peers_file_is_not_written_over_and_the_user_is_told_once() {
    let dir = crate::testing::scratch("shared-unreadable");
    let store = Arc::new(overdesk_net::store::Store::open(&dir).unwrap());
    let (fp, id) = ([4u8; 32], PeerId([4; 16]));
    store.pin(fp).unwrap();
    let junk = vec![b'x'; 70 * 1024]; // over the cap: unreadable, though it is there
    std::fs::write(dir.join(super::super::persist::PEERS_FILE), &junk).unwrap();
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me::new("me", Os::Linux, 1, 1);
    let loaded = super::super::persist::load_peers(&dir);
    let shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir.clone(), store),
        loaded,
        (me, PeerId([0xee; 16])),
        None,
        Arc::new(crate::testing::Silent),
    );
    assert!(
        rx.borrow()
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Couldn't read the saved names"))
    );
    shared.learn_peer(&fp, id, ("Desk", Os::Linux), vec![]);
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
    let dir = crate::testing::scratch(&format!("shared-{name}"));
    let store = Arc::new(overdesk_net::store::Store::open(&dir).unwrap());
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me::new("me", Os::Linux, 1, 1);
    let mut shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir.clone(), store.clone()),
        Ok(Default::default()),
        (me, PeerId([0xee; 16])),
        None,
        Arc::new(crate::testing::Silent),
    );
    shared.vpn = || false;
    (shared, rx, dir, store)
}

#[tokio::test]
async fn a_reading_for_the_idle_desk_waits_for_the_one_under_way() {
    /// Counts how often its monitors were read.
    #[derive(Default)]
    struct Counted(AtomicU64);
    impl crate::Clipboard for Counted {}
    impl crate::Platform for Counted {
        fn swallow(&self, _: bool) {}
        fn inject(&self, _: overdesk_core::engine::Inject) {}
        fn monitors(&self) -> Vec<Rect> {
            self.0.fetch_add(1, Ordering::SeqCst);
            vec![rect(0, 0, 800, 600)]
        }
    }
    let (mut shared, _rx, dir, _store) = fresh("read-guard");
    let counted = Arc::new(Counted::default());
    shared.platform = counted.clone();
    let shared = Arc::new(shared);
    let held = shared.reading.clone().lock_owned().await;
    shared.read_mine();
    // Long enough for an unguarded read to reach the blocking pool; a correct one never does while this is held.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        counted.0.load(Ordering::SeqCst),
        0,
        "a second thread joined the reading"
    );
    drop(held);
    while shared.mine.relock().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(counted.0.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_address_a_peer_was_reached_at_is_tried_first_after_a_restart() {
    let (shared, _rx, dir, store) = fresh("good-saved");
    let fp = [6; 32];
    let id = peer_id(&fp);
    store.pin(fp).unwrap();
    let at: std::net::SocketAddrV4 = "192.168.1.20:4711".parse().unwrap();
    shared.good.relock().insert(id, at);
    shared.learn_peer(&fp, id, ("Desk", Os::Linux), vec![]);
    let (state, _rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let again = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir.clone(), store),
        load_peers(&dir),
        (Me::new("me", Os::Linux, 1, 1), PeerId([0xee; 16])),
        None,
        Arc::new(crate::testing::Silent),
    );
    assert_eq!(again.good.relock().get(&id), Some(&at));
    std::fs::remove_dir_all(dir).unwrap();
}

fn heard(id: u8, name: &str, port: u16) -> Nearby {
    Nearby {
        id: PeerId([id; 16]),
        name: name.into(),
        os: Os::Windows,
        address: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port),
        addresses: Vec::new(),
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

#[cfg(unix)]
#[test]
fn a_forget_that_cannot_be_written_tells_the_user_to_try_again() {
    use std::os::unix::fs::PermissionsExt;
    let (shared, rx, dir, store) = fresh("forget-fails");
    let fp = [3; 32];
    store.pin(fp).unwrap();
    shared.learn_peer(&fp, peer_id(&fp), ("Desk", Os::Linux), vec![]);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Root writes into a read-only folder, so there is nothing to fail.
    if std::fs::File::create(dir.join("probe")).is_ok() {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    shared.forget_files(peer_id(&fp));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        rx.borrow().notice.as_deref(),
        Some("Couldn't forget that computer. Try again.")
    );
    assert_eq!(
        shared.peers.relock()[&peer_id(&fp)].name,
        "Desk",
        "still paired, so its details stay"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_peer_being_forgotten_is_untrusted_at_once_and_an_unpinned_peer_is_not_learned() {
    let (shared, _rx, dir, store) = fresh("forgetting");
    let (keep, going) = ([1; 32], [2; 32]);
    store.pin(keep).unwrap();
    store.pin(going).unwrap();
    shared.book.revoke(peer_id(&going));
    assert_eq!(*shared.pins(), BTreeSet::from([keep]));
    assert_eq!(shared.pin_of(peer_id(&going)), None);
    assert_eq!(shared.pin_of(peer_id(&keep)).map(|p| p.0), Some(keep));
    let stranger = ([9; 32], PeerId([9; 16]));
    shared.learn_peer(&stranger.0, stranger.1, ("Nobody", Os::Linux), vec![]);
    assert!(!shared.peers.relock().contains_key(&stranger.1));
    std::fs::remove_dir_all(dir).unwrap();
}

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// The saved line of a computer that connected as the `rank`th, with `monitors`. Pinning it is the test's own step.
fn known(shared: &Shared, fp: u8, rank: u32, monitors: Vec<Rect>) -> PeerId {
    let id = peer_id(&[fp; 32]);
    shared.peers.relock().insert(
        id,
        Known {
            name: format!("pc{fp}"),
            os: Some(Os::Linux),
            monitors,
            last: rank,
            ..Known::default()
        },
    );
    id
}

fn other(rx: &watch::Receiver<AppState>) -> Option<PeerId> {
    rx.borrow().desk.as_ref()?.other.as_ref().map(|o| o.id)
}

#[test]
fn the_idle_desk_shows_the_most_recent_computer_that_has_monitors_unless_one_is_picked() {
    let (shared, rx, dir, store) = fresh("idle-choice");
    shared.refresh_nearby();
    let me = rx.borrow().desk.clone().unwrap().me;
    assert_eq!(
        (me.monitors, me.online, me.placement),
        (vec![rect(0, 0, 1, 1)], true, None)
    );
    assert_eq!(other(&rx), None, "nobody paired: this computer alone");
    for fp in 1..=3 {
        store.pin([fp; 32]).unwrap();
    }
    let (a, b) = (
        known(&shared, 1, 3, vec![rect(0, 0, 100, 100)]),
        known(&shared, 2, 5, vec![rect(0, 0, 200, 100)]),
    );
    // The latest rank, but nothing known of its screen (an old file): it cannot be drawn.
    let c = known(&shared, 3, 9, vec![]);
    shared.refresh_nearby();
    assert_eq!(other(&rx), Some(b));
    let seen = rx.borrow().desk.clone().unwrap().other.unwrap();
    assert!(!seen.online, "idle: drawn dimmed");
    assert_eq!(
        seen.monitors,
        [rect(1, 0, 200, 100)],
        "to the right by default, beside the 1x1 screen"
    );
    assert_eq!(seen.name, "pc2");
    // A selected row overrides; one with nothing to draw does not; None goes back to the most recent.
    shared.show(Some(a));
    assert_eq!(other(&rx), Some(a));
    shared.show(Some(c));
    assert_eq!(other(&rx), Some(b));
    shared.show(Some(PeerId([77; 16])));
    assert_eq!(other(&rx), Some(b), "not a paired computer");
    shared.show(Some(a));
    shared.show(None);
    assert_eq!(other(&rx), Some(b));
    // A forgotten computer is gone from it at once, before its files are.
    shared.book.revoke(b);
    shared.refresh_nearby();
    assert_eq!(other(&rx), Some(a));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_saved_line_that_outlived_its_pin_is_neither_drawn_nor_moved() {
    let (shared, rx, dir, store) = fresh("no-pin");
    let shared = Arc::new(shared);
    store.pin([1; 32]).unwrap();
    let paired = known(&shared, 1, 1, vec![rect(0, 0, 100, 100)]);
    let left = known(&shared, 2, 2, vec![rect(0, 0, 100, 100)]);
    shared.refresh_nearby();
    assert_eq!(other(&rx), Some(paired), "not the most recent: that one is not paired");
    shared.show(Some(left));
    assert_eq!(other(&rx), Some(paired));
    let place = Placement {
        mine: 0,
        side: Side::Left,
        theirs: 0,
        offset: 0,
    };
    shared.arrange(left, place);
    assert!(shared.moved.relock().is_empty());
    shared.arrange(paired, place);
    assert!(shared.moved.relock().contains_key(&paired), "a paired one is moved");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn placements_changed_in_a_burst_wait_and_share_one_write() {
    let (shared, _rx, dir, store) = fresh("burst");
    let shared = Arc::new(shared);
    let fp = [6; 32];
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    shared.learn_peer(&fp, id, ("Studio", Os::MacOs), vec![rect(0, 0, 100, 50)]);
    let at = |offset| Placement {
        mine: 0,
        side: Side::Right,
        theirs: 0,
        offset,
    };
    for offset in 1..=5 {
        shared.place(id, at(offset));
    }
    let saved = || load_peers(&dir).unwrap()[&id].placement;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        saved(),
        None,
        "nothing is written per change, only when the wait is over"
    );
    // The write is a synced blocking one, so its time is the disk's: wait for it, not a guess.
    crate::testing::wait_for("the newest placement to be written", || saved() == Some(at(5))).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn moving_an_offline_computer_saves_the_place_shows_it_and_is_offered_at_the_next_session() {
    let (shared, rx, dir, store) = fresh("offline-move");
    let shared = Arc::new(shared);
    let fp = [5; 32];
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    shared.learn_peer(
        &fp,
        id,
        ("Studio", Os::MacOs),
        vec![rect(0, 0, 100, 50), rect(100, 0, 100, 50)],
    );
    shared.refresh_nearby();
    assert_eq!(
        rx.borrow().desk.as_ref().unwrap().other.as_ref().unwrap().monitors[0],
        rect(1, 0, 100, 50)
    );
    let above = Placement {
        mine: 0,
        side: Side::Above,
        theirs: 1,
        offset: 0,
    };
    shared.arrange(id, above);
    let seen = rx.borrow().desk.clone().unwrap().other.unwrap();
    assert_eq!(
        seen.monitors,
        [rect(-100, -50, 100, 50), rect(0, -50, 100, 50)],
        "theirs[1] is over our monitor"
    );
    assert_eq!(seen.placement, Some(above));
    assert!(!seen.online);
    assert_eq!(
        shared.moved.relock().get(&id),
        Some(&above),
        "offered at the next session"
    );
    let path = dir.join(super::super::persist::PEERS_FILE);
    for _ in 0..200 {
        if std::fs::read_to_string(&path).is_ok_and(|t| t.contains("0:above:1:0")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.contains("\tabove\t0:above:1:0\t0,0,100,50;100,0,100,50\t1\t\tpx\n"),
        "{saved:?}"
    );
    // What does not fit, or is nobody's, changes nothing.
    shared.arrange(
        id,
        Placement {
            offset: 10_000,
            ..above
        },
    );
    shared.arrange(id, Placement { theirs: 9, ..above });
    shared.arrange(PeerId([99; 16]), above);
    assert_eq!(
        rx.borrow().desk.as_ref().unwrap().other.as_ref().unwrap().placement,
        Some(above)
    );
    assert_eq!(shared.moved.relock().len(), 1);
    // The dialer authors it for the next session.
    assert_eq!(shared.arrangement(id), Arrangement::Saved(above));
    assert_eq!(shared.arrangement(PeerId([98; 16])), Arrangement::Side(Side::Right));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_computer_that_needs_monitors_cannot_be_moved_until_they_are_known() {
    let (shared, rx, dir, store) = fresh("offline-unknown");
    let shared = Arc::new(shared);
    let fp = [6; 32];
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    // Paired by a build that did not keep monitors.
    shared.learn_peer(&fp, id, ("Old", Os::Linux), vec![]);
    shared.arrange(
        id,
        Placement {
            mine: 0,
            side: Side::Left,
            theirs: 0,
            offset: 0,
        },
    );
    assert!(shared.moved.relock().is_empty());
    assert_eq!(other(&rx), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saves_that_finish_out_of_order_cannot_bring_an_older_placement_back() {
    let (shared, _rx, dir, store) = fresh("save-order");
    let fp = [8; 32];
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    let at = |offset| Placement {
        mine: 0,
        side: Side::Right,
        theirs: 0,
        offset,
    };
    // The connect decides one place, the user a newer one, and then the connect's write runs last.
    shared.want(id, at(1));
    shared.learn_peer(&fp, id, ("Desk", Os::Linux), vec![rect(0, 0, 10, 10)]);
    assert_eq!(shared.peers.relock()[&id].placement, Some(at(1)));
    shared.want(id, at(2));
    shared.learn_peer(
        &fp,
        id,
        ("Desk", Os::Linux),
        vec![rect(0, 0, 10, 10), rect(10, 0, 10, 10)],
    );
    assert_eq!(
        shared.peers.relock()[&id].placement,
        Some(at(2)),
        "the write takes the newest, not the one it was started with"
    );
    shared.flush_placements();
    assert_eq!(shared.peers.relock()[&id].placement, Some(at(2)));
    assert_eq!(load_peers(&dir).unwrap()[&id].placement, Some(at(2)));
    // A flush for a computer that has no line (forgotten) writes nothing and brings nothing back.
    shared.forget_files(id);
    shared.want(id, at(3));
    shared.flush_placements();
    assert!(
        !std::fs::read_to_string(dir.join(super::super::persist::PEERS_FILE))
            .unwrap_or_default()
            .contains(&id.to_hex())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_most_recent_rank_goes_to_the_computer_that_connects() {
    let (shared, _rx, dir, store) = fresh("rank");
    let (f1, f2) = ([1; 32], [2; 32]);
    store.pin(f1).unwrap();
    store.pin(f2).unwrap();
    let (a, b) = (peer_id(&f1), peer_id(&f2));
    for (fp, id) in [(f1, a), (f2, b), (f1, a), (f1, a)] {
        shared.learn_peer(&fp, id, ("n", Os::Linux), vec![rect(0, 0, 5, 5)]);
    }
    let last = |id| shared.peers.relock()[&id].last;
    assert_eq!(
        (last(a), last(b)),
        (3, 2),
        "each connect after another's goes one higher; a repeat keeps its rank"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_forgotten_computer_that_is_online_leaves_the_list_at_once() {
    let (shared, rx, dir, store) = fresh("forget-online");
    let fp = [3; 32];
    store.pin(fp).unwrap();
    shared.hear(Change::Found(heard(3, "", 5000)));
    assert!(rx.borrow().nearby[0].paired);
    shared.forget_files(peer_id(&fp));
    assert!(rx.borrow().nearby.is_empty(), "{:?}", rx.borrow().nearby);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_goodbye_heard_during_the_session_counts_once_the_computer_is_gone_unless_it_announced_since() {
    let (shared, rx, dir, store) = fresh("gone");
    let fp = [3; 32];
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    let found = || Change::Found(heard(3, "", 5000));
    shared.hear(found());
    shared.begin(Phase::Connected {
        peer: crate::controller::PeerView {
            id,
            name: "Desk".into(),
            os: Os::Windows,
            features: 0,
        },
        mode: overdesk_core::engine::Mode::Local,
    });
    shared.hear(Change::Lost(id));
    assert_eq!(rx.borrow().nearby.len(), 1, "connected: plainly there");
    shared.hear(found());
    shared.drop_gone(id);
    assert_eq!(rx.borrow().nearby.len(), 1, "it announced itself again");
    shared.hear(Change::Lost(id));
    shared.drop_gone(id);
    assert!(rx.borrow().nearby.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// One monitor of `peer`, 100 by 100 at `(x, y)` on the Desk.
fn screen(peer: PeerId, x: i32, y: i32) -> overdesk_proto::DeskScreen {
    overdesk_proto::DeskScreen {
        peer,
        name: String::new(),
        x,
        y,
        w: 100,
        h: 100,
    }
}

#[tokio::test]
async fn a_desk_from_the_session_is_shown_only_while_it_is_live_and_readable() {
    use super::super::model::PeerView;
    let (shared, rx, dir, _store) = fresh("desk-changed");
    let shared = Arc::new(shared);
    let (me, peer) = (PeerId([0xee; 16]), PeerId([7; 16]));
    let generation = shared.begin(Phase::Connected {
        peer: PeerView {
            id: peer,
            name: "pc".into(),
            os: Os::Linux,
            features: 0,
        },
        mode: overdesk_core::engine::Mode::Local,
    });
    let desk = |screens| Desk {
        version: 1,
        author: me,
        screens,
    };
    let shown = || {
        rx.borrow()
            .desk
            .as_ref()
            .and_then(|d| d.other.as_ref().map(|o| o.monitors.clone()))
    };
    let before = rx.borrow().desk.clone();
    // Not this pair's Desk: unreadable, so nothing changes.
    shared.desk_changed(
        generation,
        &desk(vec![screen(me, 0, 0)]),
        (me, "me"),
        (peer, "pc", Os::Linux),
    );
    // A session that has ended writes nothing, though its Desk says where the peer sits.
    let beside = desk(vec![screen(me, 0, 0), screen(peer, 100, 0)]);
    shared.desk_changed(generation + 1, &beside, (me, "me"), (peer, "pc", Os::Linux));
    assert_eq!(
        rx.borrow().desk,
        before,
        "neither the unreadable nor the stale Desk was shown"
    );
    assert!(shared.placed.relock().is_empty(), "nor the stale placement saved");
    // Apart, so it explains no placement: shown, never saved.
    let apart = desk(vec![screen(me, 0, 0), screen(peer, 500, 500)]);
    shared.desk_changed(generation, &apart, (me, "me"), (peer, "pc", Os::Linux));
    assert_eq!(shown(), Some(vec![rect(500, 500, 100, 100)]));
    assert!(shared.placed.relock().is_empty(), "no placement to save");
    // The same Desk again is no news.
    let mut rx2 = rx.clone();
    rx2.mark_unchanged();
    shared.desk_changed(generation, &apart, (me, "me"), (peer, "pc", Os::Linux));
    assert!(!rx2.has_changed().unwrap(), "republished an unchanged Desk");
    // The live session's Desk beside it is shown and its placement saved.
    shared.desk_changed(generation, &beside, (me, "me"), (peer, "pc", Os::Linux));
    assert_eq!(shown(), Some(vec![rect(100, 0, 100, 100)]));
    assert!(shared.placed.relock().contains_key(&peer));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn news_that_is_not_about_a_device_changes_no_list() {
    let (shared, rx, dir, _store) = fresh("not-a-device");
    let mut rx = rx;
    rx.mark_unchanged();
    shared.hear(Change::NetworkChanged);
    assert!(!rx.has_changed().unwrap());
    assert!(shared.found.relock().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn forgetting_the_computer_picked_for_the_idle_desk_unpicks_it_but_not_another() {
    let (shared, _rx, dir, store) = fresh("forget-shown");
    let (fp, other) = ([3; 32], peer_id(&[4; 32]));
    store.pin(fp).unwrap();
    let id = peer_id(&fp);
    *shared.shown.relock() = Some(id);
    shared.forget_files(id);
    assert_eq!(*shared.shown.relock(), None);
    *shared.shown.relock() = Some(other);
    store.pin(fp).unwrap();
    shared.forget_files(id);
    assert_eq!(*shared.shown.relock(), Some(other), "another pick stays");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn an_unpair_whose_files_could_not_be_forgotten_still_untrusts_the_computer() {
    let (shared, _rx, dir, store) = fresh("unpair-panics");
    let shared = Arc::new(shared);
    let fp = [3; 32];
    store.pin(fp).unwrap();
    shared
        .unpair_with(peer_id(&fp), |_, _| panic!("a bug in the forget"))
        .await;
    assert_eq!(shared.pin_of(peer_id(&fp)), None, "untrusted at once all the same");
    shared.unpair(peer_id(&fp)).await;
    assert!(store.pins().unwrap().is_empty(), "the real forget removes the pin");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_forget_whose_pins_cannot_be_read_keeps_the_computer_and_says_to_try_again() {
    let (shared, rx, dir, store) = fresh("forget-unreadable");
    let fp = [3; 32];
    store.pin(fp).unwrap();
    shared.learn_peer(&fp, peer_id(&fp), ("Desk", Os::Linux), vec![]);
    // A folder where the pins file should be: on every OS, the unpin cannot read it.
    std::fs::remove_file(dir.join("pins.txt")).unwrap();
    std::fs::create_dir(dir.join("pins.txt")).unwrap();
    shared.forget_files(peer_id(&fp));
    let notice = rx.borrow().notice.clone().unwrap_or_default();
    assert!(notice.contains("Couldn't forget that computer. Try again."), "{notice}");
    assert_eq!(
        shared.peers.relock()[&peer_id(&fp)].name,
        "Desk",
        "still paired, so its details stay"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_save_of_placements_that_panics_is_logged_not_lost_in_silence() {
    let (shared, _rx, dir, store) = fresh("flush-panics");
    let shared = Arc::new(shared);
    store.pin([5; 32]).unwrap();
    let id = known(&shared, 5, 1, vec![rect(0, 0, 100, 50)]);
    let above = Placement {
        mine: 0,
        side: Side::Above,
        theirs: 0,
        offset: 0,
    };
    shared.want(id, above);
    let saved = || std::fs::read_to_string(dir.join(super::super::persist::PEERS_FILE)).unwrap_or_default();
    // It returns, so the controller still ends, and the placement is still waiting.
    shared.clone().flush_with(|_| panic!("a bug in the save")).await;
    assert!(!saved().contains("0:above:0:0"));
    shared.flush_now().await;
    assert!(saved().contains("0:above:0:0"), "{:?}", saved());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_session_that_is_over_by_the_time_its_peer_is_saved_writes_nothing_back() {
    let (shared, _rx, dir, store) = fresh("learn-stale");
    let fp = [5; 32];
    store.pin(fp).unwrap();
    let generation = shared.begin(Phase::Idle);
    shared.learn_peer_of(generation + 1, &fp, peer_id(&fp), ("Late", Os::Linux), vec![]);
    assert!(
        !shared.peers.relock().contains_key(&peer_id(&fp)),
        "a stale session saved its peer"
    );
    shared.learn_peer_of(generation, &fp, peer_id(&fp), ("Now", Os::Linux), vec![]);
    assert_eq!(shared.peers.relock()[&peer_id(&fp)].name, "Now");
    std::fs::remove_dir_all(dir).unwrap();
}
