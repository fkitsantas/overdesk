use super::*;
use crate::transport::{Identity, Node};

/// A bound loopback node with a fresh identity.
fn node() -> (Identity, Node) {
    let id = Identity::generate().unwrap();
    let node = Node::bind(&id, "127.0.0.1:0".parse().unwrap()).unwrap();
    node.set_gate(|_, _| true);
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
        drop(d); // ends the connection without a close reason
    });
    assert!(matches!(r, Err(SessionError::Pairing(PairError::Dangling))), "{r:?}");
}

#[tokio::test]
async fn a_dialer_that_says_why_it_left_after_the_nonce_is_not_dangling() {
    let (mut d, mut l) = links().await;
    let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
        d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
        assert!(matches!(d.recv_pairing().await, Ok(Pairing::Nonce { .. })));
        d.close(CloseReason::Leave);
    });
    assert!(matches!(r, Err(SessionError::Net(NetError::PeerLeft))), "{r:?}");
}

/// The listener's user is never asked in time; the dialer's user answers `verdict` (or never does,
/// for `None`) and the dialer's connection then ends without a close reason.
async fn listener_prompt_ended_by(verdict: Option<bool>) -> Result<Paired, SessionError> {
    let (mut d, mut l) = links().await;
    let ((asked, dialer_asked), (prompted, listener_asked)) =
        (tokio::sync::oneshot::channel(), tokio::sync::oneshot::channel());
    let prompt = async |_| {
        let _ = prompted.send(());
        std::future::pending().await
    };
    let (r, ()) = tokio::join!(pair(&mut l, prompt), async {
        let ask = async |_| {
            let _ = asked.send(());
            match verdict {
                Some(v) => v,
                None => std::future::pending().await,
            }
        };
        // Cut once both users are asked (the dialer's verdict is sent in the step that follows its ask),
        // not after a guessed time.
        let both = async { (dialer_asked.await, listener_asked.await) };
        tokio::select! { _ = both => {}, _ = pair(&mut d, ask) => {} }
        drop(d);
    });
    r
}

#[tokio::test]
async fn a_reject_that_arrives_with_the_hang_up_is_a_decline() {
    let r = listener_prompt_ended_by(Some(false)).await;
    assert!(matches!(r, Err(SessionError::Declined)), "{r:?}");
}

#[tokio::test]
async fn a_confirm_that_arrives_with_the_hang_up_is_a_decline_not_an_attack() {
    // The dialer's user confirmed, waited and cancelled: the honest device must not be charged as sure.
    let r = listener_prompt_ended_by(Some(true)).await;
    assert!(matches!(r, Err(SessionError::Declined)), "{r:?}");
}

#[tokio::test]
async fn a_dialer_whose_own_time_limit_ends_the_pairing_is_a_network_error_not_an_attack() {
    let (mut d, mut l) = links().await;
    let (r, _) = tokio::join!(
        pair(&mut l, async |_| std::future::pending().await),
        pair_with_limits(
            &mut d,
            async |_| std::future::pending().await,
            EXCHANGE_TIMEOUT,
            std::time::Duration::from_millis(800),
        )
    );
    assert!(
        matches!(r, Err(SessionError::Net(NetError::Refused(CloseReason::PairingFailed)))),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_connection_that_ends_with_no_verdict_and_no_reason_is_a_network_error_not_an_attack() {
    let r = listener_prompt_ended_by(None).await;
    assert!(matches!(r, Err(SessionError::Net(NetError::Closed(_)))), "{r:?}");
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
        let committed = std::time::Instant::now();
        d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
        assert!(matches!(d.recv_pairing().await, Ok(Pairing::Nonce { .. })));
        // The pause that keeps a relay from trying many codes a second; load can only lengthen it.
        assert!(committed.elapsed() >= super::NONCE_DELAY, "{:?}", committed.elapsed());
        d.send_pairing(&Pairing::Confirm).await.unwrap();
        let _ = d.recv_pairing().await;
    });
    // Anything but a reveal once the code is out is charged like silence, or a relay could grind codes.
    assert!(matches!(r, Err(SessionError::Pairing(PairError::Dangling))), "{r:?}");
    // So is a frame that is no pairing message at all: one that does not decode, and one too long to read.
    for junk in [
        Control::Key { code: 4, pressed: true },
        Control::Clipboard { text: "x".repeat(200) },
    ] {
        let (mut d, mut l) = links().await;
        d.trust(|_| true).unwrap(); // only so that it may send a control message
        let (r, ()) = tokio::join!(pair(&mut l, async |_| true), async {
            d.send_pairing(&Pairing::Commit { digest: [7; 32] }).await.unwrap();
            assert!(matches!(d.recv_pairing().await, Ok(Pairing::Nonce { .. })));
            d.send_control(&junk).await.unwrap();
            let _ = d.recv_pairing().await;
        });
        assert!(
            matches!(r, Err(SessionError::Pairing(PairError::Dangling))),
            "{junk:?}: {r:?}"
        );
    }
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

/// Both sides pair; the dialer's user never answers and its link is closed once the listener's user is asked.
async fn pair_with_a_dialer_that_leaves(confirm: impl AsyncFnOnce(u32) -> bool) -> Result<Paired, SessionError> {
    let (mut d, mut l) = links().await;
    let (asked, cut) = tokio::sync::oneshot::channel();
    let confirm = async |code| {
        let _ = asked.send(());
        confirm(code).await
    };
    let (r, ()) = tokio::join!(pair(&mut l, confirm), async {
        tokio::select! { _ = cut => {}, _ = pair(&mut d, async |_| std::future::pending::<bool>().await) => {} }
        d.close(CloseReason::Leave);
    });
    r
}

#[tokio::test]
async fn a_peer_that_leaves_while_the_user_is_asked_ends_the_prompt() {
    let r = pair_with_a_dialer_that_leaves(async |_| std::future::pending().await).await;
    assert!(matches!(r, Err(SessionError::PeerGone)), "{r:?}");
}

#[tokio::test]
async fn a_peer_that_leaves_before_its_verdict_ends_the_pairing_unpinned() {
    let r = pair_with_a_dialer_that_leaves(async |_| true).await;
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}

#[tokio::test]
async fn a_peer_that_leaves_after_our_hello_ends_the_hello() {
    let (mut d, mut l) = links().await;
    d.trust(|_| true).unwrap();
    l.trust(|_| true).unwrap();
    let me = Me::new("n", Os::Linux, 1, 1);
    let (r, ()) = tokio::join!(hello(&mut d, &me), async {
        assert!(matches!(l.recv_control().await, Ok(Control::Hello { .. })));
        l.close(CloseReason::Leave);
    });
    assert!(matches!(r, Err(SessionError::Net(_))), "{r:?}");
}
