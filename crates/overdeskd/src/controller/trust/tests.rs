use super::*;
/// A host on the network.
const LAN: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));

#[test]
fn backoff_grows_and_caps() {
    let secs = |n| pairing_backoff(n).as_secs();
    assert_eq!([0, 1, 2, 3, 99].map(secs), [0, 10, 30, 60, 60]);
}

#[test]
fn backoff_blocks_only_until_its_deadline() {
    let t0 = Instant::now();
    let mut b = Backoff::default();
    for _ in 0..FREE_DECLINES {
        b.decline(t0);
    }
    assert!(!b.blocked(t0), "the first declines are free");
    b.decline(t0);
    assert!(b.blocked(t0 + Duration::from_secs(9)));
    assert!(!b.blocked(t0 + Duration::from_secs(10)));
    b.decline(t0);
    assert!(b.blocked(t0 + Duration::from_secs(29)));
}

/// A pin book on a fresh folder.
fn book(name: &str) -> (PinBook, PathBuf) {
    let dir = crate::testing::scratch(&format!("trust-{name}"));
    let store = Store::open(&dir).expect("store");
    (PinBook::new(dir.clone(), Arc::new(store)), dir)
}

/// A fingerprint whose peer id is `n` repeated.
fn fp(n: u8) -> Fingerprint {
    [n; 32]
}

#[test]
fn a_session_older_than_a_forget_stays_revoked_after_the_peer_is_paired_again() {
    let (book, dir) = book("revoked-repaired");
    book.store.pin(fp(1)).unwrap();
    let before = book.generation();
    book.revoke(peer_id(&fp(1)));
    assert!(book.unpin_peer(peer_id(&fp(1)), |_| ()));
    book.store.pin(fp(1)).unwrap();
    assert!(book.contains(&fp(1)), "pinned again");
    assert!(!book.not_revoked(before, &fp(1)), "the old session stays revoked");
    assert!(!book.still_trusted(before, &fp(1)));
    assert!(
        book.not_revoked(book.generation(), &fp(1)),
        "a session that starts now is fine"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pins_follow_the_file_and_forget_revokes() {
    let (book, dir) = book("pins");
    assert!(book.load().is_empty());
    let before = book.generation();
    book.store.pin(fp(1)).unwrap();
    book.store.pin(fp(2)).unwrap();
    assert_eq!(*book.load(), BTreeSet::from([fp(1), fp(2)]));
    let (a, b) = (book.load(), book.load());
    assert!(Arc::ptr_eq(&a, &b), "a hit hands out the cached set, not a copy");
    assert!(book.still_trusted(before, &fp(1)));
    assert!(!book.still_trusted(before, &fp(3)));
    let mut errors = Vec::new();
    assert!(book.unpin_peer(peer_id(&fp(1)), |e| errors.push(e)));
    assert!(!book.unpin_peer(peer_id(&fp(1)), |e| errors.push(e)), "already gone");
    assert!(errors.is_empty());
    assert_eq!(*book.load(), BTreeSet::from([fp(2)]));
    book.revoke(peer_id(&fp(1)));
    assert!(
        book.still_trusted(before, &fp(2)),
        "another peer's Forget leaves it alone"
    );
    book.revoke(peer_id(&fp(2)));
    assert!(
        !book.still_trusted(before, &fp(2)),
        "a Forget made the old session stale"
    );
    assert!(
        !book.still_trusted(book.generation(), &fp(2)),
        "nor may one that starts now, while its pin is still being removed"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pairing_key_follows_its_pin_and_forget_deletes_it() {
    let (book, dir) = book("keys");
    let key = PairKey::from_bytes([5; 32]);
    book.store.pin_keyed(fp(1), key).unwrap();
    book.store.pin(fp(2)).unwrap();
    assert_eq!(*book.load_keyed(), PinMap::from([(fp(1), Some(key)), (fp(2), None)]));
    assert!(book.unpin_peer(peer_id(&fp(1)), drop));
    assert_eq!(
        *book.load_keyed(),
        PinMap::from([(fp(2), None)]),
        "no key, no recognition"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unreadable_pins_are_reported_once_and_trust_nobody() {
    let (book, dir) = book("bad");
    book.store.pin(fp(1)).unwrap();
    assert!(!book.load().is_empty() && book.take_warning().is_none());
    // A file that cannot be read at all (a malformed line is only skipped, by the store).
    std::fs::remove_file(dir.join("pins.txt")).unwrap();
    std::fs::create_dir(dir.join("pins.txt")).unwrap();
    assert!(book.load().is_empty(), "nobody is trusted");
    assert!(!book.contains(&fp(1)));
    assert!(
        book.take_warning().is_some(),
        "any reader's failure is kept for whoever tells the user"
    );
    assert!(
        book.take_warning().is_none() && book.load().is_empty(),
        "once per outage"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_expected_pinned_peer_passes() {
    let pins = BTreeSet::from([fp(1)]);
    assert_eq!(check_expected(None, &fp(9), &pins), Ok(()));
    assert_eq!(check_expected(Some(peer_id(&fp(1))), &fp(1), &pins), Ok(()));
    assert_eq!(
        check_expected(Some(peer_id(&fp(2))), &fp(1), &pins),
        Err(UnexpectedPeer)
    );
    assert_eq!(
        check_expected(Some(peer_id(&fp(2))), &fp(2), &pins),
        Err(UnexpectedPeer)
    );
}

#[tokio::test(start_paused = true)]
async fn dangling_exchanges_are_charged_to_their_own_address() {
    let (w, other) = (PairingWindow::default(), "10.0.0.9".parse().unwrap());
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let dangle = Err::<(), _>(SessionError::Pairing(PairError::Dangling));
    for _ in 0..FREE_DANGLES - 1 {
        w.record(LAN, &dangle, false);
    }
    assert!(w.allowed_from(LAN), "the first few are free");
    w.record(LAN, &dangle, false);
    assert!(!w.allowed_from(LAN), "then that address is refused");
    assert!(!w.admit(std::net::SocketAddr::new(LAN, 5000)));
    assert!(w.allowed_from(other) && w.allowed(), "nobody else is");
    tokio::time::advance(DANGLE_MEMORY + Duration::from_secs(1)).await;
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(w.allowed_from(LAN), "and only for ten minutes");
}

#[test]
fn an_honest_pairing_and_a_decline_never_dangle() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..FREE_DANGLES * 2 {
        w.record(LAN, &Ok([1; 32]), true);
        w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
        w.record(LAN, &Err::<(), _>(SessionError::TimedOut), true); // after the code: the user's prompt, not a stall
    }
    assert!(w.allowed_from(LAN), "a success between declines keeps them free");
}

#[test]
fn declines_and_silent_drops_on_screen_add_up_when_nothing_succeeds_between() {
    let net = || Err::<(), _>(SessionError::Net(NetError::Closed("gone".into())));
    for end in [Err::<(), _>(SessionError::Declined), net()] {
        let w = PairingWindow::default();
        w.set(Some(Instant::now() + Duration::from_secs(60)));
        w.record(LAN, &end, true);
        assert!(w.allowed_from(LAN), "one {end:?} is free");
        for _ in 0..FREE_DANGLES {
            w.record(LAN, &end, true);
        }
        assert!(
            !w.allowed_from(LAN),
            "a stranger cannot buy endless prompts with {end:?}"
        );
    }
}

#[test]
fn a_stall_before_the_code_and_a_hang_up_after_it_are_charged_to_the_address_not_to_everyone() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let net = || Err::<(), _>(SessionError::Net(NetError::Closed("gone".into())));
    for _ in 0..FREE_DANGLES {
        w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
    }
    assert!(w.allowed_from(LAN), "the first stall is free");
    w.record(LAN, &net(), false);
    assert!(!w.allowed_from(LAN), "holding the pairing slot for nothing is not free");
    let other: std::net::IpAddr = "10.0.0.9".parse().unwrap();
    for _ in 0..FREE_DANGLES {
        w.record(other, &Err::<(), _>(SessionError::PeerGone), true);
    }
    assert!(
        !w.allowed_from(other) && w.allowed(),
        "and the user's own backoff is untouched"
    );
    w.record("10.0.0.7".parse().unwrap(), &Err::<(), _>(SessionError::Declined), true);
    assert_eq!(
        w.backoff.relock().declined,
        FREE_DANGLES + 1,
        "a hang-up after the code costs the user a prompt, like their own 'doesn't match'"
    );
}

#[test]
fn hanging_up_after_the_code_from_many_addresses_still_meets_the_global_delay() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for n in 0..=FREE_DECLINES {
        w.record(
            std::net::Ipv4Addr::from(n + 1).into(),
            &Err::<(), _>(SessionError::PeerGone),
            true,
        );
    }
    assert!(!w.allowed(), "a stranger cannot dodge the count by changing address");
}

#[tokio::test(start_paused = true)]
async fn one_stall_in_ten_minutes_never_locks_a_real_device_out() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let stall = Err::<(), _>(SessionError::TimedOut);
    for _ in 0..FREE_DANGLES {
        w.record(LAN, &stall, false);
    }
    assert!(
        w.allowed_from(LAN),
        "flaky Wi-Fi: three tries and the real device still gets in"
    );
    w.record(LAN, &stall, false);
    assert!(!w.allowed_from(LAN), "but a source that keeps stalling is refused");
    tokio::time::advance(DANGLE_MEMORY + Duration::from_secs(1)).await;
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    w.record(LAN, &stall, false);
    assert!(w.allowed_from(LAN), "ten quiet minutes make the next one free again");
}

#[test]
fn a_success_clears_that_addresss_charges() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..FREE_DANGLES - 1 {
        w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
    }
    w.record(LAN, &Ok([1; 32]), true);
    assert!(w.dangling.relock().is_empty());
}

#[test]
fn a_key_function_counts_addresses_together() {
    let w = PairingWindow::with_key(|_| LAN);
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for n in 0..=FREE_DANGLES {
        w.record(
            std::net::Ipv4Addr::from(n + 1).into(),
            &Err::<(), _>(SessionError::TimedOut),
            false,
        );
    }
    assert!(
        !w.allowed_from("10.9.9.9".parse().unwrap()),
        "one source, however many addresses"
    );
}

#[test]
fn the_dangling_list_stays_small() {
    let w = PairingWindow::default();
    for n in 0..=DANGLE_MAX_IPS as u32 + 5 {
        w.record(
            std::net::Ipv4Addr::from(n).into(),
            &Err::<(), _>(SessionError::Pairing(PairError::Dangling)),
            false,
        );
    }
    assert_eq!(w.dangling.relock().len(), DANGLE_MAX_IPS);
}

#[test]
fn a_refused_address_is_told_to_wait_and_the_oldest_charge_is_evicted_first() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let dangle = Err::<(), _>(SessionError::Pairing(PairError::Dangling));
    for _ in 0..FREE_DANGLES {
        w.record(LAN, &dangle, false);
    }
    assert_eq!(w.refusal(LAN), CloseReason::PairingPaused);
    assert!(w.delay_left(LAN).is_some_and(|d| d > Duration::from_secs(590)));
    assert_eq!(w.refusal("10.0.0.9".parse().unwrap()), CloseReason::NotPaired);
    // Filling the list with fresh addresses must not push out the one charged most recently.
    for n in 1..DANGLE_MAX_IPS as u32 + 8 {
        w.record(std::net::Ipv4Addr::from(n).into(), &dangle, false);
        w.record(LAN, &dangle, false);
    }
    assert!(!w.allowed_from(LAN));
}

#[test]
fn the_window_is_closed_until_opened_and_backs_off() {
    let w = PairingWindow::default();
    assert!(!w.allowed());
    let slot = w.claim().expect("free");
    assert!(w.claim().is_none(), "one pairing at a time");
    drop(slot);
    assert!(w.claim().is_some(), "free again once it ended");
    let deadline = Instant::now() + Duration::from_secs(60);
    w.set(Some(deadline));
    assert!(w.allowed() && w.closes_at(deadline));
    w.set(Some(deadline + Duration::from_secs(1)));
    assert!(!w.closes_at(deadline), "re-armed");
    for _ in 0..10 {
        w.record(LAN, &Err::<(), _>(SessionError::Pairing(PairError::BadReveal)), false);
    }
    assert!(w.allowed(), "broken exchanges that showed no code never stall it");
    w.set(None);
    assert!(!w.allowed());
}

#[tokio::test(start_paused = true)]
async fn two_admitted_links_both_get_through_once_and_a_stale_one_not_at_all() {
    let w = PairingWindow::default();
    let (a, b): (std::net::SocketAddr, std::net::SocketAddr) =
        ("10.0.0.2:5000".parse().unwrap(), "10.0.0.3:5001".parse().unwrap());
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(w.admit(a) && w.admit(b));
    let slot = w.claim().expect("a pairing is on screen");
    w.set(None); // the app closes the window when a code appears
    assert!(
        w.admitted(a) && w.admitted(b),
        "the second admit did not overwrite the first"
    );
    drop(slot);
    assert!(!w.admitted(a) && !w.admitted(b), "once each");
    // An admission nobody used expires, so a later redial from the same port is a stranger.
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(w.admit(a));
    tokio::time::advance(ADMIT_TTL + Duration::from_secs(1)).await;
    let slot = w.claim().expect("free");
    w.set(None);
    assert!(!w.admitted(a));
    drop(slot);
}

#[test]
fn one_host_cannot_push_other_admitted_links_out() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let other: std::net::SocketAddr = "10.0.0.9:7000".parse().unwrap();
    assert!(w.admit(other));
    for port in 5000..5020 {
        assert!(w.admit(std::net::SocketAddr::from(([10, 0, 0, 2], port))));
    }
    let _slot = w.claim().expect("free");
    w.set(None);
    assert!(w.admitted(other), "the other host's place survived");
    let held = (5000..5020).filter(|p| w.admitted(([10, 0, 0, 2], *p).into())).count();
    assert_eq!(held, ADMIT_PER_IP);
}

#[test]
fn a_link_that_was_let_in_is_not_turned_away_when_the_window_closes_under_it() {
    let w = PairingWindow::default();
    let at: std::net::SocketAddr = "10.0.0.2:5000".parse().unwrap();
    assert!(!w.admit(at), "closed window admits nobody");
    assert!(!w.admitted(at));
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(w.admit(at));
    let slot = w.claim().expect("free");
    w.set(None);
    assert!(!w.allowed());
    assert!(!w.admitted("10.0.0.3:5000".parse().unwrap()), "only that link");
    assert!(w.admitted(at));
    assert!(!w.admitted(at), "once");
    drop(slot);
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(w.admit(at));
    w.set(None);
    assert!(
        w.admitted(at),
        "a close that lands before the link claims the pairing does not turn it away"
    );
}

#[test]
fn a_stranger_turned_away_by_the_delay_is_told_apart_from_a_closed_window() {
    let w = PairingWindow::default();
    assert_eq!(w.refusal(LAN), CloseReason::NotPaired, "closed");
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert_eq!(
        (w.refusal(LAN), w.delay_left(LAN)),
        (CloseReason::NotPaired, None),
        "open and free"
    );
    // From a different network each time, so only the user's own backoff is counted, not a source's.
    for i in 0..=FREE_DECLINES {
        let from = std::net::IpAddr::from([10, u8::try_from(i).unwrap(), 0, 1]);
        w.record(from, &Err::<(), _>(SessionError::Declined), true);
    }
    let left = w.delay_left(LAN).expect("the sixth decline earns a delay");
    assert!(
        left > Duration::from_secs(8) && left <= Duration::from_secs(10),
        "{left:?}"
    );
    assert_eq!(w.refusal(LAN), CloseReason::PairingPaused);
    w.set(None);
    assert_eq!(w.refusal(LAN), CloseReason::NotPaired, "a closed window shows no delay");
}

#[test]
fn the_delay_notice_counts_whole_seconds_in_plain_english() {
    assert_eq!(
        delay_notice(Duration::from_millis(9_100)),
        "Someone on your network keeps trying to pair with this computer. Pairing will open again in 10 seconds."
    );
    assert!(delay_notice(Duration::from_millis(300)).ends_with("in 1 second."));
}

#[test]
fn only_time_clears_the_delay_not_reopening_the_window() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..=FREE_DECLINES {
        w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
    }
    assert!(!w.allowed());
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(
        !w.allowed(),
        "renewing a window that is still open keeps what strangers earned"
    );
    w.set(None);
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    assert!(!w.allowed(), "reopening the window never wipes what strangers earned");
    let mut b = Backoff::default();
    let t = Instant::now();
    for _ in 0..=FREE_DECLINES {
        b.decline(t);
    }
    assert!(b.blocked(t));
    b.decline(t + DECLINE_MEMORY + Duration::from_secs(1));
    assert!(
        !b.blocked(t + DECLINE_MEMORY + Duration::from_secs(1)),
        "old declines are forgotten"
    );
}

#[test]
fn repeated_declines_count_against_the_next_pairing() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..10 {
        w.record(LAN, &Err::<(), _>(SessionError::TimedOut), false);
        w.record(
            LAN,
            &Err::<(), _>(SessionError::Net(NetError::Closed("gone".into()))),
            false,
        );
    }
    for _ in 0..FREE_DECLINES {
        w.record(LAN, &Err::<(), _>(SessionError::Declined), true);
    }
    assert!(
        w.allowed(),
        "timeouts, dropped links and a few declines never lock the real device out"
    );
    w.record(
        LAN,
        &Err::<(), _>(SessionError::Net(NetError::Closed("hung up after the code".into()))),
        true,
    );
    assert!(
        !w.allowed(),
        "a stranger cannot keep showing codes until one is accepted, even by hanging up"
    );
}

#[test]
fn a_pin_after_an_unpin_is_seen_even_when_the_file_stamp_repeats() {
    let (book, dir) = book("stamp");
    book.store.pin(fp(1)).unwrap();
    assert_eq!(*book.load(), BTreeSet::from([fp(1)]));
    let stamp = book.cache.relock().stamp.0.unwrap();
    book.unpin_peer(peer_id(&fp(1)), drop);
    book.store.pin(fp(2)).unwrap();
    // The same modified time and length as when it was cached: a coarse clock can do this.
    std::fs::File::options()
        .write(true)
        .open(dir.join("pins.txt"))
        .unwrap()
        .set_modified(stamp.0)
        .unwrap();
    assert_eq!(*book.load(), BTreeSet::from([fp(2)]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_later_group_write_on_the_folder_is_seen_through_the_cache() {
    use std::os::unix::fs::PermissionsExt;
    let (book, dir) = book("mode");
    book.store.pin(fp(1)).unwrap();
    assert_eq!(*book.load(), BTreeSet::from([fp(1)]));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(book.load().is_empty(), "refused again, not served from the cache");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_answer_reaches_only_the_code_it_names() {
    let w = PairingWindow::default();
    let mut rx = w.prompt(7);
    assert!(!w.answer_by_user(8, true));
    assert!(rx.try_recv().is_err(), "a click on another code is ignored");
    assert!(w.answer_by_user(7, true));
    assert_eq!(rx.try_recv(), Ok(true));
    assert!(!w.answer_by_user(7, true), "nothing is left to answer");
}

#[test]
fn the_users_no_is_noted_until_the_pairing_reads_it_and_a_missed_click_leaves_nothing() {
    let w = PairingWindow::default();
    let mut rx = w.prompt(7);
    w.answer_by_user(7, false);
    assert_eq!((rx.try_recv(), w.declined.load(Ordering::SeqCst)), (Ok(false), true));
    let w = PairingWindow::default();
    let _rx = w.prompt(8);
    w.answer_by_user(9, false);
    assert!(
        !w.declined.load(Ordering::SeqCst),
        "a click on an old code is no decline"
    );
}

#[test]
fn a_no_nobody_received_is_not_noted() {
    let w = PairingWindow::default();
    drop(w.prompt(7));
    assert!(!w.answer_by_user(7, false));
    assert!(!w.declined.load(Ordering::SeqCst));
}

#[test]
fn a_second_answer_to_the_same_code_leaves_the_first_no_standing() {
    let w = PairingWindow::default();
    let mut rx = w.prompt(7);
    w.answer_by_user(7, false);
    w.answer_by_user(7, false);
    w.answer_by_user(7, true);
    assert_eq!((rx.try_recv(), w.declined.load(Ordering::SeqCst)), (Ok(false), true));
}

#[tokio::test]
async fn a_delayed_stranger_is_turned_away_and_the_user_told_only_once_in_a_while() {
    let (mut a, b) = linked().await;
    let ip = b.remote_address().ip();
    let w = PairingWindow::default();
    assert_eq!(w.turn_away(&b), None, "closed: nothing to say");
    a.trust(|_| true).unwrap();
    let (_a_tx, mut a_rx) = a.split().unwrap();
    assert!(
        matches!(
            tokio::time::timeout(Duration::from_secs(5), a_rx.recv_control()).await,
            Ok(Err(NetError::Refused(CloseReason::NotPaired)))
        ),
        "the stranger is told why it is turned away"
    );
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..=FREE_DECLINES {
        w.record(ip, &Err::<(), _>(SessionError::Declined), true);
    }
    let told = w.turn_away(&b).expect("a delay is told the first time");
    assert!(told.contains("Pairing"), "{told}");
    assert_eq!(w.turn_away(&b), None, "then not again within the quiet spell");
}

#[tokio::test]
async fn a_pinned_peer_comes_in_while_pairing_is_closed_and_a_stranger_does_not() {
    let w = PairingWindow::default();
    let (_a, b) = linked().await;
    let at = b.remote_address();
    assert!(w.admit_or_turn_away(b, true).is_ok(), "pinned");
    assert!(!w.admitted(at), "a pinned peer uses no admission");
    let (_a, b) = linked().await;
    assert!(
        matches!(w.admit_or_turn_away(b, false), Err(None)),
        "stranger, window closed"
    );
}

#[test]
fn a_moved_device_skips_its_backoff_at_most_once_a_minute() {
    let (id, now) = (PeerId([7; 16]), Instant::now());
    let (mut retry, mut forgiven) = (BTreeMap::new(), BTreeMap::new());
    assert!(!forgive_move(&mut retry, &mut forgiven, id, now), "nothing to drop");
    retry.insert(id, now + Duration::from_secs(60));
    assert!(forgive_move(&mut retry, &mut forgiven, id, now));
    assert!(retry.is_empty());
    // A spoofed announcement at yet another address cannot clear the next backoff early.
    retry.insert(id, now + Duration::from_secs(60));
    assert!(!forgive_move(
        &mut retry,
        &mut forgiven,
        id,
        now + Duration::from_secs(10)
    ));
    assert!(retry.contains_key(&id));
    assert!(forgive_move(&mut retry, &mut forgiven, id, now + MOVE_FORGIVE_EVERY));
    assert!(retry.is_empty());
}

#[tokio::test]
async fn unpinning_off_the_async_threads_reports_found_missing_and_unwritable() {
    let (book, dir) = book("unpin-blocking");
    book.store.pin(fp(1)).unwrap();
    assert_eq!(book.unpin_blocking(peer_id(&fp(1))).await, (true, None));
    assert_eq!(
        book.unpin_blocking(peer_id(&fp(1))).await,
        (false, None),
        "already gone"
    );
    std::fs::remove_file(dir.join("pins.txt")).unwrap();
    std::fs::create_dir(dir.join("pins.txt")).unwrap();
    let (found, error) = book.unpin_blocking(peer_id(&fp(2))).await;
    assert!(!found && error.is_some_and(|e| e.contains("pins.txt")));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_forgotten_peer_is_out_of_every_reading_until_its_unpin_ends() {
    let (book, dir) = book("forgetting");
    book.store.pin(fp(1)).unwrap();
    book.store.pin(fp(2)).unwrap();
    book.revoke(peer_id(&fp(1)));
    assert_eq!(*book.load(), BTreeSet::from([fp(2)]), "hidden before the pin is gone");
    assert!(!book.contains(&fp(1)) && book.load_keyed().len() == 1);
    assert!(
        !book.still_trusted(book.generation(), &fp(1)),
        "so a session started now cannot connect"
    );
    book.unpin_blocking(peer_id(&fp(1))).await;
    book.store.pin(fp(1)).unwrap();
    book.changed();
    assert!(book.contains(&fp(1)), "paired again afterwards");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_dropped_prompt_leaves_nothing_to_answer() {
    let w = PairingWindow::default();
    let mut rx = w.prompt(5);
    w.drop_prompt();
    assert!(rx.try_recv().is_err());
    assert!(!w.answer_by_user(5, true), "the answer has nowhere to go");
}

#[test]
fn the_admitted_list_drops_its_oldest_place_when_full() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + Duration::from_secs(60)));
    let at = |n: u8| std::net::SocketAddr::from(([10, 0, 0, n], 7000));
    for n in 1..=ADMIT_MAX as u8 + 1 {
        assert!(w.admit(at(n)));
    }
    let _slot = w.claim().expect("free");
    w.set(None);
    assert!(!w.admitted(at(1)), "the oldest place went");
    assert!(w.admitted(at(ADMIT_MAX as u8 + 1)), "the newest stayed");
}

/// Two linked ends over loopback QUIC: `(dialer, listener)`.
async fn linked() -> (Link, Link) {
    use overdesk_net::transport::{Identity, Node};
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
    a_node.set_gate(|_, _| true);
    let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
    let addr = b_node.local_addr().unwrap();
    let (a_link, b_link) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    (a_link.unwrap(), b_link.unwrap())
}

/// Pairs `link` the way the controller does, the user at once agreeing to every code.
async fn pair_agreeing(link: &mut Link, book: &PinBook, window: &PairingWindow) -> Result<(), Unpaired> {
    pair_with_user(
        link,
        Direction::Outbound,
        book,
        window,
        |p| {
            if let Phase::Pairing { code, .. } = p {
                window.answer_by_user(code, true);
            }
            true
        },
        || {},
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn many_sources_share_one_probe_budget_until_it_expires() {
    let w = PairingWindow::default();
    w.set(Some(Instant::now() + DANGLE_MEMORY * 2));
    let source = |n: u32| std::net::IpAddr::from(std::net::Ipv4Addr::from(n));
    let dangle = || Err::<(), _>(SessionError::Pairing(PairError::Dangling));
    // A hang-up worded as a refusal, after the code was read but before this user saw one.
    let refusal = || Err::<(), _>(SessionError::Net(NetError::Refused(CloseReason::PairingFailed)));
    for n in 1..PROBE_BUDGET {
        w.record(source(n), &dangle(), false);
    }
    assert_eq!(w.probe_delay(), None, "a few cost nothing");
    w.record(source(PROBE_BUDGET), &refusal(), false);
    assert_eq!(w.probe_delay(), Some(PROBE_DELAY));
    for n in PROBE_BUDGET + 1..=DANGLE_MAX_IPS as u32 * 2 {
        w.record(source(n), &dangle(), false);
    }
    assert!(w.allowed_from(source(1)), "no single source is refused");
    assert_eq!(w.probe_delay(), Some(PROBE_DELAY));
    tokio::time::advance(DANGLE_MEMORY).await;
    assert_eq!(w.probe_delay(), None, "they fade");
    w.record(LAN, &dangle(), false);
    assert_eq!(w.probe_delay(), None, "and the count starts over");
    for n in 1..PROBE_BUDGET {
        w.record(source(n), &dangle(), false);
    }
    w.record(LAN, &Ok([1; 32]), true);
    assert_eq!(w.probe_delay(), None, "a success clears them");
}

#[tokio::test]
async fn an_honest_computer_still_pairs_after_many_probes_only_later() {
    let (mut a, mut b) = linked().await;
    let (book_a, dir_a) = book("probed-a");
    let (book_b, dir_b) = book("probed-b");
    let (wa, wb) = (PairingWindow::default(), PairingWindow::default());
    wb.set(Some(Instant::now() + Duration::from_secs(60)));
    for _ in 0..PROBE_BUDGET {
        wb.record(LAN, &Err::<(), _>(SessionError::Pairing(PairError::Dangling)), false);
    }
    let started = Instant::now();
    let (ra, rb) = tokio::join!(
        pair_agreeing(&mut a, &book_a, &wa),
        pair_with_user(
            &mut b,
            Direction::Inbound,
            &book_b,
            &wb,
            |p| {
                if let Phase::Pairing { code, .. } = p {
                    wb.answer_by_user(code, true);
                }
                true
            },
            || {},
        ),
    );
    assert_eq!((ra, rb), (Ok(()), Ok(())));
    assert!(started.elapsed() >= PROBE_DELAY);
    std::fs::remove_dir_all(dir_a).unwrap();
    std::fs::remove_dir_all(dir_b).unwrap();
}

#[tokio::test]
async fn a_second_pairing_while_one_runs_is_turned_away_without_a_prompt() {
    let (mut a, _b) = linked().await;
    let (book, dir) = book("busy");
    let window = PairingWindow::default();
    let _running = window.claim().expect("free");
    window.declined.store(true, Ordering::SeqCst);
    assert_eq!(pair_agreeing(&mut a, &book, &window).await, Err(Unpaired::Refused));
    assert!(
        window.declined.load(Ordering::SeqCst),
        "the refused one leaves the running pairing's No alone"
    );
    assert!(book.load().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_stranger_who_dials_while_the_window_is_closed_is_refused_without_a_prompt() {
    let (mut a, mut b) = linked().await;
    let (book, dir) = book("closed-window");
    let (wa, wb) = (PairingWindow::default(), PairingWindow::default());
    // The dialer drives the exchange, so an acceptor that did not refuse would reach `show`.
    let (_, rb) = tokio::join!(
        pair_agreeing(&mut a, &book, &wa),
        pair_with_user(&mut b, Direction::Inbound, &book, &wb, |_| panic!("a prompt"), || {}),
    );
    assert_eq!(rb, Err(Unpaired::Refused));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_pairing_that_cannot_be_saved_fails_here_but_not_for_the_peer() {
    let ((mut a, mut b), (book_a, dir_a), (book_b, dir_b)) = (linked().await, book("save-a"), book("save-b"));
    std::fs::remove_file(dir_a.join("pins.txt")).ok();
    std::fs::create_dir(dir_a.join("pins.txt")).unwrap();
    let (wa, wb) = (PairingWindow::default(), PairingWindow::default());
    let (ra, rb) = tokio::join!(pair_agreeing(&mut a, &book_a, &wa), pair_agreeing(&mut b, &book_b, &wb));
    assert_eq!(
        ra,
        Err(Unpaired::Failed("Couldn't save the pairing. Try again.".into()))
    );
    assert_eq!(rb, Ok(()));
    assert_eq!(book_b.load().len(), 1, "the peer saved its side");
    for d in [dir_a, dir_b] {
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[tokio::test]
async fn a_code_that_never_reached_the_screen_ends_the_pairing_without_a_backoff() {
    let ((mut a, mut b), (book_a, dir_a), (book_b, dir_b)) = (linked().await, book("stale-a"), book("stale-b"));
    let (wa, wb) = (PairingWindow::default(), PairingWindow::default());
    wb.set(Some(Instant::now() + Duration::from_secs(60)));
    // The user moved on before the code was shown, so `show` reports that it is not on screen.
    let stale = pair_with_user(&mut b, Direction::Inbound, &book_b, &wb, |_| false, || {});
    let (_, rb) = tokio::join!(pair_agreeing(&mut a, &book_a, &wa), stale);
    assert!(matches!(rb, Err(Unpaired::Failed(_))), "{rb:?}");
    assert!(
        wb.backoff.relock().last.is_none(),
        "nobody saw a code, so nothing was declined"
    );
    for d in [dir_a, dir_b] {
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[tokio::test]
async fn a_shown_code_abandoned_mid_pairing_counts_once_and_only_for_the_one_dialed_into() {
    let ((mut a, mut b), (book_a, dir_a), (book_b, dir_b)) = (linked().await, book("dropped-a"), book("dropped-b"));
    let (wa, wb) = (PairingWindow::default(), PairingWindow::default());
    wb.set(Some(Instant::now() + Duration::from_secs(60)));
    let shown = tokio::sync::Semaphore::new(0);
    let show = |_| {
        shown.add_permits(1);
        true
    };
    // Neither user answers: once both codes are up, `select!` drops both pairings, as aborting their tasks does.
    tokio::select! {
        r = async {
            tokio::join!(
                pair_with_user(&mut a, Direction::Outbound, &book_a, &wa, show, || {}),
                pair_with_user(&mut b, Direction::Inbound, &book_b, &wb, show, || {}),
            )
        } => panic!("ended with nobody answering: {r:?}"),
        both = shown.acquire_many(2) => drop(both.unwrap()),
    }
    assert_eq!(wb.backoff.relock().declined, 1);
    assert_eq!(wa.backoff.relock().declined, 0, "the user's own dial earns no backoff");
    // One that ends is counted once, by `record` alone.
    let (mut a, mut b) = linked().await;
    let no = |p| {
        if let Phase::Pairing { code, .. } = p {
            wb.answer_by_user(code, false);
        }
        true
    };
    let _ = tokio::join!(
        pair_agreeing(&mut a, &book_a, &wa),
        pair_with_user(&mut b, Direction::Inbound, &book_b, &wb, no, || {}),
    );
    assert_eq!(wb.backoff.relock().declined, 2);
    for d in [dir_a, dir_b] {
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[tokio::test]
async fn a_pin_or_unpin_whose_thread_panics_is_a_failure_not_a_crash() {
    let (book, dir) = book("blocking-panics");
    let pinned = book.pin_with(fp(1), None, |_, _, _| panic!("a bug in the store")).await;
    assert!(matches!(pinned, Err(NetError::Io(_))), "{pinned:?}");
    assert!(!book.contains(&fp(1)));
    let (found, error) = book
        .unpin_with(peer_id(&fp(1)), |_, _| panic!("a bug in the store"))
        .await;
    assert!(!found && error.is_some_and(|e| e.contains("panicked")));
    std::fs::remove_dir_all(dir).unwrap();
}
