use super::*;
use crate::testing::Silent;
use overdesk_core::engine::Mode;
use overdesk_net::transport::NetError;
use overdesk_proto::Os;
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;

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
fn shared(name: &str) -> (Shared<Silent>, watch::Receiver<AppState>) {
    let dir = std::env::temp_dir().join(format!("overdesk-ctl-unit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).expect("store");
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let mut shared = Shared::new(
        dir.clone(),
        state,
        PinBook::new(dir, Arc::new(store)),
        Ok(Default::default()),
        crate::Me {
            name: "me".into(),
            os: Os::Linux,
            width: 1,
            height: 1,
            features: 0,
        },
        None,
        Silent,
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
fn backing_off(name: &str, phase: Phase) -> (Supervisor<Silent>, watch::Receiver<AppState>) {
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
    let addr = low_node.local_addr().unwrap();
    sup.node = Arc::new(low_node);
    sup.shared.book.pin_blocking(high.fingerprint(), None).await.unwrap();
    let high_node = Node::bind(&high, "127.0.0.1:0".parse().unwrap()).unwrap();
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
    assert!(matches!(rx.borrow().phase, Phase::Connecting { .. }));
}

#[tokio::test]
async fn an_invisible_automatic_dial_yields_unless_aimed_at_the_caller_and_a_stranger_keeps_its_slot() {
    use overdesk_net::transport::Identity;
    let (me, them) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let their_id = peer_id(&them.fingerprint());
    let (mut sup, _rx) = backing_off("auto-yields", Phase::Idle);
    let my_node = Node::bind(&me, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = my_node.local_addr().unwrap();
    sup.node = Arc::new(my_node);
    let their_node = Node::bind(&them, "127.0.0.1:0".parse().unwrap()).unwrap();
    let mut keep = Vec::new();
    let running = |sup: &mut Supervisor<Silent>| {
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
    sup.claim(inbound.unwrap(), PeerId([255; 16]));
    tokio::task::yield_now().await;
    assert!(old.is_finished(), "an invisible dial does not turn a caller away");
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
    sup.command(Command::Connect {
        address: "127.0.0.1:9".parse().unwrap(),
        side: Some(Side::Right),
        expect: None,
    });
    tokio::task::yield_now().await;
    assert!(old.is_finished(), "Connect replaces an invisible automatic dial");
}

#[tokio::test]
async fn a_pinned_peer_redialing_while_shown_connected_replaces_its_dead_link() {
    use overdesk_net::transport::Identity;
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (mut sup, _rx) = backing_off("redial-live", Phase::Idle);
    let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = a_node.local_addr().unwrap();
    sup.node = Arc::new(a_node);
    sup.shared.book.pin_blocking(b.fingerprint(), None).await.unwrap();
    let their_id = peer_id(&b.fingerprint());
    let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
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
    let set = |sup: &Supervisor<Silent>, phase| sup.shared.state.send_modify(|s| s.phase = phase);
    set(
        &sup,
        Phase::Connecting {
            host: "10.0.0.9".into(),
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
    sup.auto_dial(ME);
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
    sup.auto_dial(ME);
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

/// A failed dial to `OTHER`, automatic or manual, with a VPN up or not.
async fn failed_dial(shared: &Arc<Shared<Silent>>, auto: bool) {
    failed_dial_stale(shared, auto, false).await;
}

/// [`failed_dial`], where an automatic one dialed a remembered address, if `stale`.
async fn failed_dial_stale(shared: &Arc<Shared<Silent>>, auto: bool, stale: bool) {
    let auto = auto.then_some(Auto {
        peer: OTHER,
        restore: Phase::Idle,
        stale,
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
async fn a_failed_remembered_address_is_forgotten_and_the_announced_one_tried_at_once() {
    let (sh, _rx) = shared("stale-good");
    let sh = Arc::new(sh);
    let at = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 1);
    sh.good.relock().insert(OTHER, at);
    failed_dial_stale(&sh, true, true).await;
    assert!(sh.good.relock().is_empty() && sh.retry_after.relock().is_empty());
    failed_dial_stale(&sh, true, false).await;
    assert!(
        sh.retry_after.relock().contains_key(&OTHER),
        "the announced address backs off"
    );
}

#[tokio::test]
async fn a_vpn_hint_is_shown_once_for_automatic_dials_until_a_session_connects() {
    let (mut sh, rx) = shared("vpn-auto");
    sh.vpn = || true;
    let sh = Arc::new(sh);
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
