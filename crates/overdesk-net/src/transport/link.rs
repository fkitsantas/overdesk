// SPDX-License-Identifier: AGPL-3.0-only
//! An authenticated connection to one peer, and the length-prefixed frames on its control stream.

use std::net::SocketAddr;
use std::time::Duration;

use quinn::{Connection, RecvStream, SendStream};
use rustls::pki_types::CertificateDer;
use serde::{Serialize, de::DeserializeOwned};

use overdesk_proto::{Control, FrameError, LEN_PREFIX, MAX_FRAME_LEN, Pairing, encode_frame};

use super::error::{CloseReason, NetError, closed, closed_on, tls};
use super::halves::{LinkRx, LinkTx};
use super::node::{PRE_TRUST_WINDOW, STREAM_PREAMBLE, trusted_window};
use crate::pairing::{Fingerprint, fingerprint};

/// Largest pairing message is ~40 bytes; an unpaired peer gets no more than this.
const MAX_PAIRING_FRAME: usize = 128;

/// Which side opened the connection. Fixed at creation, so callers cannot get the
/// pairing order wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// This side opened the connection and plays the committing side of pairing.
    Dialer,
    /// This side accepted the connection and plays the nonce-first side of pairing.
    Listener,
}

/// An authenticated connection to one peer. Until [`Link::trust`] succeeds, only
/// pairing messages can be exchanged: control returns `Untrusted` and [`Link::split`], the way to
/// motion and transfers, is refused.
pub struct Link {
    /// The QUIC connection, used for datagrams, closing and peer metadata.
    conn: Connection,
    /// Sending half of the single bidirectional control stream.
    send: SendStream,
    /// Receiving half of the single bidirectional control stream.
    recv: RecvStream,
    /// Fingerprint of the certificate the peer authenticated with in this handshake.
    peer: Fingerprint,
    /// This device's own certificate fingerprint.
    local: Fingerprint,
    /// Which side opened the connection; decides the pairing role.
    role: Role,
    /// Set only by a successful [`Link::trust`]; gates every control call and splitting.
    trusted: bool,
    /// The connection receive window a trusted peer gets; an untrusted one has [`PRE_TRUST_WINDOW`].
    trusted_window: u32,
    /// An admission slot the accepting endpoint charges until trust is granted; dropped by a
    /// successful [`Link::trust`] or with the link.
    held: Option<Box<dyn Send>>,
}

/// The fingerprint of the certificate the peer of `conn` presented in the handshake.
///
/// # Errors
///
/// [`NetError::Tls`] if it presented none.
pub(super) fn peer_fingerprint(conn: &Connection) -> Result<Fingerprint, NetError> {
    let certs = conn
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| tls("peer presented no certificate"))?;
    let leaf = certs.first().ok_or_else(|| tls("empty certificate chain"))?;
    Ok(fingerprint(leaf))
}

impl Link {
    /// Resolves once the connection has closed (cancel-safe): lets a prompt end when the peer leaves.
    pub(crate) fn gone(&self) -> impl Future<Output = ()> + Send + 'static {
        let conn = self.conn.clone();
        async move {
            conn.closed().await;
        }
    }

    /// Opens (as the [`Role::Dialer`]) or accepts (as the [`Role::Listener`]) the control stream of
    /// an established connection and wraps it, reading the peer's fingerprint from the leaf
    /// certificate TLS verified the handshake signature with. The link starts untrusted; `transfers`
    /// is what the node that made `conn` was bound with.
    ///
    /// Not part of the stable API: it is how an endpoint of another address family (Overdesk Pro's)
    /// makes [`Link`]s. It knows no address and has no timeout of its own; callers bound it with
    /// [`SETUP_TIMEOUT`](super::SETUP_TIMEOUT).
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Closed`] if the stream cannot be set up and [`NetError::Tls`] if the peer
    /// presented no certificate.
    #[doc(hidden)]
    pub async fn from_connection(
        conn: Connection,
        local: Fingerprint,
        role: Role,
        transfers: bool,
    ) -> Result<Self, NetError> {
        let (send, recv) = match role {
            Role::Dialer => {
                let (mut send, recv) = conn.open_bi().await.map_err(|e| closed_on(&conn, e))?;
                // Without this write the listener would never see the stream and would time out.
                send.write_all(&[STREAM_PREAMBLE])
                    .await
                    .map_err(|e| closed_on(&conn, e))?;
                (send, recv)
            }
            Role::Listener => {
                let (send, mut recv) = conn.accept_bi().await.map_err(|e| closed_on(&conn, e))?;
                let mut preamble = [0u8];
                recv.read_exact(&mut preamble).await.map_err(|e| closed_on(&conn, e))?;
                if preamble[0] != STREAM_PREAMBLE {
                    CloseReason::Other.close(&conn);
                    return Err(closed("unknown stream format"));
                }
                (send, recv)
            }
        };
        Ok(Self {
            peer: peer_fingerprint(&conn)?,
            local,
            role,
            trusted: false,
            trusted_window: trusted_window(transfers),
            held: None,
            conn,
            send,
            recv,
        })
    }

    /// Keeps `guard` (an endpoint's admission slot) alive until [`Link::trust`] succeeds or the
    /// link drops, so authenticated-but-unpaired links still count against the endpoint's caps.
    /// Not part of the stable API; Overdesk Pro's endpoint uses it too.
    #[doc(hidden)]
    #[must_use]
    pub fn hold(mut self, guard: impl Send + 'static) -> Self {
        self.held = Some(Box::new(guard));
        self
    }

    /// The fingerprint of the certificate the peer proved it holds the key for.
    pub fn peer_fingerprint(&self) -> Fingerprint {
        self.peer
    }

    /// This device's own fingerprint.
    pub fn local_fingerprint(&self) -> Fingerprint {
        self.local
    }

    /// Which side opened this connection.
    pub fn role(&self) -> Role {
        self.role
    }

    /// The peer's network address, for display before its name is known.
    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Unlocks control, splitting, motion and transfers if `pinned` accepts the peer's fingerprint.
    ///
    /// A rejection also revokes any earlier trust on this link.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Untrusted`] if `pinned` rejects the fingerprint.
    pub fn trust(&mut self, pinned: impl Fn(&Fingerprint) -> bool) -> Result<(), NetError> {
        self.trusted = pinned(&self.peer);
        // Memory is committed to a peer only once it is pinned, and taken back if it is not.
        if self.trusted {
            self.conn.set_receive_window(self.trusted_window.into());
            self.held = None;
            Ok(())
        } else {
            self.conn.set_receive_window(PRE_TRUST_WINDOW.into());
            Err(NetError::Untrusted)
        }
    }

    /// Guard called at the top of every control and split operation.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Untrusted`] unless [`Link::trust`] has succeeded.
    fn require_trust(&self) -> Result<(), NetError> {
        if self.trusted { Ok(()) } else { Err(NetError::Untrusted) }
    }

    /// Sends one pairing message. Allowed before trust, since pairing is how trust is
    /// established.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Frame`] if encoding fails and [`NetError::Closed`] if the
    /// stream is gone.
    pub async fn send_pairing(&mut self, msg: &Pairing) -> Result<(), NetError> {
        write_frame(&mut self.send, &self.conn, msg).await
    }

    /// Receives one pairing message. Allowed before trust, but frames are capped at
    /// `MAX_PAIRING_FRAME` (128) bytes so an unpaired peer cannot make us buffer more.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Frame`] for an oversized or undecodable frame (an oversized
    /// one also closes the connection) and [`NetError::Closed`] if the stream ends.
    pub(crate) async fn recv_pairing(&mut self) -> Result<Pairing, NetError> {
        read_frame(&mut self.recv, &self.conn, MAX_PAIRING_FRAME).await
    }

    /// Sends one control message on the reliable, ordered stream.
    ///
    /// Not cancel-safe: dropping the future mid-frame leaves a partial frame on the stream
    /// and desynchronises it, so close the link after abandoning it. A peer that stops
    /// reading stalls it for good; use [`LinkTx::send_control_timeout`] on a split link where that matters.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Untrusted`] before [`Link::trust`] succeeds,
    /// [`NetError::Frame`] if the message is too large to encode, and
    /// [`NetError::Closed`] if the stream is gone.
    pub async fn send_control(&mut self, msg: &Control) -> Result<(), NetError> {
        self.require_trust()?;
        write_frame(&mut self.send, &self.conn, msg).await
    }

    /// Receives one control message, up to [`MAX_FRAME_LEN`] bytes.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Untrusted`] before [`Link::trust`] succeeds,
    /// [`NetError::Frame`] for an oversized or undecodable frame, and
    /// [`NetError::Closed`] if the stream ends.
    ///
    /// Unlike [`LinkRx::recv_control`], an undecodable frame is an error here and is not skipped:
    /// this is the pairing and `Hello` phase, where a peer sending anything unreadable is not
    /// running a compatible protocol, and ending the setup is the right answer.
    pub async fn recv_control(&mut self) -> Result<Control, NetError> {
        self.require_trust()?;
        read_frame(&mut self.recv, &self.conn, MAX_FRAME_LEN).await
    }

    /// Splits a trusted link into independent writer and reader halves, so one task
    /// can read while another writes. Untrusted links never split.
    ///
    /// The halves carry no trust flag of their own: trust is checked once here, which
    /// is why only a trusted link may be split.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Untrusted`] if the link is not trusted.
    pub fn split(self) -> Result<(LinkTx, LinkRx), NetError> {
        self.require_trust()?;
        let Link { conn, send, recv, .. } = self;
        Ok((
            LinkTx {
                conn: conn.clone(),
                send,
            },
            LinkRx { conn, recv },
        ))
    }

    /// Closes the connection immediately, sending `reason` to the peer. Data still
    /// queued on the control stream may be discarded.
    pub fn close(&self, reason: CloseReason) {
        reason.close(&self.conn);
    }
}

/// Encodes `msg` as one length-prefixed frame and writes it in full to `send`.
///
/// # Errors
///
/// Returns [`NetError::Frame`] if the message cannot be encoded or exceeds
/// [`MAX_FRAME_LEN`], and [`NetError::Closed`] if the stream is gone.
pub(super) async fn write_frame<T: Serialize>(
    send: &mut SendStream,
    conn: &Connection,
    msg: &T,
) -> Result<(), NetError> {
    let frame = encode_frame(msg)?;
    send.write_all(&frame).await.map_err(|e| closed_on(conn, e))
}

/// [`write_frame`] bounded by `limit`; on expiry closes `conn`, because the frame may be
/// half written and the stream is unusable.
///
/// # Errors
///
/// As for [`write_frame`], and [`NetError::Closed`] on timeout.
pub(super) async fn write_frame_timeout<T: Serialize>(
    send: &mut SendStream,
    conn: &Connection,
    msg: &T,
    limit: Duration,
) -> Result<(), NetError> {
    if let Ok(r) = tokio::time::timeout(limit, write_frame(send, conn, msg)).await {
        r
    } else {
        CloseReason::Other.close(conn);
        Err(closed("send timed out"))
    }
}

/// Reads one frame: 4-byte length, limit check, then the body as it arrives, so a
/// peer that announces a large frame and dribbles bytes cannot pin `max_len` of memory.
/// Not cancel-safe: abandoning it mid-frame desynchronises the stream, so give each
/// stream a single reader that always runs to completion.
///
/// # Errors
///
/// Returns [`NetError::Frame`] if the announced length exceeds `max_len` (the
/// connection is closed too) or the body does not decode, and [`NetError::Closed`] if
/// the stream ends before the frame is complete.
pub(super) async fn read_frame<T: DeserializeOwned>(
    recv: &mut RecvStream,
    conn: &Connection,
    max_len: usize,
) -> Result<T, NetError> {
    let mut len = [0u8; LEN_PREFIX];
    recv.read_exact(&mut len).await.map_err(|e| closed_on(conn, e))?;
    let n = u32::from_be_bytes(len) as usize;
    if n > max_len {
        CloseReason::Other.close(conn);
        return Err(FrameError::TooLarge(n).into());
    }
    // A frame that arrives whole (the common case) is decoded in place; a split one is
    // gathered as its bytes arrive, so only what has really arrived is ever held.
    let mut payload = Vec::new();
    while payload.len() < n {
        let chunk = recv
            .read_chunk(n - payload.len(), true)
            .await
            .map_err(|e| closed_on(conn, e))?;
        let chunk = chunk.ok_or_else(|| closed("stream ended mid-frame"))?;
        if chunk.bytes.len() == n {
            return Ok(overdesk_proto::decode_payload(&chunk.bytes)?);
        }
        if payload.capacity() == 0 {
            payload.reserve_exact(n.min(4096));
        }
        payload.extend_from_slice(&chunk.bytes);
    }
    Ok(overdesk_proto::decode_payload(&payload)?)
}

#[cfg(test)]
mod tests {
    use super::super::node::node;
    use super::*;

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
}
