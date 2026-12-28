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
use mdns_sd::{DaemonEvent, IfKind, IfPredicate, ServiceDaemon, ServiceEvent, ServiceInfo};
use overdesk_proto::sync::Relock;
use overdesk_proto::{Os, PROTOCOL_VERSION, PeerId};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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
/// Events buffered between the mDNS thread and the consumer; [`forward_with`] says what happens to
/// more. Shared with the Pro browsers.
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
    /// Every address worth dialing, best first, so `address` is the first. Anyone on the network can
    /// add a forged address to a device's announcement, so an automatic dial that fails tries the next at once.
    pub addresses: Vec<SocketAddrV4>,
    /// When the listener first heard this device, as a count the caller sets (discovery leaves 0),
    /// so the newest can be told when too many are remembered and one has to go.
    pub seen: u64,
}

/// A change in the set of nearby devices; `N` is how a device is described (Pro's own type differs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change<N = Nearby> {
    /// A device appeared or re-announced itself.
    Found(N),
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
    let mut seen = overdesk_proto::sync::Relock::relock(&SEEN);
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
/// there is missed (the same-subnet rule in [`on_our_lan`] still dials its address only after the near ones).
///
/// Extension API used by Overdesk Pro: its own browser judges interfaces the same way. It reads no address.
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
///
/// The [`Advertiser`] replaces a daemon that a flood has filled or keeps from answering. Every stream of
/// the old one then closes, and whoever still wants it browses again on [`Mdns::daemon`].
///
/// shortcut: only an [`Advertiser`] checks for that, so an engine that only browses is never replaced;
/// the app always announces. Count from the browse too if a build ever only browses.
#[derive(Clone)]
pub struct Mdns(Arc<Engine>);

/// The daemon, shut down on drop, whether a [`Browser`] is live on it, and the ids this process
/// announces.
struct Engine {
    /// The daemon thread's handle; locked while it is replaced.
    daemon: Mutex<ServiceDaemon>,
    /// How often the daemon was replaced, so that what was registered on an old one is registered again.
    replacements: std::sync::atomic::AtomicUsize,
    /// The exit answer of a replaced daemon that had not stopped yet; no further replacement while it runs on,
    /// so a lasting flood leaves at most one daemon behind.
    stopping: Mutex<Option<mdns_sd::Receiver<mdns_sd::DaemonStatus>>>,
    /// The live browser's interface selections, made again on a daemon that replaces this one.
    prepared: Mutex<Option<Prepare>>,
    /// Whether a browser is live.
    browsing: std::sync::atomic::AtomicBool,
    /// The ids of our own announcements, so a browser skips what it hears of itself. A withdrawn id
    /// stays until the time given: our own goodbye is heard after it, and must not be taken for a
    /// stranger's.
    own: Mutex<BTreeMap<PeerId, Option<Instant>>>,
}

impl Drop for Engine {
    /// Stops the daemon thread, which closes every event stream.
    fn drop(&mut self) {
        let _ = self.daemon.relock().shutdown();
    }
}

/// What a browser sets up on a daemon before it browses (see [`Browser::start_with`]).
type Prepare = Box<dyn Fn(&ServiceDaemon) -> Result<(), mdns_sd::Error> + Send>;

/// Keeps tunnels and IPv6 off `daemon`: the selections every daemon of the engine starts with.
fn select_interfaces(daemon: &ServiceDaemon) -> Result<(), mdns_sd::Error> {
    daemon.disable_interface(IfKind::Predicate(IfPredicate::new(is_tunnel)))?;
    // IPv6 stays off (no multicast join, no AAAA announced): the open core is IPv4 only.
    daemon.disable_interface(IfKind::IPv6)
}

/// Most records the daemon may cache before it is replaced. mdns-sd caps nothing and keeps an address,
/// service or text record of any name for as long as its sender says, whether or not anyone browses for
/// it, so one host could otherwise take all the memory. Far above what a busy office announces.
const MAX_CACHED: i64 = 8192;

/// Most timers the daemon may hold before it is replaced. It adds two for every repeat of a record it
/// already has and drops them only when due, at a time the sender chooses, so repeating one record grows
/// its memory while the cached count stands still.
const MAX_TIMERS: i64 = 65536;

/// Checks in a row without an answer after which the daemon counts as flooded: one too busy to say
/// what it holds would otherwise never be replaced.
const MAX_MISSED: u8 = 3;

/// How often the daemon is checked.
const CHECK_GAP: Duration = Duration::from_secs(5);

/// The records of all kinds that the daemon's `metrics` count in its cache.
fn cached_records(metrics: &HashMap<String, i64>) -> i64 {
    metrics
        .iter()
        .filter(|(name, _)| name.starts_with("cached-"))
        .map(|(_, count)| *count)
        .sum()
}

/// The timers the daemon's `metrics` count.
fn held_timers(metrics: &HashMap<String, i64>) -> i64 {
    metrics.get("timer").copied().unwrap_or(0)
}

/// Whether the daemon is to be replaced at `now`. It is flooded when its `answer` counts more than
/// [`MAX_CACHED`] cached records or [`MAX_TIMERS`] timers, or when this is the [`MAX_MISSED`]th check in
/// a row without one (`missed` keeps that count); the `last` replacement must be at least [`PURGE_GAP`] old.
fn restart_due(answer: Option<&HashMap<String, i64>>, missed: &mut u8, last: Option<Instant>, now: Instant) -> bool {
    let flooded = match answer {
        Some(metrics) => {
            *missed = 0;
            cached_records(metrics) > MAX_CACHED || held_timers(metrics) > MAX_TIMERS
        }
        None => {
            *missed = missed.saturating_add(1);
            *missed >= MAX_MISSED
        }
    };
    flooded && last.is_none_or(|t| now.duration_since(t) >= PURGE_GAP)
}

impl Mdns {
    /// Starts the engine, with tunnels kept out: not announced on, not listened on, and so not
    /// reported as a network change. A selection, so a tunnel that appears later is excluded too.
    ///
    /// One engine serves the whole process: while any [`Mdns`] is alive, `start` returns a clone of
    /// it, and the daemon shuts down when the last clone drops.
    pub fn start() -> Result<Self, DiscoveryError> {
        static LIVE: std::sync::Mutex<std::sync::Weak<Engine>> = std::sync::Mutex::new(std::sync::Weak::new());
        let mut live = overdesk_proto::sync::Relock::relock(&LIVE);
        if let Some(engine) = live.upgrade() {
            return Ok(Self(engine));
        }
        let daemon = ServiceDaemon::new()?;
        select_interfaces(&daemon)?;
        let engine = Arc::new(Engine {
            daemon: Mutex::new(daemon),
            prepared: Default::default(),
            replacements: Default::default(),
            stopping: Default::default(),
            browsing: Default::default(),
            own: Default::default(),
        });
        *live = Arc::downgrade(&engine);
        Ok(Self(engine))
    }

    /// The daemon as it is now, for browsing or registering a service of its own. Ask again each
    /// time rather than keeping it: a flooded one is replaced.
    pub fn daemon(&self) -> ServiceDaemon {
        self.0.daemon.relock().clone()
    }

    /// Runs `f` on the daemon, which is not replaced until `f` returns.
    fn with_daemon<R>(&self, f: impl FnOnce(&ServiceDaemon) -> R) -> R {
        f(&self.0.daemon.relock())
    }

    /// Shuts the daemon down, which empties its cache and closes its streams, and puts the one `make`
    /// gives in its place, with the same interface selections. The old one is kept if that fails.
    fn replace(&self, make: impl FnOnce() -> Result<ServiceDaemon, mdns_sd::Error>) -> Result<(), mdns_sd::Error> {
        let mut daemon = self.0.daemon.relock();
        let mut stopping = self.0.stopping.relock();
        if stopping
            .as_ref()
            .is_some_and(|r| matches!(r.try_recv(), Err(mdns_sd::TryRecvError::Empty)))
        {
            return Err(mdns_sd::Error::Again);
        }
        *stopping = None;
        let new = make()?;
        let selected = select_interfaces(&new).and_then(|()| {
            self.0
                .prepared
                .relock()
                .as_ref()
                .map_or(Ok(()), |prepare| prepare(&new))
        });
        if let Err(e) = selected {
            let _ = new.shutdown();
            return Err(e);
        }
        // A flood can keep the command queue full; a daemon that never took the command must not be let go.
        let mut stopped = daemon.shutdown();
        for _ in 0..20 {
            if !matches!(stopped, Err(mdns_sd::Error::Again)) {
                break;
            }
            std::thread::sleep(STALE_POLL);
            stopped = daemon.shutdown();
        }
        if let Err(e @ mdns_sd::Error::Again) = stopped {
            let _ = new.shutdown();
            return Err(e);
        }
        // shortcut: mdns-sd reads its sockets until they are empty before it takes a command, so a daemon that a
        // flood keeps busy may not service Exit: it then runs on, with its memory, beside the new one until the
        // flood lets up; `stopping` keeps it to one. Bounding the reads needs a patched mdns-sd, if the owner
        // decides to carry one.
        if let Ok(done) = stopped
            && done
                .recv_timeout(ASK_GAP)
                .is_err_and(|e| e == mdns_sd::RecvTimeoutError::Timeout)
        {
            *stopping = Some(done);
        }
        *daemon = new;
        self.0.replacements.fetch_add(1, SeqCst);
        Ok(())
    }

    /// [`Mdns::replace`]s the daemon if [`restart_due`] says so; `true` if it did, for the caller to
    /// register on the new one at once. `last` is when it was last tried, `missed` the checks in a row
    /// that got no answer.
    fn restart_if_flooded(&self, last: &mut Option<Instant>, missed: &mut u8) -> bool {
        let answer = match self.daemon().get_metrics() {
            Ok(reply) => match reply.recv_timeout(ASK_GAP) {
                Ok(metrics) => Some(metrics),
                Err(mdns_sd::RecvTimeoutError::Timeout) => None,
                Err(_) => return false, // the daemon is gone, not busy
            },
            Err(mdns_sd::Error::Again) => None,
            Err(_) => return false,
        };
        let now = Instant::now();
        if !restart_due(answer.as_ref(), missed, *last, now) {
            return false;
        }
        *last = Some(now);
        static FULL: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();
        FULL.warn_once("too much discovery traffic on this network; starting discovery over");
        self.replace(ServiceDaemon::new)
            .inspect(|()| *missed = 0) // the new daemon has missed nothing
            .inspect_err(|e| overdesk_proto::log::warn(format_args!("could not restart discovery: {e}")))
            .is_ok()
    }

    /// Whether `id` is one of this process's own announcements, which a browser must not list.
    pub fn is_own(&self, id: &PeerId) -> bool {
        self.0
            .own
            .relock()
            .get(id)
            .is_some_and(|until| until.is_none_or(|t| Instant::now() < t))
    }

    /// Stops listing `id` as ours once its goodbye has had time to loop back.
    fn withdraw(&self, id: PeerId) {
        let now = Instant::now();
        let mut own = self.0.own.relock();
        own.retain(|_, until| until.is_none_or(|t| now < t));
        own.insert(id, Some(now + GOODBYE_GRACE + Duration::from_secs(1)));
    }
}

/// How long a read of [`own_subnets`] is reused; the scan is a system call per interface.
const SUBNET_TTL: Duration = Duration::from_secs(5);

/// An address and prefix length of one of our own LAN interfaces.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub type Subnet = (Ipv4Addr, u8);

/// Our own IPv4 interface subnets right now; empty when they cannot be read. A VPN tunnel is
/// kept as its address alone (/32), so [`on_our_lan`] never dials it yet nothing counts as near it.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn own_subnets() -> Vec<Subnet> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .filter(|i| i.is_oper_up() && !i.is_loopback())
        .filter_map(|i| match &i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, if is_tunnel(i) { 32 } else { a.prefixlen })),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

/// Whether `a` and `b` share their first `prefix` bits; link-local addresses never count, as
/// every link has the same 169.254/16, and nor does a /0 (some virtual adapters report one), which
/// would make every address, public ones too, near.
fn same_subnet(a: Ipv4Addr, (b, prefix): Subnet) -> bool {
    let prefix = prefix.min(32);
    prefix > 0 && !a.is_link_local() && (u32::from(a) ^ u32::from(b)) >> (32 - prefix) == 0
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

/// Whether a VPN tunnel is up on this computer now: an up tunnel holding a routable-looking IPv4
/// address; `false` when the interfaces cannot be read. Why not link-local: macOS always has idle
/// utun0..utun7 with only link-local addresses, and a real VPN tunnel gets an IPv4 (only the VPN's
/// utun8 had `10.1.0.4` here).
pub fn vpn_active() -> bool {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .any(|i| match i.ip() {
            IpAddr::V4(a) => is_tunnel(i) && i.is_oper_up() && !a.is_loopback() && !a.is_link_local(),
            IpAddr::V6(_) => false,
        })
}

/// Private, link-local or carrier-grade NAT (100.64/10): addresses a LAN peer can have. Shared with the Pro browsers.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn local_range(a: Ipv4Addr) -> bool {
    a.is_private() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64)
}

/// The announced addresses worth dialing: those on a subnet of `own` first (a tunnel address never
/// is), then local-range ones (private, link-local, carrier NAT), which keeps networks that relay
/// announcements between subnets working; the lowest first within each, so the order does not change
/// between announcements. A forged address on our subnet then costs one failed dial and never hides
/// the real relayed one. Never one of our own addresses: a forged announcement could aim a dial at
/// this device. Never a public address off our subnets.
///
/// Extension API used by Overdesk Pro: Overdesk Pro's phone app hears announcements through its own system's
/// browser and picks where to dial by the same rule.
#[doc(hidden)]
pub fn on_our_lan(addrs: &[Ipv4Addr], own: &[Subnet]) -> Vec<Ipv4Addr> {
    let near = |a: &Ipv4Addr| own.iter().any(|s| same_subnet(*a, *s));
    let mut lan: Vec<Ipv4Addr> = addrs
        .iter()
        .copied()
        .filter(|a| own.iter().all(|(ip, _)| ip != a) && (near(a) || local_range(*a)))
        .collect();
    lan.sort_unstable_by_key(|a| (!near(a), *a));
    lan
}

/// `addrs` in the order to dial them: link-local ones last, otherwise in the order given (the order
/// [`on_our_lan`] chose). Each address once.
fn by_preference(mut addrs: Vec<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut seen = std::collections::HashSet::new();
    addrs.retain(|a| seen.insert(*a));
    addrs.sort_by_key(Ipv4Addr::is_link_local);
    addrs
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
///
/// Extension API used by Overdesk Pro.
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
///
/// Extension API used by Overdesk Pro.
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

/// Most addresses kept from one announcement. Anyone on the network can add addresses to it, so
/// this caps the memory and work each one costs. Extension API used by Overdesk Pro, whose own
/// announcements keep the same cap.
#[doc(hidden)]
pub const MAX_ANNOUNCED_ADDRESSES: usize = 64;

/// Keeps at most `max` of `items`, chosen at random and in their original order. A fresh key each
/// time: a forger cannot choose which stay, and one that was dropped has the same chance again at
/// the next announcement.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn keep_random<T: std::hash::Hash>(items: Vec<T>, max: usize) -> Vec<T> {
    if items.len() <= max {
        return items;
    }
    let key = std::hash::RandomState::new();
    let mut kept: Vec<(usize, T)> = items.into_iter().enumerate().collect();
    kept.sort_unstable_by_key(|(_, a)| std::hash::BuildHasher::hash_one(&key, a));
    kept.truncate(max);
    // Back in the order to dial, so the same-subnet ones kept still come first.
    kept.sort_unstable_by_key(|(i, _)| *i);
    kept.into_iter().map(|(_, a)| a).collect()
}

/// Validates one announcement. `txt` holds the TXT key/value pairs, `addrs` the resolved
/// addresses and `port` the service port. Over [`MAX_ANNOUNCED_ADDRESSES`], a random choice of
/// that many is kept, drawn again for each announcement.
///
/// Returns `None` when [`parse_txt`] does, or there is no usable address (loopback, unspecified
/// and multicast ones are ignored) or the port is 0.
fn parse(txt: &[(&str, &str)], addrs: &[Ipv4Addr], port: u16) -> Option<Nearby> {
    let Announced { id, name, os } = parse_txt(txt)?;
    // The address is unauthenticated: never aim a dial at port 0 or at this host itself.
    if port == 0 {
        return None;
    }
    let usable = addrs
        .iter()
        .copied()
        .filter(|a| !(a.is_loopback() || a.is_unspecified() || a.is_multicast()))
        .collect();
    let ips = keep_random(by_preference(usable), MAX_ANNOUNCED_ADDRESSES);
    let addresses: Vec<SocketAddrV4> = ips.into_iter().map(|ip| SocketAddrV4::new(ip, port)).collect();
    Some(Nearby {
        id,
        name,
        os,
        address: *addresses.first()?,
        addresses,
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

/// The longest the announcement and the browse go without a look at the clock, so a day that turned
/// while the computer slept, or a date put right, is noticed within this. Nothing is sent unless an id
/// changed or the date jumped ([`Holds::jumped`]).
const RECHECK: Duration = Duration::from_secs(600);

/// The longest a dropped [`Advertiser`] waits for its goodbyes, all of them together, to be sent.
const GOODBYE_WAIT: Duration = Duration::from_millis(200);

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
    /// The engine's count of replaced daemons when `up` was registered.
    on: usize,
}

impl Live {
    /// Makes the registered instances the ones wanted now: new ones go out before the goodbye of the
    /// ones they replace, so a listener that knows this device never sees it gone. Returns what the
    /// daemon answers on once it has sent each goodbye, for a caller that must not end before that, and
    /// whether the daemon's queue was full for any of it, so the caller tries again soon.
    fn sync(&mut self) -> (Vec<mdns_sd::Receiver<mdns_sd::UnregisterStatus>>, bool) {
        let daemon = self.mdns.daemon();
        self.sync_with(|full| daemon.unregister(full))
    }

    /// [`Live::sync`] with the daemon's `unregister` passed in, so a test can make its queue full.
    fn sync_with(
        &mut self,
        unregister: impl Fn(&str) -> Result<mdns_sd::Receiver<mdns_sd::UnregisterStatus>, mdns_sd::Error>,
    ) -> (Vec<mdns_sd::Receiver<mdns_sd::UnregisterStatus>>, bool) {
        let on = self.mdns.0.replacements.load(SeqCst);
        if on != self.on {
            self.on = on;
            self.up.clear(); // the old daemon's registrations went with it
        }
        let day = rid::today();
        let mut want: BTreeMap<PeerId, bool> = self
            .keys
            .iter()
            .take(MAX_ANNOUNCED)
            .map(|key| (rid::rid(key, &self.ann.fp, day), false))
            .collect();
        want.extend(self.pairing.map(|id| (id, true)));
        let mut again = false;
        for (id, named) in &want {
            if self.up.contains_key(id) {
                continue;
            }
            // Own before registered: the browser must never hear our own instance as a stranger's.
            self.mdns.0.own.relock().insert(*id, None);
            match self.ann.register(&self.mdns, *id, *named) {
                Ok(full) => {
                    self.up.insert(*id, full);
                }
                Err(e) => {
                    // Only a full queue passes; any other refusal would fail again on each retry.
                    again |= matches!(e, DiscoveryError::Mdns(mdns_sd::Error::Again));
                    self.mdns.0.own.relock().remove(id);
                    overdesk_proto::log::warn(format_args!("could not update the announcement: {e}"));
                }
            }
        }
        let mut goodbyes = Vec::new();
        self.up.retain(|id, full| {
            if want.contains_key(id) {
                return true;
            }
            match unregister(full) {
                Ok(sent) => goodbyes.push(sent),
                // A full queue took nothing: kept, so the next sync withdraws it. No other error passes with a retry.
                Err(mdns_sd::Error::Again) => {
                    again = true;
                    return true;
                }
                Err(_) => {}
            }
            self.mdns.withdraw(*id);
            false
        });
        (goodbyes, again)
    }
}

/// Publishes this device on the LAN until dropped: one instance per paired peer (see
/// [`Pairable::keys`]), each under an id only that peer can recognise, and while the pairing window is
/// open (see [`Pairable::set`]) one with its name under a random id. Nothing while there is neither.
/// A thread re-announces when the UTC day changes.
pub struct Advertiser {
    /// Sends the thread its messages.
    tx: mpsc::Sender<Msg>,
    /// The thread that keeps the announcement current, joined on drop, which waits for the goodbyes to
    /// be sent, at most [`GOODBYE_WAIT`].
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Advertiser {
    /// Starts advertising this device (certificate fingerprint `fp`) on `port`, with TXT records `id`,
    /// `os` and `v` (and `name` on the pairing instance). Addresses are taken from the host's
    /// interfaces automatically. Nothing is announced until the [`Pairable`] says to; a registration
    /// the daemon refuses is logged on the advertiser's thread.
    pub fn start(mdns: &Mdns, fp: &Fingerprint, name: &str, os: Os, port: u16) -> Self {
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
            on: 0,
        };
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            // When the next look at the clock is due, when the daemon was last checked and when it was last
            // replaced.
            let (mut due, mut counted, mut replaced) = (Instant::now() + RECHECK, Instant::now(), None);
            let mut missed = 0; // checks in a row the daemon did not answer
            loop {
                let msg = rx.recv_timeout(CHECK_GAP.min(due.saturating_duration_since(Instant::now())));
                let mut restarted = false;
                if counted.elapsed() >= CHECK_GAP {
                    counted = Instant::now();
                    restarted = live.mdns.restart_if_flooded(&mut replaced, &mut missed);
                }
                match msg {
                    Ok(Msg::Named(open)) if open != live.pairing.is_some() => {
                        // A fresh random id for the pairing instance; none if the RNG fails (never a weaker id).
                        live.pairing = if open {
                            crate::secrets::random().map(PeerId)
                        } else {
                            None
                        };
                    }
                    Ok(Msg::Keys(keys)) if keys != live.keys => live.keys = keys,
                    // Nothing changed, but the sync still looks at the clock: steady messages must not
                    // hold off the day's new ids by restarting the wait.
                    Ok(Msg::Named(_) | Msg::Keys(_)) => {}
                    Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) if !restarted && Instant::now() < due => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                // A full daemon queue is tried again soon, not at the next recheck.
                due = Instant::now() + if live.sync().1 { ASK_GAP } else { RECHECK };
            }
            (live.keys, live.pairing) = (BTreeSet::new(), None);
            // The daemon has its own thread, and the process may end as soon as this one does.
            let deadline = Instant::now() + GOODBYE_WAIT;
            for sent in live.sync().0 {
                let _ = sent.recv_deadline(deadline);
            }
        });
        Self {
            tx,
            thread: Some(thread),
        }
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
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
    }
}

/// How long a goodbye is held while the devices are asked again; a real departure is reported this late.
const GOODBYE_GRACE: Duration = Duration::from_secs(3);
/// Most goodbyes heard that are held at once. A further one is ignored (neither held nor reported): under a flood a
/// gone device may linger until a later removal or announcement, but a present one is never hidden.
const MAX_HELD: usize = 32;
/// How long a device heard before the daemon's cache was emptied has to answer the new browse. The browse
/// asks at 0, 1, 3 and 7 s (mdns-sd doubles the gap), so one lost answer does not drop a device that is there.
const DOUBT_GRACE: Duration = Duration::from_secs(10);

/// Distinct announced instances after which the daemon's cache is emptied: honest networks hold a few
/// devices, and mdns-sd caps nothing, so one host announcing endless names would grow every browser's memory.
const MAX_INSTANCES: usize = 1024;

/// The least time between two such emptyings, so a flood that goes on costs one browse start per interval.
const PURGE_GAP: Duration = Duration::from_secs(30);
/// Least time between two browse queries; one query asks every device, so a flood of goodbyes costs
/// one per interval, not one each.
const ASK_GAP: Duration = Duration::from_secs(1);

/// How long a replaced browse stream is waited on before the current one is looked at.
const STALE_POLL: Duration = Duration::from_millis(50);

/// Goodbyes waiting out their grace, and when the devices are to be asked again.
#[derive(Default)]
struct Holds {
    /// Held goodbyes by id, each with the time it falls due: at most [`MAX_HELD`] heard ones, and after a
    /// restart one for everything in `known`.
    held: BTreeMap<PeerId, Instant>,
    /// The ids passed on as found and not yet as gone. An emptied cache brings no goodbye for them, so
    /// a restart holds one for each.
    ///
    /// shortcut: at most [`MAX_INSTANCES`], so a device first heard when a flood has filled the set is not
    /// reported gone after a restart; count what the consumer still lists if that ever matters.
    known: BTreeSet<PeerId>,
    /// When the last browse query went out.
    asked: Option<Instant>,
    /// When the next one is due, set by a goodbye that arrived after the last query was sent (the
    /// device's answer to that one would have been suppressed by what we had cached).
    ask_at: Option<Instant>,
    /// The UTC day of the last look at the clock that found no jump, or of the last browse.
    day: Option<u32>,
}

impl Holds {
    /// Holds a goodbye for `id` heard at `now`, and schedules a query if none is due yet (never sooner
    /// than [`ASK_GAP`] after the last), so the device can answer it. One already held keeps its
    /// earlier deadline, and one beyond [`MAX_HELD`] is ignored.
    fn hold(&mut self, id: PeerId, now: Instant) {
        if self.held.contains_key(&id) || self.held.len() >= MAX_HELD {
            return;
        }
        self.held.insert(id, now + GOODBYE_GRACE);
        let at = self.asked.map_or(now, |last| now.max(last + ASK_GAP));
        self.ask_at.get_or_insert(at);
    }

    /// Notes that `id` announced: it is present, so a goodbye held for it was not its own.
    fn present(&mut self, id: &PeerId) {
        self.held.remove(id);
    }

    /// Notes that `id` was passed on as found.
    fn found(&mut self, id: PeerId) {
        if self.known.len() < MAX_INSTANCES {
            self.known.insert(id);
        }
    }

    /// Takes the goodbyes due at `now`: nobody answered, so these devices are gone.
    fn due(&mut self, now: Instant) -> Vec<PeerId> {
        let gone: Vec<PeerId> = self
            .held
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in &gone {
            self.held.remove(id);
            self.known.remove(id);
        }
        gone
    }

    /// Whether the devices are to be asked now; if so, notes that they were.
    fn ask(&mut self, now: Instant) -> bool {
        let due = self.ask_at.is_some_and(|at| at <= now) && !self.held.is_empty();
        if due {
            (self.asked, self.ask_at) = (Some(now), None);
        } else if self.held.is_empty() {
            self.ask_at = None;
        }
        due
    }

    /// Whether the date moved by more than a day since the last look: it was wrong before, so a paired
    /// device's id may have been taken for a stranger's, and the daemon does not report an unchanged
    /// announcement again unless a new browse replays its cache. True until a browse went out and `day`
    /// was set. A midnight is no jump: tomorrow's ids are recognised already.
    fn jumped(&mut self, today: u32) -> bool {
        let jumped = self.day.is_some_and(|day| day.abs_diff(today) > 1);
        if !jumped {
            self.day = Some(today);
        }
        jumped
    }

    /// Notes that the browse is being started over at `now`, after its stream closed with events lost:
    /// the answers may have been among them, so everything held gets its full grace again, and the new
    /// browse is the query due. The cache may have been emptied with it, so every device known is held
    /// too, for [`DOUBT_GRACE`]: one that left without a goodbye would otherwise never be reported.
    fn restarted(&mut self, now: Instant) {
        self.held.values_mut().for_each(|at| *at = now + GOODBYE_GRACE);
        self.held.extend(self.known.iter().map(|id| (*id, now + DOUBT_GRACE)));
        (self.asked, self.ask_at) = (Some(now), None);
    }

    /// When something next needs doing (a goodbye falls due, or a query is to go out); `None` with
    /// nothing held.
    fn next(&self) -> Option<Instant> {
        self.held.values().chain(self.ask_at.iter()).min().copied()
    }
}

/// Serialises starting a new browse with stopping one. mdns-sd keeps one querier per service type, so a
/// browse started by an old browser's thread after the browser dropped (and a new one began) would take
/// the new one's events: the thread browses, and the drop stops, only while holding the lock.
#[derive(Default)]
pub(crate) struct BrowseGate {
    /// Set once the browser dropped; also ends the network watch.
    stop: Arc<AtomicBool>,
    /// Held across the check of `stop` and the browse, and across setting it and stopping the browse.
    lock: Mutex<()>,
}

impl BrowseGate {
    /// The flag [`watch_network`] ends on.
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// Browses for [`SERVICE`] again; `None` once the browser dropped.
    ///
    /// # Errors
    ///
    /// [`mdns_sd::Error`] if the daemon is too busy to take the browse, or has shut down.
    fn rebrowse(&self, daemon: &ServiceDaemon) -> Result<Option<mdns_sd::Receiver<ServiceEvent>>, mdns_sd::Error> {
        let _held = self.lock.relock();
        if self.stop.load(SeqCst) {
            Ok(None)
        } else {
            daemon.browse(SERVICE).map(Some)
        }
    }

    /// Empties the daemon's cache of [`SERVICE`] after an overflow or a flood of names. The cache has no size limit and a new
    /// browse replays all of it at once, so one too full for a stream would close every later browse, for
    /// as long as the sender of its records chose. The daemon empties it only when it stops a browse that
    /// is still live, so one is started and stopped, and its stream read as fast as the replay fills it.
    /// Should that overflow too, the next browse does as well and leads back here.
    ///
    /// shortcut: this races the daemon's replay, and the daemon wins more often the more is cached (on an
    /// M-series Mac, about half the time with 3,000 devices and nearly always with 10,000), so a large
    /// enough cache still is never emptied here and waits for the daemon to be replaced ([`MAX_CACHED`]);
    /// upgrade once mdns-sd can cap its cache or empty it on request.
    ///
    /// Only for after an overflow or a flood of names: mdns-sd then reports no removal for what it dropped, so the
    /// caller asks after the devices itself ([`Holds::restarted`]).
    fn flush(&self, daemon: &ServiceDaemon) {
        let held = self.lock.relock();
        if self.stop.load(SeqCst) {
            return;
        }
        // A daemon too busy for either command is left to the browse that follows, which replaces this one.
        let Ok(replay) = daemon.browse(SERVICE) else { return };
        if daemon.stop_browse(SERVICE).is_err() {
            return;
        }
        drop(held); // a browser being dropped need not wait for the replay
        // The daemon disconnects the stream; the timeout is for one that shut down with the browse unread.
        while replay.recv_timeout(ASK_GAP).is_ok() {}
    }

    /// Marks the browser dropped and stops the browse; no later [`Self::rebrowse`] starts one.
    pub(crate) fn close(&self, daemon: &ServiceDaemon) {
        let _held = self.lock.relock();
        self.stop.store(true, SeqCst);
        let _ = daemon.stop_browse(SERVICE);
    }
}

/// `current`, unless the replaced `stale` stream has an older event: that one is returned and
/// `current` is parked in `later`.
fn older_first<T>(stale: &Option<mdns_sd::Receiver<T>>, current: T, later: &mut Option<T>) -> T {
    match stale.as_ref().and_then(|s| s.try_recv().ok()) {
        Some(older) => {
            *later = Some(current);
            older
        }
        None => current,
    }
}

/// The next event of the browse: what the replaced `stale` stream still holds comes first (a short
/// wait, so the current stream and the deadlines are not stalled), and `stale` is dropped once it
/// disconnects. Then the current `events` are waited for until `due`. `Ok(None)` when nothing came;
/// `Err` when `events` closed. A current event taken while a stale one arrived meanwhile is left in
/// `later`, so the stale one is still handled first.
fn next_event<T>(
    stale: &mut Option<mdns_sd::Receiver<T>>,
    events: &mdns_sd::Receiver<T>,
    due: Instant,
    later: &mut Option<T>,
) -> Result<Option<T>, ()> {
    if let Some(parked) = later.take() {
        // Any further stale event still goes before the parked one.
        return Ok(Some(older_first(stale, parked, later)));
    }
    match stale.as_ref().map(|s| s.recv_timeout(STALE_POLL)) {
        Some(Ok(event)) => return Ok(Some(event)),
        Some(Err(mdns_sd::RecvTimeoutError::Timeout)) => {
            let Ok(current) = events.try_recv() else {
                return Ok(None);
            };
            return Ok(Some(older_first(stale, current, later)));
        }
        _ => *stale = None,
    }
    match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
        Ok(event) => Ok(Some(event)),
        Err(mdns_sd::RecvTimeoutError::Timeout) => Ok(None),
        Err(_) => Err(()),
    }
}

/// The id in the name of an announced instance, which an honest device names by the hex of its TXT `id`.
/// Only the first 32 characters count: after a name conflict mdns-sd renames one to `<hex> (2)`.
fn instance_id(fullname: &str) -> Option<PeerId> {
    fullname.get(..32).and_then(PeerId::from_hex)
}

/// Counts `event`'s instance in `seen` (a removal drops it); `true` once more than [`MAX_INSTANCES`] are
/// counted, when `seen` is emptied to start the count again.
fn crowded(seen: &mut HashSet<String>, event: &ServiceEvent) -> bool {
    match event {
        ServiceEvent::ServiceFound(_, name) => seen.insert(name.clone()),
        ServiceEvent::ServiceResolved(svc) => seen.insert(svc.fullname.clone()),
        ServiceEvent::ServiceRemoved(_, name) => {
            seen.remove(name);
            return false;
        }
        _ => return false,
    };
    let full = seen.len() > MAX_INSTANCES;
    if full {
        seen.clear();
    }
    full
}

/// Runs the thread that turns the browse `events` into changes on `tx`, shared with the Pro browser.
/// `map` turns an event other than a removal into a change, which waits for room in a full queue;
/// `is_own` says which ids are this process's own announcements; `lost` makes the change for a gone
/// device. An announcement whose TXT `id` is not its instance's ([`instance_id`]) is dropped: a goodbye
/// names only the instance, so that device could never be reported gone.
///
/// A goodbye is unsigned and the id public, so any host could forge one: every goodbye is held
/// for [`GOODBYE_GRACE`] while the daemon browses again (the record is already dropped, and a present
/// device answers), and reported only if the device did not announce meanwhile. At most
/// [`MAX_HELD`] are held; more are ignored. `gate` is the browser's, to end it safely. The thread ends
/// when the browser drops, the daemon shuts down or the receiver drops, and while nothing is held wakes
/// only every [`RECHECK`], to browse again if the date jumped ([`Holds::jumped`]).
/// mdns-sd also closes a stream that falls too far behind (a flood of announcements, or a consumer too
/// slow to make room); the browse is then started over after [`ASK_GAP`], with the daemon's cache emptied
/// ([`BrowseGate::flush`]). The same is done, at most every [`PURGE_GAP`], when more than
/// [`MAX_INSTANCES`] distinct instances were announced: the cache grows with every name a host makes up.
///
/// A daemon replaced for a flood ([`Mdns::replace`]) closes the stream too, and the browse starts
/// over on the new one the same way. Either way every device passed on as found that does not announce
/// again within [`DOUBT_GRACE`] is reported gone.
///
/// shortcut: between two emptyings or replacements the cache still holds what was announced, up to what
/// [`PURGE_GAP`] lets a host send; upgrade once mdns-sd can cap its cache.
fn forward_browse<T: Send + 'static>(
    mdns: Mdns,
    gate: Arc<BrowseGate>,
    events: mdns_sd::Receiver<ServiceEvent>,
    tx: mpsc::SyncSender<T>,
    is_own: impl Fn(&PeerId) -> bool + Send + 'static,
    lost: fn(PeerId) -> T,
    mut map: impl FnMut(ServiceEvent) -> Option<T> + Send + 'static,
) {
    std::thread::spawn(move || {
        let (mut events, mut stale, mut holds) = (events, None::<mdns_sd::Receiver<ServiceEvent>>, Holds::default());
        let mut later = None; // a current event taken ahead of a replaced stream's newer one
        let (mut seen, mut purged) = (HashSet::new(), None::<Instant>);
        loop {
            let now = Instant::now();
            for id in holds.due(now) {
                if !forward_with(&tx, lost(id), false) {
                    return; // receiver dropped
                }
            }
            let today = rid::today();
            // A replaced stream is read until the daemon disconnects it (it does so once it handles the
            // new browse), and only then may another browse replace the current one (a pending ask
            // waits), so no stream is dropped with events still in it.
            if stale.is_none() && (holds.ask(now) || holds.jumped(today)) {
                match mdns.with_daemon(|d| gate.rebrowse(d)) {
                    Ok(Some(next)) => {
                        stale = Some(std::mem::replace(&mut events, next));
                        holds.day = Some(today);
                    }
                    _ => holds.ask_at = Some(now + ASK_GAP), // no query went out: asked again well before the goodbyes fall due
                }
            }
            let event = match next_event(&mut stale, &events, holds.next().unwrap_or(now + RECHECK), &mut later) {
                Ok(Some(event)) => event,
                Ok(None) => continue,
                Err(()) if gate.stop.load(SeqCst) => break,
                Err(()) => {
                    // The wait comes first, so that a flood that goes on costs one attempt per interval.
                    std::thread::sleep(ASK_GAP);
                    gate.flush(&mdns.daemon());
                    holds.restarted(Instant::now());
                    match mdns.with_daemon(|d| gate.rebrowse(d)) {
                        Ok(Some(next)) => {
                            static OVERFLOWED: overdesk_proto::log::Latch = overdesk_proto::log::Latch::new();
                            OVERFLOWED.warn_once(
                                "too many announcements on this network at once; looking for nearby devices again",
                            );
                            events = next;
                        }
                        Ok(None) | Err(mdns_sd::Error::DaemonShutdown) => break,
                        Err(_) => {} // busy: the closed stream leads back here
                    }
                    continue;
                }
            };
            if crowded(&mut seen, &event) && purged.is_none_or(|t| t.elapsed() >= PURGE_GAP) {
                purged = Some(Instant::now());
                gate.flush(&mdns.daemon());
                holds.restarted(Instant::now());
                match mdns.with_daemon(|d| gate.rebrowse(d)) {
                    Ok(Some(next)) => events = next,
                    Ok(None) | Err(mdns_sd::Error::DaemonShutdown) => break,
                    Err(_) => {} // busy: the stopped stream closes and leads to the restart above
                }
            }
            let change = match event {
                // The instance name holds the id (checked below when it was announced), so removal needs no cached state.
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    if let Some(id) = instance_id(&fullname).filter(|id| !is_own(id)) {
                        holds.hold(id, Instant::now());
                    }
                    None
                }
                ServiceEvent::ServiceResolved(ref svc) => {
                    let announced = svc
                        .txt_properties
                        .iter()
                        .find(|p| p.key() == "id")
                        .and_then(|p| PeerId::from_hex(p.val_str()));
                    // Our own and mismatched announcements are dropped before any further work.
                    match announced.filter(|id| instance_id(&svc.fullname) == Some(*id) && !is_own(id)) {
                        Some(id) => {
                            holds.present(&id);
                            let change = map(event);
                            if change.is_some() {
                                holds.found(id);
                            }
                            change
                        }
                        None => None,
                    }
                }
                event => map(event),
            };
            if change.is_some_and(|c| !forward_with(&tx, c, false)) {
                break; // receiver dropped
            }
        }
    });
}

/// Listens for other Overdesk devices until dropped.
pub struct Browser {
    /// The shared mDNS engine; ending the browse ends the event thread.
    mdns: Mdns,
    /// Ends the browse and the network watch thread on drop.
    gate: Arc<BrowseGate>,
}

impl Browser {
    /// Starts browsing for [`SERVICE`]. Devices other than this process's own announcements
    /// ([`Mdns::is_own`]) that pass validation are reported on the returned channel under the id they
    /// announced (see [`rid::Rids`] for mapping it to a paired device). A goodbye is unsigned, so a removal
    /// is reported only when the device does not answer a fresh query within a few seconds; the same goes for
    /// every device found, when discovery has had to start over. After the `Browser` drops,
    /// the channel closes once its network watch ends too: at the next network change, or at once
    /// when the engine shuts down (the last [`Mdns`] clone dropped).
    ///
    /// # Errors
    ///
    /// [`DiscoveryError::BrowserRunning`] if another `Browser` is live on `mdns` (one at a time);
    /// [`DiscoveryError::Mdns`] if the daemon refuses.
    pub fn start(mdns: &Mdns) -> Result<(Self, mpsc::Receiver<Change>), DiscoveryError> {
        let mut subnets = (None::<Instant>, Vec::new());
        Self::start_with(
            mdns,
            || Change::NetworkChanged,
            Change::Lost,
            |_| Ok(()),
            move |event| {
                let ServiceEvent::ServiceResolved(svc) = event else {
                    return None;
                };
                let txt: Vec<(&str, &str)> = svc.txt_properties.iter().map(|p| (p.key(), p.val_str())).collect();
                let addrs = ipv4_only(svc.addresses.iter().map(|a| a.to_ip_addr()));
                // Our own and unidentifiable announcements are dropped before the interface scan.
                if subnets.0.is_none_or(|t| t.elapsed() > SUBNET_TTL) {
                    subnets = (Some(Instant::now()), own_subnets());
                }
                parse(&txt, &on_our_lan(&addrs, &subnets.1), svc.port).map(Change::Found)
            },
        )
    }

    /// [`Browser::start`] for a browser with its own kind of change `T` (Overdesk Pro's): `changed` and `lost` make the network-change and goodbye changes, `prepare` sets
    /// the daemon up before the browse (an error ends the start; a daemon that replaces it is set up the
    /// same way), and `map` turns an announcement into
    /// a change. Same errors and one-at-a-time rule as `start`.
    #[doc(hidden)]
    pub fn start_with<T: Send + 'static>(
        mdns: &Mdns,
        changed: fn() -> T,
        lost: fn(PeerId) -> T,
        prepare: impl Fn(&ServiceDaemon) -> Result<(), mdns_sd::Error> + Send + 'static,
        map: impl FnMut(ServiceEvent) -> Option<T> + Send + 'static,
    ) -> Result<(Self, mpsc::Receiver<T>), DiscoveryError> {
        Self::start_watching(mdns, changed, lost, prepare, map, watch_network)
    }

    /// [`Browser::start_with`] with the network watch started by `watch` ([`watch_network`]), so a
    /// test can have it refused.
    fn start_watching<T: Send + 'static>(
        mdns: &Mdns,
        changed: fn() -> T,
        lost: fn(PeerId) -> T,
        prepare: impl Fn(&ServiceDaemon) -> Result<(), mdns_sd::Error> + Send + 'static,
        map: impl FnMut(ServiceEvent) -> Option<T> + Send + 'static,
        watch: Watch<T>,
    ) -> Result<(Self, mpsc::Receiver<T>), DiscoveryError> {
        if mdns.0.browsing.swap(true, SeqCst) {
            return Err(DiscoveryError::BrowserRunning);
        }
        let daemon = mdns.daemon();
        let events = prepare(&daemon)
            .and_then(|()| daemon.browse(SERVICE))
            .inspect_err(|_| mdns.0.browsing.store(false, SeqCst))?;
        // Bounded: a flood of announcements must not grow memory while the UI is slow.
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
        let gate = Arc::new(BrowseGate::default());
        if let Err(e) = watch(mdns, tx.clone(), changed, gate.flag()) {
            let _ = daemon.stop_browse(SERVICE);
            mdns.0.browsing.store(false, SeqCst);
            return Err(e.into());
        }
        *mdns.0.prepared.relock() = Some(Box::new(prepare));
        let own = mdns.clone();
        forward_browse(
            mdns.clone(),
            gate.clone(),
            events,
            tx,
            move |id| own.is_own(id),
            lost,
            map,
        );
        Ok((
            Self {
                mdns: mdns.clone(),
                gate,
            },
            rx,
        ))
    }
}

/// What starts a browser's network watch: [`watch_network`], or a test's stand-in.
type Watch<T> = fn(&Mdns, mpsc::SyncSender<T>, fn() -> T, Arc<AtomicBool>) -> Result<(), mdns_sd::Error>;

/// Passes `change` on; `false` once the receiver is gone. A `lossy` change (a network
/// change, which only makes a redial come sooner) is dropped on a full queue. Any other waits for room:
/// the daemon reports a removal once, and an announcement not again until it changes. Shared with the
/// Pro adapters.
///
/// Extension API used by Overdesk Pro.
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
/// `stop` is set, when the receiver drops, or when the daemon shuts down for good: a replaced daemon is
/// watched in turn (a blocking wait: no idle wakeups).
///
/// # Errors
///
/// [`mdns_sd::Error`] if the daemon refuses to be monitored.
pub(crate) fn watch_network<T: Send + 'static>(
    mdns: &Mdns,
    tx: mpsc::SyncSender<T>,
    changed: fn() -> T,
    stop: Arc<AtomicBool>,
) -> Result<(), mdns_sd::Error> {
    let mut monitor = mdns.daemon().monitor()?;
    // Weak: a thread waiting for events must not keep the engine alive.
    let engine = Arc::downgrade(&mdns.0);
    std::thread::spawn(move || {
        loop {
            while let Ok(event) = monitor.recv() {
                if stop.load(SeqCst) {
                    return;
                }
                if matches!(event, DaemonEvent::IpAdd(_) | DaemonEvent::IpDel(_)) && !forward_with(&tx, changed(), true)
                {
                    return;
                }
            }
            // Closed: the daemon was replaced, or it shut down, which refuses a new monitor.
            let Some(next) = engine.upgrade().and_then(|e| Mdns(e).daemon().monitor().ok()) else {
                return;
            };
            monitor = next;
        }
    });
    Ok(())
}

impl Drop for Browser {
    /// Stops the browse, which closes the event stream and ends the event thread, and the network
    /// watch; the shared engine keeps running for the others.
    fn drop(&mut self) {
        self.mdns.with_daemon(|d| self.gate.close(d));
        self.mdns.0.browsing.store(false, SeqCst);
    }
}

#[cfg(test)]
mod tests;
