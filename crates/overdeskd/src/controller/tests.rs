use super::*;
use crate::testing::Silent;
use overdesk_core::engine::Mode;
use overdesk_net::transport::NetError;
use overdesk_proto::Os;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::model::PeerView;

const ME: PeerId = PeerId([1; 16]);
const OTHER: PeerId = PeerId([2; 16]);

fn connected_to(id: PeerId) -> Phase {
    Phase::Connected {
        peer: PeerView {
            id,
            name: "peer".into(),
            os: Os::Linux,
            features: 0,
        },
        mode: Mode::Local,
    }
}

fn connecting() -> Phase {
    Phase::Connecting {
        host: "127.0.0.1".into(),
        inbound: false,
    }
}

#[test]
fn forgetting_ends_only_what_may_involve_that_peer() {
    // A session with the peer ends; one with another computer does not, whatever was aimed at.
    assert!(forgetting_ends(&connected_to(ME), true, None, ME));
    assert!(!forgetting_ends(&connected_to(OTHER), true, Some(ME), ME));
    // An attempt aimed at the peer, or at no one known yet, ends; one aimed elsewhere survives.
    assert!(forgetting_ends(&connecting(), true, Some(ME), ME));
    assert!(forgetting_ends(&connecting(), true, None, ME));
    assert!(!forgetting_ends(&connecting(), true, Some(OTHER), ME));
    // Nothing running, or a screen that is not an attempt: nothing to end.
    assert!(!forgetting_ends(&connecting(), false, None, ME));
    assert!(!forgetting_ends(&Phase::Idle, true, None, ME));
    assert!(!forgetting_ends(&Phase::Lost { peer: "x".into() }, true, None, ME));
}

/// A [`Shared`] on a fresh folder, and a receiver of what it publishes.
fn shared(name: &str) -> (Shared, watch::Receiver<AppState>) {
    let dir = crate::testing::scratch(&format!("ctl-unit-{name}"));
    let store = Store::open(&dir).expect("store");
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let mut shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir, Arc::new(store)),
        Ok(Default::default()),
        (crate::Me::new("me", Os::Linux, 1, 1), PeerId([0xee; 16])),
        None,
        Arc::new(Silent),
    );
    shared.vpn = || false;
    (shared, rx)
}

#[tokio::test]
async fn only_the_newest_generation_may_write_the_phase() {
    let (shared, rx) = shared("generation");
    let old = shared.begin(connecting());
    shared.set(old, Phase::Error("first".into()), None);
    assert_eq!(rx.borrow().phase, Phase::Error("first".into()));
    let new = shared.begin(Phase::Idle);
    assert_ne!(old, new);
    shared.set(old, Phase::Error("stale".into()), None);
    assert_eq!(
        rx.borrow().phase,
        Phase::Idle,
        "a session that outlived its abort wrote nothing"
    );
    shared.set(new, connecting(), None);
    assert_eq!(rx.borrow().phase, connecting());
}

#[test]
fn a_line_any_host_can_cause_is_written_once_per_quiet_period() {
    let (mut last, t0) = (None, Instant::now());
    assert!(sparse_due(&mut last, t0));
    assert!(!sparse_due(&mut last, t0 + SPARSE - Duration::from_secs(1)));
    assert!(sparse_due(&mut last, t0 + SPARSE));
}

#[test]
fn a_stranger_line_never_silences_another_kind_of_line() {
    let stranger = Location::caller();
    let peer = Location::caller();
    let now = Instant::now();
    assert!(site_due(stranger, now));
    assert!(!site_due(stranger, now), "the same site stays quiet");
    assert!(site_due(peer, now), "another site has its own window");
}

#[tokio::test]
async fn disconnecting_means_leave_me_alone_only_for_a_live_attempt() {
    for (phase, ends) in [
        (connecting(), true),
        (connected_to(ME), true),
        (Phase::Idle, false),
        (Phase::Lost { peer: "x".into() }, false),
        (Phase::Error("x".into()), false),
    ] {
        let (shared, rx) = shared("disconnect");
        // With no link to say goodbye on, either farewell must behave the same.
        for farewell in [Farewell::Leave, Farewell::Forget] {
            let generation = shared.begin(phase.clone());
            let mut active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
            let mut suppressed = false;
            disconnect(&shared, &mut active, &mut suppressed, farewell);
            assert_eq!(suppressed, ends, "{phase:?} {farewell:?}");
            assert!(active.is_none(), "the task is aborted either way");
            assert_eq!(rx.borrow().phase, Phase::Idle);
            shared.set(generation, connecting(), None);
            assert_eq!(rx.borrow().phase, Phase::Idle, "the old attempt can no longer write");
        }
    }
}

/// A supervisor with a paired, nearby `OTHER` (the higher id, so this device dials) that is
/// backing off for an hour, in `phase`; `name` keeps parallel tests' folders apart.
fn backing_off(name: &str, phase: Phase) -> (Supervisor, watch::Receiver<AppState>) {
    let (shared, rx) = shared(name);
    let peer = NearbyDevice {
        name: "peer".into(),
        os: Os::Linux,
        address: "127.0.0.1:9".parse().unwrap(),
        id: OTHER,
        paired: true,
    };
    shared.state.send_modify(|s| {
        s.phase = phase;
        s.nearby = vec![peer];
    });
    shared
        .retry_after
        .relock()
        .insert(OTHER, Instant::now() + Duration::from_secs(3600));
    let node = Node::bind(
        &overdesk_net::transport::Identity::generate().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap();
    let sup = Supervisor {
        node: Arc::new(node),
        shared: Arc::new(shared),
        active: None,
        suppressed: false,
        aimed: None,
        stranger: false,
        pairing_timer: None,
        down_since: None,
    };
    (sup, rx)
}

#[tokio::test]
async fn closing_pairing_always_closes_even_while_an_inbound_device_stalls_and_one_timer_is_kept() {
    let (mut sup, _rx) = backing_off("pairing", Phase::Idle);
    sup.command(Command::AllowPairing(true));
    assert!(sup.shared.window.allowed());
    // An inbound claim: busy, aimed at nobody known.
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    sup.aimed = None;
    sup.command(Command::AllowPairing(false));
    assert!(
        !sup.shared.window.allowed(),
        "a stranger stalling at the prompt cannot keep the window open"
    );
    assert!(!sup.shared.state.borrow().pairing_open);
    assert!(sup.pairing_timer.is_none());
    // Opening twice leaves one timer, and the first is aborted.
    sup.command(Command::AllowPairing(true));
    let first = sup.pairing_timer.as_ref().map(|t| t.0.abort_handle()).unwrap();
    sup.command(Command::AllowPairing(true));
    tokio::task::yield_now().await;
    assert!(first.is_finished(), "the replaced timer is gone");
}

#[tokio::test]
async fn crossed_dials_end_with_the_higher_ids_link_and_the_lower_ones_dial_aborted() {
    use overdesk_net::transport::Identity;
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (low, high) = if peer_id(&a.fingerprint()) < peer_id(&b.fingerprint()) {
        (a, b)
    } else {
        (b, a)
    };
    let (my_id, their_id) = (peer_id(&low.fingerprint()), peer_id(&high.fingerprint()));
    let (mut sup, rx) = backing_off("crossed", Phase::Idle);
    let low_node = Node::bind(&low, "127.0.0.1:0".parse().unwrap()).unwrap();
    low_node.set_gate(|_, _| true);
    let addr = low_node.local_addr().unwrap();
    sup.node = Arc::new(low_node);
    sup.shared.book.pin_blocking(high.fingerprint(), None).await.unwrap();
    let high_node = Node::bind(&high, "127.0.0.1:0".parse().unwrap()).unwrap();
    high_node.set_gate(|_, _| true);
    let (dialed, inbound) = tokio::join!(high_node.connect(addr), async {
        sup.node.accept().await.unwrap().await
    });
    let (_dialed, inbound) = (dialed.unwrap(), inbound.unwrap());
    // This computer is dialing the pinned peer; the lower id gives way only when it is the lower.
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    let old = sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap();
    sup.aimed = Some(their_id);
    sup.shared.state.send_modify(|s| s.phase = connecting());
    sup.claim(inbound, PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(!old.is_finished(), "the higher id keeps its own dial");
    assert_eq!(sup.aimed, Some(their_id));
    // The same pair, seen from the lower id, which takes the other's link.
    let (_dialed, inbound) = {
        let (d, i) = tokio::join!(high_node.connect(addr), async {
            sup.node.accept().await.unwrap().await
        });
        (d.unwrap(), i.unwrap())
    };
    sup.claim(inbound, my_id);
    tokio::task::yield_now().await;
    assert!(old.is_finished(), "the old dial is aborted");
    assert_eq!(sup.aimed, None);
    assert!(!sup.stranger && sup.busy(), "a pinned peer's link is now the attempt");
    assert!(matches!(rx.borrow().phase, Phase::Connecting { inbound: true, .. }));
}

#[tokio::test]
async fn an_invisible_automatic_dial_yields_unless_aimed_at_the_caller_and_a_stranger_keeps_its_slot() {
    use overdesk_net::transport::Identity;
    let (me, them) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let their_id = peer_id(&them.fingerprint());
    let (mut sup, _rx) = backing_off("auto-yields", Phase::Idle);
    let my_node = Node::bind(&me, "127.0.0.1:0".parse().unwrap()).unwrap();
    my_node.set_gate(|_, _| true);
    let addr = my_node.local_addr().unwrap();
    sup.node = Arc::new(my_node);
    let their_node = Node::bind(&them, "127.0.0.1:0".parse().unwrap()).unwrap();
    their_node.set_gate(|_, _| true);
    let mut keep = Vec::new();
    let running = |sup: &mut Supervisor| {
        sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap()
    };
    // The higher id (255..) dialing this very peer keeps its dial when the peer dials in at once.
    let (d, inbound) = tokio::join!(their_node.connect(addr), async {
        sup.node.accept().await.unwrap().await
    });
    keep.push(d.unwrap());
    let old = running(&mut sup);
    sup.aimed = Some(their_id);
    sup.claim(inbound.unwrap(), PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(!old.is_finished(), "an automatic dial aimed at the caller stays");
    // Aimed at someone else, it gives way to a stranger's link.
    let (d, inbound) = tokio::join!(their_node.connect(addr), async {
        sup.node.accept().await.unwrap().await
    });
    keep.push(d.unwrap());
    sup.aimed = Some(OTHER);
    let hold_other = |sup: &Supervisor| {
        sup.shared
            .retry_after
            .relock()
            .insert(OTHER, Instant::now() + DIAL_HOLD)
    };
    hold_other(&sup);
    sup.claim(inbound.unwrap(), PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(old.is_finished(), "an invisible dial does not turn a caller away");
    assert!(
        !sup.shared.retry_after.relock().contains_key(&OTHER),
        "the dial that gave way is not waited out"
    );
    assert!(sup.stranger, "the new link is a stranger's attempt");
    // A stranger stalling at the code is not displaced by another stranger.
    sup.shared.state.send_modify(|s| s.phase = connecting());
    let hold = running(&mut sup);
    let (d, inbound) = tokio::join!(their_node.connect(addr), async {
        sup.node.accept().await.unwrap().await
    });
    keep.push(d.unwrap());
    sup.claim(inbound.unwrap(), PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(!hold.is_finished(), "one stranger does not kick another off the prompt");
    // The user's own Connect takes an invisible dial's place too.
    sup.shared.state.send_modify(|s| s.phase = Phase::Idle);
    sup.stranger = false;
    let old = running(&mut sup);
    sup.aimed = Some(OTHER);
    hold_other(&sup);
    sup.command(Command::Connect {
        address: "127.0.0.1:9".parse().unwrap(),
        side: Some(Side::Right),
        // Aimed at another computer, so it clears only that one's backoff itself.
        expect: Some(PeerId([7; 16])),
    });
    tokio::task::yield_now().await;
    assert!(old.is_finished(), "Connect replaces an invisible automatic dial");
    assert!(
        !sup.shared.retry_after.relock().contains_key(&OTHER),
        "nor is the one the user's Connect replaced"
    );
}

#[tokio::test]
async fn a_pinned_peer_redialing_while_shown_connected_replaces_its_dead_link() {
    use overdesk_net::transport::Identity;
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (mut sup, _rx) = backing_off("redial-live", Phase::Idle);
    let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
    a_node.set_gate(|_, _| true);
    let addr = a_node.local_addr().unwrap();
    sup.node = Arc::new(a_node);
    sup.shared.book.pin_blocking(b.fingerprint(), None).await.unwrap();
    let their_id = peer_id(&b.fingerprint());
    let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
    let (dialed, inbound) = tokio::join!(b_node.connect(addr), async { sup.node.accept().await.unwrap().await });
    let (_dialed, inbound) = (dialed.unwrap(), inbound.unwrap());
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    let old = sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap();
    sup.shared.state.send_modify(|s| s.phase = connected_to(their_id));
    sup.claim(inbound, PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(
        old.is_finished(),
        "the dead session is replaced, not the new link refused"
    );
    assert!(matches!(sup.shared.state.borrow().phase, Phase::Connecting { .. }));
}

#[tokio::test]
async fn a_strangers_new_address_leaves_no_forgiven_entry() {
    use overdesk_net::discovery::{Change, Nearby};
    let (sup, _rx) = backing_off("stranger-moves", Phase::Idle);
    let at = |port| Nearby {
        id: OTHER,
        name: "x".into(),
        os: Os::Linux,
        address: std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        addresses: Vec::new(),
        seen: 0,
    };
    sup.shared.hear(Change::Found(at(1)));
    sup.shared.hear(Change::Found(at(2)));
    assert!(sup.shared.forgiven.relock().is_empty());
}

#[tokio::test]
async fn an_automatic_dial_that_meets_busy_leaves_no_notice_and_no_error() {
    let (sup, rx) = backing_off("busy-silent", Phase::Idle);
    let generation = sup.shared.begin(connecting());
    let auto = Auto {
        peer: OTHER,
        restore: Phase::Idle,
        stale: false,
        cycling: false,
    };
    Dial::new(sup.shared.clone(), generation, sup.shared.book.generation(), Some(auto))
        .run(
            Err(NetError::Refused(CloseReason::Busy)),
            Side::Right,
            Direction::Outbound,
            Some(OTHER),
        )
        .await;
    let state = rx.borrow();
    assert_eq!((&state.phase, &state.notice), (&Phase::Idle, &None));
}

#[tokio::test]
async fn only_a_first_contact_attempt_can_be_displaced() {
    let (mut sup, _rx) = backing_off("displace", Phase::Idle);
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    let set = |sup: &Supervisor, phase| sup.shared.state.send_modify(|s| s.phase = phase);
    set(
        &sup,
        Phase::Connecting {
            host: "10.0.0.9".into(),
            inbound: false,
        },
    );
    assert!(!sup.displaceable(), "the user's own attempt stays");
    sup.stranger = true;
    assert!(sup.displaceable(), "a stranger's attempt");
    sup.aimed = Some(OTHER);
    sup.stranger = false;
    assert!(!sup.displaceable(), "a dial to a paired peer stays");
    sup.aimed = None;
    sup.stranger = true;
    set(&sup, connected_to(OTHER));
    assert!(!sup.displaceable(), "a live session stays");
    // An automatic dial shows no phase: the user's Connect and any inbound link may take its place.
    sup.stranger = false;
    set(&sup, Phase::Idle);
    assert!(sup.displaceable(), "an invisible automatic dial");
    set(&sup, Phase::Lost { peer: "x".into() });
    assert!(sup.displaceable(), "an automatic dial after a loss");
    sup.active = None;
    assert!(!sup.displaceable(), "nothing running, nothing to displace");
}

#[tokio::test]
async fn a_new_announced_address_ends_that_peers_backoff_only() {
    let (sup, _rx) = backing_off("moved", Phase::Idle);
    let shared = &sup.shared;
    let other = PeerId([8; 16]);
    shared.book.pin_blocking([2; 32], None).await.unwrap(); // OTHER is paired: only a paired device is forgiven
    shared
        .retry_after
        .relock()
        .insert(other, Instant::now() + Duration::from_secs(3600));
    let announce = |id: PeerId, port: u16| {
        overdesk_net::discovery::Change::Found(overdesk_net::discovery::Nearby {
            id,
            name: "peer".into(),
            os: Os::Linux,
            address: SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), port),
            addresses: Vec::new(),
            seen: 0,
        })
    };
    shared.hear(announce(OTHER, 9));
    // Heard again after being gone counts as a move too; at most once a minute, like any other.
    shared.forgiven.relock().clear();
    shared
        .retry_after
        .relock()
        .insert(OTHER, Instant::now() + Duration::from_secs(3600));
    shared.hear(announce(OTHER, 9));
    assert!(
        shared.retry_after.relock().contains_key(&OTHER),
        "same address: still backing off"
    );
    shared.hear(announce(OTHER, 10));
    let retry = shared.retry_after.relock();
    assert!(!retry.contains_key(&OTHER), "moved: dial the new address at once");
    assert!(retry.contains_key(&other), "another peer's backoff is untouched");
}

#[tokio::test]
async fn a_network_change_ends_the_backoff_and_redials_at_once() {
    let (mut sup, rx) = backing_off("redial", Phase::Idle);
    sup.auto_dial(ME, Instant::now());
    assert!(!sup.busy(), "still backing off");
    sup.network_changed(ME);
    assert!(sup.busy(), "dialing without waiting for the tick");
    assert_eq!(sup.aimed, Some(OTHER));
    // Only the hold of the dial that just started is left, and nothing is shown until it connects.
    assert!(sup.shared.retry_after.relock()[&OTHER] <= Instant::now() + DIAL_HOLD);
    assert_eq!(
        rx.borrow().phase,
        Phase::Idle,
        "an unreachable computer never flickers the window"
    );
}

#[tokio::test]
async fn a_lost_phase_redials_even_while_the_old_attempt_has_not_finished() {
    let (mut sup, rx) = backing_off("unfinished", Phase::Idle);
    sup.shared.retry_after.relock().clear();
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending())));
    assert!(sup.busy());
    sup.auto_dial(ME, Instant::now());
    assert_eq!(sup.aimed, Some(OTHER), "the wake is not lost");
    assert_eq!(rx.borrow().phase, Phase::Idle);
}

#[tokio::test]
async fn each_failed_automatic_dial_waits_longer_until_something_resets_it() {
    let (sh, rx) = shared("backoff");
    let sh = Arc::new(sh);
    for secs in [5, 10, 20, 40, 60, 60] {
        failed_dial(&sh, true).await;
        let left = sh.retry_after.relock()[&OTHER].saturating_duration_since(Instant::now());
        assert!(
            left <= Duration::from_secs(secs) && left > Duration::from_secs(secs - 2),
            "{secs}: {left:?}"
        );
        assert_eq!(rx.borrow().phase, Phase::Idle, "silent");
    }
    sh.reset_backoff(Some(OTHER));
    failed_dial(&sh, true).await;
    assert_eq!(
        sh.strikes.relock()[&OTHER],
        1,
        "a session, network change or manual Connect starts over"
    );
}

#[tokio::test]
async fn cancelling_a_pairing_does_not_turn_off_reconnecting() {
    let pairing = Phase::Pairing {
        peer: "x".into(),
        code: 1,
    };
    let (mut sup, _rx) = backing_off("cancel-pairing", pairing);
    sup.command(Command::Disconnect);
    assert!(!sup.suppressed);
    sup.shared.begin(connected_to(OTHER));
    sup.command(Command::Disconnect);
    assert!(sup.suppressed, "leaving a live session still means leave me alone");
}

#[tokio::test]
async fn quit_ends_a_live_session_as_disconnect_does() {
    let (mut sup, _rx) = backing_off("quit", connected_to(OTHER));
    sup.command(Command::Quit);
    assert!(sup.suppressed);
    assert_eq!(sup.shared.state.borrow().phase, Phase::Idle);
}

#[tokio::test]
async fn quit_stops_reconnecting_even_with_nothing_live() {
    let (mut sup, _rx) = backing_off("quit-idle", Phase::Idle);
    sup.command(Command::Disconnect);
    assert!(!sup.suppressed);
    sup.command(Command::Quit);
    assert!(sup.suppressed, "no dial may start under the goodbye");
}

#[tokio::test]
async fn cancelling_a_stranger_before_its_code_shows_does_not_turn_off_reconnecting() {
    let inbound = || Phase::Connecting {
        host: "127.0.0.1".into(),
        inbound: true,
    };
    let (mut sup, _rx) = backing_off("cancel-stranger", inbound());
    sup.stranger = true;
    sup.command(Command::Disconnect);
    assert!(!sup.suppressed);
    sup.shared.begin(inbound());
    sup.stranger = false;
    sup.command(Command::Disconnect);
    assert!(sup.suppressed, "cancelling a paired computer means leave me alone");
}

#[tokio::test]
async fn cancelling_a_dial_turns_off_reconnecting_only_when_it_was_to_a_paired_computer() {
    let (mut sup, _rx) = backing_off("cancel-dial", connecting());
    sup.command(Command::Disconnect);
    assert!(!sup.suppressed, "a typed address, or a computer to pair with");
    sup.shared.begin(connecting());
    sup.aimed = Some(OTHER);
    sup.command(Command::Disconnect);
    assert!(sup.suppressed, "a paired computer: leave me alone");
}

#[tokio::test]
async fn a_plain_dial_follows_only_when_a_device_answered_that_is_none_of_the_paired_ones() {
    let keys = |n: u8| (0..n).map(|i| ([i; 32], PairKey::from_bytes([i; 32])));
    let silent = || NetError::Closed("setup timed out".into());
    let tried = async |n, answers: u8| {
        first_keyed(keys(n), move |peer, _| async move {
            Err(if peer[0] < answers {
                NetError::NotThePairedDevice
            } else {
                silent()
            })
        })
        .await
    };
    assert!(matches!(tried(0, 0).await, Ok(None)), "nobody is paired");
    assert!(matches!(tried(2, 2).await, Ok(None)), "a new device answered");
    assert!(matches!(tried(2, 1).await, Ok(None)), "one reply is enough");
    assert!(
        matches!(tried(2, 0).await, Err(NetError::Closed(_))),
        "a dead address costs no second wait"
    );
}

#[tokio::test]
async fn every_paired_computer_is_tried_without_more_dials_at_once_than_a_listener_takes() {
    /// How a dial of the pin with this number ends, besides the refusal of one too many.
    async fn tried(fails: impl Fn(u8) -> bool) -> (Vec<u8>, usize, Result<Option<Link>, NetError>) {
        let (seen, running, refused) = (Arc::new(Mutex::new(Vec::new())), Arc::default(), Arc::default());
        let (seen_in, running_in, refused_in): (_, Arc<AtomicUsize>, Arc<AtomicUsize>) =
            (seen.clone(), running, Arc::clone(&refused));
        let keys = (0..9).map(|i| ([i; 32], PairKey::from_bytes([i; 32])));
        let end = first_keyed(keys, move |peer, _| {
            let (seen, running, refused) = (seen_in.clone(), running_in.clone(), refused_in.clone());
            let fails = fails(peer[0]);
            async move {
                seen.relock().push(peer[0]);
                if running.fetch_add(1, Ordering::SeqCst) >= MAX_HANDSHAKES_PER_IP {
                    refused.fetch_add(1, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
                running.fetch_sub(1, Ordering::SeqCst);
                Err(if fails {
                    NetError::Closed("lost".into())
                } else {
                    NetError::NotThePairedDevice
                })
            }
        })
        .await;
        let mut seen = seen.relock().clone();
        seen.sort_unstable();
        (seen, refused.load(Ordering::SeqCst), end)
    }
    let all: Vec<u8> = (0..9).collect();
    let (seen, refused, end) = tried(|_| false).await;
    assert_eq!((seen, refused), (all.clone(), 0));
    assert!(matches!(end, Ok(None)));
    let (seen, ..) = tried(|n| n > 0).await;
    assert_eq!(
        seen, all,
        "dials that fail otherwise leave nobody untried once a device has answered"
    );
    let (seen, _, end) = tried(|_| true).await;
    assert_eq!(seen.len(), KEYED_AT_ONCE, "a dead address costs one wait");
    assert!(matches!(end, Err(NetError::Closed(_))));
}

/// Passes datagrams between `listener` and whoever else writes to it, in order and `late` each way, so dials
/// made together are in flight together, as on a real network. Returns its address.
async fn slow_path(listener: SocketAddrV4, late: Duration) -> (SocketAddrV4, AbortOnDrop) {
    let at = |port| SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let socket = Arc::new(tokio::net::UdpSocket::bind(at(0)).await.unwrap());
    let address = at(socket.local_addr().unwrap().port());
    let (queue, mut due) = mpsc::unbounded_channel::<(Instant, Vec<u8>, std::net::SocketAddr)>();
    let out = socket.clone();
    let task = tokio::spawn(async move {
        let send = async {
            while let Some((when, data, to)) = due.recv().await {
                tokio::time::sleep_until(when).await;
                let _ = out.send_to(&data, to).await;
            }
        };
        let receive = async {
            let (mut buf, mut dialer) = (vec![0; 65536], None);
            while let Ok((n, from)) = socket.recv_from(&mut buf).await {
                let to = if from == listener.into() {
                    dialer
                } else {
                    dialer = Some(from);
                    Some(listener.into())
                };
                let Some(to) = to else { continue };
                let _ = queue.send((Instant::now() + late, buf[..n].to_vec(), to));
            }
        };
        tokio::join!(send, receive);
    });
    (address, AbortOnDrop(task))
}

/// A real listener with its real limits: the computer at the typed address is one of many paired ones.
#[tokio::test]
async fn an_expected_computer_that_is_no_longer_paired_is_not_dialed_at_all() {
    let end = link_to(
        vec![0_u8],
        Some(PeerId([1; 16])),
        Arc::default,
        |_, _, _| async { panic!("a paired dial") },
        async |_| panic!("a plain dial"),
    )
    .await;
    assert!(matches!(end, Err(NetError::Untrusted)));
}

#[tokio::test]
async fn a_typed_address_reaches_one_of_many_paired_computers() {
    use overdesk_net::transport::Identity;
    let node = |id: &Identity| Arc::new(Node::bind(id, "127.0.0.1:0".parse().unwrap()).unwrap());
    let (me, there) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (my_fp, their_fp) = (me.fingerprint(), there.fingerprint());
    let (dialer, listener) = (node(&me), node(&there));
    let key = PairKey::from_bytes([77; 32]);
    let pins = overdesk_net::store::PinMap::from([(my_fp, Some(key))]);
    let (address, _path) = slow_path(listener.local_addr().unwrap(), Duration::from_millis(30)).await;
    // The name is made for the address that was dialed.
    listener.set_gate(move |name, _| knows_v4(today(), &their_fp, address.into(), &pins, name));
    let _listening = AbortOnDrop(tokio::spawn(async move {
        while let Some(setup) = listener.accept_with(move |fp| *fp == my_fp).await {
            tokio::spawn(async move {
                // The link lives until the test ends: the dialer looks at it.
                if let Ok(_link) = setup.await {
                    std::future::pending::<()>().await;
                }
            });
        }
    }));
    let mut keyed: Vec<_> = (0..12).map(|i| ([i; 32], PairKey::from_bytes([i; 32]))).collect();
    keyed.insert(6, (their_fp, key)); // neither among the first to arrive nor among the last
    let link = first_keyed(keyed, |peer, key| {
        let dialer = dialer.clone();
        async move { dialer.connect_paired(address, peer, Some(key)).await }
    })
    .await
    .unwrap();
    assert_eq!(link.expect("its key was tried").peer_fingerprint(), their_fp);
}

#[tokio::test]
async fn a_network_change_never_touches_a_live_session() {
    let (mut sup, rx) = backing_off("live", connected_to(OTHER));
    sup.network_changed(ME);
    assert!(!sup.busy());
    assert_eq!(rx.borrow().phase, connected_to(OTHER));
}

#[tokio::test]
async fn a_network_change_does_not_override_a_manual_disconnect() {
    let (mut sup, _rx) = backing_off("manual", Phase::Idle);
    sup.suppressed = true;
    sup.network_changed(ME);
    assert!(!sup.busy());
}

#[tokio::test]
async fn a_computer_forgotten_before_its_dial_is_sent_nothing() {
    let (mut sup, rx) = backing_off("forgotten-dial", Phase::Idle);
    // Nothing was tried, so a VPN is not to blame.
    Arc::get_mut(&mut sup.shared).unwrap().vpn = || true;
    let there = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(at) = there.local_addr().unwrap() else {
        panic!("IPv4")
    };
    // Expected as `OTHER`, which has no pin here.
    dial(&sup.node, &sup.shared, vec![at], None, Some(OTHER), None)
        .await
        .unwrap();
    there.set_nonblocking(true).unwrap();
    assert!(there.recv_from(&mut [0; 1]).is_err(), "no packet left for it");
    let unpaired = "This computer isn't paired with that one. Pair them first.";
    assert_eq!(rx.borrow().phase, Phase::Error(unpaired.into()));
}

/// A failed dial to `OTHER`, automatic or manual, with a VPN up or not.
async fn failed_dial(shared: &Arc<Shared>, auto: bool) {
    failed_dial_stale(shared, auto, false).await;
}

/// [`failed_dial`], where an automatic one dialed a remembered address, if `stale`.
async fn failed_dial_stale(shared: &Arc<Shared>, auto: bool, stale: bool) {
    let auto = auto.then_some(Auto {
        peer: OTHER,
        restore: Phase::Idle,
        stale,
        cycling: false,
    });
    let dial = Dial::new(
        shared.clone(),
        shared.begin(Phase::Idle),
        shared.book.generation(),
        auto,
    );
    dial.run(
        Err(NetError::Io("down".into())),
        Side::Right,
        Direction::Outbound,
        Some(OTHER),
    )
    .await;
}

#[tokio::test]
async fn a_failed_remembered_address_is_kept_and_the_announced_one_tried_at_once() {
    let (sh, _rx) = shared("stale-good");
    let sh = Arc::new(sh);
    let at = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 1);
    sh.good.relock().insert(OTHER, at);
    failed_dial_stale(&sh, true, true).await;
    assert!(
        sh.retry_after.relock().is_empty(),
        "no wait before the announced address"
    );
    failed_dial_stale(&sh, true, false).await;
    assert!(
        sh.retry_after.relock().contains_key(&OTHER),
        "the announced address backs off"
    );
    assert_eq!(sh.good.relock().get(&OTHER), Some(&at), "tried again after it");
}

/// Waits for a dial to reach `socket`.
async fn dialed(socket: &tokio::net::UdpSocket, what: &str) {
    tokio::time::timeout(Duration::from_secs(10), socket.recv_from(&mut [0; 2048]))
        .await
        .expect(what)
        .expect(what);
}

#[tokio::test(start_paused = true)]
async fn a_paired_computer_with_a_lower_id_is_dialed_once_this_one_has_been_down_for_a_while() {
    let (sup, _rx) = backing_off("loop-higher", Phase::Idle);
    // The lower id normally dials; this one may only after HIGHER_DIALS_AFTER without a session.
    sup.shared.state.send_modify(|s| s.nearby[0].id = PeerId([0; 16]));
    sup.shared.retry_after.relock().clear();
    let (commands, rx) = mpsc::unbounded_channel();
    let shared = sup.shared.clone();
    let task = tokio::spawn(control(sup.node.clone(), shared.clone(), rx, ME));
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(shared.retry_after.relock().is_empty(), "not dialed at once");
    // No state change and no announcement: only the loop's own timer can wake it.
    tokio::time::advance(HIGHER_DIALS_AFTER + Duration::from_millis(1)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(
        shared.retry_after.relock().contains_key(&PeerId([0; 16])),
        "dialed when the wait was up"
    );
    drop(commands);
    task.await.expect("the loop ends when the UI is gone");
}

#[tokio::test]
async fn the_address_that_worked_last_and_the_announced_one_take_turns() {
    let (mut sup, _rx) = backing_off("turns", Phase::Idle);
    // Paired: a dial to a computer with no pin sends nothing.
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
    let (good, announced) = (bind().await.unwrap(), bind().await.unwrap());
    let at = |s: &tokio::net::UdpSocket| SocketAddrV4::new(Ipv4Addr::LOCALHOST, s.local_addr().unwrap().port());
    sup.shared.good.relock().insert(OTHER, at(&good));
    sup.shared.state.send_modify(|s| s.nearby[0].address = at(&announced));
    for (strikes, socket) in [(0, &good), (1, &announced), (2, &good)] {
        sup.shared.retry_after.relock().clear();
        sup.shared.strikes.relock().insert(OTHER, strikes);
        while socket.try_recv_from(&mut [0; 2048]).is_ok() {} // what an earlier turn left
        sup.auto_dial(ME, Instant::now());
        dialed(socket, "the dial after that many failures").await;
        if strikes == 0 {
            // A further dial would start one stagger later.
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert!(
                announced.try_recv_from(&mut [0; 2048]).is_err(),
                "not this turn's address"
            );
        }
    }
}

#[tokio::test]
async fn with_no_address_known_to_work_the_announced_ones_are_dialed_a_batch_at_a_time() {
    let (mut sup, _rx) = backing_off("batches", Phase::Idle);
    // Paired, so each address gets a dial that checks it is this computer.
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    let mut sockets = Vec::new();
    for _ in 0..ANNOUNCED_AT_ONCE + 2 {
        sockets.push(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    }
    let at = |s: &tokio::net::UdpSocket| SocketAddrV4::new(Ipv4Addr::LOCALHOST, s.local_addr().unwrap().port());
    let addresses: Vec<SocketAddrV4> = sockets.iter().map(at).collect();
    sup.shared.state.send_modify(|s| s.nearby[0].address = addresses[0]);
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: addresses[0],
        addresses,
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    // The first batch at once, then the rest after one failure, so no address waits behind the others.
    for (strikes, batch) in [(0, &sockets[..ANNOUNCED_AT_ONCE]), (1, &sockets[ANNOUNCED_AT_ONCE..])] {
        sup.shared.retry_after.relock().clear();
        sup.shared.strikes.relock().insert(OTHER, strikes);
        for socket in &sockets {
            while socket.try_recv_from(&mut [0; 2048]).is_ok() {} // what an earlier turn left
        }
        sup.auto_dial(ME, Instant::now());
        for socket in batch {
            dialed(socket, "every address of the batch").await;
        }
        if strikes == 0 {
            // A further dial would start one stagger later. (Later turns are not checked: the
            // first batch's dials are still retrying.)
            tokio::time::sleep(Duration::from_millis(800)).await;
            for socket in &sockets[ANNOUNCED_AT_ONCE..] {
                assert!(socket.try_recv_from(&mut [0; 2048]).is_err(), "outside the first batch");
            }
        }
    }
}

#[tokio::test]
async fn an_address_that_worked_takes_turns_with_the_announced_ones_all_at_once() {
    let (mut sup, _rx) = backing_off("turns-each", Phase::Idle);
    // Paired, so each address gets a dial that checks it is this computer.
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
    let (good, first, second) = (bind().await.unwrap(), bind().await.unwrap(), bind().await.unwrap());
    let at = |s: &tokio::net::UdpSocket| SocketAddrV4::new(Ipv4Addr::LOCALHOST, s.local_addr().unwrap().port());
    sup.shared.good.relock().insert(OTHER, at(&good));
    sup.shared.state.send_modify(|s| s.nearby[0].address = at(&first));
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: at(&first),
        addresses: vec![at(&first), at(&second)],
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    for (strikes, turn) in [(0, &[&good][..]), (1, &[&first, &second]), (2, &[&good])] {
        sup.shared.retry_after.relock().clear();
        sup.shared.strikes.relock().insert(OTHER, strikes);
        for socket in [&good, &first, &second] {
            while socket.try_recv_from(&mut [0; 2048]).is_ok() {} // what an earlier turn left
        }
        sup.auto_dial(ME, Instant::now());
        for socket in turn {
            dialed(socket, "the dial after that many failures").await;
        }
        if strikes == 0 {
            // A further dial would start one stagger later.
            tokio::time::sleep(Duration::from_millis(800)).await;
            for socket in [&first, &second] {
                assert!(socket.try_recv_from(&mut [0; 2048]).is_err(), "not this turn's address");
            }
        }
    }
}

#[tokio::test]
async fn announced_addresses_are_tried_without_a_wait_until_each_has_failed_once() {
    let (mut sup, _rx) = backing_off("cycling", Phase::Idle);
    // Port 0 cannot be dialed, so each attempt fails at once. Three batches, the last not full.
    let addresses: Vec<SocketAddrV4> = (1..=2 * ANNOUNCED_AT_ONCE as u8 + 1)
        .map(|n| SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, n), 0))
        .collect();
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: addresses[0],
        addresses: addresses.clone(),
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    // Each pass waits only after its last batch, the second pass as the first.
    for (strikes, waits) in [(0, false), (1, false), (2, true), (3, false), (4, false), (5, true)] {
        sup.shared.retry_after.relock().clear();
        sup.shared.strikes.relock().insert(OTHER, strikes);
        sup.auto_dial(ME, Instant::now());
        (&mut sup.active.as_mut().expect("a dial").0).await.unwrap();
        assert_eq!(sup.shared.strikes.relock()[&OTHER], strikes + 1, "the dial failed");
        assert_eq!(
            sup.shared.retry_after.relock().contains_key(&OTHER),
            waits,
            "a wait after {} failures",
            strikes + 1
        );
    }
}

#[tokio::test]
async fn with_an_address_that_worked_the_announced_turns_also_go_a_batch_at_a_time_without_a_wait() {
    let (mut sup, _rx) = backing_off("cycling-good", Phase::Idle);
    // Port 0 cannot be dialed, so each attempt fails at once. Three batches, the last not full.
    let addresses: Vec<SocketAddrV4> = (1..=2 * ANNOUNCED_AT_ONCE as u8 + 1)
        .map(|n| SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, n), 0))
        .collect();
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: addresses[0],
        addresses: addresses.clone(),
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    // The address that worked, outside the announced list and then inside it: either way its turns
    // (even strikes) never wait. A pass of three batches takes strikes 1, 3 and 5, the next 7, 9 and 11,
    // and only the last batch of each pass waits.
    for good in [SocketAddrV4::new(Ipv4Addr::new(127, 0, 1, 1), 0), addresses[0]] {
        sup.shared.good.relock().insert(OTHER, good);
        for strikes in 0..12 {
            sup.shared.retry_after.relock().clear();
            sup.shared.strikes.relock().insert(OTHER, strikes);
            sup.auto_dial(ME, Instant::now());
            (&mut sup.active.as_mut().expect("a dial").0).await.unwrap();
            assert_eq!(sup.shared.strikes.relock()[&OTHER], strikes + 1, "the dial failed");
            assert_eq!(
                sup.shared.retry_after.relock().contains_key(&OTHER),
                strikes % 6 == 5,
                "a wait after {} failures with {good} as the address that worked",
                strikes + 1
            );
        }
    }
}

#[tokio::test]
async fn a_manual_connect_to_a_paired_computer_races_the_address_that_worked_and_the_announced_ones() {
    let (mut sup, _rx) = backing_off("manual-race", Phase::Idle);
    // Paired, so each address gets a dial that checks it is this computer.
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
    let (good, chosen, other) = (bind().await.unwrap(), bind().await.unwrap(), bind().await.unwrap());
    let at = |s: &tokio::net::UdpSocket| SocketAddrV4::new(Ipv4Addr::LOCALHOST, s.local_addr().unwrap().port());
    sup.shared.good.relock().insert(OTHER, at(&good));
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: at(&chosen),
        addresses: vec![at(&chosen), at(&other)],
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    sup.command(Command::Connect {
        address: at(&chosen),
        side: None,
        expect: Some(OTHER),
    });
    for socket in [&good, &chosen, &other] {
        dialed(socket, "every address the computer is known by").await;
    }
}

#[tokio::test]
async fn a_manual_connect_races_only_the_first_batch_of_a_flood_of_announced_addresses() {
    let (mut sup, _rx) = backing_off("manual-flood", Phase::Idle);
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
    let (good, chosen) = (bind().await.unwrap(), bind().await.unwrap());
    let mut announced = Vec::new();
    for _ in 0..ANNOUNCED_AT_ONCE + 3 {
        announced.push(bind().await.unwrap());
    }
    let at = |s: &tokio::net::UdpSocket| SocketAddrV4::new(Ipv4Addr::LOCALHOST, s.local_addr().unwrap().port());
    sup.shared.good.relock().insert(OTHER, at(&good));
    let heard = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: at(&announced[0]),
        addresses: announced.iter().map(at).collect(),
        seen: 0,
    };
    sup.shared.found.relock().insert(OTHER, heard);
    sup.command(Command::Connect {
        address: at(&chosen),
        side: None,
        expect: Some(OTHER),
    });
    for socket in [&good, &chosen].into_iter().chain(&announced[..ANNOUNCED_AT_ONCE]) {
        dialed(socket, "the address that worked, the chosen one and the first batch").await;
    }
    // A further dial would start one stagger after the last of the batch.
    tokio::time::sleep(Duration::from_millis(800)).await;
    for socket in &announced[ANNOUNCED_AT_ONCE..] {
        assert!(socket.try_recv_from(&mut [0; 2048]).is_err(), "beyond the first batch");
    }
}

#[tokio::test(start_paused = true)]
async fn racing_dials_start_one_after_another_or_at_once_when_one_fails() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let begin = tokio::time::Instant::now();
    // The second fails at once; the others never answer.
    let dials = (0..4).map(|n| {
        let started = started.clone();
        async move {
            started.relock().push(begin.elapsed());
            if n == 1 {
                return Err(NetError::Io("refused".into()));
            }
            std::future::pending().await
        }
    });
    assert!(
        tokio::time::timeout(Duration::from_secs(5), first_link(dials))
            .await
            .is_err()
    );
    let ms = |n| Duration::from_millis(n);
    assert_eq!(*started.relock(), [ms(0), ms(250), ms(250), ms(500)]);
}

/// [`backing_off`], but `OTHER` is free to be dialed and not announced: it was lost after a session at a typed address.
async fn by_address(name: &str) -> Supervisor {
    let (sup, _rx) = backing_off(name, Phase::Lost { peer: "peer".into() });
    sup.shared.state.send_modify(|s| s.nearby.clear());
    sup.shared.retry_after.relock().clear();
    sup.shared.book.pin_blocking([2; 32], None).await.unwrap();
    sup.shared.good.relock().insert(OTHER, "127.0.0.1:9".parse().unwrap());
    sup
}

#[tokio::test]
async fn a_computer_lost_at_a_typed_address_is_redialed_there_until_it_left_or_was_disconnected_or_forgotten() {
    let redials = |sup: &mut Supervisor| {
        sup.shared.left.relock().clear(); // as a later Connect to another computer does
        sup.suppressed = false; // as any later session does
        sup.aimed = None; // only a new dial aims again
        sup.auto_dial(PeerId([9; 16]), Instant::now());
        sup.aimed == Some(OTHER)
    };
    let mut sup = by_address("typed-lost").await;
    assert!(
        redials(&mut sup),
        "also by the higher id: the other side has no address"
    );

    let mut sup = by_address("typed-done").await;
    // A reconnect runs behind the Lost screen, and holds the computer while it does.
    sup.aimed = Some(OTHER);
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    sup.shared
        .retry_after
        .relock()
        .insert(OTHER, Instant::now() + DIAL_HOLD);
    sup.command(Command::Disconnect);
    assert!(
        redials(&mut sup),
        "closing the Lost screen is no goodbye, and the reconnect it ended is not waited out"
    );

    let mut sup = by_address("typed-wait").await;
    sup.shared
        .retry_after
        .relock()
        .insert(OTHER, Instant::now() + Duration::from_secs(3600));
    assert!(!redials(&mut sup), "a failure is waited out");

    let mut sup = by_address("typed-left").await;
    sup.shared.leave(OTHER);
    assert!(!redials(&mut sup), "it left");

    let mut sup = by_address("typed-bye").await;
    sup.shared.begin(connected_to(OTHER));
    sup.command(Command::Disconnect);
    assert!(!redials(&mut sup), "the user disconnected it");

    let mut sup = by_address("typed-forgot").await;
    sup.command(Command::Forget(OTHER));
    assert!(!redials(&mut sup), "forgotten, also before the files are written");
}

#[tokio::test]
async fn a_computer_that_left_is_not_redialed_when_it_drops_off_the_network_and_returns() {
    use overdesk_net::discovery::rid::{rid, today};
    use overdesk_net::discovery::{Change, Nearby};
    // A paired device announces a rotating id: a goodbye under its permanent one is ignored before it gets here.
    let key = PairKey::from_bytes([7; 32]);
    let announced = rid(&key, &[2; 32], today());
    for left in [false, true] {
        let mut sup = by_address(if left { "returned-left" } else { "returned" }).await;
        sup.shared.book.pin_blocking([2; 32], Some(key)).await.unwrap();
        let found = Change::Found(Nearby {
            id: announced,
            name: "peer".into(),
            os: Os::Linux,
            address: "127.0.0.1:9".parse().unwrap(),
            addresses: Vec::new(),
            seen: 0,
        });
        sup.shared.on_change(found.clone());
        if left {
            sup.shared.leave(OTHER);
        }
        sup.shared.on_change(Change::Lost(announced));
        assert!(sup.shared.found.relock().is_empty(), "the goodbye is heard");
        sup.shared.on_change(found);
        // The lower id, which dials at once.
        sup.auto_dial(PeerId([0; 16]), Instant::now());
        assert_eq!(sup.aimed == Some(OTHER), !left, "left: {left}");
    }
}

#[test]
fn a_manual_connect_lists_each_address_once_with_a_full_batch_of_the_other_announced_ones() {
    let announced: Vec<usize> = (0..ANNOUNCED_AT_ONCE + 3).collect();
    let expected: Vec<usize> = [1, 0].into_iter().chain(2..ANNOUNCED_AT_ONCE + 2).collect();
    assert_eq!(manual_addresses(Some(1), Some(0), &announced), expected);
    assert_eq!(manual_addresses(Some(20), Some(20), &[20, 21, 21]), [20, 21]);
}

/// A platform whose monitors a test changes.
struct Screens(Mutex<Vec<overdesk_proto::Rect>>);

impl crate::Clipboard for Screens {}

impl Platform for Screens {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: overdesk_core::engine::Inject) {}
    fn monitors(&self) -> Vec<overdesk_proto::Rect> {
        self.0.relock().clone()
    }
}

#[tokio::test]
async fn opening_the_window_draws_the_idle_desk_with_the_monitors_as_they_are_now() {
    let whole = overdesk_proto::Rect::whole;
    let (mut sup, mut rx) = backing_off("undocked", Phase::Idle);
    let screens = Arc::new(Screens(Mutex::new(vec![whole(1440, 900)])));
    Arc::get_mut(&mut sup.shared).unwrap().platform = screens.clone();
    sup.command(Command::AllowPairing(true));
    let mut drawn = async |width: u32| {
        let has = |s: &AppState| s.desk.as_ref().is_some_and(|d| d.me.monitors[0].w == width);
        let waited = tokio::time::timeout(Duration::from_secs(10), rx.wait_for(has)).await;
        waited.expect("the desk follows the monitors").unwrap();
    };
    drawn(1440).await;
    screens.0.relock()[0] = whole(1920, 1080);
    sup.command(Command::AllowPairing(true));
    drawn(1920).await;
    // A display server that does not answer does not empty the desk.
    screens.0.relock().clear();
    sup.command(Command::AllowPairing(true));
    // The reading's task is the only one that holds the state besides the pairing timer, so it is over once it let go.
    sup.command(Command::AllowPairing(false));
    let shared = sup.shared.clone();
    crate::testing::wait_for("the reading", || Arc::strong_count(&shared) == 2).await;
    drawn(1920).await;
    // Nor does a dial whose reading timed out.
    shared.set_mine(Vec::new());
    drawn(1920).await;
}

#[tokio::test]
async fn a_vpn_hint_is_shown_once_for_automatic_dials_until_a_session_connects() {
    let (mut sh, rx) = shared("vpn-auto");
    sh.vpn = || true;
    let sh = Arc::new(sh);
    failed_dial(&sh, true).await;
    assert_eq!(
        rx.borrow().notice,
        None,
        "reached by address only: maybe not on this network"
    );
    let nearby = overdesk_net::discovery::Nearby {
        id: OTHER,
        name: "peer".into(),
        os: Os::Linux,
        address: "127.0.0.1:9".parse().unwrap(),
        addresses: Vec::new(),
        seen: 0,
    };
    sh.found.relock().insert(OTHER, nearby);
    failed_dial(&sh, true).await;
    assert_eq!(rx.borrow().notice.as_deref(), Some(VPN_HINT));
    sh.state.send_modify(|s| s.notice = None);
    failed_dial(&sh, true).await;
    assert_eq!(rx.borrow().notice, None, "not again after the user dismissed it");
    sh.vpn_warned.store(false, Ordering::SeqCst); // what a connected session does
    failed_dial(&sh, true).await;
    assert_eq!(rx.borrow().notice.as_deref(), Some(VPN_HINT));
}

#[tokio::test]
async fn a_vpn_hint_ends_a_manual_error_and_never_shows_without_a_vpn() {
    let (mut sh, rx) = shared("vpn-manual");
    sh.vpn = || true;
    let sh = Arc::new(sh);
    failed_dial(&sh, false).await;
    assert!(matches!(&rx.borrow().phase, Phase::Error(m) if m.ends_with(VPN_HINT)));
    assert_eq!(rx.borrow().notice, None);
    let (sh, rx) = shared("no-vpn");
    let sh = Arc::new(sh);
    failed_dial(&sh, true).await;
    failed_dial(&sh, false).await;
    assert_eq!(rx.borrow().notice, None);
    assert!(matches!(&rx.borrow().phase, Phase::Error(m) if !m.contains("VPN")));
}

#[tokio::test]
async fn a_paired_computer_that_answers_with_another_certificate_gets_its_own_sentence_and_no_vpn_hint() {
    let (mut sh, rx) = shared("not-the-paired");
    sh.vpn = || true;
    let sh = Arc::new(sh);
    let dial = Dial::new(sh.clone(), sh.begin(Phase::Idle), sh.book.generation(), None);
    dial.run(
        Err(NetError::NotThePairedDevice),
        Side::Right,
        Direction::Outbound,
        Some(OTHER),
    )
    .await;
    assert!(
        matches!(&rx.borrow().phase, Phase::Error(m) if m.starts_with("That computer didn't recognise") && !m.contains("VPN")),
        "the computer answered, so the VPN is not the cause"
    );
}

#[tokio::test]
async fn a_failed_save_tells_the_user_once() {
    let (shared, rx) = shared("saves");
    let failure = || Err(NetError::Io("disk full".into()));
    shared.saved(Ok(()));
    assert_eq!(rx.borrow().notice, None);
    shared.saved(failure());
    let first = rx.borrow().notice.clone();
    assert!(first.is_some());
    shared.state.send_modify(|s| s.notice = None);
    shared.saved(failure());
    assert_eq!(rx.borrow().notice, None, "not again after the user dismissed it");
}

#[tokio::test(start_paused = true)]
async fn an_open_pairing_window_closes_itself_when_its_time_is_up() {
    let (mut sup, rx) = backing_off("window-expiry", Phase::Idle);
    sup.command(Command::AllowPairing(true));
    assert!(rx.borrow().pairing_open && sup.shared.window.allowed());
    tokio::time::advance(PAIRING_WINDOW - Duration::from_secs(1)).await;
    assert!(rx.borrow().pairing_open, "not before its time");
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert!(!rx.borrow().pairing_open);
    assert!(!sup.shared.window.allowed());
}

#[tokio::test(start_paused = true)]
async fn a_window_reopened_before_its_old_timer_ran_out_is_left_open() {
    let (mut sup, rx) = backing_off("window-reopen", Phase::Idle);
    sup.command(Command::AllowPairing(true));
    tokio::time::advance(PAIRING_WINDOW / 2).await;
    sup.command(Command::AllowPairing(true));
    tokio::time::advance(PAIRING_WINDOW - Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(
        rx.borrow().pairing_open,
        "the first timer's deadline passed; the second's has not"
    );
}

#[tokio::test]
async fn another_computers_automatic_dial_is_not_aborted_for_a_new_target() {
    let (mut sup, _rx) = backing_off("keeps-dial", Phase::Idle);
    let third = PeerId([3; 16]);
    sup.shared.state.send_modify(|s| {
        s.nearby.push(NearbyDevice {
            name: "third".into(),
            os: Os::Linux,
            address: "127.0.0.1:10".parse().unwrap(),
            id: third,
            paired: true,
        });
    });
    // OTHER is backing off; the third computer is due, while a dial aimed at OTHER runs.
    sup.active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
    let running = sup.active.as_ref().map(|t| t.0.abort_handle()).unwrap();
    sup.aimed = Some(OTHER);
    sup.auto_dial(ME, Instant::now());
    tokio::task::yield_now().await;
    assert!(!running.is_finished(), "left to finish");
    assert_eq!(sup.aimed, Some(OTHER));
    assert!(
        !sup.shared.retry_after.relock().contains_key(&third),
        "no second dial was started"
    );
}

#[tokio::test]
async fn an_automatic_dial_shows_nothing_until_it_reaches_the_computer() {
    use overdesk_net::transport::Identity;
    let (mut sup, rx) = backing_off("auto-reaches", Phase::Idle);
    let them = Identity::generate().unwrap();
    let their_node = Node::bind(&them, "127.0.0.1:0".parse().unwrap()).unwrap();
    their_node.set_gate(|_, _| true);
    let their_id = peer_id(&them.fingerprint());
    sup.shared.book.pin_blocking(them.fingerprint(), None).await.unwrap();
    sup.shared.state.send_modify(|s| {
        s.nearby = vec![NearbyDevice {
            name: "peer".into(),
            os: Os::Linux,
            address: their_node.local_addr().unwrap(),
            id: their_id,
            paired: true,
        }];
    });
    sup.shared.retry_after.relock().clear();
    // Only the lower id dials, and it has to be this one.
    sup.auto_dial(PeerId([0; 16]), Instant::now());
    assert!(sup.busy());
    assert_eq!(
        rx.borrow().phase,
        Phase::Idle,
        "an unreachable computer never flickers the window"
    );
    let _their_link = their_node.accept().await.unwrap().await;
    let mut rx = rx;
    tokio::time::timeout(
        Duration::from_secs(10),
        rx.wait_for(|s| matches!(s.phase, Phase::Connecting { inbound: false, .. })),
    )
    .await
    .expect("shown once the computer answered")
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn another_computer_is_dialed_as_soon_as_the_attempt_before_it_ends() {
    let (sup, _state) = backing_off("loop-next", Phase::Idle);
    let third = PeerId([3; 16]);
    sup.shared.state.send_modify(|s| {
        // Port 0 cannot be dialed, so this attempt fails at once.
        s.nearby[0].address = "127.0.0.1:0".parse().unwrap();
        s.nearby.push(NearbyDevice {
            id: third,
            address: "127.0.0.1:10".parse().unwrap(),
            ..s.nearby[0].clone()
        });
    });
    sup.shared.retry_after.relock().clear();
    let (commands, rx) = mpsc::unbounded_channel();
    let shared = sup.shared.clone();
    let start = Instant::now();
    let task = tokio::spawn(control(sup.node.clone(), shared.clone(), rx, ME));
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(Instant::now(), start, "no timer woke the loop");
    assert!(shared.retry_after.relock().contains_key(&OTHER), "the first was tried");
    assert!(shared.retry_after.relock().contains_key(&third), "and then the other");
    drop(commands);
    task.await.expect("the loop ends when the UI is gone");
}

#[tokio::test(start_paused = true)]
async fn the_loop_sleeps_until_a_backoff_ends_and_then_redials() {
    let (sup, _rx) = backing_off("loop-wake", Phase::Idle);
    let (commands, rx) = mpsc::unbounded_channel();
    let shared = sup.shared.clone();
    let before = shared.retry_after.relock()[&OTHER];
    let task = tokio::spawn(control(sup.node.clone(), shared.clone(), rx, ME));
    tokio::time::advance(Duration::from_secs(3601)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let after = shared.retry_after.relock()[&OTHER];
    assert!(
        after > before && after > Instant::now(),
        "dialed again once the hour was up"
    );
    drop(commands);
    task.await.expect("the loop ends when the UI is gone");
}

#[tokio::test]
async fn a_stranger_turned_away_for_a_delay_makes_the_owner_hear_why() {
    use overdesk_net::pairing::PairError;
    use overdesk_net::session::SessionError;
    use overdesk_net::transport::Identity;
    let (sup, rx) = backing_off("delay-notice", Phase::Idle);
    let shared = sup.shared.clone();
    let addr = sup.node.local_addr().unwrap();
    shared.set_pairing(Some(Instant::now() + PAIRING_WINDOW));
    // This address has abandoned the code too often: the window is open for others, not for it.
    let dangle = Err::<(), _>(SessionError::Pairing(PairError::Dangling));
    for _ in 0..4 {
        shared.window.record(Ipv4Addr::LOCALHOST.into(), &dangle, false);
    }
    sup.node.set_gate(|_, _| true);
    let (commands, cmd_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(control(sup.node.clone(), shared.clone(), cmd_rx, ME));
    let stranger = Node::bind(&Identity::generate().unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let _link = stranger.connect(addr).await; // held: dropping it would fail the setup instead
    let mut rx = rx;
    let told = tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|s| s.notice.is_some()))
        .await
        .expect("the owner is told")
        .unwrap()
        .notice
        .clone()
        .unwrap();
    assert!(
        told.starts_with("Someone on your network keeps trying to pair with this computer."),
        "{told}"
    );
    drop(commands);
    task.await.unwrap();
}

#[tokio::test]
async fn an_inbound_link_the_caller_does_not_allow_is_dropped_before_it_spends_an_admission() {
    use overdesk_net::transport::Identity;
    let (sup, _rx) = backing_off("inbound-allow", Phase::Idle);
    sup.shared.set_pairing(Some(Instant::now() + PAIRING_WINDOW));
    sup.node.set_gate(|_, _| true);
    let addr = sup.node.local_addr().unwrap();
    let (claims_tx, mut claims) = mpsc::channel(1);
    for allowed in [false, true] {
        let stranger = Node::bind(&Identity::generate().unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let mut from = None;
        let inbound = async {
            let setup = sup.node.accept_with(|_| false).await.unwrap();
            let allow = |link: &Link| {
                from = Some(link.remote_address());
                allowed
            };
            let window = &sup.shared.window;
            admit_inbound(setup, |_| false, window, &claims_tx, allow, |n| panic!("{n}")).await;
        };
        let (_link, ()) = tokio::join!(stranger.connect(addr), inbound);
        assert_eq!(claims.try_recv().is_ok(), allowed);
        assert_eq!(sup.shared.window.admitted(from.unwrap()), allowed);
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_timer_never_closes_a_window_opened_after_it() {
    let (mut sup, rx) = backing_off("window-old-timer", Phase::Idle);
    sup.command(Command::AllowPairing(true));
    // A pairing succeeded and closed the window; the timer is still running. Then it opens again.
    sup.shared.set_pairing(None);
    let later = tokio::time::Instant::now() + PAIRING_WINDOW * 2;
    sup.shared.set_pairing(Some(later));
    tokio::time::advance(PAIRING_WINDOW + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(
        rx.borrow().pairing_open && sup.shared.window.allowed(),
        "the first timer's deadline passed, the second window's has not"
    );
}

#[tokio::test]
async fn ending_a_live_session_tells_the_peer_why() {
    use overdesk_net::transport::Identity;
    for (farewell, heard) in [
        (Farewell::Leave, NetError::PeerLeft),
        (Farewell::Forget, NetError::Forgotten),
    ] {
        let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let a_node = Node::bind(&a_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        a_node.set_gate(|_, _| true);
        let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        b_node.set_gate(|_, _| true);
        let addr = b_node.local_addr().unwrap();
        let (a, b) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        a.trust(|_| true).unwrap();
        b.trust(|_| true).unwrap();
        let ((a_tx, _a_rx), (_b_tx, mut b_rx)) = (a.split().unwrap(), b.split().unwrap());
        let (shared, rx) = shared("farewell");
        *shared.closer.relock() = Some(a_tx.closer());
        shared.begin(connected_to(ME));
        let mut active = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        let mut suppressed = false;
        disconnect(&shared, &mut active, &mut suppressed, farewell);
        assert!(suppressed && active.is_none());
        assert_eq!(rx.borrow().phase, Phase::Idle);
        assert!(shared.closer.relock().is_none(), "the link is not closed twice");
        let err = b_rx.recv_control().await.unwrap_err();
        assert_eq!(
            std::mem::discriminant(&err),
            std::mem::discriminant(&heard),
            "{farewell:?}: {err}"
        );
    }
}

#[tokio::test]
async fn a_computer_whose_goodbye_was_ignored_is_dropped_when_its_announced_address_does_not_answer() {
    use overdesk_net::discovery::{Change, Nearby};
    let (sh, rx) = shared("gone-dial");
    let sh = Arc::new(sh);
    sh.book.pin_blocking([2; 32], None).await.unwrap();
    let found = Change::Found(Nearby {
        id: OTHER,
        name: String::new(),
        os: Os::Linux,
        address: "127.0.0.1:9".parse().unwrap(),
        addresses: Vec::new(),
        seen: 0,
    });
    sh.hear(found);
    failed_dial(&sh, true).await;
    assert_eq!(rx.borrow().nearby.len(), 1, "no goodbye: kept, and tried again later");
    sh.begin(connected_to(OTHER));
    sh.hear(Change::Lost(OTHER));
    failed_dial_stale(&sh, true, true).await;
    assert_eq!(
        rx.borrow().nearby.len(),
        1,
        "a remembered address says nothing of this one"
    );
    failed_dial(&sh, true).await;
    assert!(rx.borrow().nearby.is_empty());
}

#[tokio::test]
async fn disconnecting_saves_a_new_place_without_waiting_for_its_timer() {
    let (mut sup, _rx) = backing_off("flush", Phase::Idle);
    let sh = sup.shared.clone();
    sh.book.pin_blocking([2; 32], None).await.unwrap();
    sh.learn_peer(&[2; 32], OTHER, ("Desk", Os::Linux), vec![]);
    let left = overdesk_core::arrange::Placement {
        mine: 0,
        side: Side::Left,
        theirs: 0,
        offset: 0,
    };
    sh.want(OTHER, left); // `place` without its timer, so only the command can write it
    sup.command(Command::Disconnect);
    let saved = || load_peers(&sh.dir).unwrap()[&OTHER].placement;
    for _ in 0..200 {
        if saved().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(saved(), Some(left));
}

#[test]
fn auto_addresses_rotates_over_any_address_type() {
    let all: Vec<u32> = (1..=ANNOUNCED_AT_ONCE as u32 + 2).collect();
    let (first, rest) = all.split_at(ANNOUNCED_AT_ONCE);
    // Nothing worked: a batch per failure, the list starting again after the last, and the fallback when none is announced.
    assert_eq!(auto_addresses(0, None, &all, 0), (first.to_vec(), true));
    assert_eq!(auto_addresses(1, None, &all, 0), (rest.to_vec(), false));
    assert_eq!(auto_addresses(2, None, &all, 0), (first.to_vec(), true));
    assert_eq!(auto_addresses(5, None, &[], 9), (vec![9], false));
    // One worked: it takes every second turn, and the batches the turns between.
    assert_eq!(auto_addresses(0, Some(7), &all, 0), (vec![7], true));
    assert_eq!(auto_addresses(1, Some(7), &all, 0), (first.to_vec(), true));
    assert_eq!(auto_addresses(3, Some(7), &all, 0), (rest.to_vec(), false));
    assert_eq!(auto_addresses(2, Some(7), &[], 9), (vec![7], false));
}

#[tokio::test]
async fn a_session_lost_at_once_backs_off_and_only_a_stable_one_clears_the_count() {
    let (sh, _rx) = shared("short_session");
    let lived = |secs| Duration::from_secs(secs);
    for (n, secs) in [(1, 5), (2, 10)] {
        sh.session_ended(OTHER, crate::Ended::Lost, lived(1));
        assert_eq!(sh.strikes.relock()[&OTHER], n);
        let left = sh.retry_after.relock()[&OTHER].saturating_duration_since(Instant::now());
        assert!(left <= lived(secs) && left > lived(secs - 2), "{left:?}");
    }
    sh.session_ended(OTHER, crate::Ended::Lost, shared::STABLE_LINK);
    assert!(!sh.strikes.relock().contains_key(&OTHER), "a long session starts over");
    sh.session_ended(OTHER, crate::Ended::Lost, lived(1));
    sh.session_ended(OTHER, crate::Ended::PeerLeft, lived(1));
    assert!(!sh.strikes.relock().contains_key(&OTHER), "a goodbye is not a failure");
}

#[test]
fn the_strike_rule_counts_short_losses_and_forgets_on_a_long_or_polite_end() {
    let mut strikes = std::collections::BTreeMap::new();
    let short = Duration::from_secs(1);
    assert_eq!(strike_after(&mut strikes, OTHER, crate::Ended::Lost, short), Some(1));
    assert_eq!(strike_after(&mut strikes, OTHER, crate::Ended::Lost, short), Some(2));
    assert_eq!(strike_after(&mut strikes, OTHER, crate::Ended::PeerLeft, short), None);
    assert!(strikes.is_empty());
    strike_after(&mut strikes, OTHER, crate::Ended::Lost, short);
    assert_eq!(
        strike_after(&mut strikes, OTHER, crate::Ended::Lost, shared::STABLE_LINK),
        None
    );
    assert!(strikes.is_empty());
    assert_eq!(strike_after(&mut strikes, OTHER, crate::Ended::Display, short), Some(1));
    assert_eq!(
        strike_after(&mut strikes, OTHER, crate::Ended::Display, shared::STABLE_LINK),
        None
    );
    assert!(strikes.is_empty());
}

#[tokio::test(start_paused = true)]
async fn racing_dials_that_all_fail_end_with_the_last_error_and_a_dial_that_panics_is_passed_over() {
    // The first fails after the stagger, so the list runs out while the others still run; the second panics.
    let dials = [(300, 0), (100, 1), (500, 2)].map(|(ms, n)| async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        assert_ne!(n, 1, "a bug in a dial");
        Err(NetError::Io(format!("dial {n}")))
    });
    let end = first_link(dials).await;
    assert!(matches!(&end, Err(NetError::Io(e)) if e == "dial 2"), "{:?}", end.err());
    // A device answers, then a silent address times out: the answer is what the user needs to hear.
    let dials = [(0, true), (500, false)].map(|(ms, answered)| async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        Err(if answered {
            NetError::NotThePairedDevice
        } else {
            NetError::Io("timed out".into())
        })
    });
    let end = first_link(dials).await;
    assert!(matches!(end, Err(NetError::NotThePairedDevice)), "{:?}", end.err());
    assert!(matches!(
        first_link(Vec::<std::future::Ready<_>>::new()).await,
        Err(NetError::Io(_))
    ));
}

#[tokio::test]
async fn a_keyed_dial_that_panics_is_passed_over_and_the_others_still_count() {
    let keys = (0..2).map(|i| ([i; 32], PairKey::from_bytes([i; 32])));
    let end = first_keyed(keys, |peer, _| async move {
        assert_ne!(peer[0], 0, "a bug in a dial");
        Err(NetError::Closed("lost".into()))
    })
    .await;
    assert!(
        matches!(end, Err(NetError::Closed(_))),
        "the dial that ran still decides"
    );
}

#[tokio::test]
async fn picking_a_computer_for_the_idle_desk_shows_it_until_unpicked() {
    let (mut sup, rx) = backing_off("show-desk", Phase::Idle);
    let fps = [[3u8; 32], [4; 32]];
    for (last, fp) in (0..).zip(fps) {
        sup.shared.book.pin_blocking(fp, None).await.unwrap();
        let monitors = vec![overdesk_proto::Rect::whole(100, 100)];
        let known = persist::Known {
            monitors,
            last,
            ..persist::Known::default()
        };
        sup.shared.peers.relock().insert(peer_id(&fp), known);
    }
    let other = || rx.borrow().desk.as_ref().and_then(|d| d.other.as_ref().map(|o| o.id));
    sup.command(Command::ShowDesk(Some(peer_id(&fps[0]))));
    assert_eq!(other(), Some(peer_id(&fps[0])), "the one picked");
    sup.command(Command::ShowDesk(None));
    assert_eq!(other(), Some(peer_id(&fps[1])), "the most recent again");
}

#[tokio::test]
async fn a_controller_loop_that_panics_shows_an_error_and_one_that_ends_leaves_the_screen_alone() {
    let (shared, rx) = shared("supervise");
    let shared = Arc::new(shared);
    supervise_control(shared.clone(), async {}).await;
    assert_eq!(rx.borrow().phase, Phase::Idle);
    supervise_control(shared.clone(), async { panic!("a bug in the loop") }).await;
    assert_eq!(
        rx.borrow().phase,
        Phase::Error("Something went wrong inside Overdesk. Please restart it.".into())
    );
}

#[tokio::test]
async fn pairing_is_announced_on_each_change_only_and_the_watch_ends_with_the_controller() {
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let (told, heard) = std::sync::mpsc::channel();
    let follow = tokio::spawn(follow_pairing(rx, move |open| told.send(open).unwrap()));
    for open in [true, true, false] {
        state.send_modify(|s| s.pairing_open = open);
        tokio::task::yield_now().await;
    }
    state.send_modify(|s| s.name = "renamed".into()); // not about pairing
    drop(state);
    tokio::time::timeout(Duration::from_secs(5), follow)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.try_iter().collect::<Vec<_>>(), [true, false]);
}

#[tokio::test]
async fn a_link_that_finds_the_claim_queue_full_is_told_this_side_is_busy() {
    let link = async || {
        let (a, b) = (
            overdesk_net::transport::Identity::generate().unwrap(),
            overdesk_net::transport::Identity::generate().unwrap(),
        );
        let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
        a_node.set_gate(|_, _| true);
        let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
        b_node.set_gate(|_, _| true);
        let addr = b_node.local_addr().unwrap();
        let (far, near) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
        (far.unwrap(), near.unwrap(), a_node, b_node)
    };
    let (claims, mut queued) = mpsc::channel(1);
    let (_far1, first, _n1, _n2) = link().await;
    let (mut far, second, _n3, _n4) = link().await;
    queue_claim(&claims, first);
    queue_claim(&claims, second);
    far.trust(|_| true).unwrap();
    let refused = far.recv_control().await;
    assert!(
        matches!(refused, Err(NetError::Refused(CloseReason::Busy))),
        "{refused:?}"
    );
    assert!(queued.try_recv().is_ok(), "the first waits to be claimed");
}
