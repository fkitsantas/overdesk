use super::*;
use crate::pairing::PairKey;

/// Accepts the next connection and runs its setup in the background, as a real caller does.
async fn spawn_next_setup(server: &Node) -> tokio::task::JoinHandle<Result<Link, NetError>> {
    tokio::spawn(server.accept().await.unwrap())
}

/// [`spawn_next_setup`] for a peer the node treats as paired.
async fn spawn_next_pinned(server: &Node) -> tokio::task::JoinHandle<Result<Link, NetError>> {
    tokio::spawn(server.accept_with(|_| true).await.unwrap())
}

/// Completes TLS but never opens the control stream.
async fn stalled_peer(addr: SocketAddrV4) -> (Node, quinn::Connection) {
    let (_, n) = node();
    let conn = n.endpoint.connect(addr.into(), SERVER_NAME).unwrap().await.unwrap();
    (n, conn)
}

#[test]
fn admission_caps_total_and_per_source() {
    let adm = Arc::new(Admission::<Ipv4Addr>::default());
    let (a, b) = (Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2));
    let held: Vec<_> = (0..2).map(|_| adm.enter(a, 3, 2).unwrap()).collect();
    assert!(adm.enter(a, 3, 2).is_none(), "per-IP cap");
    let _b = adm.enter(b, 3, 2).unwrap();
    assert!(adm.enter(b, 3, 2).is_none(), "total cap");
    drop(held);
    assert!(adm.enter(a, 3, 2).is_some(), "slots free on drop");
}

/// Whether `slot` was told it was evicted.
async fn fired(slot: &Slot<u8>) -> bool {
    tokio::time::timeout(Duration::from_millis(20), slot.evicted())
        .await
        .is_ok()
}

#[tokio::test]
async fn a_full_pool_evicts_only_what_has_outlived_the_grace() {
    let adm = Arc::new(Admission::<u8>::default());
    let enter = |k, grace| adm.enter_evicting(k, (2, 2), grace, |_| false);
    let (a, b) = (enter(1, Duration::ZERO).unwrap(), enter(2, Duration::ZERO).unwrap());
    // Both are younger than the grace: a flood of arrivals evicts nobody.
    for k in 3..10 {
        assert!(enter(k, Duration::from_secs(60)).is_none(), "young slots are safe");
    }
    assert!(!fired(&a).await && !fired(&b).await);
    // Once the oldest has outlived the grace it, and only it, makes room.
    let c = enter(3, Duration::ZERO).unwrap();
    assert!(fired(&a).await, "the oldest was evicted");
    assert!(!fired(&b).await, "the newer one was not");
    drop(a); // an evicted slot must not be counted twice
    assert!(
        enter(4, Duration::from_secs(60)).is_none(),
        "b and c still fill the pool"
    );
    drop((b, c));
    assert!(enter(5, Duration::from_secs(60)).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_handshake_is_dropped_at_once() {
    let (_, mut server) = node();
    // Long, so that only the eviction can end the setup in the time allowed below.
    (server.handshake_timeout, server.setup_timeout) = (Duration::from_secs(60), Duration::from_secs(60));
    let addr = server.local_addr().unwrap();
    let (release, hang) = std::sync::mpsc::channel();
    let (client, _dial) = stalled_handshake(addr, hang);
    // Declared after the dial so that a failing test drops it first: the dial waits for the stalled verifier.
    let release = release;
    let setup = spawn_next_setup(&server).await;
    // A pool of one: the next arrival pushes the stalled handshake out.
    let other = Ipv4Addr::new(10, 0, 0, 9);
    let newer = server
        .admission
        .enter_evicting(other, (1, 4), Duration::ZERO, |_| false);
    assert!(newer.is_some());
    let link = tokio::time::timeout(Duration::from_secs(10), setup)
        .await
        .expect("the evicted handshake was not dropped")
        .unwrap();
    assert!(matches!(link, Err(NetError::Closed(m)) if m.contains("handshake evicted")));
    drop((release, client));
}

#[tokio::test]
async fn untrusted_links_keep_their_slot_until_trusted() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let held = |s: &Node| s.unpaired.in_flight.relock().counts.values().sum::<usize>();
    let (dialed, link) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (_dialed, mut link) = (dialed.unwrap(), link.unwrap());
    assert_eq!(held(&server), 1, "untrusted link still counts");
    assert!(link.trust(|_| false).is_err());
    assert_eq!(held(&server), 1, "a rejection keeps the slot");
    link.trust(|_| true).unwrap();
    assert_eq!(held(&server), 0, "trusted link is released");
}

#[tokio::test]
async fn dropping_an_untrusted_link_frees_its_slot() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialed, link) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let _dialed = dialed.unwrap();
    drop(link.unwrap());
    assert!(server.unpaired.in_flight.relock().counts.is_empty());
}

#[tokio::test]
async fn strangers_holding_every_unpaired_slot_do_not_block_a_pinned_peer() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (paired_id, paired) = node();
    let pin = paired_id.fingerprint();
    // Fill the unpaired slots; the clients stay connected and unpaired.
    let mut strangers = Vec::new();
    for _ in 0..MAX_UNPAIRED_PER_IP {
        let (_, c) = node();
        let (d, l) = tokio::join!(c.connect(addr), async { server.accept().await.unwrap().await });
        strangers.push((c, d.unwrap(), l.unwrap()));
    }
    // The loopback source is at its per-IP cap: another stranger is refused...
    let (_, c) = node();
    let (_dialed, l) = tokio::join!(c.connect(addr), async { server.accept().await.unwrap().await });
    assert!(matches!(l, Err(NetError::Closed(_))), "stranger over the cap");
    // ...but the pinned peer gets in.
    let (d, l) = tokio::join!(paired.connect(addr), async {
        server.accept_with(move |f| *f == pin).await.unwrap().await
    });
    d.unwrap();
    assert_eq!(l.unwrap().peer_fingerprint(), pin);
}

#[tokio::test]
async fn stalled_peer_does_not_block_accepting_others() {
    let (_, mut server) = node();
    // Long, so the stalled setup cannot end by timing out and let the second peer through.
    server.setup_timeout = Duration::from_secs(60);
    let addr = server.local_addr().unwrap();
    // Spawned like a real caller would: the handshake runs, the stream never comes. A pinned peer, so the
    // short wait of a stranger does not end it.
    let (stalled_setup, (_slow_node, _slow_conn)) = tokio::join!(spawn_next_pinned(&server), stalled_peer(addr));
    let (fast_id, fast) = node();
    let (dialed, link) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(fast.connect(addr), async { server.accept().await.unwrap().await })
    })
    .await
    .expect("second peer was blocked behind the stalled one");
    dialed.unwrap();
    assert_eq!(link.unwrap().peer_fingerprint(), fast_id.fingerprint());
    assert!(!stalled_setup.is_finished());
    stalled_setup.abort();
}

#[tokio::test]
async fn strangers_that_stall_after_tls_do_not_hold_handshake_slots_from_a_pinned_peer() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (paired_id, paired) = node();
    let pin = paired_id.fingerprint();
    // As many strangers as one source may have handshakes in flight: each completes TLS and stalls.
    let mut strangers = Vec::new();
    for _ in 0..MAX_HANDSHAKES_PER_IP {
        let (setup, peer) = tokio::join!(spawn_next_setup(&server), stalled_peer(addr));
        strangers.push((setup, peer));
    }
    // Their handshakes end on our side too: wait for the slots to be released, up to a loaded machine's pace.
    for _ in 0..500 {
        if server.admission.in_flight.relock().counts.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        server.admission.in_flight.relock().counts.is_empty(),
        "no handshake slot is held"
    );
    // A setup that timed out frees its slot too, so a stranger must still be stalling (those over the unpaired cap
    // are refused at once).
    assert!(
        strangers.iter().any(|(setup, _)| !setup.is_finished()),
        "slots freed only by the stall timing out"
    );
    let (d, l) = tokio::time::timeout(Duration::from_millis(900), async {
        tokio::join!(paired.connect(addr), async {
            server.accept_with(move |f| *f == pin).await.unwrap().await
        })
    })
    .await
    .expect("the pinned peer was held up");
    d.unwrap();
    assert_eq!(l.unwrap().peer_fingerprint(), pin);
    // The strangers wait a second for their control stream, not the whole setup time.
    for (setup, _peer) in strangers {
        let ended = tokio::time::timeout(Duration::from_secs(3), setup).await;
        assert!(matches!(ended.unwrap().unwrap(), Err(NetError::Closed(_))));
    }
    assert!(server.unpaired.in_flight.relock().counts.is_empty());
}

#[tokio::test]
async fn a_stranger_never_learns_the_real_fingerprint_while_pairing_is_closed() {
    let (server_id, server) = ungated_node();
    assert!(server.set_gate(|_, _| false));
    let addr = server.local_addr().unwrap();
    let (_, stranger) = node();
    let (dialed, _) = tokio::join!(stranger.connect(addr), async { server.accept().await.unwrap().await });
    let seen = dialed.unwrap().peer_fingerprint();
    assert_ne!(seen, server_id.fingerprint(), "the throwaway certificate, not ours");
}

#[tokio::test]
async fn a_node_with_no_gate_serves_the_throwaway_certificate() {
    let (server_id, server) = ungated_node();
    let addr = server.local_addr().unwrap();
    let (_, stranger) = node();
    let (dialed, _) = tokio::join!(stranger.connect(addr), async { server.accept().await.unwrap().await });
    assert_ne!(dialed.unwrap().peer_fingerprint(), server_id.fingerprint());
}

#[tokio::test]
async fn pairing_still_works_while_the_window_is_open() {
    let (server_id, server) = ungated_node();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = open.clone();
    server.set_gate(move |_, _| gate.load(std::sync::atomic::Ordering::SeqCst));
    let addr = server.local_addr().unwrap();
    let (_, stranger) = node();
    let (closed_dial, _) = tokio::join!(stranger.connect(addr), async { server.accept().await.unwrap().await });
    assert_ne!(closed_dial.unwrap().peer_fingerprint(), server_id.fingerprint());
    open.store(true, std::sync::atomic::Ordering::SeqCst);
    let (dialed, listened) = tokio::join!(stranger.connect(addr), async { server.accept().await.unwrap().await });
    assert_eq!(dialed.unwrap().peer_fingerprint(), server_id.fingerprint());
    listened.unwrap();
}

#[tokio::test]
async fn a_paired_peer_connects_through_a_closed_gate_a_day_either_side() {
    let (server_id, server) = ungated_node();
    let (client_id, client) = node();
    let key = PairKey::from_bytes([5; 32]);
    let pins = crate::store::PinMap::from([(client_id.fingerprint(), Some(key))]);
    let local = server_id.fingerprint();
    // The listener's clock says day 100.
    server.set_gate(move |name, to| crate::transport::knows_v4(100, &local, to, &pins, name));
    let addr = server.local_addr().unwrap();
    let (sfp, cfp, client, server) = (server_id.fingerprint(), client_id.fingerprint(), &client, &server);
    let dial = |day: u32| async move {
        tokio::join!(client.connect_paired_on(addr, sfp, Some(key), day), async {
            server.accept_with(move |f| *f == cfp).await.unwrap().await
        })
    };
    for day in [99, 100, 101] {
        let (dialed, listened) = dial(day).await;
        assert_eq!(dialed.unwrap().peer_fingerprint(), sfp, "day {day}");
        listened.unwrap();
    }
    let (dialed, _) = dial(102).await;
    assert!(
        matches!(dialed, Err(NetError::NotThePairedDevice)),
        "two days off is a stranger, so the dial says the paired device did not answer"
    );
    let (dialed, _) = dial(100).await;
    assert!(dialed.is_ok(), "and the next dial still works");
}

/// A keyed dial of `server` at `addr` (it listens there) with the name made for `named`, on day 100;
/// the dialer's pin of the server is `server_fp`. Returns whether the server showed its real certificate.
async fn keyed_dial_shows_real_certificate(
    server: &Node,
    (client_id, client): (&Identity, &Node),
    (server_fp, key): (Fingerprint, PairKey),
    (addr, named): (SocketAddr, SocketAddr),
) -> bool {
    let tls = &client.gate.1;
    let verifier = Arc::new(Expect::new(tls.provider.clone(), server_fp));
    let config = client_config(&tls.provider, verifier, &tls.gated.real, (false, tls.timers)).unwrap();
    let SocketAddr::V4(named_v4) = named else {
        panic!("tests dial IPv4")
    };
    let named_octets = named_v4.ip().octets();
    let name = dial_name(&key, &server_fp, &named_octets, named.port(), 100);
    let cfp = client_id.fingerprint();
    let (dialed, _) = tokio::join!(
        dial_on(&client.endpoint, Some(config), &name, addr, cfp, false, SETUP_TIMEOUT),
        async { server.accept_with(move |f| *f == cfp).await.unwrap().await }
    );
    dialed.is_ok()
}

#[tokio::test]
async fn a_name_made_for_one_address_is_refused_at_another_the_same_day() {
    let (server_id, server) = ungated_node();
    let client = node();
    let key = PairKey::from_bytes([5; 32]);
    let pins = crate::store::PinMap::from([(client.0.fingerprint(), Some(key))]);
    let local = server_id.fingerprint();
    server.set_gate(move |name, to| crate::transport::knows_v4(100, &local, to, &pins, name));
    let addr = SocketAddr::from(server.local_addr().unwrap());
    let elsewhere = SocketAddr::new(addr.ip(), addr.port().wrapping_add(1));
    let other_ip = SocketAddr::new("127.0.0.2".parse().unwrap(), addr.port());
    let pair = (local, key);
    let dial = |named| keyed_dial_shows_real_certificate(&server, (&client.0, &client.1), pair, (addr, named));
    assert!(dial(addr).await, "the name made for the address dialed");
    assert!(
        !dial(elsewhere).await,
        "a name captured for another port is a stranger's"
    );
    assert!(!dial(other_ip).await, "and for another IP");
    assert!(dial(addr).await, "and the next honest dial still works");
}

#[tokio::test]
// macOS asks to allow incoming connections for a wildcard bind; coverage.sh runs it there with --ignored.
#[cfg_attr(target_os = "macos", ignore = "binds a wildcard socket reachable from the LAN")]
async fn a_wildcard_bound_listener_checks_the_name_against_the_ip_the_packet_was_sent_to() {
    let id = Identity::generate().unwrap();
    let server = Node::bind(&id, "0.0.0.0:0".parse().unwrap()).unwrap();
    let (client_id, client) = node();
    let key = PairKey::from_bytes([5; 32]);
    let pins = crate::store::PinMap::from([(client_id.fingerprint(), Some(key))]);
    let local = id.fingerprint();
    server.set_gate(move |name, to| crate::transport::knows_v4(100, &local, to, &pins, name));
    let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), server.local_addr().unwrap().port());
    let wildcard = SocketAddr::new((*server.local_addr().unwrap().ip()).into(), addr.port());
    let dial = |named| keyed_dial_shows_real_certificate(&server, (&client_id, &client), (local, key), (addr, named));
    assert!(
        dial(addr).await,
        "the destination of the packet, not the wildcard socket address"
    );
    assert!(!dial(wildcard).await, "the unspecified address is nobody's");
}

#[tokio::test]
async fn a_dial_to_a_paired_device_aborts_when_another_certificate_answers() {
    let (_, impostor) = node();
    let (_, client) = node();
    let addr = impostor.local_addr().unwrap();
    let expected = Identity::generate().unwrap().fingerprint();
    let (dialed, listened) = tokio::join!(client.connect_paired(addr, expected, None), async {
        impostor.accept().await.unwrap().await
    });
    assert!(matches!(dialed, Err(NetError::NotThePairedDevice)));
    assert!(
        listened.is_err(),
        "the handshake never completed, so no client certificate arrived"
    );
}

/// A setup timeout short enough for tests.
const SHORT: Duration = Duration::from_millis(100);

#[tokio::test]
async fn stalled_setup_times_out() {
    let (_, mut server) = node();
    server.setup_timeout = SHORT;
    let addr = server.local_addr().unwrap();
    let (setup, (_n, _c)) = tokio::join!(spawn_next_setup(&server), stalled_peer(addr));
    let result = setup.await.unwrap();
    assert!(matches!(result, Err(NetError::Closed(_))));
}

#[test]
fn a_veto_hook_refuses_a_class_of_keys() {
    let adm = Arc::new(Admission::<u8>::default());
    let _a = adm.enter(1, 9, 9).unwrap();
    let _b = adm.enter(2, 9, 9).unwrap();
    let at_most_one_other = |m: &HashMap<u8, usize>| m.keys().filter(|k| **k != 3).count() >= 1;
    assert!(adm.enter_unless(3, 9, 9, at_most_one_other).is_none());
    assert!(adm.enter_unless(3, 9, 9, |_| false).is_some());
}

/// A client that answers the Retry and then hangs in certificate checking until released: the
/// server's handshake starts and never finishes.
#[derive(Debug)]
struct Hang(Mutex<std::sync::mpsc::Receiver<()>>);

impl rustls::client::danger::ServerCertVerifier for Hang {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // Hand this worker's queued tasks to another thread while stalling: a plain block can strand the
        // server's wake-up in this worker's LIFO slot, so its handshake timer never fires and the test hangs.
        let _ = tokio::task::block_in_place(|| self.0.relock().recv());
        Err(rustls::Error::General("released".into()))
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("unused".into()))
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("unused".into()))
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        crate::transport::provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A dial whose handshake stalls until `hang` is released or closed; dropping what is returned ends it.
fn stalled_handshake(addr: SocketAddrV4, hang: std::sync::mpsc::Receiver<()>) -> (Endpoint, quinn::Connecting) {
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(crate::transport::provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Hang(Mutex::new(hang))))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut client = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client.set_default_client_config(quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(tls).unwrap(),
    )));
    let dial = client.connect(addr.into(), SERVER_NAME).unwrap();
    (client, dial)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_handshake_has_its_own_shorter_limit() {
    let (_, mut server) = node();
    // Setup may take long, but the handshake may not: it fails with the handshake's own message.
    server.handshake_timeout = Duration::from_millis(200);
    server.setup_timeout = Duration::from_secs(30);
    let addr = server.local_addr().unwrap();
    let (release, hang) = std::sync::mpsc::channel();
    let (_client, _dial) = stalled_handshake(addr, hang);
    let release = release; // dropped before the dial, which waits for the stalled verifier
    let started = std::time::Instant::now();
    let link = server.accept().await.unwrap().await;
    assert!(matches!(link, Err(NetError::Closed(m)) if m.contains("handshake timed out")));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the setup limit was not the one that fired"
    );
    assert!(
        server.admission.in_flight.relock().counts.is_empty(),
        "the slot is released"
    );
    drop(release);
}

/// A dialer that trusts the server but presents no certificate of its own never gets a link: the
/// listener asks every dialer for one.
#[tokio::test]
async fn a_dialer_without_a_certificate_is_refused_by_the_listener() {
    let (server_id, server) = node();
    let (_, client) = node();
    let addr = server.local_addr().unwrap();
    let tls = &client.gate.1;
    let verifier = Arc::new(Expect::new(tls.provider.clone(), server_id.fingerprint()));
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(crate::transport::provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN.to_vec()];
    let mut raw = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    raw.set_default_client_config(quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(config).unwrap(),
    )));
    let dial = raw.connect(addr.into(), SERVER_NAME).unwrap();
    let (_, listened) = tokio::join!(dial, async { server.accept().await.unwrap().await });
    // The TLS handshake itself fails; the link layer's own check of the peer's certificate is only a backstop.
    assert!(
        matches!(listened, Err(NetError::Closed(_))),
        "no link without a client certificate: {:?}",
        listened.as_ref().err()
    );
}

#[tokio::test]
async fn connect_to_a_silent_listener_times_out() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, mut client) = node();
    client.setup_timeout = SHORT;
    // The server never calls accept, so the handshake never completes.
    let result = client.connect(addr).await;
    assert!(matches!(result, Err(NetError::Closed(_))));
}

#[tokio::test]
async fn a_stranger_who_becomes_paired_leaves_the_unpaired_pool() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let mut held = Vec::new();
    for _ in 0..MAX_UNPAIRED_PER_IP {
        let (_, c) = node();
        let (d, l) = tokio::join!(c.connect(addr), async { server.accept().await.unwrap().await });
        held.push((c, d.unwrap(), l.unwrap()));
    }
    let count = |s: &Node| s.unpaired.in_flight.relock().counts.values().sum::<usize>();
    assert_eq!(count(&server), MAX_UNPAIRED_PER_IP);
    held[0].2.trust(|_| true).unwrap();
    assert_eq!(count(&server), MAX_UNPAIRED_PER_IP - 1, "trust releases the slot");
    // The freed slot admits a new stranger.
    let (_, c) = node();
    let (d, l) = tokio::join!(c.connect(addr), async { server.accept().await.unwrap().await });
    d.unwrap();
    l.expect("freed slot admits a stranger");
}

#[test]
fn handshake_and_unpaired_caps_are_independent() {
    let ip = Ipv4Addr::new(10, 0, 0, 1);
    let (handshakes, unpaired) = (
        Arc::new(Admission::<Ipv4Addr>::default()),
        Arc::new(Admission::<Ipv4Addr>::default()),
    );
    let _h: Vec<_> = (0..MAX_HANDSHAKES_PER_IP)
        .map(|_| handshakes.enter(ip, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP).unwrap())
        .collect();
    assert!(handshakes.enter(ip, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP).is_none());
    let _u: Vec<_> = (0..MAX_UNPAIRED_PER_IP)
        .map(|_| unpaired.enter(ip, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP).unwrap())
        .collect();
    assert!(unpaired.enter(ip, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP).is_none());
    // Each pool full for this source; a fresh unpaired slot is still free elsewhere and vice versa.
    let other = Ipv4Addr::new(10, 0, 0, 2);
    assert!(handshakes.enter(other, MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP).is_some());
    assert!(unpaired.enter(other, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP).is_some());
    drop(_h);
    assert!(
        unpaired.enter(ip, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP).is_none(),
        "handshake release frees no unpaired slot"
    );
}

#[tokio::test]
async fn an_endpoint_on_a_socket_of_ours_dials_a_paired_device_and_checks_its_certificate() {
    let (server_id, server) = node();
    let client_id = Identity::generate().unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (config, client, endpoint_acceptor) = endpoint_configs_gated(&client_id, false, Arc::default()).unwrap();
    let endpoint = endpoint_with(config, client, socket).unwrap();
    let addr = SocketAddr::from(server.local_addr().unwrap());
    let (dialed, listened) = tokio::join!(
        connect_paired_on(
            &endpoint,
            &endpoint_acceptor,
            addr,
            server_id.fingerprint(),
            None,
            false,
            SETUP_TIMEOUT
        ),
        async { server.accept().await.unwrap().await }
    );
    assert_eq!(dialed.unwrap().peer_fingerprint(), server_id.fingerprint());
    assert_eq!(listened.unwrap().peer_fingerprint(), client_id.fingerprint());
    let someone_else = Identity::generate().unwrap().fingerprint();
    let (dialed, listened) = tokio::join!(
        connect_paired_on(
            &endpoint,
            &endpoint_acceptor,
            addr,
            someone_else,
            None,
            false,
            SETUP_TIMEOUT
        ),
        async { server.accept().await.unwrap().await }
    );
    assert!(dialed.is_err(), "a certificate other than the pinned one is refused");
    assert!(listened.is_err(), "and no client certificate was ever sent");
    close_endpoint(&endpoint);
}

#[tokio::test]
async fn a_policy_that_refuses_turns_the_dial_away_and_a_closed_endpoint_ends_accepting() {
    let (_, server) = node();
    let endpoint = server.endpoint.clone();
    let acceptor = endpoint_configs_gated(&Identity::generate().unwrap(), false, Arc::default())
        .unwrap()
        .2;
    let accepting = tokio::spawn(async move { accept_admitted(&endpoint, &acceptor, |_| None::<()>).await.is_none() });
    let (_, client) = node();
    assert!(client.connect(server.local_addr().unwrap()).await.is_err());
    server.close();
    assert!(accepting.await.unwrap(), "no connection was admitted");
}

#[tokio::test]
async fn a_node_on_an_ipv6_socket_reports_no_ipv4_address() {
    let Ok(socket) = UdpSocket::bind("[::1]:0") else {
        return; // a host without IPv6 loopback has nothing to check
    };
    let (id, mut node) = node();
    node.endpoint = endpoint_on(&id, socket, false).unwrap();
    assert!(matches!(node.local_addr(), Err(NetError::Io(_))));
}

#[tokio::test]
async fn a_control_stream_of_an_unknown_format_is_refused_and_the_link_closed() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (setup, (_n, conn)) = tokio::join!(spawn_next_setup(&server), stalled_peer(addr));
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(&[STREAM_PREAMBLE + 1]).await.unwrap();
    let refused = setup.await.unwrap().err().expect("refused");
    assert!(
        matches!(&refused, NetError::Closed(why) if why.contains("unknown stream format")),
        "{refused}"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), conn.closed())
            .await
            .is_ok()
    );
}

/// A UDP relay to `to` that can go silent, as a peer that vanishes (crash, sleep, cable) does.
fn silenceable_relay(to: SocketAddr) -> (SocketAddr, Arc<std::sync::atomic::AtomicBool>) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let addr = socket.local_addr().unwrap();
    let silent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let quiet = silent.clone();
    std::thread::spawn(move || {
        let (mut buf, mut dialer) = ([0u8; 2048], None);
        // Ends once silent: nothing more is relayed either way.
        while !quiet.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((n, from)) = socket.recv_from(&mut buf) else {
                continue;
            };
            if from != to {
                dialer = Some(from);
            }
            if let Some(dest) = if from == to { dialer } else { Some(to) } {
                let _ = socket.send_to(&buf[..n], dest);
            }
        }
    });
    (addr, silent)
}

#[tokio::test]
async fn a_link_between_computers_stays_up_while_idle_and_both_ends_notice_a_vanished_peer() {
    let (_, server) = node();
    let (_, client) = node();
    let (relay, silent) = silenceable_relay(server.local_addr().unwrap().into());
    let SocketAddr::V4(relay) = relay else { unreachable!() };
    let (accepted, dialed) = tokio::join!(spawn_next_setup(&server), client.connect(relay));
    let (mut listened, mut dialed) = (accepted.await.unwrap().unwrap(), dialed.unwrap());
    listened.trust(|_| true).unwrap();
    dialed.trust(|_| true).unwrap();
    // Longer than the idle timeout with nothing to send: only the dialer's pings keep both ends up.
    let idle = IDLE_TIMEOUT + Duration::from_secs(1);
    assert!(
        tokio::time::timeout(idle, listened.recv_control()).await.is_err(),
        "the listener kept the link"
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, dialed.recv_control())
            .await
            .is_err(),
        "the dialer kept the link"
    );
    silent.store(true, std::sync::atomic::Ordering::Relaxed);
    // Each end hears nothing more, so each notices within the idle timeout (plus a margin for a loaded machine).
    let bound = IDLE_TIMEOUT + Duration::from_secs(2);
    let (l, d) = tokio::join!(
        tokio::time::timeout(bound, listened.recv_control()),
        tokio::time::timeout(bound, dialed.recv_control())
    );
    assert!(matches!(l, Ok(Err(NetError::Closed(_)))), "listener: {l:?}");
    assert!(matches!(d, Ok(Err(NetError::Closed(_)))), "dialer: {d:?}");
}

#[tokio::test]
async fn a_dialer_with_long_link_timers_is_not_dropped_between_its_rare_pings() {
    let (server_id, server) = node();
    let (_, client) = node();
    let client = client
        .with_link_timers(Duration::from_secs(20), Duration::from_secs(60))
        .unwrap();
    let addr = server.local_addr().unwrap();
    let (accepted, dialed) = tokio::join!(
        spawn_next_pinned(&server),
        client.connect_paired(addr, server_id.fingerprint(), None)
    );
    let (mut listened, mut dialed) = (accepted.await.unwrap().unwrap(), dialed.unwrap());
    listened.trust(|_| true).unwrap();
    dialed.trust(|_| true).unwrap();
    assert_eq!(
        client.gate.1.timers.0,
        Duration::from_secs(20),
        "paired dials take the timers"
    );
    // A plain dial (as pairing makes) takes them too: no ping within two of a computer's intervals.
    let (_raw_setup, pings) = tokio::join!(spawn_next_pinned(&server), async {
        let conn = client
            .endpoint
            .connect(addr.into(), SERVER_NAME)
            .unwrap()
            .await
            .unwrap();
        // Path MTU probes are PINGs too, sent just after the handshake: count from after them.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = conn.stats().frame_tx.ping;
        tokio::time::sleep(2 * KEEP_ALIVE).await;
        conn.stats().frame_tx.ping - before
    });
    assert_eq!(pings, 0);
    // Past a computer's idle timeout with no packet either way: the link took the dialer's long one.
    let idle = IDLE_TIMEOUT + Duration::from_secs(1);
    assert!(
        tokio::time::timeout(idle, listened.recv_control()).await.is_err(),
        "the listener kept the link"
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, dialed.recv_control())
            .await
            .is_err(),
        "the dialer kept the link"
    );
}

#[test]
fn links_offer_the_hybrid_post_quantum_key_exchange_first_and_only_x25519_after_it() {
    let groups: Vec<_> = super::super::provider().kx_groups.iter().map(|g| g.name()).collect();
    assert_eq!(groups, [rustls::NamedGroup::X25519MLKEM768, rustls::NamedGroup::X25519]);
}

#[test]
fn uncounting_a_key_that_holds_no_slot_changes_no_count() {
    let mut counts = HashMap::from([(1u8, 2usize)]);
    Admission::<u8>::uncount(&mut counts, &9);
    assert_eq!(counts, HashMap::from([(1, 2)]));
    Admission::<u8>::uncount(&mut counts, &1);
    Admission::<u8>::uncount(&mut counts, &1);
    assert!(counts.is_empty(), "a count that reaches zero is removed");
}

#[tokio::test]
async fn a_paired_dial_that_nobody_answers_fails_without_blaming_another_device() {
    let (server_id, client) = node();
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = silent.local_addr().unwrap();
    let dialed = connect_paired_on(
        &client.endpoint,
        &client.gate.1,
        to,
        server_id.fingerprint(),
        None,
        false,
        SHORT,
    )
    .await;
    assert!(matches!(dialed, Err(NetError::Closed(_))), "{:?}", dialed.err());
}

/// A raw client whose hello offers only `alpn` and fits one Initial packet (X25519 alone, no hybrid share),
/// so the listener reads all of it before it accepts the connection.
fn raw_client(server_fp: Fingerprint, alpn: &[u8]) -> Endpoint {
    let mut provider = crate::transport::provider();
    provider.kx_groups.retain(|g| g.name() == rustls::NamedGroup::X25519);
    let provider = Arc::new(provider);
    let verifier = Arc::new(Expect::new(provider.clone(), server_fp));
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![alpn.to_vec()];
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(Duration::from_secs(2).try_into().unwrap()));
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
    config.transport_config(Arc::new(transport));
    let mut raw = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    raw.set_default_client_config(config);
    raw
}

#[tokio::test]
async fn a_hello_the_listener_cannot_accept_is_dropped_and_the_next_dialer_is_still_taken() {
    let (server_id, server) = node();
    let addr = server.local_addr().unwrap();
    let accepted = tokio::spawn(async move { server.accept().await.unwrap().await.map(|l| l.peer_fingerprint()) });
    let raw = raw_client(server_id.fingerprint(), b"not-overdesk");
    let refused = raw.connect(addr.into(), SERVER_NAME).unwrap().await;
    assert!(refused.is_err(), "another protocol gets no connection");
    let (client_id, client) = node();
    let (dialed, accepted) = tokio::join!(client.connect(addr), accepted);
    assert!(dialed.is_ok());
    assert_eq!(
        accepted.unwrap().unwrap(),
        client_id.fingerprint(),
        "the same accept went on to the next dialer"
    );
}

#[tokio::test]
async fn a_listener_that_cannot_make_its_server_configuration_refuses_the_dialer() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, _, mut broken) = endpoint_configs_gated(&Identity::generate().unwrap(), false, Arc::default()).unwrap();
    // QUIC needs TLS_AES_128_GCM_SHA256 for its Initial packets: without it no server configuration is made.
    let mut provider = crate::transport::provider();
    provider
        .cipher_suites
        .retain(|s| s.suite() != rustls::CipherSuite::TLS13_AES_128_GCM_SHA256);
    broken.tls = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::server::ResolvesServerCertUsingSni::new()));
    let endpoint = server.endpoint.clone();
    let accepting = tokio::spawn(async move { accept_admitted(&endpoint, &broken, |_| Some(())).await.is_none() });
    let (_, mut client) = node();
    client.setup_timeout = SHORT;
    assert!(client.connect(addr).await.is_err());
    server.close();
    assert!(accepting.await.unwrap(), "nothing was accepted");
}

#[tokio::test]
async fn a_dialer_from_an_ipv6_address_is_refused() {
    let (Ok(socket), Ok(dialer_socket)) = (UdpSocket::bind("[::1]:0"), UdpSocket::bind("[::1]:0")) else {
        return; // a host without IPv6 loopback has nothing to check
    };
    let (id, mut server) = node();
    server.endpoint = endpoint_on(&id, socket, false).unwrap();
    let addr = server.endpoint.local_addr().unwrap();
    let accepting = tokio::spawn(async move { server.accept().await.is_some() });
    let dialer = endpoint_on(&Identity::generate().unwrap(), dialer_socket, false).unwrap();
    let dialed = dialer.connect(addr, SERVER_NAME).unwrap().await;
    assert!(dialed.is_err(), "the per-source caps count IPv4 sources only");
    assert!(!accepting.is_finished(), "and nothing was accepted");
    accepting.abort();
}

#[tokio::test]
async fn a_source_holding_every_handshake_slot_of_its_own_is_refused_until_one_frees() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let held: Vec<_> = (0..MAX_HANDSHAKES_PER_IP)
        .map(|_| {
            server
                .admission
                .enter(*addr.ip(), MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP)
                .unwrap()
        })
        .collect();
    let accepted = tokio::spawn(async move { server.accept().await.unwrap().await.map(|l| l.peer_fingerprint()) });
    let (client_id, mut client) = node();
    client.setup_timeout = SHORT;
    assert!(
        client.connect(addr).await.is_err(),
        "a fifth handshake from one address"
    );
    drop(held);
    client.setup_timeout = SETUP_TIMEOUT;
    let (dialed, accepted) = tokio::join!(client.connect(addr), accepted);
    assert!(dialed.is_ok());
    assert_eq!(accepted.unwrap().unwrap(), client_id.fingerprint());
}

#[tokio::test]
async fn a_peer_that_leaves_before_the_control_stream_may_carry_a_byte_gives_no_link() {
    let (_, server) = node();
    let addr = SocketAddr::from(server.local_addr().unwrap());
    // No room on any stream the dialer opens: its first byte waits until the listener leaves.
    let mut config = (*server.gate.1.config(addr).unwrap()).clone();
    let mut transport = quinn::TransportConfig::default();
    transport.stream_receive_window(0u32.into());
    config.transport_config(Arc::new(transport));
    let listen = async {
        let incoming = server.endpoint.accept().await.unwrap();
        let conn = incoming.accept_with(Arc::new(config)).unwrap().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        CloseReason::Leave.close(&conn);
        conn
    };
    let (client_id, client) = node();
    let dial = async {
        let conn = client.endpoint.connect(addr, SERVER_NAME).unwrap().await.unwrap();
        Link::from_connection(conn, client_id.fingerprint(), Role::Dialer, false).await
    };
    let (made, _conn) = tokio::join!(dial, listen);
    assert!(matches!(made, Err(NetError::PeerLeft)), "{:?}", made.err());
}

#[tokio::test]
async fn connections_beyond_the_incoming_cap_are_refused_while_nobody_accepts() {
    let identity = Identity::generate().unwrap();
    let gate = Arc::<Gate>::default();
    gate.set(|_, _| true);
    let (server, client, _) = endpoint_configs_gated(&identity, false, gate).unwrap();
    let listener = endpoint_with(server, client, UdpSocket::bind("127.0.0.1:0").unwrap()).unwrap();
    let addr = listener.local_addr().unwrap();
    let (_, dialer) = node();
    // Past the cap, quinn drops a first packet without a reply, so the extra dials are only ever
    // missing from the queue. Dial more than the cap, then take everything that was queued.
    let _dials: Vec<_> = (0..MAX_INCOMING + 6)
        .map(|_| dialer.endpoint.connect(addr, SERVER_NAME).unwrap())
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await; // before the first retransmit
    let mut queued = Vec::new();
    while let Ok(Some(incoming)) = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await {
        queued.push(incoming);
    }
    assert_eq!(
        queued.len(),
        MAX_INCOMING,
        "no more than MAX_INCOMING wait for an accept"
    );
}

/// Packets after a first one wait in a bounded buffer: both caps are well under
/// quinn's defaults of 10 MiB per connection and 100 MiB in all.
#[test]
fn the_listener_buffers_little_for_connections_it_has_not_accepted() {
    let (server, _, _) = endpoint_configs_gated(&Identity::generate().unwrap(), false, Arc::default()).unwrap();
    // quinn has no getters for these; its Debug output is what shows they were set.
    let built = format!("{server:?}");
    assert!(built.contains("incoming_buffer_size: 65536,"), "{built}");
    assert!(built.contains("incoming_buffer_size_total: 1048576,"), "{built}");
}

#[test]
fn the_listener_hands_out_no_resumption_tickets() {
    // A resumed handshake sends no certificate, so it would pass by the gate's choice of one.
    let (_, _, acceptor) = endpoint_configs_gated(&Identity::generate().unwrap(), false, Arc::default()).unwrap();
    assert_eq!(acceptor.tls.send_tls13_tickets, 0);
}
