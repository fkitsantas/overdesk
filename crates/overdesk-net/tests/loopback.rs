// SPDX-License-Identifier: AGPL-3.0-only
//! Two real QUIC peers over 127.0.0.1.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use overdesk_net::pairing::peer_id;
use overdesk_net::session::{
    Me, SessionError, hello, hello_with_timeout, monitors, monitors_with_timeout, pair, pair_with_limits,
};
use overdesk_net::transport::{CloseReason, Identity, Link, NetError, Node, Role};
use overdesk_proto::{Control, FrameError, MAX_FRAME_LEN, Motion, Os, PROTOCOL_VERSION, Pairing, Rect};

/// Every test is bounded: a hang is a failure, not a stuck CI job.
async fn within<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .expect("timed out")
}

/// Two connected links over loopback, with the identities behind them.
struct Pair {
    /// The side that dialed.
    dialer: Link,
    /// The side that accepted.
    listener: Link,
    /// The dialer's identity, for checking fingerprints.
    dialer_id: Identity,
    /// The listener's identity, for checking fingerprints.
    listener_id: Identity,
    /// Keeps both endpoints alive; dropping a node would close its links.
    _nodes: (Node, Node),
}

/// Binds two nodes on ephemeral ports and connects them. Neither link is trusted yet.
async fn connected() -> Pair {
    connected_with([false, false]).await
}

/// Like [`connected`], with the transfer option set per side: `[dialer, listener]`.
async fn connected_with(transfers: [bool; 2]) -> Pair {
    let (dialer_id, listener_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a = Node::bind_with_transfers(&dialer_id, "127.0.0.1:0".parse().unwrap(), transfers[0]).unwrap();
    a.set_gate(|_, _| true);
    let b = Node::bind_with_transfers(&listener_id, "127.0.0.1:0".parse().unwrap(), transfers[1]).unwrap();
    b.set_gate(|_, _| true);
    let addr = b.local_addr().unwrap();
    let (dialer, listener) = tokio::join!(a.connect(addr), async { b.accept().await.unwrap().await });
    Pair {
        dialer: dialer.unwrap(),
        listener: listener.unwrap(),
        dialer_id,
        listener_id,
        _nodes: (a, b),
    }
}

/// Both sides already paired: each trusts exactly the other's fingerprint.
async fn trusted() -> Pair {
    trusted_with([false, false]).await
}

/// Like [`trusted`], with the transfer option set per side: `[dialer, listener]`.
async fn trusted_with(transfers: [bool; 2]) -> Pair {
    let mut p = connected_with(transfers).await;
    let (dfp, lfp) = (p.dialer_id.fingerprint(), p.listener_id.fingerprint());
    p.dialer.trust(|fp| *fp == lfp).unwrap();
    p.listener.trust(|fp| *fp == dfp).unwrap();
    p
}

/// A `Me` with the given name and fixed placeholder OS and screen size.
fn me(name: &str) -> Me {
    Me::new(name, Os::MacOs, 1920, 1080)
}

#[tokio::test]
async fn both_sides_see_the_other_certificate_and_their_role() {
    within(async {
        let p = connected().await;
        assert_eq!(p.dialer.peer_fingerprint(), p.listener_id.fingerprint());
        assert_eq!(p.listener.peer_fingerprint(), p.dialer_id.fingerprint());
        assert_eq!((p.dialer.role(), p.listener.role()), (Role::Dialer, Role::Listener));
    })
    .await;
}

#[tokio::test]
async fn untrusted_link_refuses_control_and_the_motion_halves() {
    within(async {
        let mut p = connected().await;
        let key = Control::Key { code: 4, pressed: true };
        assert!(matches!(p.dialer.send_control(&key).await, Err(NetError::Untrusted)));
        assert!(matches!(p.listener.recv_control().await, Err(NetError::Untrusted)));
        // Motion and transfers exist only on the halves of a split, which an untrusted link refuses.
        assert!(matches!(p.dialer.split(), Err(NetError::Untrusted)));
    })
    .await;
}

#[tokio::test]
async fn trust_refuses_an_unpinned_fingerprint() {
    within(async {
        let mut p = connected().await;
        assert!(matches!(p.dialer.trust(|_| false), Err(NetError::Untrusted)));
        let key = Control::Key { code: 4, pressed: true };
        assert!(matches!(p.dialer.send_control(&key).await, Err(NetError::Untrusted)));
    })
    .await;
}

#[tokio::test]
async fn control_frames_flow_both_ways_in_order() {
    within(async {
        let mut p = trusted().await;
        for code in [4, 5, 6] {
            p.dialer
                .send_control(&Control::Key { code, pressed: true })
                .await
                .unwrap();
        }
        for code in [4, 5, 6] {
            assert_eq!(
                p.listener.recv_control().await.unwrap(),
                Control::Key { code, pressed: true }
            );
        }
        p.listener
            .send_control(&Control::Key {
                code: 7,
                pressed: false,
            })
            .await
            .unwrap();
        assert_eq!(
            p.dialer.recv_control().await.unwrap(),
            Control::Key {
                code: 7,
                pressed: false
            }
        );
    })
    .await;
}

#[tokio::test]
async fn oversized_frame_is_refused_before_sending() {
    within(async {
        let mut p = trusted().await;
        let big = Control::Clipboard {
            text: "x".repeat(MAX_FRAME_LEN + 1),
        };
        assert!(matches!(p.dialer.send_control(&big).await, Err(NetError::Frame(_))));
    })
    .await;
}

#[tokio::test]
async fn motion_datagrams_arrive() {
    within(async {
        let p = trusted().await;
        let (dtx, _drx) = p.dialer.split().unwrap();
        let (_ltx, lrx) = p.listener.split().unwrap();
        let lmotion = lrx.motion();
        let m = Motion { seq: 42, x: 100, y: -5 };
        // Datagrams may drop; loopback practically never does, but retry to stay deterministic.
        let got = loop {
            dtx.motion_sender().send(&m).unwrap();
            if let Ok(Ok(got)) = tokio::time::timeout(Duration::from_millis(200), lmotion.recv()).await {
                break got;
            }
        };
        assert_eq!(got, m);
    })
    .await;
}

#[tokio::test]
async fn a_motion_sender_works_without_the_writer_half() {
    within(async {
        let p = trusted().await;
        let (tx, _rx) = p.dialer.split().unwrap();
        let (_ltx, lrx) = p.listener.split().unwrap();
        let sender = tx.motion_sender();
        drop(tx); // the handle is independent of the half it came from
        let lmotion = lrx.motion();
        let m = Motion { seq: 7, x: 1, y: 2 };
        let got = loop {
            sender.send(&m).unwrap();
            if let Ok(Ok(got)) = tokio::time::timeout(Duration::from_millis(200), lmotion.recv()).await {
                break got;
            }
        };
        assert_eq!(got, m);
    })
    .await;
}

#[tokio::test]
async fn peer_going_away_is_noticed() {
    within(async {
        let mut p = trusted().await;
        p.dialer.close(CloseReason::Busy);
        let e = p.listener.recv_control().await.unwrap_err();
        assert!(matches!(e, NetError::Refused(CloseReason::Busy)), "{e}");
    })
    .await;
}

#[tokio::test]
async fn a_deliberate_leave_is_told_apart_from_a_lost_link() {
    within(async {
        let p = trusted().await;
        let (tx, _rx) = p.dialer.split().unwrap();
        tx.closer().leave();
        let (_tx, mut rx) = p.listener.split().unwrap();
        assert!(matches!(rx.recv_control().await, Err(NetError::PeerLeft)));
    })
    .await;
}

#[tokio::test]
async fn forgetting_is_told_apart_from_leaving() {
    within(async {
        let p = trusted().await;
        let (tx, _rx) = p.dialer.split().unwrap();
        tx.closer().forget();
        let (_tx, mut rx) = p.listener.split().unwrap();
        assert!(matches!(rx.recv_control().await, Err(NetError::Forgotten)));
    })
    .await;
}

/// A QUIC Initial from a source nobody has validated gets a Retry, not a handshake: spoofed
/// floods then cost the listener one small stateless packet each.
#[tokio::test]
async fn a_fresh_initial_is_answered_with_a_retry() {
    within(async {
        let (dialer_id, listener_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let a = Node::bind(&dialer_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        let b = Node::bind(&listener_id, "127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = std::net::SocketAddr::from(b.local_addr().unwrap());
        // A raw socket stands in for the peer: the dialer's first datagram is a real Initial, which
        // is sent on to the listener from this socket, so the listener's reply comes back here.
        let raw = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let std::net::SocketAddr::V4(raw_addr) = raw.local_addr().unwrap() else {
            unreachable!("bound to IPv4")
        };
        let probe = async {
            let mut buf = [0u8; 2048];
            let (n, _) = raw.recv_from(&mut buf).await.unwrap();
            raw.send_to(&buf[..n], listener).await.unwrap();
            loop {
                // The dialer retransmits its Initial here too: only the listener's datagram counts.
                let (n, from) = raw.recv_from(&mut buf).await.unwrap();
                if from == listener {
                    return buf[..n].to_vec();
                }
            }
        };
        let reply = tokio::select! {
            r = probe => r,
            _ = a.connect(raw_addr) => panic!("the raw socket never answers"),
            _ = b.accept() => panic!("the listener took a connection from an unvalidated source"),
        };
        // A long header (0x80), the fixed bit (0x40) and packet type 0b11 (0x30) is a Retry; QUIC version 1.
        assert_eq!(reply[0] & 0xF0, 0xF0, "not a Retry packet: {reply:02x?}");
        assert_eq!(reply[1..5], 1u32.to_be_bytes());
    })
    .await;
}

#[tokio::test]
async fn pairing_shows_the_same_code_and_pins_on_both_confirms() {
    within(async {
        let mut p = connected().await;
        let (dfp, lfp) = (p.dialer_id.fingerprint(), p.listener_id.fingerprint());
        let (codes_tx, mut codes_rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx1, tx2) = (codes_tx.clone(), codes_tx);
        let (d, l) = tokio::join!(
            pair(&mut p.dialer, async move |c| {
                tx1.send(c).unwrap();
                true
            }),
            pair(&mut p.listener, async move |c| {
                tx2.send(c).unwrap();
                true
            }),
        );
        let (d, l) = (d.unwrap(), l.unwrap());
        assert_eq!((d.fingerprint, l.fingerprint), (lfp, dfp));
        assert_eq!(d.key, l.key, "both sides derived the same key");
        assert_eq!(codes_rx.recv().await.unwrap(), codes_rx.recv().await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn pairing_fails_if_either_user_declines() {
    within(async {
        let mut p = connected().await;
        let (d, l) = tokio::join!(
            pair(&mut p.dialer, async |_| true),
            pair(&mut p.listener, async |_| false)
        );
        assert!(matches!(d, Err(SessionError::Declined)));
        assert!(matches!(l, Err(SessionError::Declined)));
    })
    .await;
}

#[tokio::test]
async fn untrusted_peer_cannot_send_input() {
    within(async {
        // Even a dialer that (wrongly) trusts, sending real Control, cannot get past
        // a listener that is pairing: those bytes never decode as Pairing.
        let mut p = connected().await;
        p.dialer.trust(|_| true).unwrap();
        p.dialer
            .send_control(&Control::Key { code: 4, pressed: true })
            .await
            .unwrap();
        assert!(matches!(
            pair(&mut p.listener, async |_| true).await,
            Err(SessionError::Net(NetError::Frame(_)))
        ));
    })
    .await;
}

#[tokio::test]
async fn pre_pairing_frames_are_tiny() {
    within(async {
        let mut p = connected().await;
        p.dialer.trust(|_| true).unwrap();
        p.dialer
            .send_control(&Control::Clipboard { text: "x".repeat(1000) })
            .await
            .unwrap();
        let r = pair(&mut p.listener, async |_| true).await;
        assert!(
            matches!(r, Err(SessionError::Net(NetError::Frame(FrameError::TooLarge(_))))),
            "{r:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn hello_exchanges_and_checks_identity() {
    within(async {
        let mut p = trusted().await;
        let (mac, mut pc) = (me("mac"), me("pc"));
        pc.features = overdesk_proto::FEATURE_KEY_TEXT | 1 << 40; // an unknown bit is carried, not rejected
        let (d, l) = tokio::join!(hello(&mut p.dialer, &mac), hello(&mut p.listener, &pc));
        let overdesk_net::session::PeerHello { name, id, features, .. } = d.unwrap();
        assert_eq!(features, overdesk_proto::FEATURE_KEY_TEXT | 1 << 40);
        assert_eq!((name.as_str(), id), ("pc", peer_id(&p.listener_id.fingerprint())));
        assert_eq!(l.unwrap().name, "mac");
    })
    .await;
}

#[tokio::test]
async fn hello_requires_trust() {
    within(async {
        let mut p = connected().await;
        assert!(matches!(
            hello(&mut p.dialer, &me("mac")).await,
            Err(SessionError::Net(NetError::Untrusted))
        ));
    })
    .await;
}

#[tokio::test]
async fn hello_with_wrong_version_or_forged_id_is_rejected() {
    within(async {
        let mut p = trusted().await;
        let forged = Control::Hello {
            version: PROTOCOL_VERSION,
            peer: overdesk_proto::PeerId([0xAA; 16]),
            name: "evil".into(),
            os: Os::Windows,
            width: 1,
            height: 1,
            features: 0,
        };
        p.dialer.send_control(&forged).await.unwrap();
        assert!(matches!(
            hello(&mut p.listener, &me("pc")).await,
            Err(SessionError::IdentityMismatch)
        ));

        let mut p = trusted().await;
        let future = Control::Hello {
            version: PROTOCOL_VERSION + 1,
            peer: peer_id(&p.dialer_id.fingerprint()),
            name: "future".into(),
            os: Os::Windows,
            width: 1,
            height: 1,
            features: 0,
        };
        p.dialer.send_control(&future).await.unwrap();
        let r = hello(&mut p.listener, &me("pc")).await;
        assert!(
            matches!(&r, Err(SessionError::VersionMismatch { ours: PROTOCOL_VERSION, theirs, name }) if *theirs == PROTOCOL_VERSION + 1 && name == "future"),
            "the error names the device: {r:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_first_frame_that_is_not_a_hello_is_refused() {
    within(async {
        let mut p = trusted().await;
        p.dialer
            .send_control(&Control::Key { code: 4, pressed: true })
            .await
            .unwrap();
        assert!(matches!(
            hello(&mut p.listener, &me("pc")).await,
            Err(SessionError::NoHello)
        ));
    })
    .await;
}

#[tokio::test]
async fn pairing_message_type_is_distinct_on_the_wire() {
    // Guards the gate above: a Pairing frame is not a Control frame.
    within(async {
        let mut p = trusted().await;
        p.dialer.send_pairing(&Pairing::Confirm).await.unwrap();
        assert!(matches!(p.listener.recv_control().await, Err(NetError::Frame(_))));
    })
    .await;
}

#[tokio::test]
async fn silent_peer_cannot_hold_pairing_open() {
    within(async {
        let mut p = connected().await;
        let r = pair_with_limits(
            &mut p.listener,
            async |_| true,
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
        .await;
        assert!(matches!(r, Err(SessionError::TimedOut)), "{r:?}");
    })
    .await;
}

#[tokio::test]
async fn stalled_exchange_times_out_long_before_the_total_limit() {
    within(async {
        let mut p = connected().await;
        let started = std::time::Instant::now();
        let r = pair_with_limits(
            &mut p.listener,
            async |_| true,
            Duration::from_millis(200),
            Duration::from_secs(30),
        )
        .await;
        assert!(matches!(r, Err(SessionError::TimedOut)), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    })
    .await;
}

#[tokio::test]
async fn split_halves_send_and_receive_concurrently() {
    within(async {
        let p = trusted().await;
        let (dtx, mut drx) = p.dialer.split().unwrap();
        let (ltx, mut lrx) = p.listener.split().unwrap();
        let (mut dtx, mut ltx) = (dtx, ltx);
        // Both readers park first, then both writers send: no lock-step needed.
        let readers = tokio::spawn(async move {
            let a = lrx.recv_control().await.unwrap();
            let b = drx.recv_control().await.unwrap();
            (a, b)
        });
        dtx.send_control(&Control::Key { code: 4, pressed: true })
            .await
            .unwrap();
        ltx.send_control(&Control::Key { code: 5, pressed: true })
            .await
            .unwrap();
        let (a, b) = readers.await.unwrap();
        assert_eq!(a, Control::Key { code: 4, pressed: true });
        assert_eq!(b, Control::Key { code: 5, pressed: true });
        dtx.motion_sender().send(&Motion { seq: 1, x: 2, y: 3 }).unwrap();
    })
    .await;
}

#[tokio::test]
async fn only_trusted_links_split() {
    // Transfers and motion exist only on the halves, so refusing the split gates them too.
    within(async {
        let p = connected_with([true, true]).await;
        assert!(matches!(p.dialer.split(), Err(NetError::Untrusted)));
        assert!(matches!(p.listener.split(), Err(NetError::Untrusted)));
    })
    .await;
}

#[tokio::test]
async fn a_32_mib_transfer_does_not_starve_control() {
    const TOTAL: usize = 32 * 1024 * 1024;
    let p = trusted_with([true, true]).await;
    let (mut dtx, _drx) = p.dialer.split().unwrap();
    let (_ltx, mut lrx) = p.listener.split().unwrap();
    let incoming = lrx.transfers();
    let id = [7u8; 16];
    let writer = dtx.transfer_opener().open_transfer(id).await.unwrap();
    let sender = tokio::spawn(async move {
        let mut w = writer;
        let chunk = vec![0xA5u8; 64 * 1024];
        for _ in 0..TOTAL / chunk.len() {
            w.write_all(&chunk).await.unwrap();
        }
        w.shutdown().await.unwrap();
    });
    let total = Arc::new(AtomicUsize::new(0));
    let receiver = tokio::spawn({
        let total = total.clone();
        async move {
            let (got, mut r) = incoming.accept().await.unwrap();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = r.read(&mut buf).await.unwrap();
                if n == 0 {
                    return got;
                }
                assert!(buf[..n].iter().all(|b| *b == 0xA5));
                total.fetch_add(n, Ordering::SeqCst);
            }
        }
    });
    // Control keeps flowing while the bytes move. Bounded at 60 s, so a stall fails instead of hanging.
    let started = Instant::now();
    let (mut slowest, mut during) = (Duration::ZERO, 0u32);
    while !sender.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(60), "transfer did not finish");
        let (t, before) = (Instant::now(), total.load(Ordering::SeqCst));
        dtx.send_control(&Control::Key { code: 4, pressed: true })
            .await
            .unwrap();
        assert_eq!(
            lrx.recv_control().await.unwrap(),
            Control::Key { code: 4, pressed: true }
        );
        slowest = slowest.max(t.elapsed());
        // Only a hop that began and ended with bytes still to come was made while the transfer ran.
        during += u32::from(before > 0 && total.load(Ordering::SeqCst) < TOTAL);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        during >= 1 && slowest < Duration::from_secs(5),
        "{during} hops during the transfer, slowest {slowest:?}"
    );
    let (sent, received) = tokio::time::timeout(Duration::from_secs(60), async { (sender.await, receiver.await) })
        .await
        .expect("transfer timed out");
    sent.unwrap();
    assert_eq!(received.unwrap(), id);
    assert_eq!(total.load(Ordering::SeqCst), TOTAL);
    println!("32 MiB in {:?}, slowest control hop {slowest:?}", started.elapsed());
}

#[tokio::test]
async fn a_free_node_refuses_transfer_streams() {
    let p = trusted_with([true, false]).await;
    let (dtx, _drx) = p.dialer.split().unwrap();
    // The dialer allows transfers, the listener is a default (Free) node: it grants no stream credit.
    // Refusal is silence, so the wait is long enough for a slow host to have opened a stream if it were going to.
    let opened = tokio::time::timeout(Duration::from_secs(3), dtx.transfer_opener().open_transfer([1; 16])).await;
    assert!(opened.is_err(), "a Free node accepted a transfer stream");
}

#[tokio::test]
async fn silent_peer_cannot_hold_hello_open() {
    within(async {
        let mut p = trusted().await;
        let r = hello_with_timeout(&mut p.listener, &me("pc"), Duration::from_millis(300)).await;
        assert!(matches!(r, Err(SessionError::TimedOut)), "{r:?}");
        // The timeout closed the link, so the other side notices.
        while p.dialer.recv_control().await.is_ok() {} // its own Hello may still arrive first
    })
    .await;
}

#[tokio::test]
async fn hello_name_is_sanitised_and_screen_size_checked() {
    within(async {
        let mut p = trusted().await;
        let sneaky = Control::Hello {
            version: PROTOCOL_VERSION,
            peer: peer_id(&p.dialer_id.fingerprint()),
            name: format!("Work\u{202E}\u{200B}\n PC{}", "x".repeat(200)),
            os: Os::Windows,
            width: 1,
            height: 65_535,
            features: 0,
        };
        p.dialer.send_control(&sneaky).await.unwrap();
        let name = hello(&mut p.listener, &me("pc")).await.unwrap().name;
        assert!(name.starts_with("Work PCxxx") && name.chars().count() == 64, "{name:?}");

        for (width, height) in [(0, 10), (10, 0), (65_536, 10), (10, u32::MAX)] {
            let mut p = trusted().await;
            let bad = Control::Hello {
                version: PROTOCOL_VERSION,
                peer: peer_id(&p.dialer_id.fingerprint()),
                name: "bad".into(),
                os: Os::Windows,
                width,
                height,
                features: 0,
            };
            p.dialer.send_control(&bad).await.unwrap();
            let r = hello(&mut p.listener, &me("pc")).await;
            assert!(
                matches!(r, Err(SessionError::BadScreen { .. })),
                "{width}x{height}: {r:?}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_sender_dropped_mid_transfer_looks_aborted_not_complete() {
    within(async {
        let p = trusted_with([true, true]).await;
        let (dtx, _drx) = p.dialer.split().unwrap();
        let (_ltx, lrx) = p.listener.split().unwrap();
        let incoming = lrx.transfers();
        let mut w = dtx.transfer_opener().open_transfer([9; 16]).await.unwrap();
        w.write_all(b"partial").await.unwrap();
        w.flush().await.unwrap();
        let (id, mut r) = incoming.accept().await.unwrap();
        assert_eq!(id, [9; 16]);
        drop(w); // aborted: never shut down
        let mut all = Vec::new();
        assert!(
            r.read_to_end(&mut all).await.is_err(),
            "an aborted transfer read as complete"
        );
    })
    .await;
}

#[tokio::test]
async fn a_shut_down_transfer_reads_as_complete() {
    within(async {
        let p = trusted_with([true, true]).await;
        let (dtx, _drx) = p.dialer.split().unwrap();
        let (_ltx, lrx) = p.listener.split().unwrap();
        let incoming = lrx.transfers();
        let mut w = dtx.transfer_opener().open_transfer([9; 16]).await.unwrap();
        w.write_all(b"whole").await.unwrap();
        w.shutdown().await.unwrap();
        drop(w);
        let (_, mut r) = incoming.accept().await.unwrap();
        let mut all = Vec::new();
        r.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, b"whole");
    })
    .await;
}

#[tokio::test]
async fn a_frame_far_larger_than_one_packet_arrives_whole() {
    within(async {
        let mut p = trusted().await;
        let text = "é".repeat(400_000);
        p.dialer
            .send_control(&Control::Clipboard { text: text.clone() })
            .await
            .unwrap();
        assert_eq!(p.listener.recv_control().await.unwrap(), Control::Clipboard { text });
    })
    .await;
}

#[tokio::test]
async fn a_closer_ends_the_link_with_the_reason_it_is_given() {
    within(async {
        let p = trusted().await;
        let (tx, _rx) = p.dialer.split().unwrap();
        tx.closer().close(CloseReason::Busy);
        let (_tx, mut rx) = p.listener.split().unwrap();
        let ended = rx.recv_control().await.unwrap_err();
        assert!(matches!(ended, NetError::Refused(CloseReason::Busy)), "{ended}");
    })
    .await;
}

#[tokio::test]
async fn a_finished_transfer_writer_accepts_nothing_more_but_closes_quietly() {
    within(async {
        let p = trusted_with([true, true]).await;
        let (dtx, _drx) = p.dialer.split().unwrap();
        let (_ltx, _lrx) = p.listener.split().unwrap();
        let mut w = dtx.transfer_opener().open_transfer([3; 16]).await.unwrap();
        w.shutdown().await.unwrap();
        let late = w.write_all(b"after the end").await.unwrap_err();
        assert_eq!(
            late.kind(),
            std::io::ErrorKind::BrokenPipe,
            "bytes after the end are refused"
        );
        w.flush().await.unwrap();
        w.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_stalled_send_times_out_and_closes_the_link() {
    within(async {
        let p = trusted().await;
        let (mut dtx, _drx) = p.dialer.split().unwrap();
        let _stalled = p.listener; // never reads
        let big = Control::Clipboard {
            text: "x".repeat(MAX_FRAME_LEN - 64),
        };
        let r: Result<(), NetError> = async {
            loop {
                dtx.send_control_timeout(&big, Duration::from_millis(500)).await?;
            }
        }
        .await;
        assert!(matches!(r, Err(NetError::Closed(_))), "{r:?}");
    })
    .await;
}

#[tokio::test]
async fn our_own_impossible_screen_is_not_announced() {
    within(async {
        let mut p = trusted().await;
        let mut bad = me("mac");
        bad.width = 0;
        let r = hello(&mut p.dialer, &bad).await;
        assert!(matches!(r, Err(SessionError::OwnScreen { width: 0, .. })), "{r:?}");
    })
    .await;
}

#[tokio::test]
async fn monitors_cross_both_ways_and_a_list_over_the_cap_is_refused() {
    within(async {
        let mut p = trusted().await;
        let (a, b) = (
            vec![Rect::whole(10, 10)],
            vec![
                Rect::whole(20, 20),
                Rect {
                    x: 20,
                    ..Rect::whole(5, 5)
                },
            ],
        );
        let (d, l) = tokio::join!(monitors(&mut p.dialer, &a), monitors(&mut p.listener, &b));
        assert_eq!((d.unwrap(), l.unwrap()), (b, a));

        // A list over MAX_MONITORS is refused before it leaves (the decode-side cap is tested in proto).
        let mut p = trusted().await;
        let many = Control::Monitors {
            list: vec![Rect::whole(1, 1); overdesk_proto::MAX_MONITORS + 1],
        };
        assert!(matches!(
            p.dialer.send_control(&many).await,
            Err(NetError::Frame(FrameError::Malformed(_)))
        ));
    })
    .await;
}

#[tokio::test]
async fn monitors_wants_monitors_and_gives_up_on_a_silent_peer() {
    within(async {
        let mut p = trusted().await;
        p.dialer
            .send_control(&Control::Key { code: 4, pressed: true })
            .await
            .unwrap();
        let r = monitors(&mut p.listener, &[Rect::whole(1, 1)]).await;
        assert!(matches!(r, Err(SessionError::NoMonitors)), "{r:?}");

        let mut p = trusted().await;
        let started = Instant::now();
        let r = monitors_with_timeout(&mut p.listener, &[Rect::whole(1, 1)], Duration::from_millis(100)).await;
        assert!(matches!(r, Err(SessionError::TimedOut)), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    })
    .await;
}
