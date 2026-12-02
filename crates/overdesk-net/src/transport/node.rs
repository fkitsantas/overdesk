// SPDX-License-Identifier: AGPL-3.0-only
//! The QUIC endpoint: dialing, accepting, and the caps on handshakes in flight.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Endpoint, EndpointConfig, TokioRuntime, TransportConfig};
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;
use rustls::sign::SingleCertAndKey;

use overdesk_proto::{LEN_PREFIX, MAX_FRAME_LEN};

use super::error::{CloseReason, NetError, closed, io, tls};
use super::gate::{Gate, Gated, dial_name};
use super::identity::{Expect, Identity, PinLater, SERVER_NAME};
use super::link::{Link, Role, peer_fingerprint};
use crate::discovery::rid::today;
use crate::pairing::{Fingerprint, PairKey};
use crate::sync::Relock;

/// ALPN protocol identifier negotiated in the TLS handshake. Both sides offer only this
/// value, so a connection from any other QUIC application fails during the handshake
/// instead of reaching the Overdesk framing layer.
pub(crate) const ALPN: &[u8] = b"overdesk/1";
/// Interval between QUIC keep-alive packets, so an idle but healthy link never reaches
/// [`IDLE_TIMEOUT`].
const KEEP_ALIVE: Duration = Duration::from_millis(1500);
/// Time without any packet from the peer after which the connection is declared lost: a
/// vanished peer (crash, sleep, cable) is noticed within ~5 s (a Wi-Fi roam or power-save stall shorter than that keeps the session), so its held keys are
/// released and swallowed input comes back quickly.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// First byte on the control stream. QUIC only announces a stream to the peer once data
/// is written, so the dialer sends this immediately; it doubles as a stream-format version.
pub(super) const STREAM_PREAMBLE: u8 = 1;
/// A peer that connects but never opens its control stream is dropped after this.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a peer that is not pinned has, once its handshake is done, to open its control stream: it
/// is charged to the unpaired pool meanwhile, and a real dialer writes at once.
#[doc(hidden)]
pub const UNPAIRED_SETUP_TIMEOUT: Duration = Duration::from_secs(1);
/// A peer that has not completed the QUIC and TLS handshake after this is dropped, well before
/// [`SETUP_TIMEOUT`]: stalled handshakes hold shared slots ([`MAX_HANDSHAKES`]) and a host with a
/// few addresses could otherwise keep paired peers out for the whole setup time.
#[doc(hidden)]
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
/// quinn's bound on incoming connections it has received but we have not yet accepted
/// or refused. It does not bound handshakes in flight once accepted; see
/// [`MAX_HANDSHAKES`].
const MAX_INCOMING: usize = 64;
/// Bytes buffered for one not-yet-accepted connection beyond its first packet.
const INCOMING_BUFFER: u64 = 64 * 1024;
/// Bytes buffered for all not-yet-accepted connections together.
const INCOMING_BUFFER_TOTAL: u64 = 1024 * 1024;
/// Upper bound on handshakes in flight on one endpoint, from accepting the connection
/// until its [`Link`] exists; further ones are refused, so a burst of connections cannot
/// exhaust memory before any of them is authenticated.
#[doc(hidden)]
pub const MAX_HANDSHAKES: usize = 16;
/// Handshakes in flight allowed from one source IP, so one host cannot fill
/// [`MAX_HANDSHAKES`] and lock out the device the user is pairing.
#[doc(hidden)]
pub const MAX_HANDSHAKES_PER_IP: usize = 4;
/// Upper bound on links from peers that are not pinned, from the end of their setup until
/// they are trusted or dropped. Pinned peers are never charged, so strangers who stall in
/// pairing cannot lock out a paired device's reconnect.
#[doc(hidden)]
pub const MAX_UNPAIRED: usize = 8;
/// Unpaired links allowed from one source IP.
#[doc(hidden)]
pub const MAX_UNPAIRED_PER_IP: usize = 2;
/// One control frame with its length prefix: the unit of every flow-control window.
const FRAME_BYTES: u32 = (MAX_FRAME_LEN + LEN_PREFIX) as u32;
/// QUIC transport settings shared by the server and client sides: liveness timers,
/// tight flow-control windows and small datagram buffers, sized for one control stream
/// and a trickle of motion datagrams. With `transfers`, the peer may also open one
/// inbound uni stream (see [`TransferOpener::open_transfer`]) and the connection window grows to
/// four frames, so a bulk transfer filling its own two-frame stream window still leaves
/// room for control frames.
fn transport(transfers: bool) -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(KEEP_ALIVE));
    t.max_idle_timeout(Some(IDLE_TIMEOUT.try_into().expect("5 s fits a QUIC varint")));
    // One control stream per connection and windows just above one frame: quinn's
    // defaults (100+100 streams, unbounded connection window) let any peer that merely
    // completes TLS make us buffer hundreds of megabytes.
    let frame = FRAME_BYTES;
    t.max_concurrent_bidi_streams(1u32.into());
    t.max_concurrent_uni_streams(u32::from(transfers).into());
    t.stream_receive_window((2 * frame).into());
    // Small until `Link::trust` raises it (see `PRE_TRUST_WINDOW`). The stream window cannot be
    // raised after the handshake, so it keeps its full size; the connection window bounds both.
    t.receive_window(PRE_TRUST_WINDOW.into());
    t.send_window(4 * frame as u64);
    // Motion datagrams are ~15 bytes; a small buffer drops stale ones under load.
    t.datagram_receive_buffer_size(Some(16 * 1024));
    // Small on purpose: a queued motion sample older than the next one is worse than none.
    t.datagram_send_buffer_size(512);
    Arc::new(t)
}

/// The connection receive window until the peer is trusted: room for pairing messages (at most
/// 128 bytes each) and a `Hello`, nothing more, so a peer that has merely completed TLS can make
/// us buffer a few KB, not megabytes. [`Link::trust`] raises it to [`trusted_window`].
pub(super) const PRE_TRUST_WINDOW: u32 = 8 * 1024;

/// The connection receive window of a trusted peer: two frames, four with transfers.
pub(super) fn trusted_window(transfers: bool) -> u32 {
    let frame = FRAME_BYTES;
    (if transfers { 4 } else { 2 }) * frame
}

/// A bound QUIC endpoint that can both dial and accept.
///
/// Every connection, in either direction, uses mutual TLS 1.3 with this device's
/// [`Identity`]. A dial to a paired device ([`Node::connect_paired`]) checks the pinned fingerprint
/// in the handshake; any other peer's certificate is accepted at the TLS layer and only trusted
/// later, through [`Link::trust`]. Until [`Node::set_gate`], the node shows its certificate to every
/// dialer.
pub struct Node {
    /// The underlying quinn endpoint, configured as both server and client.
    endpoint: Endpoint,
    /// This device's certificate fingerprint, copied into every [`Link`].
    local: Fingerprint,
    /// The TLS pieces of the endpoint, kept for the client configuration of each dial to a paired device.
    tls: (Arc<CryptoProvider>, Arc<SingleCertAndKey>),
    /// Who is served the real certificate (see [`Node::set_gate`]).
    gate: Arc<Gate>,
    /// Counts handshakes in flight, overall and per source address.
    admission: Arc<Admission<Ipv4Addr>>,
    /// Counts links of unpinned peers waiting to be trusted, overall and per source address.
    unpaired: Arc<Admission<Ipv4Addr>>,
    /// Whether links may carry transfers; sets the window a trusted peer gets.
    transfers: bool,
    /// Bound on one connection's setup; [`SETUP_TIMEOUT`] except in tests.
    setup_timeout: Duration,
    /// Bound on the QUIC and TLS handshake alone; [`HANDSHAKE_TIMEOUT`] except in tests.
    handshake_timeout: Duration,
}

/// Counts slots in flight by source key, so [`Node::accept`] can refuse the excess. The open
/// core keys by IPv4 address; Overdesk Pro's endpoint keys by a wider address and adds its own
/// limits through [`Admission::enter_unless`].
///
/// Not part of the stable API.
#[doc(hidden)]
pub struct Admission<K> {
    /// Slots held by source key (the total is their sum).
    in_flight: Mutex<HashMap<K, usize>>,
}

impl<K> Default for Admission<K> {
    fn default() -> Self {
        Self {
            in_flight: Mutex::default(),
        }
    }
}

/// One admitted slot; released on drop, whether setup finished, failed or was never polled.
#[doc(hidden)]
pub struct Slot<K: Copy + Eq + std::hash::Hash> {
    /// Where the slots are counted.
    admission: Arc<Admission<K>>,
    /// Source key this slot is charged to.
    key: K,
}

impl<K: Copy + Eq + std::hash::Hash> Admission<K> {
    /// Takes a slot for `key`, or `None` if the total or that key is at its limit.
    pub fn enter(self: &Arc<Self>, key: K, total_max: usize, per_key_max: usize) -> Option<Slot<K>> {
        self.enter_unless(key, total_max, per_key_max, |_| false)
    }

    /// Like [`Admission::enter`], and `None` too if `refuse` (given the counts by key before this
    /// slot) says so: the hook for limits on a class of keys, such as one subnet.
    pub fn enter_unless(
        self: &Arc<Self>,
        key: K,
        total_max: usize,
        per_key_max: usize,
        refuse: impl FnOnce(&HashMap<K, usize>) -> bool,
    ) -> Option<Slot<K>> {
        let mut by_source = self.in_flight.relock();
        if by_source.values().sum::<usize>() >= total_max
            || by_source.get(&key).copied().unwrap_or(0) >= per_key_max
            || refuse(&by_source)
        {
            return None;
        }
        *by_source.entry(key).or_insert(0) += 1;
        Some(Slot {
            admission: self.clone(),
            key,
        })
    }
}

impl<K: Copy + Eq + std::hash::Hash> Drop for Slot<K> {
    fn drop(&mut self) {
        let mut by_source = self.admission.in_flight.relock();
        if let Some(n) = by_source.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                by_source.remove(&self.key);
            }
        }
    }
}

/// The server and client sides of the QUIC endpoint for `identity`: mutual TLS 1.3 only, client
/// certificates mandatory, only the [`ALPN`] protocol, no session tickets, and the transport
/// settings and incoming-connection bound of [`Node`]. With `transfers` the peer may also open one
/// transfer stream. The server hands its certificate to every dialer; [`endpoint_configs_gated`]
/// can withhold it.
///
/// Not part of the stable API: it is the one piece of TLS and transport setup that an endpoint of
/// another address family (Overdesk Pro's) shares with [`Node`], and it chooses no address.
///
/// # Errors
///
/// Returns [`NetError::Tls`] if the TLS configuration cannot be built (for example a key that does
/// not match the certificate).
#[doc(hidden)]
pub fn endpoint_configs(
    identity: &Identity,
    transfers: bool,
) -> Result<(quinn::ServerConfig, quinn::ClientConfig), NetError> {
    endpoint_configs_gated(identity, transfers, Arc::default())
}

/// [`endpoint_configs`], whose server hands the real certificate only to the dialers `gate` allows
/// and a throwaway one to the rest.
///
/// Not part of the stable API.
///
/// # Errors
///
/// As [`endpoint_configs`].
#[doc(hidden)]
pub fn endpoint_configs_gated(
    identity: &Identity,
    transfers: bool,
    gate: Arc<Gate>,
) -> Result<(quinn::ServerConfig, quinn::ClientConfig), NetError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let resolver = identity.resolver()?; // one signing key for both sides
    configs(&provider, &resolver, transfers, gate)
}

/// [`endpoint_configs_gated`] over a provider and resolver the caller keeps, for the dials that need a
/// client configuration of their own.
fn configs(
    provider: &Arc<CryptoProvider>,
    resolver: &Arc<SingleCertAndKey>,
    transfers: bool,
    gate: Arc<Gate>,
) -> Result<(quinn::ServerConfig, quinn::ClientConfig), NetError> {
    let verifier = Arc::new(PinLater(provider.clone()));
    let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .with_client_cert_verifier(verifier.clone())
        .with_cert_resolver(Arc::new(Gated::new(resolver.clone(), gate)));
    server.alpn_protocols = vec![ALPN.to_vec()];
    // Dialers of different peers send different server names, so tickets could never resume
    // the right one: keep no session state.
    server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    server.send_tls13_tickets = 0;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(server).map_err(tls)?));
    server.transport_config(transport(transfers));
    // A desk has a handful of devices; bound the queue of not-yet-accepted connections
    // here and the accepted handshakes in `Node::accept`.
    server.max_incoming(MAX_INCOMING);
    // Packets after the first of a not-yet-accepted connection (quinn's default is 10 MiB each,
    // 100 MiB in all); a client's handshake flight is a few KB, and drops are retransmitted.
    server
        .incoming_buffer_size(INCOMING_BUFFER)
        .incoming_buffer_size_total(INCOMING_BUFFER_TOTAL);
    // Chain validation is replaced by fingerprint pinning; see `PinLater`.
    Ok((server, client_config(provider, verifier, resolver, transfers)?))
}

/// The client side: mutual TLS 1.3 with `resolver`'s certificate, the server checked by `verifier`.
fn client_config(
    provider: &Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
    resolver: &Arc<SingleCertAndKey>,
    transfers: bool,
) -> Result<quinn::ClientConfig, NetError> {
    let mut client = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_cert_resolver(resolver.clone());
    client.alpn_protocols = vec![ALPN.to_vec()];
    client.resumption = rustls::client::Resumption::disabled();
    let mut client = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(client).map_err(tls)?));
    client.transport_config(transport(transfers));
    Ok(client)
}

/// A QUIC endpoint on `socket` that accepts and dials with `identity` (see [`endpoint_configs`]).
///
/// Not part of the stable API: with the functions below it is what an endpoint of another address
/// family (Overdesk Pro's) shares with [`Node`]; the socket, and so the family, is the caller's.
///
/// # Errors
///
/// [`NetError::Tls`] if the TLS configuration cannot be built, [`NetError::Io`] if quinn cannot use the socket.
#[doc(hidden)]
pub fn endpoint_on(identity: &Identity, socket: UdpSocket, transfers: bool) -> Result<Endpoint, NetError> {
    let (server, client) = endpoint_configs(identity, transfers)?;
    endpoint_with(server, client, socket)
}

/// An endpoint on `socket` with the given configurations.
fn endpoint_with(
    server: quinn::ServerConfig,
    client: quinn::ClientConfig,
    socket: UdpSocket,
) -> Result<Endpoint, NetError> {
    let mut endpoint =
        Endpoint::new(EndpointConfig::default(), Some(server), socket, Arc::new(TokioRuntime)).map_err(io)?;
    endpoint.set_default_client_config(client);
    Ok(endpoint)
}

/// Closes `endpoint` as [`Node::close`] does.
#[doc(hidden)]
pub fn close_endpoint(endpoint: &Endpoint) {
    // The leave reason, so a quitting app reads as "left" on the other side, not as a lost link.
    endpoint.close(0u32.into(), CloseReason::Leave.code().as_bytes());
}

/// Dials `addr` and opens the control stream, bounded by `setup_timeout`: [`Node::connect`] on any endpoint.
///
/// # Errors
///
/// As [`Node::connect`].
#[doc(hidden)]
pub async fn connect_on(
    endpoint: &Endpoint,
    addr: SocketAddr,
    local: Fingerprint,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    dial_on(endpoint, None, SERVER_NAME, addr, local, transfers, setup_timeout).await
}

/// [`connect_on`] with a client configuration of its own (`None`: the endpoint's) and the TLS server
/// `name` to send.
async fn dial_on(
    endpoint: &Endpoint,
    client: Option<quinn::ClientConfig>,
    name: &str,
    addr: SocketAddr,
    local: Fingerprint,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    let setup = async {
        let connecting = match client {
            Some(client) => endpoint.connect_with(client, addr, name),
            None => endpoint.connect(addr, name),
        };
        let conn = connecting.map_err(io)?.await.map_err(closed)?;
        Link::from_connection(conn, local, Role::Dialer, transfers).await
    };
    // A peer that stalls at any step must not hang the caller; dropping closes the connection.
    tokio::time::timeout(setup_timeout, setup)
        .await
        .map_err(|_| closed("setup timed out"))?
}

/// [`Node::connect_paired`] on an endpoint of [`endpoint_on`]: dials the paired device with certificate
/// fingerprint `peer` at `addr` (either family) as `identity`, checking its certificate before ours is sent.
///
/// Not part of the stable API.
///
/// # Errors
///
/// As [`connect_on`], and [`NetError::Tls`] if the dial's TLS configuration cannot be built.
#[doc(hidden)]
pub async fn connect_paired_on(
    endpoint: &Endpoint,
    identity: &Identity,
    addr: SocketAddr,
    peer: Fingerprint,
    key: Option<PairKey>,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let resolver = identity.resolver()?;
    let to = Paired {
        addr,
        peer,
        key,
        day: today(),
    };
    paired_on(
        endpoint,
        &provider,
        &resolver,
        to,
        identity.fingerprint(),
        transfers,
        setup_timeout,
    )
    .await
}

/// Where a paired dial goes: the address, the device's fingerprint, the pairing's key, and the UTC day its name is for.
struct Paired {
    /// The device's address.
    addr: SocketAddr,
    /// Its pinned certificate fingerprint.
    peer: Fingerprint,
    /// The pairing's key, if the pin has one.
    key: Option<PairKey>,
    /// The UTC day the dial name is for.
    day: u32,
}

/// A paired dial: the [`Expect`] verifier and the keyed server name.
async fn paired_on(
    endpoint: &Endpoint,
    provider: &Arc<CryptoProvider>,
    resolver: &Arc<SingleCertAndKey>,
    to: Paired,
    local: Fingerprint,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    let verifier = Arc::new(Expect(PinLater(provider.clone()), to.peer));
    let client = client_config(provider, verifier, resolver, transfers)?;
    let name = to
        .key
        .map_or_else(|| SERVER_NAME.to_owned(), |key| dial_name(&key, &to.peer, to.day));
    dial_on(endpoint, Some(client), &name, to.addr, local, transfers, setup_timeout).await
}

/// The next incoming connection of `endpoint` whose source address is validated (QUIC Retry, so
/// spoofed floods cost a stateless packet, not a handshake) and that `admit` takes: the caller's
/// admission policy, whose slot comes back with it. Refused otherwise. `None` once the endpoint is closed.
#[doc(hidden)]
pub async fn accept_admitted<S>(
    endpoint: &Endpoint,
    mut admit: impl FnMut(&quinn::Incoming) -> Option<S>,
) -> Option<(quinn::Incoming, S)> {
    loop {
        let incoming = endpoint.accept().await?;
        if !incoming.remote_address_validated() && incoming.may_retry() {
            let _ = incoming.retry();
            continue;
        }
        // The address is validated now, so charging it to a per-source cap is meaningful.
        match admit(&incoming) {
            Some(slot) => return Some((incoming, slot)),
            None => incoming.refuse(),
        }
    }
}

/// Finishes an admitted connection and sorts it, as soon as its handshake is done: the handshake
/// `slot` is released then, and the peer's certificate (already checked by the handshake) tells
/// `pinned` whether it is a paired device. A pinned peer is never charged; any other is charged to the
/// unpaired pool by `charge` before the wait for its control stream and has only
/// [`UNPAIRED_SETUP_TIMEOUT`] for it, or the connection is closed as busy when `charge` finds no
/// room. So a host that completes TLS and then stalls never holds a handshake slot a paired device
/// needs. The whole is bounded by `setup_timeout` and the handshake alone by `handshake_timeout`;
/// `local` is this device's fingerprint and `transfers` as in [`Node::bind_with_transfers`]. An unpaired link stays charged until trusted or
/// dropped.
///
/// Not part of the stable API: [`Node`] and Overdesk Pro's endpoint share it, each with its own
/// source key and `charge` (usually [`Admission::enter`] on its unpaired pool with `MAX_UNPAIRED`
/// and `MAX_UNPAIRED_PER_IP`).
///
/// # Errors
///
/// [`NetError::Closed`] if a limit passes, the handshake or stream setup fails or the unpaired pool is full.
#[doc(hidden)]
pub async fn finish_incoming<K: Copy + Eq + std::hash::Hash + Send + Sync + 'static>(
    incoming: quinn::Incoming,
    slot: Slot<K>,
    (local, transfers): (Fingerprint, bool),
    (setup_timeout, handshake_timeout): (Duration, Duration),
    pinned: impl FnOnce(&Fingerprint) -> bool,
    charge: impl FnOnce() -> Option<Slot<K>>,
) -> Result<Link, NetError> {
    tokio::time::timeout(setup_timeout, async {
        let conn = tokio::time::timeout(handshake_timeout, incoming)
            .await
            .map_err(|_| closed("handshake timed out"))?
            .map_err(closed)?;
        let peer = peer_fingerprint(&conn)?;
        drop(slot); // only unpinned peers stay charged, to the unpaired caps
        let (held, wait) = if pinned(&peer) {
            (None, setup_timeout)
        } else {
            let Some(held) = charge() else {
                CloseReason::Busy.close(&conn);
                return Err(closed("too many unpaired links"));
            };
            (Some(held), UNPAIRED_SETUP_TIMEOUT)
        };
        let link = tokio::time::timeout(wait, Link::from_connection(conn, local, Role::Listener, transfers))
            .await
            .map_err(|_| closed("setup timed out"))??;
        Ok(match held {
            Some(held) => link.hold(held),
            None => link,
        })
    })
    .await
    .map_err(|_| closed("setup timed out"))?
}

impl Node {
    /// Binds a UDP socket at `addr` (IPv4) and configures it to accept and dial with
    /// `identity`. Only TLS 1.3 is offered, client certificates are mandatory, and only
    /// the `ALPN` protocol is negotiated.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if the TLS configuration cannot be built (for example
    /// a key that does not match the certificate) and [`NetError::Io`] if the socket
    /// cannot be bound.
    pub fn bind(identity: &Identity, addr: SocketAddrV4) -> Result<Self, NetError> {
        Self::bind_with_transfers(identity, addr, false)
    }

    /// Like [`Node::bind`], and with `transfers` the peer may open one transfer stream
    /// at a time to this node ([`TransferRx::accept`](super::TransferRx::accept)). Off in [`Node::bind`]: such a
    /// node resets every uni stream, which keeps Free limits exactly.
    ///
    /// # Errors
    ///
    /// Same as [`Node::bind`].
    pub fn bind_with_transfers(identity: &Identity, addr: SocketAddrV4, transfers: bool) -> Result<Self, NetError> {
        let socket = UdpSocket::bind(addr).map_err(io)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let resolver = identity.resolver()?;
        let gate = Arc::<Gate>::default();
        let (server, client) = configs(&provider, &resolver, transfers, gate.clone())?;
        Ok(Self {
            endpoint: endpoint_with(server, client, socket)?,
            tls: (provider, resolver),
            gate,
            local: identity.fingerprint(),
            admission: Arc::default(),
            unpaired: Arc::default(),
            transfers,
            setup_timeout: SETUP_TIMEOUT,
            handshake_timeout: HANDSHAKE_TIMEOUT,
        })
    }

    /// The socket address the endpoint is bound to, including the port the OS chose
    /// when binding to port 0.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the socket address cannot be read.
    pub fn local_addr(&self) -> Result<SocketAddrV4, NetError> {
        match self.endpoint.local_addr().map_err(io)? {
            SocketAddr::V4(addr) => Ok(addr),
            SocketAddr::V6(_) => Err(io("not an IPv4 socket")),
        }
    }

    /// Closes the endpoint: every link ends and [`Node::accept`] returns `None`. Call it on
    /// shutdown so peers see an immediate close, not an idle timeout.
    pub fn close(&self) {
        close_endpoint(&self.endpoint);
    }

    /// Limits the real certificate to the dialers `allows` accepts, given the TLS server name each sent
    /// (a [`dial_name`] of a paired device, or the plain name of a first pairing); every other dialer is
    /// served a throwaway certificate, so it learns nothing of this device and cannot pair. `allows`
    /// runs for each handshake, so it must be cheap: the embedder opens it for a paired device's
    /// name and while pairing is open. Set once; `false` if a gate was set already.
    pub fn set_gate(&self, allows: impl Fn(&str) -> bool + Send + Sync + 'static) -> bool {
        self.gate.set(allows)
    }

    /// Dials the paired device with certificate fingerprint `peer` at `addr` and opens the control
    /// stream. The handshake aborts, before this device's certificate is sent, unless the server
    /// presents that certificate. With `key` (the [`PairKey`] of the pairing) the dial also proves
    /// to a gated listener that it is paired; without one the listener serves it only while its
    /// pairing is open.
    ///
    /// # Errors
    ///
    /// As [`Node::connect`]; [`NetError::Closed`] too when the server is someone else.
    pub async fn connect_paired(
        &self,
        addr: SocketAddrV4,
        peer: Fingerprint,
        key: Option<PairKey>,
    ) -> Result<Link, NetError> {
        self.connect_paired_on(addr, peer, key, today()).await
    }

    /// [`Node::connect_paired`] on UTC `day`.
    async fn connect_paired_on(
        &self,
        addr: SocketAddrV4,
        peer: Fingerprint,
        key: Option<PairKey>,
        day: u32,
    ) -> Result<Link, NetError> {
        let (provider, resolver) = &self.tls;
        let to = Paired {
            addr: addr.into(),
            peer,
            key,
            day,
        };
        paired_on(
            &self.endpoint,
            provider,
            resolver,
            to,
            self.local,
            self.transfers,
            self.setup_timeout,
        )
        .await
    }

    /// Dials `addr` and opens the control stream.
    ///
    /// The returned [`Link`] is authenticated (the peer proved it holds its
    /// certificate's key) but not yet trusted.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the dial cannot start, [`NetError::Closed`] if the
    /// handshake or stream setup fails, and [`NetError::Tls`] if the peer presented no
    /// usable certificate.
    pub async fn connect(&self, addr: SocketAddrV4) -> Result<Link, NetError> {
        connect_on(
            &self.endpoint,
            addr.into(),
            self.local,
            self.transfers,
            self.setup_timeout,
        )
        .await
    }

    /// [`Node::accept_with`] for a node that pins nobody: every link counts as unpaired.
    pub async fn accept(&self) -> Option<impl Future<Output = Result<Link, NetError>> + use<>> {
        self.accept_with(|_| false).await
    }

    /// Waits for the next incoming connection and returns its setup as a separate
    /// future, so a stalled peer cannot hold up others: spawn one per connection.
    /// Setup is bounded by [`SETUP_TIMEOUT`], and its QUIC and TLS handshake alone by 4 s.
    /// At most 16 handshakes are in flight per node and 4 per source IP (no per-subnet limit: the user's own devices share the attacker's LAN subnet); the excess is refused
    /// outright, and the slot is released as soon as the handshake ends. A peer `pinned` does not
    /// accept is then charged to one of 8 unpaired slots (2 per source IP), has one second to open its
    /// control stream, and holds the slot until [`Link::trust`] succeeds or it drops; the future is
    /// `Err` if none is free. A pinned peer is never charged, so strangers cannot refuse it. Spawn
    /// the future promptly and trust or drop each link. `None` once the endpoint is closed.
    pub async fn accept_with<P: Fn(&Fingerprint) -> bool + Send + 'static>(
        &self,
        pinned: P,
    ) -> Option<impl Future<Output = Result<Link, NetError>> + use<P>> {
        let (incoming, (slot, ip)) = accept_admitted(&self.endpoint, |incoming| {
            let SocketAddr::V4(from) = incoming.remote_address() else {
                return None;
            };
            let slot = self
                .admission
                .enter(*from.ip(), MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP)?;
            Some((slot, *from.ip()))
        })
        .await?;
        let (ip, unpaired) = (ip, self.unpaired.clone());
        let (local, transfers) = (self.local, self.transfers);
        let timeouts = (self.setup_timeout, self.handshake_timeout);
        Some(async move {
            let charge = || unpaired.enter(ip, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP);
            finish_incoming(incoming, slot, (local, transfers), timeouts, pinned, charge).await
        })
    }
}

/// A bound node on the loopback interface with a fresh identity, for the tests of every
/// transport module.
#[cfg(test)]
pub(super) fn node() -> (Identity, Node) {
    let id = Identity::generate().unwrap();
    let node = Node::bind(&id, "127.0.0.1:0".parse().unwrap()).unwrap();
    (id, node)
}

#[cfg(test)]
mod tests {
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

    #[tokio::test]
    async fn untrusted_links_keep_their_slot_until_trusted() {
        let (_, server) = node();
        let addr = server.local_addr().unwrap();
        let (_, client) = node();
        let held = |s: &Node| s.unpaired.in_flight.relock().values().sum::<usize>();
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
        assert!(server.unpaired.in_flight.relock().is_empty());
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
        tokio::time::sleep(Duration::from_millis(200)).await; // their handshakes end on our side too
        assert!(
            server.admission.in_flight.relock().is_empty(),
            "no handshake slot is held"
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
        assert!(server.unpaired.in_flight.relock().is_empty());
    }

    #[tokio::test]
    async fn a_stranger_never_learns_the_real_fingerprint_while_pairing_is_closed() {
        let (server_id, server) = node();
        assert!(server.set_gate(|_| false));
        let addr = server.local_addr().unwrap();
        let (_, stranger) = node();
        let (dialed, _) = tokio::join!(stranger.connect(addr), async { server.accept().await.unwrap().await });
        let seen = dialed.unwrap().peer_fingerprint();
        assert_ne!(seen, server_id.fingerprint(), "the throwaway certificate, not ours");
    }

    #[tokio::test]
    async fn pairing_still_works_while_the_window_is_open() {
        let (server_id, server) = node();
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = open.clone();
        server.set_gate(move |_| gate.load(std::sync::atomic::Ordering::SeqCst));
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
        let (server_id, server) = node();
        let (client_id, client) = node();
        let key = PairKey::from_bytes([5; 32]);
        let pins = crate::store::PinMap::from([(client_id.fingerprint(), Some(key))]);
        let (local, names) = (
            server_id.fingerprint(),
            Mutex::new(crate::transport::DialNames::default()),
        );
        // The listener's clock says day 100.
        server.set_gate(move |name| names.relock().knows(100, &local, &pins, name));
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
        assert!(dialed.is_err(), "two days off is a stranger");
        let (dialed, _) = dial(100).await;
        assert!(dialed.is_ok(), "and the next dial still works");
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
        assert!(dialed.is_err());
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
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_handshake_has_its_own_shorter_limit() {
        let (_, mut server) = node();
        // Setup may take long, but the handshake may not: it fails with the handshake's own message.
        server.handshake_timeout = Duration::from_millis(200);
        server.setup_timeout = Duration::from_secs(30);
        let addr = server.local_addr().unwrap();
        let (release, hang) = std::sync::mpsc::channel();
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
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
        let _dial = client.connect(addr.into(), SERVER_NAME).unwrap();
        let started = std::time::Instant::now();
        let link = server.accept().await.unwrap().await;
        assert!(matches!(link, Err(NetError::Closed(m)) if m.contains("handshake timed out")));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the setup limit was not the one that fired"
        );
        assert!(server.admission.in_flight.relock().is_empty(), "the slot is released");
        drop(release);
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
        let count = |s: &Node| s.unpaired.in_flight.relock().values().sum::<usize>();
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
}
