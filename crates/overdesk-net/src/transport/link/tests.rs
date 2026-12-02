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
    assert!(
        tokio::time::timeout(short, dialer.send.write_all(&chunk))
            .await
            .is_err(),
        "64 KiB must not fit before trust"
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
    // A peer sending nothing but unreadable frames is cut off after a bounded number.
    for _ in 0..70 {
        dialer.send.write_all(&[0, 0, 0, 2, 0xFF, 0xFF]).await.unwrap();
    }
    assert!(matches!(
        rx.recv_control().await,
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
    tokio::time::sleep(Duration::from_millis(100)).await;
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
    tokio::time::sleep(Duration::from_millis(100)).await;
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
    let got = loop {
        dtx.conn.send_datagram(vec![0xFF, 0xFF, 0xFF].into()).unwrap();
        dtx.motion_sender().send(&m).unwrap();
        if let Ok(got) = tokio::time::timeout(Duration::from_millis(200), motion.recv()).await {
            break got;
        }
    };
    assert_eq!(got.unwrap(), m, "the garbage was dropped, not reported");
}
