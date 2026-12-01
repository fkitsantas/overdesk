// SPDX-License-Identifier: AGPL-3.0-only
//! LAN discovery over multicast DNS (DNS-SD), so users never type IP addresses.
//!
//! Each device runs an [`Advertiser`] that publishes one [`SERVICE`] instance per paired peer, under
//! a daily id only that peer can recognise ([`rid`]), and a [`Browser`] that reports the other
//! devices it hears as [`Change`] events. While its pairing window is open it also publishes a
//! pairing instance with its name and a random id, so a stranger on the network learns nothing
//! lasting about it and cannot follow it from network to network; with nobody paired and the window
//! closed it publishes nothing. Everything read from the network is untrusted: `parse` validates it
//! and silently drops anything malformed.

pub mod rid;

use crate::pairing::{Fingerprint, PairKey};
use crate::sync::Relock;
use mdns_sd::{DaemonEvent, IfKind, IfPredicate, ServiceDaemon, ServiceEvent, ServiceInfo};
use overdesk_proto::{Os, PROTOCOL_VERSION, PeerId};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};

/// DNS-SD service type under which Overdesk devices announce themselves.
pub const SERVICE: &str = "_overdesk._udp.local.";
/// Events buffered between the mDNS thread and the consumer; more are dropped. Shared with the Pro browsers.
#[doc(hidden)]
pub const EVENT_QUEUE: usize = 256;

/// Failure to start advertising or browsing.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    /// The mDNS daemon or its registration failed (for example, no usable network interface).
    #[error("mDNS: {0}")]
    Mdns(#[from] mdns_sd::Error),
    /// A [`Browser`] is already live on this engine; mdns-sd keeps one querier per service type, so
    /// a second would starve the first and either dropping would stop both.
    #[error("a browser is already running")]
    BrowserRunning,
}

/// A device seen on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nearby {
    /// The id it announced: today's rotating id ([`rid::rid`]), which the listener maps to a paired
    /// device's permanent id (see [`rid::Rids`]), or the random id of a pairing instance.
    pub id: PeerId,
    /// Human-readable device name, at most 64 characters, without control characters; empty
    /// when it did not announce one (its pairing window is closed).
    pub name: String,
    /// Operating system the device runs.
    pub os: Os,
    /// Where to dial it: an address on a subnet of one of our own non-tunnel interfaces if it
    /// has one, else a routable IPv4 address, then a link-local one. Only IPv4 is listened for.
    pub address: SocketAddrV4,
    /// When the listener first heard this device, as a count the caller sets (discovery leaves 0),
    /// so the oldest can be dropped first when too many are remembered.
    pub seen: u64,
}

/// A change in the set of nearby devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A device appeared or re-announced itself.
    Found(Nearby),
    /// A device went away.
    Lost(PeerId),
    /// An address of this computer was added or removed (Wi-Fi joined, cable plugged, VPN
    /// switched): worth redialing at once. Tunnel interfaces never raise it.
    NetworkChanged,
}

/// Name prefixes of tunnel interfaces: macOS `utun`, Linux `tun`/`tap`/`wg`/`ppp`/`ipsec`/`zt`
/// (ZeroTier), GlobalProtect `gpd`, and the Windows friendly names of the common VPN adapters.
const TUNNEL_PREFIXES: [&str; 12] = [
    "utun",
    "tun",
    "tap",
    "wg",
    "ppp",
    "ipsec",
    "tailscale",
    "zt",
    "gpd",
    "wintun",
    "nordlynx",
    "pangp",
];

/// Whether an interface called `name` looks like a VPN tunnel: its address is not on the LAN.
fn tunnel_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    TUNNEL_PREFIXES.iter().any(|p| n.starts_with(p)) || ["vpn", "wireguard", "anyconnect"].iter().any(|k| n.contains(k))
}

/// Windows `IfType` of a PPP adapter (dial-up and many VPN clients).
#[cfg(any(windows, test))]
const IF_TYPE_PPP: u32 = 23;
/// Windows `IfType` of a proprietary virtual adapter.
#[cfg(any(windows, test))]
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
/// Windows `IfType` of a tunnel adapter.
#[cfg(any(windows, test))]
const IF_TYPE_TUNNEL: u32 = 131;

/// Whether a Windows adapter of `if_type` and `description` is a VPN tunnel: a PPP, tunnel or
/// virtual type, or a description naming a known VPN client or driver.
#[cfg(any(windows, test))]
fn tunnel_adapter(if_type: u32, description: &str) -> bool {
    const KEYWORDS: [&str; 12] = [
        "wireguard",
        "wintun",
        "tap-windows",
        "openvpn",
        "anyconnect",
        "globalprotect",
        "pangp",
        "fortinet",
        "nordlynx",
        "tailscale",
        "zerotier",
        "vpn",
    ];
    let d = description.to_ascii_lowercase();
    matches!(if_type, IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL) || KEYWORDS.iter().any(|k| d.contains(k))
}

/// The interface indices of the Windows adapters that are tunnels by their type or description,
/// which the user cannot rename the way the friendly name can be; empty if the list cannot be read.
#[cfg(windows)]
#[allow(unsafe_code)] // one IP Helper call and a walk of the list it fills; invariants stated below
fn windows_tunnels() -> std::collections::BTreeSet<u32> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GAA_FLAG_SKIP_UNICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;
    let flags = GAA_FLAG_SKIP_UNICAST | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes: u32 = 16 * 1024;
    // The list can grow between the size query and the fill, so ask again a few times.
    for _ in 0..4 {
        // u64 units: the buffer holds structs that need 8-byte alignment.
        let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
        let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `head` points at `bytes` writable bytes, which `bytes` states; no reserved argument is used.
        let rc = unsafe { GetAdaptersAddresses(u32::from(AF_UNSPEC), flags, std::ptr::null(), head, &mut bytes) };
        if rc == ERROR_BUFFER_OVERFLOW {
            continue; // `bytes` now holds the size needed
        }
        if rc != ERROR_SUCCESS {
            break;
        }
        let mut tunnels = std::collections::BTreeSet::new();
        let mut next = head.cast_const();
        while !next.is_null() {
            // SAFETY: on success the buffer holds a valid list: each `Next` is null or points inside it,
            // and each `Description` is a NUL-terminated UTF-16 string inside it.
            let a = unsafe { &*next };
            let mut len = 0;
            // SAFETY: as above; the string ends at its NUL.
            while !a.Description.is_null() && unsafe { *a.Description.add(len) } != 0 {
                len += 1;
            }
            let text = if a.Description.is_null() {
                String::new()
            } else {
                // SAFETY: `len` units were just read from this string.
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(a.Description, len) })
            };
            if tunnel_adapter(a.IfType, &text) {
                // SAFETY: both members of this union are plain integers laid over the same bytes, so
                // reading `IfIndex` is valid whichever the API wrote.
                tunnels.insert(unsafe { a.Anonymous1.Anonymous.IfIndex });
            }
            next = a.Next.cast_const();
        }
        return tunnels;
    }
    Default::default()
}

/// [`windows_tunnels`], read at most once a second: the engine asks about every interface in turn,
/// and each ask would otherwise list every adapter again.
#[cfg(windows)]
fn windows_tunnel(index: u32) -> bool {
    use std::time::{Duration, Instant};
    static SEEN: std::sync::Mutex<Option<(Instant, std::collections::BTreeSet<u32>)>> = std::sync::Mutex::new(None);
    let mut seen = crate::sync::Relock::relock(&SEEN);
    let now = Instant::now();
    if seen
        .as_ref()
        .is_none_or(|(t, _)| now.duration_since(*t) > Duration::from_secs(1))
    {
        *seen = Some((now, windows_tunnels()));
    }
    seen.as_ref().is_some_and(|(_, set)| set.contains(&index))
}

/// Whether `i` is a tunnel: the OS says point-to-point (macOS/Linux flag, Windows PPP and tunnel
/// types), else by name, and on Windows by the adapter's type and description too.
///
/// On Windows the adapter list is read once a second at most, however many interfaces ask. Linux and macOS have
/// only the name and the point-to-point flag, so a renamed WireGuard or Tailscale interface
/// there is missed (the same-subnet rule in [`on_our_lan`] still avoids dialing it).
///
/// Not part of the stable API: a browser of another address family (Overdesk Pro's) judges
/// interfaces the same way. It reads no address.
#[doc(hidden)]
pub fn is_tunnel(i: &if_addrs::Interface) -> bool {
    #[cfg(windows)]
    if i.index.is_some_and(windows_tunnel) {
        return true;
    }
    i.is_p2p() || tunnel_name(&i.name)
}

/// The mDNS engine, shared by the [`Advertiser`], the [`Browser`] and Overdesk Pro's Apple TV
/// browser: one daemon thread and one set of sockets for all of them. Cloning shares it; the daemon
/// shuts down when the last clone drops.
#[derive(Clone)]
pub struct Mdns(Arc<Engine>);

/// The daemon, shut down on drop, whether a [`Browser`] is live on it, and the ids this process
/// announces.
struct Engine {
    /// The daemon thread's handle.
    daemon: ServiceDaemon,
    /// Whether a browser is live.
    browsing: std::sync::atomic::AtomicBool,
    /// The ids of our own announcements, so a browser skips what it hears of itself.
    own: Arc<Mutex<BTreeSet<PeerId>>>,
}

impl Drop for Engine {
    /// Stops the daemon thread, which closes every event stream.
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

impl Mdns {
    /// Starts the engine, with tunnels kept out: not announced on, not listened on, and so not
    /// reported as a network change. A selection, so a tunnel that appears later is excluded too.
    ///
    /// One engine serves the whole process: while any [`Mdns`] is alive, `start` returns a clone of
    /// it, and the daemon shuts down when the last clone drops.
    pub fn start() -> Result<Self, DiscoveryError> {
        static LIVE: std::sync::Mutex<std::sync::Weak<Engine>> = std::sync::Mutex::new(std::sync::Weak::new());
        let mut live = crate::sync::Relock::relock(&LIVE);
        if let Some(engine) = live.upgrade() {
            return Ok(Self(engine));
        }
        let engine = Engine {
            daemon: ServiceDaemon::new()?,
            browsing: Default::default(),
            own: Default::default(),
        };
        engine
            .daemon
            .disable_interface(IfKind::Predicate(IfPredicate::new(is_tunnel)))?;
        // IPv6 stays off (no multicast join, no AAAA announced): the open core is IPv4 only.
        engine.daemon.disable_interface(IfKind::IPv6)?;
        let engine = Arc::new(engine);
        *live = Arc::downgrade(&engine);
        Ok(Self(engine))
    }

    /// The daemon, for browsing or registering a service of its own.
    pub fn daemon(&self) -> &ServiceDaemon {
        &self.0.daemon
    }

    /// Whether `id` is one of this process's own announcements, which a browser must not list.
    pub fn is_own(&self, id: &PeerId) -> bool {
        self.0.own.relock().contains(id)
    }
}

/// How long a read of [`own_subnets`] is reused; the scan is a system call per interface.
const SUBNET_TTL: Duration = Duration::from_secs(5);

/// An address and prefix length of one of our own LAN interfaces.
type Subnet = (Ipv4Addr, u8);

/// Our own non-tunnel IPv4 interface subnets right now; empty when they cannot be read.
fn own_subnets() -> Vec<Subnet> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .filter(|i| i.is_oper_up() && !i.is_loopback() && !is_tunnel(i))
        .filter_map(|i| match &i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, a.prefixlen)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

/// Whether `a` and `b` share their first `prefix` bits; link-local addresses never count, as
/// every link has the same 169.254/16.
fn same_subnet(a: Ipv4Addr, (b, prefix): Subnet) -> bool {
    let prefix = prefix.min(32);
    !a.is_link_local()
        && (u32::from(a) ^ u32::from(b))
            .checked_shr(u32::from(32 - prefix))
            .unwrap_or(0)
            == 0
}

/// Whether an interface with these properties is a live VPN: a tunnel that is up and holds a
/// routable-looking IPv4 address. Why not link-local: macOS always has idle utun0..utun7 with only
/// link-local addresses, and a real VPN tunnel gets an IPv4 (only the VPN's utun8 had `10.1.0.4` here).
fn is_vpn(tunnel: bool, up: bool, addrs: &[Ipv4Addr]) -> bool {
    tunnel && up && addrs.iter().any(|a| !a.is_loopback() && !a.is_link_local())
}

/// The IPv4 addresses among `addrs`: an announced IPv6 address is dropped, as only IPv4 is dialed.
fn ipv4_only(addrs: impl IntoIterator<Item = IpAddr>) -> Vec<Ipv4Addr> {
    addrs
        .into_iter()
        .filter_map(|a| match a {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .collect()
}

/// Whether a VPN tunnel is up on this computer now; `false` when the interfaces cannot be read.
pub fn vpn_active() -> bool {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .any(|i| match i.ip() {
            IpAddr::V4(a) => is_vpn(is_tunnel(i), i.is_oper_up(), &[a]),
            IpAddr::V6(_) => false,
        })
}

/// Private, link-local or carrier-grade NAT (100.64/10): addresses a LAN peer can have. Shared with the Pro browsers.
#[doc(hidden)]
pub fn local_range(a: Ipv4Addr) -> bool {
    a.is_private() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64)
}

/// The announced addresses worth dialing: only those on a subnet of `own` if any is (a tunnel
/// address never is), else local-range ones (private, link-local, carrier NAT), which keeps
/// networks that relay announcements between subnets working. Never one of our own addresses: a
/// forged announcement could aim a dial at this device. Never a public address.
fn on_our_lan(addrs: &[Ipv4Addr], own: &[Subnet]) -> Vec<Ipv4Addr> {
    let others = || addrs.iter().copied().filter(|a| own.iter().all(|(ip, _)| ip != a));
    let near: Vec<Ipv4Addr> = others().filter(|a| own.iter().any(|s| same_subnet(*a, *s))).collect();
    if near.is_empty() {
        others().filter(|a| local_range(*a)).collect()
    } else {
        near
    }
}

/// The address to dial: routable IPv4, then link-local, the lowest address first so the choice does
/// not change between announcements. `None` for an empty list.
///
/// shortcut: one address per device; returning all candidates needs a new `Nearby` field.
fn best_address(addrs: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    addrs.iter().copied().min_by_key(|a| (a.is_link_local(), *a))
}

/// Longest device name advertised, in bytes: a TXT `name=` entry must fit in 255 bytes.
const MAX_ADVERTISED_NAME_BYTES: usize = 240;

/// `name` cut to at most [`MAX_ADVERTISED_NAME_BYTES`] bytes on a character boundary.
fn clamp_name(name: &str) -> &str {
    let mut end = name.len().min(MAX_ADVERTISED_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// What an announcement says about a device, before any address is chosen: the checked part of
/// [`parse_txt`], for builds that pick addresses their own way.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announced {
    /// The id announced (see [`Nearby::id`]).
    pub id: PeerId,
    /// The name, sanitised; empty when none was announced.
    pub name: String,
    /// Operating system the device runs.
    pub os: Os,
}

/// Checks the TXT key/value pairs of one announcement: the id must be 32 hex digits, the OS known,
/// the protocol version [`PROTOCOL_VERSION`], and any name sanitised (control and direction
/// characters dropped, cut to 64 characters), so a hostile name cannot disturb the UI. `None` when
/// a check fails; a name may be absent.
#[doc(hidden)]
pub fn parse_txt(txt: &[(&str, &str)]) -> Option<Announced> {
    let get = |key: &str| txt.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let id = PeerId::from_hex(get("id")?)?;
    let os = Os::from_id(get("os")?)?;
    if get("v")?.parse::<u16>().ok()? != PROTOCOL_VERSION {
        return None;
    }
    let name = get("name").map(crate::text::sanitize_name).unwrap_or_default();
    Some(Announced { id, name, os })
}

/// Validates one announcement. `txt` holds the TXT key/value pairs, `addrs` the resolved
/// addresses and `port` the service port.
///
/// Returns `None` when [`parse_txt`] does, or there is no usable address (loopback, unspecified
/// and multicast ones are ignored) or the port is 0.
fn parse(txt: &[(&str, &str)], addrs: &[Ipv4Addr], port: u16) -> Option<Nearby> {
    let Announced { id, name, os } = parse_txt(txt)?;
    // The address is unauthenticated: never aim a dial at port 0 or at this host itself.
    if port == 0 {
        return None;
    }
    let usable: Vec<Ipv4Addr> = addrs
        .iter()
        .copied()
        .filter(|a| !(a.is_loopback() || a.is_unspecified() || a.is_multicast()))
        .collect();
    let ip = best_address(&usable)?;
    Some(Nearby {
        id,
        name,
        os,
        address: SocketAddrV4::new(ip, port),
        seen: 0,
    })
}

/// What an [`Advertiser`] says about this device.
struct Announcement {
    /// The certificate fingerprint the paired ids are made for.
    fp: Fingerprint,
    /// The device name, announced only by the pairing instance.
    name: String,
    /// Operating system the device runs.
    os: Os,
    /// The listening port.
    port: u16,
}

impl Announcement {
    /// Registers the instance `id`, with the name when `named`, and returns its full DNS name.
    fn register(&self, mdns: &Mdns, id: PeerId, named: bool) -> Result<String, DiscoveryError> {
        let hex = id.to_hex();
        let version = PROTOCOL_VERSION.to_string();
        let mut txt = vec![("id", hex.as_str()), ("os", self.os.id()), ("v", version.as_str())];
        if named {
            txt.push(("name", clamp_name(&self.name)));
        }
        let info =
            ServiceInfo::new(SERVICE, &hex, &format!("{hex}.local."), "", self.port, &txt[..])?.enable_addr_auto();
        let fullname = info.get_fullname().to_owned();
        mdns.daemon().register(info)?;
        Ok(fullname)
    }
}

/// Most paired peers announced to at once; a desk has a handful.
const MAX_ANNOUNCED: usize = 64;

/// The longest the announcement goes without a look at the clock, so a day that turned while the
/// computer slept is noticed within this. Nothing is sent unless an id changed.
const RECHECK: Duration = Duration::from_secs(600);

/// A message to the thread that keeps an [`Advertiser`]'s announcements current.
enum Msg {
    /// The pairing window opened (`true`) or closed: the pairing instance is announced or withdrawn.
    Named(bool),
    /// The keys of the paired peers now: one instance is announced for each.
    Keys(BTreeSet<PairKey>),
    /// The advertiser dropped: withdraw the announcements.
    Stop,
}

/// Tells an [`Advertiser`] whether this device's pairing window is open and whom it is paired with;
/// clones are cheap and harmless after the advertiser is gone.
#[derive(Clone)]
pub struct Pairable(mpsc::Sender<Msg>);

impl Pairable {
    /// The window is `open`: announce a pairing instance, with the device's name and a fresh random
    /// id, while it is, and not otherwise.
    pub fn set(&self, open: bool) {
        let _ = self.0.send(Msg::Named(open));
    }

    /// The pairing keys of every paired peer now (see [`PairKey`]), replacing the last call's: each gets
    /// its own announcement, and a peer left out (forgotten) no longer can recognise this device.
    pub fn keys(&self, keys: impl IntoIterator<Item = PairKey>) {
        let _ = self.0.send(Msg::Keys(keys.into_iter().collect()));
    }
}

/// A fresh random id for a pairing instance; `None` if the system RNG fails (nothing is announced
/// then, never a weaker id).
fn random_id() -> Option<PeerId> {
    let mut id = [0; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut id).ok()?;
    Some(PeerId(id))
}

/// The announcements an [`Advertiser`]'s thread keeps registered.
struct Live {
    /// What is said.
    ann: Announcement,
    /// The engine they are registered on.
    mdns: Mdns,
    /// The paired peers' keys.
    keys: BTreeSet<PairKey>,
    /// The random id of the pairing instance while the window is open.
    pairing: Option<PeerId>,
    /// The id and full DNS name of each instance registered now.
    up: BTreeMap<PeerId, String>,
}

impl Live {
    /// Makes the registered instances the ones wanted now: new ones go out before the goodbye of the
    /// ones they replace, so a listener that knows this device never sees it gone.
    fn sync(&mut self) {
        let day = rid::today();
        let mut want: BTreeMap<PeerId, bool> = self
            .keys
            .iter()
            .take(MAX_ANNOUNCED)
            .map(|key| (rid::rid(key, &self.ann.fp, day), false))
            .collect();
        want.extend(self.pairing.map(|id| (id, true)));
        for (id, named) in &want {
            if self.up.contains_key(id) {
                continue;
            }
            // Own before registered: the browser must never hear our own instance as a stranger's.
            self.mdns.0.own.relock().insert(*id);
            match self.ann.register(&self.mdns, *id, *named) {
                Ok(full) => {
                    self.up.insert(*id, full);
                }
                Err(e) => {
                    self.mdns.0.own.relock().remove(id);
                    overdesk_proto::log::warn(format_args!("could not update the announcement: {e}"));
                }
            }
        }
        self.up.retain(|id, full| {
            let keep = want.contains_key(id);
            if !keep {
                let _ = self.mdns.daemon().unregister(full);
                self.mdns.0.own.relock().remove(id);
            }
            keep
        });
    }
}

/// Publishes this device on the LAN until dropped: one instance per paired peer (see
/// [`Pairable::keys`]), each under an id only that peer can recognise, and while the pairing window is
/// open (see [`Pairable::set`]) one with its name under a random id. Nothing while there is neither.
/// A thread re-announces when the UTC day changes.
pub struct Advertiser {
    /// Sends the thread its messages.
    tx: mpsc::Sender<Msg>,
    /// The thread that keeps the announcement current, joined on drop so the goodbye is sent.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Advertiser {
    /// Starts advertising this device (certificate fingerprint `fp`) on `port`, with TXT records `id`,
    /// `os` and `v` (and `name` on the pairing instance). Addresses are taken from the host's
    /// interfaces automatically. Nothing is announced until the [`Pairable`] says to.
    ///
    /// # Errors
    ///
    /// Never today; kept so a failing start can be reported without changing callers.
    pub fn start(mdns: &Mdns, fp: &Fingerprint, name: &str, os: Os, port: u16) -> Result<Self, DiscoveryError> {
        let mut live = Live {
            ann: Announcement {
                fp: *fp,
                name: name.to_owned(),
                os,
                port,
            },
            mdns: mdns.clone(),
            keys: BTreeSet::new(),
            pairing: None,
            up: BTreeMap::new(),
        };
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            loop {
                match rx.recv_timeout(RECHECK) {
                    Ok(Msg::Named(open)) if open != live.pairing.is_some() => {
                        live.pairing = if open { random_id() } else { None };
                    }
                    Ok(Msg::Keys(keys)) if keys != live.keys => live.keys = keys,
                    Ok(Msg::Named(_) | Msg::Keys(_)) => continue,
                    Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                live.sync();
            }
            (live.keys, live.pairing) = (BTreeSet::new(), None);
            live.sync();
        });
        Ok(Self {
            tx,
            thread: Some(thread),
        })
    }

    /// A handle to say whether the pairing window is open and whom this device is paired with.
    pub fn pairable(&self) -> Pairable {
        Pairable(self.tx.clone())
    }
}

impl Drop for Advertiser {
    /// Withdraws the announcements; errors are ignored as the daemon may already be gone.
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Listens for other Overdesk devices until dropped.
pub struct Browser {
    /// The shared mDNS engine; ending the browse ends the event thread.
    mdns: Mdns,
    /// Set on drop so the network watch thread ends too.
    stop: Arc<AtomicBool>,
}

impl Browser {
    /// Starts browsing for [`SERVICE`]. Devices other than this process's own announcements
    /// ([`Mdns::is_own`]) that pass validation are reported on the returned channel under the id they
    /// announced (see [`rid::Rids`] for mapping it to a paired device); the channel closes when the
    /// `Browser` drops.
    ///
    /// # Errors
    ///
    /// [`DiscoveryError::BrowserRunning`] if another `Browser` is live on `mdns` (one at a time);
    /// [`DiscoveryError::Mdns`] if the daemon refuses.
    pub fn start(mdns: &Mdns) -> Result<(Self, mpsc::Receiver<Change>), DiscoveryError> {
        if mdns.0.browsing.swap(true, SeqCst) {
            return Err(DiscoveryError::BrowserRunning);
        }
        let daemon = mdns.daemon();
        let events = daemon
            .browse(SERVICE)
            .inspect_err(|_| mdns.0.browsing.store(false, SeqCst))?;
        // Bounded: a flood of announcements must not grow memory while the UI is slow.
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        if let Err(e) = watch_network(daemon, tx.clone(), || Change::NetworkChanged, stop.clone()) {
            let _ = daemon.stop_browse(SERVICE);
            mdns.0.browsing.store(false, SeqCst);
            return Err(e.into());
        }
        let own = mdns.0.own.clone();
        std::thread::spawn(move || {
            let mut subnets = (None::<Instant>, Vec::new());
            while let Ok(event) = events.recv() {
                let change = match event {
                    ServiceEvent::ServiceResolved(svc) => {
                        let txt: Vec<(&str, &str)> =
                            svc.txt_properties.iter().map(|p| (p.key(), p.val_str())).collect();
                        let addrs = ipv4_only(svc.addresses.iter().map(|a| a.to_ip_addr()));
                        // Our own and unidentifiable announcements are dropped before the interface scan.
                        txt.iter()
                            .find(|(k, _)| *k == "id")
                            .and_then(|(_, v)| PeerId::from_hex(v))
                            .filter(|id| !own.relock().contains(id))
                            .and_then(|_| {
                                if subnets.0.is_none_or(|t| t.elapsed() > SUBNET_TTL) {
                                    subnets = (Some(Instant::now()), own_subnets());
                                }
                                parse(&txt, &on_our_lan(&addrs, &subnets.1), svc.port)
                            })
                            .map(Change::Found)
                    }
                    // The instance name is the hex id, so removal needs no cached state.
                    ServiceEvent::ServiceRemoved(_, fullname) => fullname
                        .split('.')
                        .next()
                        .and_then(PeerId::from_hex)
                        .filter(|id| !own.relock().contains(id))
                        .map(Change::Lost),
                    _ => None,
                };
                if change.is_some_and(|c| !forward(&tx, c)) {
                    break; // receiver dropped
                }
            }
        });
        Ok((
            Self {
                mdns: mdns.clone(),
                stop,
            },
            rx,
        ))
    }
}

/// Passes `change` on; `false` once the receiver is gone. A full queue drops a `Found` or a network
/// change (`lossy`: the next announcement refreshes the entry, and others stay queued), but a
/// removal is announced once, so it waits for room. Shared with the Pro discovery adapters.
#[doc(hidden)]
pub fn forward(tx: &mpsc::SyncSender<Change>, change: Change) -> bool {
    let lossy = !matches!(change, Change::Lost(_));
    forward_with(tx, change, lossy)
}

/// [`forward`] for any change type: `lossy` changes are dropped on a full queue, others wait.
#[doc(hidden)]
pub fn forward_with<T>(tx: &mpsc::SyncSender<T>, change: T, lossy: bool) -> bool {
    if lossy {
        !matches!(tx.try_send(change), Err(mpsc::TrySendError::Disconnected(_)))
    } else {
        tx.send(change).is_ok()
    }
}

/// Starts a thread that sends `changed()` on `tx` whenever an address of this computer comes or goes
/// (the daemon rescans interfaces itself, every 5 s). It ends at the first event after
/// `stop` is set, when the receiver drops, or when the daemon shuts down (a blocking wait: no idle wakeups). Shared with the Pro browsers.
///
/// # Errors
///
/// [`mdns_sd::Error`] if the daemon refuses to be monitored.
#[doc(hidden)]
pub fn watch_network<T: Send + 'static>(
    daemon: &ServiceDaemon,
    tx: mpsc::SyncSender<T>,
    changed: fn() -> T,
    stop: Arc<AtomicBool>,
) -> Result<(), mdns_sd::Error> {
    let monitor = daemon.monitor()?;
    std::thread::spawn(move || {
        while let Ok(event) = monitor.recv() {
            if stop.load(SeqCst) {
                break;
            }
            if matches!(event, DaemonEvent::IpAdd(_) | DaemonEvent::IpDel(_)) && !forward_with(&tx, changed(), true) {
                break;
            }
        }
    });
    Ok(())
}

impl Drop for Browser {
    /// Stops the browse, which closes the event stream and ends the event thread, and the network
    /// watch; the shared engine keeps running for the others.
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        let _ = self.mdns.daemon().stop_browse(SERVICE);
        self.mdns.0.browsing.store(false, SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const HEX: &str = "000102030405060708090a0b0c0d0e0f";
    const V4: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 7);

    fn txt<'a>(id: &'a str, name: &'a str, os: &'a str, v: &'a str) -> Vec<(&'a str, &'a str)> {
        vec![("id", id), ("name", name), ("os", os), ("v", v)]
    }

    fn good() -> Vec<(&'static str, &'static str)> {
        txt(HEX, "Studio Mac", "macos", "1")
    }

    #[test]
    fn valid_input_parses() {
        let n = parse(&good(), &[V4], 4433).expect("valid");
        assert_eq!(n.id, PeerId(std::array::from_fn(|i| i as u8)));
        assert_eq!(n.name, "Studio Mac");
        assert_eq!(n.os, Os::MacOs);
        assert_eq!(n.address, SocketAddrV4::new(V4, 4433));
    }

    #[test]
    fn the_dialed_address_does_not_depend_on_announcement_order() {
        let (a, b, ll) = (V4, Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(169, 254, 1, 1));
        for order in [[a, b, ll], [ll, b, a], [b, ll, a]] {
            assert_eq!(best_address(&order), Some(b));
        }
    }

    #[test]
    fn a_full_queue_drops_a_sighting_but_never_a_removal() {
        let (tx, rx) = mpsc::sync_channel(1);
        let found = Change::Found(parse(&good(), &[V4], 4433).unwrap());
        assert!(forward(&tx, found.clone()));
        assert!(forward(&tx, found.clone()), "dropped, not an error");
        let lost = Change::Lost(PeerId([1; 16]));
        let sender = std::thread::spawn({
            let lost = lost.clone();
            move || forward(&tx, lost)
        });
        assert_eq!(rx.recv().unwrap(), found);
        assert_eq!(rx.recv().unwrap(), lost, "the removal waited for room");
        assert!(sender.join().unwrap());
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        assert!(!forward(&tx, found), "receiver gone");
    }

    #[test]
    fn bad_ids_are_rejected() {
        for bad in [
            "",
            "00",
            &HEX[..31],
            &format!("{HEX}0"),
            "zz0102030405060708090a0b0c0d0e0f",
            "é0102030405060708090a0b0c0d0e0",
        ] {
            assert!(parse(&txt(bad, "n", "linux", "1"), &[V4], 1).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn overlong_name_is_truncated_to_64_chars() {
        let long = "é".repeat(200);
        let n = parse(&txt(HEX, &long, "linux", "1"), &[V4], 1).expect("truncated, not rejected");
        assert_eq!(n.name.chars().count(), 64);
    }

    #[test]
    fn control_chars_are_stripped_and_a_missing_or_empty_name_is_unnamed() {
        assert_eq!(
            parse(&txt(HEX, "a\nb\u{7}", "linux", "1"), &[V4], 1).unwrap().name,
            "ab"
        );
        assert_eq!(parse(&txt(HEX, "\n\t", "linux", "1"), &[V4], 1).unwrap().name, "");
        let mut t = good();
        t.remove(1);
        assert_eq!(
            parse(&t, &[V4], 1).unwrap().name,
            "",
            "a closed pairing window announces no name"
        );
    }

    #[test]
    fn invisible_and_direction_changing_characters_are_stripped() {
        // "Work PC" with a right-to-left override, zero-width space and BOM hidden inside.
        let sneaky = "Work\u{202E}\u{200B} PC\u{FEFF}\u{2028}";
        assert_eq!(
            parse(&txt(HEX, sneaky, "linux", "1"), &[V4], 1).unwrap().name,
            "Work PC"
        );
        assert_eq!(
            parse(&txt(HEX, "\u{200D}\u{2066}", "linux", "1"), &[V4], 1)
                .unwrap()
                .name,
            ""
        );
    }

    #[test]
    fn unknown_os_is_rejected() {
        assert!(parse(&txt(HEX, "n", "beos", "1"), &[V4], 1).is_none());
        assert!(parse(&txt(HEX, "n", "MacOS", "1"), &[V4], 1).is_none());
    }

    #[test]
    fn an_announcement_is_checked_without_any_address() {
        let a = parse_txt(&txt(HEX, "a\nb", "linux", "1")).unwrap();
        assert_eq!((a.name.as_str(), a.os), ("ab", Os::Linux));
        assert!(parse_txt(&txt(HEX, "n", "beos", "1")).is_none());
        assert!(parse_txt(&txt(HEX, "n", "linux", "2")).is_none());
        assert!(parse_txt(&txt("zz", "n", "linux", "1")).is_none());
    }

    #[test]
    fn wrong_or_garbled_version_is_rejected() {
        assert!(parse(&txt(HEX, "n", "linux", "2"), &[V4], 1).is_none());
        assert!(parse(&txt(HEX, "n", "linux", "x"), &[V4], 1).is_none());
    }

    #[test]
    fn missing_keys_are_rejected() {
        for skip in [0, 2, 3] {
            let mut t = good();
            t.remove(skip);
            assert!(parse(&t, &[V4], 1).is_none(), "missing key {skip}");
        }
    }

    #[test]
    fn no_addresses_is_rejected() {
        assert!(parse(&good(), &[], 1).is_none());
    }

    #[test]
    fn port_zero_and_loopback_unspecified_or_multicast_addresses_are_rejected() {
        assert!(parse(&good(), &[V4], 0).is_none());
        for bad in ["127.0.0.1", "0.0.0.0", "224.0.0.251"] {
            let bad: Vec<Ipv4Addr> = ipv4_only([bad.parse::<IpAddr>().unwrap()]);
            assert!(parse(&good(), &bad, 9).is_none(), "{bad:?}");
            // A usable address next to a bad one still wins.
            let both: Vec<Ipv4Addr> = bad.into_iter().chain([V4]).collect();
            assert_eq!(*parse(&good(), &both, 9).unwrap().address.ip(), V4);
        }
    }

    #[test]
    fn routable_beats_link_local_but_link_local_beats_nothing() {
        let ll = Ipv4Addr::new(169, 254, 3, 4);
        assert_eq!(*parse(&good(), &[ll, V4], 9).unwrap().address.ip(), V4);
        assert_eq!(*parse(&good(), &[ll], 9).unwrap().address.ip(), ll);
    }

    #[test]
    fn announced_ipv6_addresses_are_dropped() {
        let all = ["fe80::1", "2001:db8::1", "::ffff:192.168.1.7", "192.168.1.7"].map(|a| a.parse::<IpAddr>().unwrap());
        assert_eq!(ipv4_only(all), vec![V4]);
        assert!(parse(&good(), &ipv4_only(["2001:db8::1".parse::<IpAddr>().unwrap()]), 9).is_none());
    }

    #[test]
    fn advertised_name_is_clamped_on_a_char_boundary() {
        assert_eq!(clamp_name("short"), "short");
        let long = "é".repeat(200); // 400 bytes
        let c = clamp_name(&long);
        assert!(c.len() <= MAX_ADVERTISED_NAME_BYTES && c.len() >= MAX_ADVERTISED_NAME_BYTES - 1);
        assert!(c.chars().all(|ch| ch == 'é'));
        assert_eq!(clamp_name(&"x".repeat(300)).len(), MAX_ADVERTISED_NAME_BYTES);
    }

    #[test]
    #[ignore = "starts a real daemon"]
    fn two_starts_share_one_engine() {
        let (a, b) = (Mdns::start().expect("engine"), Mdns::start().expect("engine"));
        assert!(Arc::ptr_eq(&a.0, &b.0));
    }

    #[test]
    #[ignore = "starts a real daemon"]
    fn an_advertiser_announces_one_instance_per_paired_peer_and_a_random_one_while_pairable() {
        let (a, key) = ([1; 32], PairKey::from_bytes([9; 32]));
        let mdns = Mdns::start().expect("engine");
        let adv = Advertiser::start(&mdns, &a, "Loopback Test", Os::Linux, 4433).expect("advertise");
        let own = |n: usize| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let ids: Vec<PeerId> = mdns.0.own.relock().iter().copied().collect();
                if ids.len() == n {
                    return ids;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("never reached {n} announcements");
        };
        own(0);
        let pairable = adv.pairable();
        pairable.keys([key]);
        assert_eq!(own(1), [rid::rid(&key, &a, rid::today())]);
        pairable.set(true);
        let first = own(2)
            .into_iter()
            .find(|id| *id != rid::rid(&key, &a, rid::today()))
            .unwrap();
        pairable.set(false);
        own(1);
        pairable.set(true);
        assert!(!own(2).contains(&first), "a new window, a new random id");
        pairable.keys([]);
        pairable.set(false);
        own(0);
    }

    fn lan() -> Vec<Subnet> {
        vec![(Ipv4Addr::new(192, 168, 1, 20), 24)]
    }

    #[test]
    fn a_tunnel_address_loses_to_one_on_our_lan() {
        let tunnel = Ipv4Addr::new(10, 8, 0, 3);
        assert_eq!(on_our_lan(&[tunnel, V4], &lan()), vec![V4]);
        assert_eq!(
            *parse(&good(), &on_our_lan(&[tunnel, V4], &lan()), 9)
                .unwrap()
                .address
                .ip(),
            V4
        );
    }

    #[test]
    fn without_a_shared_subnet_only_local_ranges_stay() {
        let (a, b) = (Ipv4Addr::new(10, 8, 0, 3), Ipv4Addr::new(100, 64, 0, 9));
        assert_eq!(on_our_lan(&[a, b], &lan()), vec![a, b]);
        assert_eq!(on_our_lan(&[a, b], &[]), vec![a, b], "interfaces unreadable");
        for (ip, ok) in [
            ([100, 127, 0, 1], true),
            ([100, 128, 0, 1], false),
            ([172, 32, 0, 1], false),
            ([8, 8, 8, 8], false),
        ] {
            assert_eq!(!on_our_lan(&[Ipv4Addr::from(ip)], &[]).is_empty(), ok, "{ip:?}");
        }
    }

    #[test]
    fn our_own_addresses_are_never_dialed() {
        let own = lan();
        assert!(on_our_lan(&[own[0].0], &own).is_empty(), "same subnet, but it is us");
        assert_eq!(
            on_our_lan(&[own[0].0, Ipv4Addr::new(192, 168, 1, 21)], &own),
            vec![Ipv4Addr::new(192, 168, 1, 21)]
        );
        let ll = Ipv4Addr::new(169, 254, 3, 3);
        assert!(on_our_lan(&[ll], &[(ll, 16)]).is_empty(), "our own link-local address");
    }

    #[test]
    fn a_public_address_off_our_subnets_is_never_dialed() {
        let public = Ipv4Addr::new(8, 8, 8, 8);
        assert!(on_our_lan(&[public], &lan()).is_empty());
        assert!(on_our_lan(&[public], &[]).is_empty());
        // A public subnet we are actually on is fine.
        assert_eq!(on_our_lan(&[public], &[(Ipv4Addr::new(8, 8, 8, 1), 24)]), vec![public]);
    }

    #[test]
    fn a_subnet_matches_by_prefix_and_link_local_never_does() {
        let ll = Ipv4Addr::new(169, 254, 1, 1);
        let other = Ipv4Addr::new(169, 254, 9, 9);
        assert_eq!(
            on_our_lan(&[other, V4], &[(ll, 16)]),
            vec![other, V4],
            "169.254 is on every link; V4 is a local range"
        );
        assert!(same_subnet(V4, (V4, 32)) && same_subnet(V4, (V4, 0)));
        assert!(!same_subnet(V4, (Ipv4Addr::new(192, 168, 2, 7), 24)));
        // A /0 shifts by the whole width, which must not panic.
        assert!(same_subnet(V4, (Ipv4Addr::new(10, 0, 0, 1), 0)));
    }

    #[test]
    fn a_vpn_is_an_up_tunnel_with_a_real_ipv4_address() {
        let v4 = Ipv4Addr::new(10, 1, 0, 4);
        let ll4 = Ipv4Addr::new(169, 254, 1, 1);
        assert!(is_vpn(true, true, &[ll4, v4]));
        assert!(!is_vpn(true, true, &[ll4]), "idle utun");
        assert!(!is_vpn(true, true, &[Ipv4Addr::LOCALHOST]));
        assert!(!is_vpn(true, true, &[]));
        assert!(!is_vpn(true, false, &[v4]), "down");
        assert!(!is_vpn(false, true, &[v4]), "not a tunnel");
    }

    #[test]
    fn vpn_adapters_are_recognised_by_name() {
        for t in [
            "utun4",
            "tun0",
            "tap0",
            "wg0",
            "ppp0",
            "ipsec0",
            "tailscale0",
            "zt5u4",
            "gpd0",
            "WireGuard Tunnel",
            "ProtonVPN",
            "NordLynx",
        ] {
            assert!(tunnel_name(t), "{t}");
        }
        for l in [
            "en0", "eth0", "wlan0", "wlp3s0", "Ethernet", "Wi-Fi", "bridge0", "docker0",
        ] {
            assert!(!tunnel_name(l), "{l}");
        }
    }

    #[test]
    fn windows_adapters_are_tunnels_by_type_or_description() {
        for (t, d) in [
            (IF_TYPE_PPP, "RAS Async Adapter"),
            (IF_TYPE_TUNNEL, "Teredo Tunneling Pseudo-Interface"),
            (IF_TYPE_PROP_VIRTUAL, "Anything"),
            (6, "WireGuard Tunnel"),
            (6, "Wintun Userspace Tunnel"),
            (6, "TAP-Windows Adapter V9"),
            (6, "OpenVPN Data Channel Offload"),
            (6, "Cisco AnyConnect Secure Mobility Client Virtual Miniport Adapter"),
            (6, "PANGP Virtual Ethernet Adapter Secure"),
            (6, "Fortinet Virtual Ethernet Adapter (NDIS 6.30)"),
            (6, "NordLynx Tunnel"),
            (6, "Tailscale Tunnel"),
            (6, "ZeroTier Virtual Port"),
            (6, "Acme VPN Client"),
        ] {
            assert!(tunnel_adapter(t, d), "{t} {d}");
        }
        for (t, d) in [
            (6, "Intel(R) Ethernet Connection I219-V"),
            (71, "Intel(R) Wi-Fi 6 AX201 160MHz"),
        ] {
            assert!(!tunnel_adapter(t, d), "{t} {d}");
        }
    }
}
