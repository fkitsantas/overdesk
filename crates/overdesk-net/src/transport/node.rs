// SPDX-License-Identifier: AGPL-3.0-only
//! The QUIC endpoint: dialing, accepting, and the caps on handshakes in flight.

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Endpoint, EndpointConfig, TokioRuntime, TransportConfig};
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;
use rustls::server::ResolvesServerCert;
use rustls::sign::SingleCertAndKey;
use tokio::sync::Notify;

use overdesk_proto::{LEN_PREFIX, MAX_FRAME_LEN};

use super::error::{CloseReason, NetError, closed, io, tls};
use super::gate::{Dest, Gate, Gated, dial_name};
use super::identity::{Expect, Identity, PinLater, SERVER_NAME};
use super::link::{Link, Role, peer_fingerprint};
use crate::discovery::rid::today;
use crate::pairing::{Fingerprint, PairKey};
use overdesk_proto::sync::Relock;

/// ALPN protocol identifier negotiated in the TLS handshake. Both sides offer only this
/// value, so a connection from any other QUIC application fails during the handshake
/// instead of reaching the Overdesk framing layer.
pub(crate) const ALPN: &[u8] = b"overdesk/1";
/// Interval between the QUIC keep-alive packets a computer's dials send, so an idle but healthy
/// link never reaches [`IDLE_TIMEOUT`]. Only the dialer pings: the listener's ACKs keep its own end
/// alive, so a link carries one ping stream, not two.
const KEEP_ALIVE: Duration = Duration::from_millis(1500);
/// Time without any packet from the peer after which a computer's dial is declared lost: a
/// vanished peer (crash, sleep, cable) is noticed within ~5 s on both ends (a Wi-Fi roam or
/// power-save stall shorter than that keeps the session), so its held keys are released and
/// swallowed input comes back quickly. QUIC takes the smaller of the two sides'
/// values, so this is what a link between computers uses.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// The idle timeout a listener offers: long, so the dialer's own value decides, and a dialer that
/// pings rarely to save a battery ([`Node::with_link_timers`]) is not dropped between its pings.
const LISTENER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// First byte on the control stream. QUIC only announces a stream to the peer once data
/// is written, so the dialer sends this immediately; it doubles as a stream-format version.
pub(super) const STREAM_PREAMBLE: u8 = 1;
/// A peer that connects but never opens its control stream is dropped after this.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a peer that is not pinned has, once its handshake is done, to open its control stream: it
/// is charged to the unpaired pool meanwhile, and a real dialer writes at once.
#[doc(hidden)]
const UNPAIRED_SETUP_TIMEOUT: Duration = Duration::from_secs(1);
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
/// Bounds what an unauthenticated flood of first packets can make `server` hold.
fn limit_incoming(server: &mut quinn::ServerConfig) {
    // A desk has a handful of devices; bound the queue of not-yet-accepted connections
    // here and the accepted handshakes in `Node::accept`.
    server.max_incoming(MAX_INCOMING);
    // Packets after the first of a not-yet-accepted connection (quinn's default is 10 MiB each,
    // 100 MiB in all); a client's handshake flight is a few KB, and drops are retransmitted.
    server
        .incoming_buffer_size(INCOMING_BUFFER)
        .incoming_buffer_size_total(INCOMING_BUFFER_TOTAL);
}

/// Upper bound on handshakes in flight on one endpoint, from accepting the connection
/// until its [`Link`] exists; when full, the oldest one older than [`HANDSHAKE_GRACE`] is evicted
/// for a newcomer and otherwise the newcomer is refused, so a burst of connections cannot
/// exhaust memory before any of them is authenticated.
#[doc(hidden)]
pub const MAX_HANDSHAKES: usize = 16;
/// How long a handshake is safe from eviction by a newer one. An honest handshake needs a round
/// trip or two, so only stalled ones outlive it; see [`Admission::enter_evicting`].
#[doc(hidden)]
pub const HANDSHAKE_GRACE: Duration = Duration::from_secs(1);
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
/// QUIC transport settings shared by the server and client sides (see [`listener_transport`] and
/// [`dialer_transport`] for their liveness timers): tight flow-control windows and small datagram
/// buffers, sized for one control stream and a trickle of motion datagrams. With `transfers`, the peer may also open one
/// inbound uni stream (see [`TransferOpener::open_transfer`]) and the connection window grows to
/// four frames, so a bulk transfer filling its own two-frame stream window still leaves
/// room for control frames.
fn transport(transfers: bool) -> TransportConfig {
    let mut t = TransportConfig::default();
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
    t
}

/// The server side's transport: it never pings, and offers [`LISTENER_IDLE_TIMEOUT`].
fn listener_transport(transfers: bool) -> Arc<TransportConfig> {
    let mut t = transport(transfers);
    t.keep_alive_interval(None);
    t.max_idle_timeout(Some(LISTENER_IDLE_TIMEOUT.try_into().expect("60 s fits a QUIC varint")));
    Arc::new(t)
}

/// The client side's transport: it pings every `keep_alive` and offers `idle` as the idle timeout.
fn dialer_transport(transfers: bool, (keep_alive, idle): Timers) -> Arc<TransportConfig> {
    let mut t = transport(transfers);
    t.keep_alive_interval(Some(keep_alive));
    t.max_idle_timeout(Some(idle));
    Arc::new(t)
}

/// A dialer's keep-alive interval and the idle timeout it offers.
type Timers = (Duration, quinn::IdleTimeout);

/// A computer's dial timers: [`KEEP_ALIVE`] and [`IDLE_TIMEOUT`].
fn computer_timers() -> Timers {
    (KEEP_ALIVE, IDLE_TIMEOUT.try_into().expect("5 s fits a QUIC varint"))
}

/// The connection receive window until the peer is trusted: room for pairing messages (at most
/// 128 bytes each) and a `Hello`, nothing more, so a peer that has merely completed TLS can make
/// us buffer a few KB of stream data, not megabytes. [`Link::trust`] raises it to [`trusted_window`].
/// Datagrams are outside every window: they have their own 16 KiB buffer, trusted or not.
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
/// later, through [`Link::trust`]. Until [`Node::set_gate`], the node shows its throwaway
/// certificate to every dialer.
pub struct Node {
    /// The underlying quinn endpoint, configured as both server and client.
    endpoint: Endpoint,
    /// This device's certificate fingerprint, copied into every [`Link`].
    local: Fingerprint,
    /// Who is served the real certificate (see [`Node::set_gate`]), and the server configuration of each connection.
    gate: (Arc<Gate>, Acceptor),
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
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub struct Admission<K> {
    /// Slots held, by key and by age.
    in_flight: Mutex<InFlight<K>>,
}

/// What an [`Admission`] holds: counts by source key (the total is their sum) and the live slots in
/// the order they were taken, so the oldest is the first.
struct InFlight<K> {
    /// Slots held by source key.
    counts: HashMap<K, usize>,
    /// Live slots by id (ids only grow): source key, when taken, and how to tell it to stop.
    live: BTreeMap<u64, (K, Instant, Arc<Notify>)>,
    /// The id of the next slot.
    next: u64,
}

impl<K> Default for Admission<K> {
    fn default() -> Self {
        Self {
            in_flight: Mutex::new(InFlight {
                counts: HashMap::new(),
                live: BTreeMap::new(),
                next: 0,
            }),
        }
    }
}

/// One admitted slot; released on drop, whether setup finished, failed or was never polled.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub struct Slot<K: Copy + Eq + std::hash::Hash> {
    /// Where the slots are counted.
    admission: Arc<Admission<K>>,
    /// Source key this slot is charged to.
    key: K,
    /// This slot's id in [`InFlight::live`]; gone from there once evicted.
    id: u64,
    /// Told when a newer arrival takes this slot's place (see [`Admission::enter_evicting`]).
    evicted: Arc<Notify>,
}

impl<K: Copy + Eq + std::hash::Hash> Slot<K> {
    /// Resolves when this slot was evicted to make room, and stays pending forever for a slot
    /// that is not. The holder must then abandon its work: the slot no longer counts. Cancel-safe.
    pub async fn evicted(&self) {
        self.evicted.notified().await;
    }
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
        self.admit(key, (total_max, per_key_max), None, refuse)
    }

    /// Like [`Admission::enter_unless`], but when only the total is full the oldest slot held for
    /// at least `grace` is evicted (its [`Slot::evicted`] fires) and the newcomer takes its place.
    ///
    /// Why: a stalled handshake holds a slot for its whole timeout, so a hostile host with several
    /// source addresses could keep the pool full and refuse every honest dialer. An honest
    /// handshake ends in a round trip or two, far inside `grace`, so what has outlived `grace` is
    /// stalled. A slot younger than `grace` is never evicted, so no flood of arrivals can push an
    /// honest handshake out before it has had `grace` to finish; when every slot is that young the
    /// newcomer is refused (the dialer retries). The per-key and `refuse` limits still refuse.
    ///
    /// Limit: a host with more source addresses than the total divided by the per-key cap (5 or more
    /// for [`Node`]) can take nearly every slot that frees up and so keep newcomers out, and on a LAN
    /// extra addresses are cheap. This bounds a flood; it does not stop one.
    pub fn enter_evicting(
        self: &Arc<Self>,
        key: K,
        limits: (usize, usize),
        grace: Duration,
        refuse: impl FnOnce(&HashMap<K, usize>) -> bool,
    ) -> Option<Slot<K>> {
        self.admit(key, limits, Some(grace), refuse)
    }

    /// The shared body of the `enter` family; `limits` is (total, per key).
    fn admit(
        self: &Arc<Self>,
        key: K,
        (total_max, per_key_max): (usize, usize),
        grace: Option<Duration>,
        refuse: impl FnOnce(&HashMap<K, usize>) -> bool,
    ) -> Option<Slot<K>> {
        let mut held = self.in_flight.relock();
        if held.counts.get(&key).copied().unwrap_or(0) >= per_key_max || refuse(&held.counts) {
            return None;
        }
        if held.counts.values().sum::<usize>() >= total_max {
            let grace = grace?;
            let (&oldest, (_, born, _)) = held.live.iter().next()?;
            if born.elapsed() < grace {
                return None;
            }
            // The evicted slot's drop finds itself gone from `live` and does not count twice.
            let (old_key, _, notify) = held.live.remove(&oldest)?;
            Self::uncount(&mut held.counts, &old_key);
            notify.notify_one();
        }
        *held.counts.entry(key).or_insert(0) += 1;
        let (id, evicted) = (held.next, Arc::new(Notify::new()));
        held.next += 1;
        held.live.insert(id, (key, Instant::now(), evicted.clone()));
        Some(Slot {
            admission: self.clone(),
            key,
            id,
            evicted,
        })
    }

    /// Takes one off `key`'s count.
    fn uncount(counts: &mut HashMap<K, usize>, key: &K) {
        if let Some(n) = counts.get_mut(key) {
            *n -= 1;
            if *n == 0 {
                counts.remove(key);
            }
        }
    }
}

impl<K: Copy + Eq + std::hash::Hash> Drop for Slot<K> {
    fn drop(&mut self) {
        let mut held = self.admission.in_flight.relock();
        if held.live.remove(&self.id).is_some() {
            Admission::uncount(&mut held.counts, &self.key);
        }
    }
}

/// The server and client sides of the QUIC endpoint for `identity`: mutual TLS 1.3 only, client
/// certificates mandatory, only the [`ALPN`] protocol, no session tickets, and the transport
/// settings and incoming-connection bound of [`Node`]. With `transfers` the peer may also open one
/// transfer stream. The server hands the real certificate only to the dialers `gate` allows
/// (given the address each reached) and a throwaway one to the rest. The server configuration is the
/// endpoint's default, which knows no address, so it gives the real certificate to no gated dialer:
/// the connections to accept come through the [`Acceptor`] ([`accept_admitted`]).
///
/// Extension API used by Overdesk Pro: it is the one piece of TLS and transport setup that Overdesk Pro's own
/// endpoint shares with [`Node`], and it chooses no address.
///
/// # Errors
///
/// Returns [`NetError::Tls`] if the TLS configuration cannot be built (for example a key that does
/// not match the certificate).
#[doc(hidden)]
pub fn endpoint_configs_gated(
    identity: &Identity,
    transfers: bool,
    gate: Arc<Gate>,
) -> Result<(quinn::ServerConfig, quinn::ClientConfig, Acceptor), NetError> {
    let provider = Arc::new(super::provider());
    let resolver = identity.resolver()?; // one signing key for both sides
    let verifier = Arc::new(PinLater(provider.clone()));
    let gated = Arc::new(Gated::new(resolver.clone(), gate));
    let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .with_client_cert_verifier(verifier.clone())
        .with_cert_resolver(Arc::new(Dest(gated.clone(), NO_ADDRESS)));
    server.alpn_protocols = vec![ALPN.to_vec()];
    // Dialers of different peers send different server names, so tickets could never resume
    // the right one: keep no session state.
    server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    server.send_tls13_tickets = 0;
    let tls_config = server.clone();
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(server).map_err(tls)?));
    server.transport_config(listener_transport(transfers));
    limit_incoming(&mut server);
    // Chain validation is replaced by fingerprint pinning; see `PinLater`.
    let timers = computer_timers();
    let client = client_config(&provider, verifier, &resolver, (transfers, timers))?;
    let acceptor = Acceptor {
        base: server.clone(),
        tls: tls_config,
        gated,
        provider,
        local: identity.fingerprint(),
        timers,
    };
    Ok((server, client, acceptor))
}

/// The address of a connection whose destination is unknown, which no dial name is made for.
const NO_ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

/// Makes the server configuration of each accepted connection, whose certificate resolver knows the
/// local address the connection arrived on, so the [`Gate`] can check that the dial name was made for
/// it. A TLS resolver is given the ClientHello only, and quinn's `Incoming::accept_with` is the one
/// place a per-connection configuration can be given. It also keeps the endpoint's TLS pieces for the
/// client configuration of each dial to a paired device ([`connect_paired_on`]), so a dial neither
/// rebuilds the crypto provider nor parses the private key again.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub struct Acceptor {
    /// The endpoint's server configuration: transport settings, token key and bounds are shared.
    base: quinn::ServerConfig,
    /// Its TLS configuration, whose resolver each connection replaces.
    tls: rustls::ServerConfig,
    /// The certificates to serve; its real one also signs this device's paired dials.
    gated: Arc<Gated>,
    /// The crypto provider of the endpoint's TLS.
    provider: Arc<CryptoProvider>,
    /// This device's certificate fingerprint.
    local: Fingerprint,
    /// The liveness timers of this device's dials.
    timers: Timers,
}

impl Acceptor {
    /// The configuration of a connection that reached this device at `to`.
    fn config(&self, to: SocketAddr) -> Result<Arc<quinn::ServerConfig>, NetError> {
        let mut tls_config = self.tls.clone();
        tls_config.cert_resolver = Arc::new(Dest(self.gated.clone(), to)) as Arc<dyn ResolvesServerCert>;
        let mut config = self.base.clone();
        config.crypto = Arc::new(QuicServerConfig::try_from(tls_config).map_err(tls)?);
        Ok(Arc::new(config))
    }
}

/// The local address `incoming` reached: the IP it was sent to (from the packet itself, so right on
/// a wildcard bind; quinn-udp reads it everywhere we run except Solaris, where the socket's own IP
/// stands in) and the port of the socket. On a wildcard bind
/// without the packet's IP it is unspecified, which no name is made for: only the pairing window opens.
fn destination(endpoint: &Endpoint, incoming: &quinn::Incoming) -> SocketAddr {
    let bound = endpoint.local_addr().unwrap_or(NO_ADDRESS);
    SocketAddr::new(incoming.local_ip().unwrap_or(bound.ip()), bound.port())
}

/// The client side: mutual TLS 1.3 with `resolver`'s certificate, the server checked by `verifier`.
fn client_config(
    provider: &Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
    resolver: &Arc<SingleCertAndKey>,
    (transfers, timers): (bool, Timers),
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
    client.transport_config(dialer_transport(transfers, timers));
    Ok(client)
}

/// A QUIC endpoint on `socket` that accepts and dials with `identity` (see [`endpoint_configs_gated`]),
/// with a gate that lets every dialer see the real certificate, which only tests may want.
#[cfg(test)]
pub(crate) fn endpoint_on(identity: &Identity, socket: UdpSocket, transfers: bool) -> Result<Endpoint, NetError> {
    let gate = Arc::<Gate>::default();
    gate.set(|_, _| true);
    let (server, client, _) = endpoint_configs_gated(identity, transfers, gate)?;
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
///
/// Extension API used by Overdesk Pro.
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
///
/// Extension API used by Overdesk Pro.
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

/// [`Node::connect_paired`] on an endpoint of [`endpoint_configs_gated`]: dials the paired device with certificate
/// fingerprint `peer` at `addr` as the identity of the endpoint's `acceptor`, checking its
/// certificate before ours is sent. `name` is the keyed [`dial_name`] the caller made for `addr`, if the
/// pin has a key; without one the plain name goes.
///
/// Extension API used by Overdesk Pro.
///
/// # Errors
///
/// As [`connect_on`], [`NetError::Tls`] if the dial's TLS configuration cannot be built, and
/// [`NetError::NotThePairedDevice`] if the server presents another certificate.
#[doc(hidden)]
pub async fn connect_paired_on(
    endpoint: &Endpoint,
    acceptor: &Acceptor,
    addr: SocketAddr,
    peer: Fingerprint,
    name: Option<String>,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    let to = Paired { addr, peer, name };
    paired_on(endpoint, acceptor, to, transfers, setup_timeout).await
}

/// Where a paired dial goes: the address, the device's fingerprint, and the keyed server name, if the pin has a key.
struct Paired {
    /// The device's address.
    addr: SocketAddr,
    /// Its pinned certificate fingerprint.
    peer: Fingerprint,
    /// The keyed server name made for `addr`, if the pin has a key.
    name: Option<String>,
}

/// A paired dial: the [`Expect`] verifier and the keyed server name.
async fn paired_on(
    endpoint: &Endpoint,
    acceptor: &Acceptor,
    to: Paired,
    transfers: bool,
    setup_timeout: Duration,
) -> Result<Link, NetError> {
    let verifier = Arc::new(Expect::new(acceptor.provider.clone(), to.peer));
    let client = client_config(
        &acceptor.provider,
        verifier.clone(),
        &acceptor.gated.real,
        (transfers, acceptor.timers),
    )?;
    let name = to.name.as_deref().unwrap_or(SERVER_NAME);
    dial_on(
        endpoint,
        Some(client),
        name,
        to.addr,
        acceptor.local,
        transfers,
        setup_timeout,
    )
    .await
    .map_err(|e| {
        if verifier.refused() {
            NetError::NotThePairedDevice
        } else {
            e
        }
    })
}

/// The next incoming connection of `endpoint` whose source address is validated (QUIC Retry, so
/// spoofed floods cost a stateless packet, not a handshake) and that `admit` takes: the caller's
/// admission policy, whose slot comes back with it. Refused otherwise. The connection is accepted
/// with the configuration `acceptor` makes for the address it reached. `None` once the endpoint is closed.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub async fn accept_admitted<S>(
    endpoint: &Endpoint,
    acceptor: &Acceptor,
    mut admit: impl FnMut(&quinn::Incoming) -> Option<S>,
) -> Option<(quinn::Connecting, S)> {
    loop {
        let incoming = endpoint.accept().await?;
        if !incoming.remote_address_validated() && incoming.may_retry() {
            let _ = incoming.retry();
            continue;
        }
        // The address is validated now, so charging it to a per-source cap is meaningful.
        let Some(slot) = admit(&incoming) else {
            incoming.refuse();
            continue;
        };
        match acceptor.config(destination(endpoint, &incoming)) {
            Ok(config) => {
                if let Ok(connecting) = incoming.accept_with(config) {
                    return Some((connecting, slot));
                }
            }
            Err(_) => incoming.refuse(),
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
/// Extension API used by Overdesk Pro: [`Node`] and Overdesk Pro's endpoint share it, each with its own
/// source key and `charge` (usually [`Admission::enter`] on its unpaired pool with `MAX_UNPAIRED`
/// and `MAX_UNPAIRED_PER_IP`).
///
/// # Errors
///
/// [`NetError::Closed`] if a limit passes, the handshake or stream setup fails or the unpaired pool is full.
#[doc(hidden)]
pub async fn finish_incoming<K: Copy + Eq + std::hash::Hash + Send + Sync + 'static>(
    connecting: quinn::Connecting,
    slot: Slot<K>,
    (local, transfers): (Fingerprint, bool),
    (setup_timeout, handshake_timeout): (Duration, Duration),
    pinned: impl FnOnce(&Fingerprint) -> bool,
    charge: impl FnOnce() -> Option<Slot<K>>,
) -> Result<Link, NetError> {
    // Read before the handshake ends: after it the peer can move to an address it has not proven.
    let remote = connecting.remote_address();
    tokio::time::timeout(setup_timeout, async {
        let conn = tokio::select! {
            done = tokio::time::timeout(handshake_timeout, connecting) => {
                done.map_err(|_| closed("handshake timed out"))?.map_err(closed)?
            }
            () = slot.evicted() => return Err(closed("handshake evicted for a newer one")),
        };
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
        let mut link = tokio::time::timeout(wait, Link::from_connection(conn, local, Role::Listener, transfers))
            .await
            .map_err(|_| closed("setup timed out"))??;
        link.remote = remote;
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
    /// node grants no uni stream, so a peer's `open_transfer` stays pending, which keeps Free limits exactly.
    ///
    /// # Errors
    ///
    /// Same as [`Node::bind`].
    pub fn bind_with_transfers(identity: &Identity, addr: SocketAddrV4, transfers: bool) -> Result<Self, NetError> {
        let socket = UdpSocket::bind(addr).map_err(io)?;
        let gate = Arc::<Gate>::default();
        let (server, client, acceptor) = endpoint_configs_gated(identity, transfers, gate.clone())?;
        Ok(Self {
            endpoint: endpoint_with(server, client, socket)?,
            gate: (gate, acceptor),
            local: identity.fingerprint(),
            admission: Arc::default(),
            unpaired: Arc::default(),
            transfers,
            setup_timeout: SETUP_TIMEOUT,
            handshake_timeout: HANDSHAKE_TIMEOUT,
        })
    }

    /// This node's dials ping every `keep_alive` and offer `idle` as the idle timeout, instead of a
    /// computer's 1.5 s and 5 s. A link takes the smaller idle timeout of its two ends and a
    /// listener offers 60 s, so a device that must save its battery (a phone) dials with a rare
    /// ping and a long timeout, and its peers never ping it on their own. The price is that a
    /// vanished peer is noticed only after `idle`.
    ///
    /// Extension API used by Overdesk Pro.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `idle` does not fit a QUIC idle timeout, and [`NetError::Tls`] as in
    /// [`Node::bind`].
    #[doc(hidden)]
    pub fn with_link_timers(mut self, keep_alive: Duration, idle: Duration) -> Result<Self, NetError> {
        let acceptor = &mut self.gate.1;
        acceptor.timers = (keep_alive, idle.try_into().map_err(io)?);
        let verifier = Arc::new(PinLater(acceptor.provider.clone()));
        let client = client_config(
            &acceptor.provider,
            verifier,
            &acceptor.gated.real,
            (self.transfers, acceptor.timers),
        )?;
        self.endpoint.set_default_client_config(client);
        Ok(self)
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
    /// (a keyed `dial_name` of a paired device, made for the address it dialed, or the plain name of a first
    /// pairing) and the local address its connection reached; every other dialer is
    /// served a throwaway certificate, so it learns nothing of this device and cannot pair. `allows`
    /// runs for each handshake, so it must be cheap: the embedder opens it for a paired device's
    /// name and while pairing is open. Set once; `false` if a gate was set already.
    pub fn set_gate(&self, allows: impl Fn(&str, SocketAddr) -> bool + Send + Sync + 'static) -> bool {
        self.gate.0.set(allows)
    }

    /// Dials the paired device with certificate fingerprint `peer` at `addr` and opens the control
    /// stream. The handshake aborts, before this device's certificate is sent, unless the server
    /// presents that certificate. With `key` (the [`PairKey`] of the pairing) the dial also proves
    /// to a gated listener that it is paired; without one the listener serves it only while its
    /// pairing is open.
    ///
    /// # Errors
    ///
    /// As [`Node::connect`]; [`NetError::NotThePairedDevice`] when the server presents another certificate.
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
        let to = Paired {
            addr: addr.into(),
            peer,
            name: key.map(|key| dial_name(&key, &peer, &addr.ip().octets(), addr.port(), day)),
        };
        paired_on(&self.endpoint, &self.gate.1, to, self.transfers, self.setup_timeout).await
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
    /// At most 16 handshakes are in flight per node and 4 per source IP (no per-subnet limit: the user's own devices share the attacker's LAN subnet); when the node is full the oldest handshake
    /// older than 1 s (a stalled one) makes room for the newcomer, and if none is that old the newcomer is
    /// refused (a LAN host with 5 or more source addresses can still keep newcomers out: see
    /// [`Admission::enter_evicting`]); the slot is released as soon as the handshake ends. A peer `pinned` does not
    /// accept is then charged to one of 8 unpaired slots (2 per source IP), has one second to open its
    /// control stream, and holds the slot until [`Link::trust`] succeeds or it drops; the future is
    /// `Err` if none is free. A pinned peer is never charged, so strangers cannot refuse it. Spawn
    /// the future promptly and trust or drop each link. `None` once the endpoint is closed.
    pub async fn accept_with<P: Fn(&Fingerprint) -> bool + Send + 'static>(
        &self,
        pinned: P,
    ) -> Option<impl Future<Output = Result<Link, NetError>> + use<P>> {
        let (connecting, (slot, ip)) = accept_admitted(&self.endpoint, &self.gate.1, |incoming| {
            let SocketAddr::V4(from) = incoming.remote_address() else {
                return None;
            };
            let slot = self.admission.enter_evicting(
                *from.ip(),
                (MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP),
                HANDSHAKE_GRACE,
                |_| false,
            )?;
            Some((slot, *from.ip()))
        })
        .await?;
        let (ip, unpaired) = (ip, self.unpaired.clone());
        let (local, transfers) = (self.local, self.transfers);
        let timeouts = (self.setup_timeout, self.handshake_timeout);
        Some(async move {
            let charge = || unpaired.enter(ip, MAX_UNPAIRED, MAX_UNPAIRED_PER_IP);
            finish_incoming(connecting, slot, (local, transfers), timeouts, pinned, charge).await
        })
    }
}

/// A bound node on the loopback interface with a fresh identity and no gate, so it serves the
/// throwaway certificate until a test sets one.
#[cfg(test)]
pub(super) fn ungated_node() -> (Identity, Node) {
    let id = Identity::generate().unwrap();
    let node = Node::bind(&id, "127.0.0.1:0".parse().unwrap()).unwrap();
    (id, node)
}

/// A bound node on the loopback interface with a fresh identity that shows its real certificate
/// to every dialer, for the tests of every transport module.
#[cfg(test)]
pub(super) fn node() -> (Identity, Node) {
    let (id, node) = ungated_node();
    node.set_gate(|_, _| true);
    (id, node)
}

#[cfg(test)]
mod tests;
