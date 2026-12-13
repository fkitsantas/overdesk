use super::super::node::node;
use super::*;
use overdesk_proto::Motion;

#[tokio::test]
async fn an_untrusted_peer_fills_only_a_small_window_and_trust_opens_it() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    let chunk = vec![0u8; 64 * 1024];
    let short = Duration::from_millis(300);
    // The stream preamble already took one byte of the pre-trust window.
    let room = 8 * 1024 - 1;
    tokio::time::timeout(short, dialer.send.write_all(&chunk[..room]))
        .await
        .expect("the rest of the pre-trust window fits")
        .unwrap();
    assert!(
        tokio::time::timeout(short, dialer.send.write_all(&chunk[..1]))
            .await
            .is_err(),
        "one byte over the pre-trust window must not fit before trust"
    );
    assert!(listener.trust(|_| true).is_ok());
    tokio::time::timeout(Duration::from_secs(30), dialer.send.write_all(&chunk))
        .await
        .expect("room once the peer is trusted")
        .unwrap();
    assert!(listener.trust(|_| false).is_err());
}

#[tokio::test]
async fn an_unreadable_control_frame_is_skipped_and_the_next_one_arrives() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    let (_, mut rx) = listener.split().unwrap();
    // A whole frame whose body is no message (an unknown variant), then a good one.
    let mut bad = vec![0, 0, 0, 2, 0xFF, 0xFF];
    bad.extend(overdesk_proto::encode_frame(&Control::Clipboard { text: "x".into() }).unwrap());
    dialer.send.write_all(&bad).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv_control()).await;
    assert_eq!(got.unwrap().unwrap(), Control::Clipboard { text: "x".into() });
    // Exactly 64 unreadable frames in a row are still skipped; the good one after them arrives.
    let mut run = [0, 0, 0, 2, 0xFF, 0xFF].repeat(64);
    run.extend(overdesk_proto::encode_frame(&Control::Clipboard { text: "y".into() }).unwrap());
    dialer.send.write_all(&run).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv_control()).await;
    assert_eq!(got.unwrap().unwrap(), Control::Clipboard { text: "y".into() });
    // A peer sending nothing but unreadable frames is cut off at the 65th.
    dialer
        .send
        .write_all(&[0, 0, 0, 2, 0xFF, 0xFF].repeat(65))
        .await
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(2), rx.recv_control()).await;
    assert!(matches!(
        ended.expect("the 65th is returned, not skipped"),
        Err(NetError::Frame(FrameError::Malformed(_)))
    ));
    // An oversized length is still fatal.
    dialer.send.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
    assert!(matches!(
        rx.recv_control().await,
        Err(NetError::Frame(FrameError::TooLarge(_)))
    ));
}

#[tokio::test]
async fn a_bad_transfer_stream_is_skipped_and_the_next_one_arrives() {
    let id = crate::transport::Identity::generate().unwrap();
    let server = crate::transport::Node::bind_with_transfers(&id, "127.0.0.1:0".parse().unwrap(), true).unwrap();
    server.set_gate(|_, _| true);
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.trust(|_| true).unwrap();
    let (dtx, _drx) = dialer.split().unwrap();
    let (_ltx, lrx) = listener.split().unwrap();
    let incoming = lrx.transfers();
    // A stream that finishes before its 16-byte id.
    let mut bad = dtx.conn.open_uni().await.unwrap();
    bad.write_all(&[1, 2, 3]).await.unwrap();
    bad.finish().unwrap();
    // Only one transfer stream may be open at a time, so the accepting side must run first.
    let (good, accepted) = tokio::join!(
        async {
            let mut w = dtx.transfer_opener().open_transfer([5; 16]).await.unwrap();
            tokio::io::AsyncWriteExt::shutdown(&mut w).await.unwrap();
        },
        tokio::time::timeout(Duration::from_secs(2), incoming.accept()),
    );
    let () = good;
    assert_eq!(accepted.unwrap().unwrap().0, [5; 16]);
    // A peer that leaves is seen as leaving, not as a lost link.
    CloseReason::Leave.close(&dtx.conn);
    let err = tokio::time::timeout(Duration::from_secs(2), incoming.accept())
        .await
        .unwrap()
        .err()
        .unwrap();
    assert!(matches!(err, NetError::PeerLeft), "{err}");
}

#[tokio::test]
async fn a_transfer_stream_that_stays_silent_is_stopped_and_the_next_one_arrives() {
    let id = crate::transport::Identity::generate().unwrap();
    let server = crate::transport::Node::bind_with_transfers(&id, "127.0.0.1:0".parse().unwrap(), true).unwrap();
    server.set_gate(|_, _| true);
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.trust(|_| true).unwrap();
    let (dtx, _drx) = dialer.split().unwrap();
    let (_ltx, lrx) = listener.split().unwrap();
    let incoming = lrx.transfers();
    // A stream that sends part of its id and then holds it open: only the timeout frees the slot.
    let mut silent = dtx.conn.open_uni().await.unwrap();
    silent.write_all(&[1, 2, 3]).await.unwrap();
    // The real clock: the sockets are real. The good transfer waits for the one stream credit,
    // which the listener returns once its timeout has stopped the silent stream and this side,
    // told of the stop, resets it as a QUIC stack does for an application that gave up.
    let both = async {
        tokio::join!(
            async {
                let mut w = dtx.transfer_opener().open_transfer([6; 16]).await.unwrap();
                tokio::io::AsyncWriteExt::shutdown(&mut w).await.unwrap();
            },
            async {
                silent.stopped().await.unwrap();
                silent.reset(0u8.into()).unwrap();
            },
            incoming.accept(),
        )
    };
    let ((), (), accepted) = tokio::time::timeout(Duration::from_secs(20), both).await.unwrap();
    assert_eq!(accepted.unwrap().0, [6; 16]);
}

#[tokio::test]
async fn peer_cannot_open_extra_streams() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (link, _accepted) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let conn = link.unwrap().conn;
    let short = Duration::from_millis(300);
    assert!(
        tokio::time::timeout(short, conn.open_bi()).await.is_err(),
        "second bidi stream allowed"
    );
    assert!(
        tokio::time::timeout(short, conn.open_uni()).await.is_err(),
        "uni stream allowed"
    );
}

#[tokio::test]
async fn a_peer_that_leaves_mid_frame_ends_the_read_with_its_reason() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    let (_, mut rx) = listener.split().unwrap();
    // The prefix promises 1000 bytes; three arrive, then the peer goes.
    dialer.send.write_all(&[0, 0, 3, 232, 1, 2, 3]).await.unwrap();
    let reading = tokio::spawn(async move { rx.recv_control().await });
    tokio::task::yield_now().await; // the reader runs until it waits on the stream (one thread)
    CloseReason::Leave.close(&dialer.conn);
    let got = tokio::time::timeout(Duration::from_secs(2), reading)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(got, Err(NetError::PeerLeft)));
}

#[tokio::test]
async fn a_link_lost_while_a_transfer_id_is_awaited_ends_the_accept() {
    let id = crate::transport::Identity::generate().unwrap();
    let server = crate::transport::Node::bind_with_transfers(&id, "127.0.0.1:0".parse().unwrap(), true).unwrap();
    server.set_gate(|_, _| true);
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.trust(|_| true).unwrap();
    let (dtx, _drx) = dialer.split().unwrap();
    let (_ltx, lrx) = listener.split().unwrap();
    let incoming = lrx.transfers();
    // Three of the sixteen id bytes, then the sender leaves.
    let mut half = dtx.conn.open_uni().await.unwrap();
    half.write_all(&[1, 2, 3]).await.unwrap();
    let accepting = tokio::spawn(async move { incoming.accept().await.err() });
    tokio::task::yield_now().await; // the accept runs until it waits on the stream (one thread)
    CloseReason::Leave.close(&dtx.conn);
    let ended = tokio::time::timeout(Duration::from_secs(2), accepting)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ended, Some(NetError::PeerLeft)));
}

#[tokio::test]
async fn a_peer_that_ends_its_control_stream_closes_the_link_without_a_reason() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.send.finish().unwrap();
    let ended = listener.recv_control().await.unwrap_err();
    assert!(matches!(ended, NetError::Closed(_)), "{ended}");
    assert!(listener.remote_address().ip().is_loopback());
}

#[tokio::test]
async fn an_unreadable_datagram_is_skipped_and_the_next_motion_arrives() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.trust(|_| true).unwrap();
    let (dtx, _drx) = dialer.split().unwrap();
    let (_ltx, lrx) = listener.split().unwrap();
    let motion = lrx.motion();
    let m = Motion { seq: 9, x: 3, y: 4 };
    let got = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            dtx.conn.send_datagram(vec![0xFF, 0xFF, 0xFF].into()).unwrap();
            dtx.motion_sender().send(&m).unwrap();
            if let Ok(got) = tokio::time::timeout(Duration::from_millis(200), motion.recv()).await {
                break got;
            }
        }
    })
    .await
    .expect("the motion never arrived");
    assert_eq!(got.unwrap(), m, "the garbage was dropped, not reported");
}

#[test]
fn only_a_certificate_chain_names_a_peer() {
    let cert = || CertificateDer::from(vec![1, 2, 3]);
    let named = leaf_fingerprint(Some(Box::new(vec![cert()]))).unwrap();
    assert_eq!(named, fingerprint(&cert()));
    for (identity, why) in [
        (None, "no certificate"),
        (Some(Box::new(7u8) as Box<dyn std::any::Any>), "no certificate"),
        (
            Some(Box::new(Vec::<CertificateDer<'static>>::new())),
            "empty certificate chain",
        ),
    ] {
        let e = leaf_fingerprint(identity).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }
}

#[tokio::test]
async fn gone_resolves_when_the_peer_leaves() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (dialer, listener) = (dialer.unwrap(), listener.unwrap());
    let gone = listener.gone();
    tokio::pin!(gone);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut gone)
            .await
            .is_err(),
        "still connected"
    );
    drop(dialer);
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("the closed connection ends the wait");
}

#[tokio::test]
async fn a_decline_reaches_a_peer_that_confirmed_first() {
    use crate::session::{SessionError, pair};
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    let (prompted, asked) = tokio::sync::oneshot::channel();
    // Each side drops its link as soon as `pair` returns, as the callers do.
    let confirms = async move {
        // Only once the listener has read everything before it, so the `Confirm` has a frame of its own.
        pair(&mut dialer, async |_| asked.await.is_ok()).await
    };
    let declines = async move {
        let conn = listener.conn.clone();
        pair(&mut listener, async move |_| {
            let before = conn.stats().frame_rx.stream;
            prompted.send(()).unwrap();
            while conn.stats().frame_rx.stream == before {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            false // the `Confirm` is in the listener's buffer, unread
        })
        .await
    };
    let both = async { tokio::join!(confirms, declines) };
    let (d, l) = tokio::time::timeout(Duration::from_secs(10), both).await.unwrap();
    assert!(matches!(d, Err(SessionError::Declined)), "{d:?}");
    assert!(matches!(l, Err(SessionError::Declined)), "{l:?}");
}

/// A dialer endpoint's raw QUIC connection to `server`, with no control stream opened, and the
/// server's setup of it (which waits for that stream). The handshake is over on both sides.
#[allow(clippy::async_yields_async)] // the spawned setup is the point: it runs while the dial waits
async fn raw_conn(
    server: &super::super::node::Node,
) -> (
    quinn::Endpoint,
    quinn::Connection,
    tokio::task::JoinHandle<Result<Link, NetError>>,
) {
    let id = crate::transport::Identity::generate().unwrap();
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let endpoint = crate::transport::node::endpoint_on(&id, socket, false).unwrap();
    let dial = async {
        endpoint
            .connect(server.local_addr().unwrap().into(), super::super::identity::SERVER_NAME)
            .unwrap()
            .await
            .unwrap()
    };
    // The server asks whether the peer is pinned as soon as its own side of the handshake is done.
    let done = std::sync::Arc::new(tokio::sync::Notify::new());
    let asked = done.clone();
    let pinned = move |_: &Fingerprint| {
        asked.notify_one();
        false
    };
    // The setup future must run while the dial waits for the handshake, so it is spawned at once.
    let (conn, setup) = tokio::join!(dial, async { tokio::spawn(server.accept_with(pinned).await.unwrap()) });
    done.notified().await;
    (endpoint, conn, setup)
}

#[tokio::test]
async fn a_peer_that_moves_to_another_address_is_still_known_by_the_one_it_proved() {
    let (_, server) = node();
    let (endpoint, conn, setup) = raw_conn(&server).await;
    let proven = endpoint.local_addr().unwrap();
    // It moves before the control stream, so before the server has a link to ask.
    endpoint
        .rebind(std::net::UdpSocket::bind("127.0.0.1:0").unwrap())
        .unwrap();
    let moved = endpoint.local_addr().unwrap();
    assert_ne!(moved, proven);
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(&[STREAM_PREAMBLE]).await.unwrap();
    let link = tokio::time::timeout(Duration::from_secs(5), setup)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(link.conn.remote_address(), moved, "QUIC followed the move");
    assert_eq!(link.remote_address(), proven);
}

#[tokio::test]
async fn a_connection_that_is_already_closed_gives_no_link_in_either_role() {
    let (_, server) = node();
    let (_endpoint, conn, _setup) = raw_conn(&server).await;
    conn.close(0u32.into(), b"gone");
    for role in [Role::Dialer, Role::Listener] {
        let made = Link::from_connection(conn.clone(), [0; 32], role, false).await;
        assert!(matches!(made, Err(NetError::Closed(_))), "{role:?}");
    }
}

#[tokio::test]
async fn a_control_stream_reset_before_its_first_byte_gives_no_link() {
    let (_, server) = node();
    let (_endpoint, conn, setup) = raw_conn(&server).await;
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.reset(0u32.into()).unwrap();
    let made = tokio::time::timeout(Duration::from_secs(5), setup)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(made, Err(NetError::Closed(_))));
}

#[tokio::test]
async fn a_write_on_a_closed_connection_is_an_error() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, _listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let Link { conn, mut send, .. } = dialer.unwrap();
    CloseReason::Leave.close(&conn);
    let wrote = write_frame(&mut send, &conn, &Control::Clipboard { text: "x".into() }).await;
    assert!(matches!(wrote, Err(NetError::Closed(_))), "{wrote:?}");
}

#[tokio::test]
async fn a_frame_cut_short_by_the_end_of_the_stream_or_split_and_unreadable_is_an_error() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    // Four bytes promised and arriving in two pieces, neither a message: split, then refused.
    dialer.send.write_all(&[0, 0, 0, 4, 0xFF, 0xFF]).await.unwrap();
    let late = tokio::spawn(async move {
        // A turn for the reader to take the first piece (were they to coalesce, the verdict is the same).
        tokio::task::yield_now().await;
        dialer.send.write_all(&[0xFF, 0xFF]).await.unwrap();
        tokio::task::yield_now().await;
        // Then a prefix promising 1000 bytes, three bytes, and the end of the stream.
        dialer.send.write_all(&[0, 0, 3, 232, 1, 2, 3]).await.unwrap();
        dialer.send.finish().unwrap();
        dialer
    });
    let split = read_frame::<Control>(&mut listener.recv, &listener.conn, 100).await;
    assert!(
        matches!(split, Err(NetError::Frame(FrameError::Malformed(_)))),
        "{split:?}"
    );
    let cut = read_frame::<Control>(&mut listener.recv, &listener.conn, 2000).await;
    assert!(
        matches!(cut, Err(NetError::Closed(ref m)) if m.contains("mid-frame")),
        "{cut:?}"
    );
    drop(late.await.unwrap());
}

#[tokio::test]
async fn transfers_and_motion_on_a_closed_connection_end_with_an_error_and_a_shut_down_writer_stays_shut() {
    let id = crate::transport::Identity::generate().unwrap();
    let server = crate::transport::Node::bind_with_transfers(&id, "127.0.0.1:0".parse().unwrap(), true).unwrap();
    server.set_gate(|_, _| true);
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (dialer, listener) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut dialer, mut listener) = (dialer.unwrap(), listener.unwrap());
    listener.trust(|_| true).unwrap();
    dialer.trust(|_| true).unwrap();
    let (dtx, _drx) = dialer.split().unwrap();
    let (_ltx, lrx) = listener.split().unwrap();
    let incoming = lrx.transfers();
    let (mut writer, accepted) = tokio::join!(
        async { dtx.transfer_opener().open_transfer([6; 16]).await.unwrap() },
        tokio::time::timeout(Duration::from_secs(2), incoming.accept()),
    );
    accepted.unwrap().unwrap();
    // Shutting down twice is harmless, and a finished stream is not reset on drop.
    tokio::io::AsyncWriteExt::shutdown(&mut writer).await.unwrap();
    tokio::io::AsyncWriteExt::shutdown(&mut writer).await.unwrap();
    CloseReason::Leave.close(&dtx.conn);
    let opened = dtx.transfer_opener().open_transfer([7; 16]).await;
    assert!(
        matches!(opened, Err(NetError::Closed(_) | NetError::PeerLeft)),
        "{:?}",
        opened.err()
    );
    let heard = tokio::time::timeout(Duration::from_secs(2), lrx.motion().recv())
        .await
        .unwrap();
    assert!(matches!(heard, Err(NetError::PeerLeft)), "{heard:?}");
}
