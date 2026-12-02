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
