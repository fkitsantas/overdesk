// SPDX-License-Identifier: AGPL-3.0-only
//! Who is served this device's real certificate: a dialer that proves it holds a [`PairKey`] of
//! ours, or anyone while pairing is open. A listener answers everybody else with a throwaway
//! certificate, so a host on the network that has not seen a paired dial to this address learns
//! nothing of the permanent id that rotating discovery hides.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SingleCertAndKey};

use super::identity::Identity;
use crate::discovery::rid::today;
use crate::pairing::{Fingerprint, PairKey, peer_id, sha256};
use crate::store::PinMap;
use overdesk_proto::sync::Relock;

/// The TLS server name a dialer of a paired device sends to the address `ip` (its canonical bytes:
/// the caller strips a mapped form and a zone) and `port`: stable for the UTC `day`, and made by
/// nobody without `key`. It is a bearer token, but only for that address: a host that is dialed at
/// an address that is not the device's, a typed one or one from a replayed announcement, cannot
/// relay the name to the device, which checks it against the address the connection reached it on.
/// It keeps strangers from learning the certificate, not an on-path host that sees the dial to the
/// device's own address (it can replay that for about three days). The listener's fingerprint is
/// part of it, so it is good for that device only. A letter first and 128 bits of hex make a valid
/// DNS label. The price of the binding: behind a port forward or other address translation the
/// dialed address is not the one the device sees, so it serves the decoy and a paired dialer refuses
/// it until pairing is opened again on the device.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
pub fn dial_name(key: &PairKey, listener: &Fingerprint, ip: &[u8], port: u16, day: u32) -> String {
    let id = sha256(&[
        b"overdesk-dial-v2",
        key.as_bytes(),
        listener,
        ip,
        &port.to_be_bytes(),
        &day.to_be_bytes(),
    ]);
    format!("t{}", peer_id(&id).to_hex())
}

/// Whether `name` is one a device in `pins` (keyed ones only) may dial `local` at `to` (the canonical
/// address bytes and the port, as for [`dial_name`]) with on UTC
/// `day`. A device's clock may be a day off, so the names of the day before and after count too. A
/// few hashes per handshake, which the handshake's own signature dwarfs.
pub fn knows(day: u32, local: &Fingerprint, to: (&[u8], u16), pins: &PinMap, name: &str) -> bool {
    pins.values().flatten().any(|key| {
        (day.saturating_sub(1)..=day.saturating_add(1))
            .any(|d| same(dial_name(key, local, to.0, to.1, d).as_bytes(), name.as_bytes()))
    })
}

/// [`knows`] for a listener on an IPv4 socket, as the open app is: `to` is the address its connection
/// reached, and an address of another family is never known.
pub fn knows_v4(day: u32, local: &Fingerprint, to: SocketAddr, pins: &PinMap, name: &str) -> bool {
    matches!(to, SocketAddr::V4(a) if knows(day, local, (&a.ip().octets(), a.port()), pins, name))
}

/// Whether `a` equals `b`, in a time that depends only on their lengths: a dial name earns the real
/// certificate, so a timing probe must not learn it a byte at a time (every dial name has one length).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y))) == 0
}

/// Decides, from the server name a dialer sent and the local address its connection arrived on,
/// whether it gets this device's real certificate.
/// Until a hook is set (once, by the embedder that knows the pins and the pairing window) no
/// dialer does: an embedder that forgets the hook shows the throwaway certificate, never the real one.
///
/// Extension API used by Overdesk Pro.
#[doc(hidden)]
#[derive(Default)]
pub struct Gate(OnceLock<Hook>);

/// A gate's decision from the server name and the local address dialed.
type Hook = Box<dyn Fn(&str, SocketAddr) -> bool + Send + Sync>;

impl Gate {
    /// Whether a dialer that sent `name` to `to` (this side's address) gets the real certificate.
    fn allows(&self, name: &str, to: SocketAddr) -> bool {
        self.0.get().is_some_and(|f| f(name, to))
    }

    /// Sets the hook; `false` if one was set already.
    pub fn set(&self, hook: impl Fn(&str, SocketAddr) -> bool + Send + Sync + 'static) -> bool {
        self.0.set(Box::new(hook)).is_ok()
    }
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate(..)")
    }
}

/// The certificates a listener serves: the real one for a dialer the [`Gate`] allows, a throwaway
/// one (made on first use) for any other. It resolves through [`Dest`], one per connection.
#[derive(Debug)]
pub(super) struct Gated {
    /// This device's certificate and key.
    pub(super) real: Arc<SingleCertAndKey>,
    /// Who gets it.
    pub(super) gate: Arc<Gate>,
    /// A certificate of no device for everybody else, and the UTC day and local address it is for:
    /// made again each day, like the discovery ids, and on each network, so a stranger cannot link
    /// a device's days or networks by its stand-in.
    decoy: Mutex<Option<(u32, IpAddr, Arc<SingleCertAndKey>)>>,
}

impl Gated {
    /// A resolver of `real` for the dialers `gate` allows.
    pub(super) fn new(real: Arc<SingleCertAndKey>, gate: Arc<Gate>) -> Self {
        Self {
            real,
            gate,
            decoy: Mutex::new(None),
        }
    }

    /// The decoy for a dialer that reached this device at `ip` on UTC `day`. The last one made is kept,
    /// so repeated handshakes at one address cost no key generation; another address or day makes a
    /// new one.
    fn decoy(&self, day: u32, ip: IpAddr) -> Option<Arc<SingleCertAndKey>> {
        let ip = ip.to_canonical();
        let mut decoy = self.decoy.relock();
        match decoy.as_ref() {
            Some((d, at, key)) if *d == day && *at == ip => Some(key.clone()),
            _ => {
                let key = Identity::generate().and_then(|id| id.resolver()).ok()?;
                *decoy = Some((day, ip, key.clone()));
                Some(key)
            }
        }
    }
}

/// [`Gated`] for one connection, which reached this device at `.1`: the resolver of the server
/// configuration made for it (see [`super::node::Acceptor`]), since a TLS resolver is not told the
/// address.
#[derive(Debug)]
pub(super) struct Dest(pub(super) Arc<Gated>, pub(super) SocketAddr);

impl ResolvesServerCert for Dest {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let Self(this, to) = self;
        if this.gate.allows(hello.server_name().unwrap_or(""), *to) {
            return this.real.resolve(hello);
        }
        this.decoy(today(), to.ip())?.resolve(hello)
    }
}

#[cfg(test)]
mod tests;
