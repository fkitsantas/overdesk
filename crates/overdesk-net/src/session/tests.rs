use super::*;
use crate::transport::{Identity, Node};

/// A bound loopback node with a fresh identity.
fn node() -> (Identity, Node) {
    let id = Identity::generate().unwrap();
    let node = Node::bind(&id, "127.0.0.1:0".parse().unwrap()).unwrap();
    (id, node)
}

#[tokio::test]
async fn a_dialer_that_sees_the_nonce_and_never_reveals_is_dangling() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (d, l) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (mut d, mut l) = (d.unwrap(), l.unwrap());
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
        assert!(matches!(d.recv_pairing().await, Ok(Pairing::Nonce { .. })));
        d.close(CloseReason::PairingFailed);
    });
    assert!(matches!(r, Err(SessionError::Pairing(PairError::Dangling))), "{r:?}");
}

#[tokio::test]
async fn a_dialer_that_drops_before_the_nonce_is_not_dangling() {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (d, l) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    let (d, mut l) = (d.unwrap(), l.unwrap());
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.close(CloseReason::PairingFailed);
    });
    assert!(!matches!(r, Err(SessionError::Pairing(PairError::Dangling))), "{r:?}");
}

/// A dialer and a listener link over loopback.
async fn links() -> (Link, Link) {
    let (_, server) = node();
    let addr = server.local_addr().unwrap();
    let (_, client) = node();
    let (d, l) = tokio::join!(client.connect(addr), async { server.accept().await.unwrap().await });
    (d.unwrap(), l.unwrap())
}

#[tokio::test]
async fn a_dialer_whose_link_is_closed_cannot_even_commit() {
    let (mut d, _l) = links().await;
    d.close(CloseReason::Leave);
    let r = pair(&mut d, async |_| true).await;
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}

#[tokio::test]
async fn a_listener_that_cannot_answer_a_commitment_ends_the_pairing() {
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
        // Part-way through the listener's pause before it answers (and the listener ends in
        // `Net` even if load makes the pause pass first, so the test never flakes).
        tokio::time::sleep(super::NONCE_DELAY / 2).await;
        d.close(CloseReason::Leave);
    });
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}

#[tokio::test]
async fn a_listener_refuses_a_first_message_that_is_no_commitment_and_a_reveal_that_is_no_reveal() {
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.send_pairing(&Pairing::Confirm).await.unwrap();
    });
    assert!(matches!(r, Err(SessionError::Pairing(_))), "{r:?}");
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
        assert!(matches!(d.recv_pairing().await, Ok(Pairing::Nonce { .. })));
        d.send_pairing(&Pairing::Confirm).await.unwrap();
        let _ = d.recv_pairing().await;
    });
    assert!(matches!(r, Err(SessionError::Pairing(_))), "{r:?}");
}

#[tokio::test]
async fn a_listener_that_never_answers_or_answers_wrongly_ends_the_dialers_pairing() {
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut d, async |_| true), async {
        assert!(matches!(l.recv_pairing().await, Ok(Pairing::Commit { .. })));
        l.close(CloseReason::Leave);
    });
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut d, async |_| true), async {
        assert!(matches!(l.recv_pairing().await, Ok(Pairing::Commit { .. })));
        l.send_pairing(&Pairing::Confirm).await.unwrap();
    });
    assert!(
        matches!(r, Err(SessionError::Pairing(_))),
        "a verdict is no nonce: {r:?}"
    );
}

/// Both sides pair; the dialer's user never answers and its link is closed once `after` has passed.
async fn pair_with_a_dialer_that_leaves(
    confirm: impl AsyncFnOnce(u32) -> bool,
    after: std::time::Duration,
) -> Result<Paired, SessionError> {
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut l, confirm), async {
        let _ = tokio::time::timeout(after, pair(&mut d, async |_| std::future::pending::<bool>().await)).await;
        d.close(CloseReason::Leave);
    });
    r
}

#[tokio::test]
async fn a_peer_that_leaves_while_the_user_is_asked_ends_the_prompt() {
    let r = pair_with_a_dialer_that_leaves(
        async |_| std::future::pending().await,
        std::time::Duration::from_millis(800),
    )
    .await;
    assert!(matches!(r, Err(SessionError::PeerGone)), "{r:?}");
}

#[tokio::test]
async fn a_peer_that_leaves_before_its_verdict_ends_the_pairing_unpinned() {
    let r = pair_with_a_dialer_that_leaves(async |_| true, std::time::Duration::from_millis(800)).await;
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}

#[tokio::test]
async fn a_peer_that_leaves_after_our_hello_ends_the_hello() {
    let (mut d, mut l) = links().await;
    d.trust(|_| true).unwrap();
    l.trust(|_| true).unwrap();
    let me = Me {
        name: "n".into(),
        os: Os::Linux,
        width: 1,
        height: 1,
        features: 0,
    };
    let (r, ()) = tokio::join!(hello(&mut d, &me), async {
        assert!(matches!(l.recv_control().await, Ok(Control::Hello { .. })));
        l.close(CloseReason::Leave);
    });
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}
