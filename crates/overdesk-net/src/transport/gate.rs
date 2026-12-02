// SPDX-License-Identifier: AGPL-3.0-only
//! Who is served this device's real certificate: a dialer that proves it holds a [`PairKey`] of
//! ours, or anyone while pairing is open. A listener answers everybody else with a throwaway
//! certificate, so a host on the network that dials the announced port learns nothing of the
//! permanent id that rotating discovery hides.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::{Arc, Mutex, OnceLock};

use ring::digest::{Context, SHA256};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SingleCertAndKey};

use super::identity::Identity;
use crate::discovery::rid::today;
use crate::pairing::{Fingerprint, PairKey};
use crate::store::PinMap;
use crate::sync::Relock;

/// The TLS server name a dialer of a paired device sends: stable for the UTC `day`, and made by
/// nobody without `key`. It is a bearer token (a host that sees the dial can replay it for about
/// three days), so it keeps strangers from learning the certificate, not a sniffer on the path.
/// The listener's fingerprint is part of it, so it is good for that device only. A letter first
/// and 128 bits of hex make a valid DNS label.
pub fn dial_name(key: &PairKey, listener: &Fingerprint, day: u32) -> String {
    let mut hash = Context::new(&SHA256);
    hash.update(b"overdesk-dial-v1");
    hash.update(key.as_bytes());
    hash.update(listener);
    hash.update(&day.to_be_bytes());
    hash.finish().as_ref()[..16].iter().fold(String::from("t"), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The [`dial_name`]s the paired devices may use, kept for the day and pins they were made for so
/// a flood of handshakes costs one lookup each. A device's clock may be a day off, so the names of
/// the day before and after count too.
#[derive(Default)]
pub struct DialNames {
    /// The day, listener and pins the set was built for.
    built: Option<(u32, Fingerprint, PinMap)>,
    /// Every name accepted for them.
    names: HashSet<String>,
}

impl DialNames {
    /// Whether `name` is one a device in `pins` (keyed ones only) may dial `local` with on UTC `day`.
    pub fn knows(&mut self, day: u32, local: &Fingerprint, pins: &PinMap, name: &str) -> bool {
        if self
            .built
            .as_ref()
            .is_none_or(|(d, l, p)| *d != day || l != local || p != pins)
        {
            let local = *local;
            self.names = pins
                .values()
                .flatten()
                .flat_map(|key| (day.saturating_sub(1)..=day.saturating_add(1)).map(move |d| dial_name(key, &local, d)))
                .collect();
            self.built = Some((day, local, pins.clone()));
        }
        self.names.contains(name)
    }
}

/// Decides, from the server name a dialer sent, whether it gets this device's real certificate.
/// Until a hook is set (once, by the embedder that knows the pins and the pairing window) every
/// dialer does, which is what a node in a test wants.
///
/// Not part of the stable API.
#[doc(hidden)]
#[derive(Default)]
pub struct Gate(OnceLock<Hook>);

/// A gate's decision from the server name.
type Hook = Box<dyn Fn(&str) -> bool + Send + Sync>;

impl Gate {
    /// Whether a dialer that sent `name` gets the real certificate.
    fn allows(&self, name: &str) -> bool {
        self.0.get().is_none_or(|f| f(name))
    }

    /// Sets the hook; `false` if one was set already.
    pub fn set(&self, hook: impl Fn(&str) -> bool + Send + Sync + 'static) -> bool {
        self.0.set(Box::new(hook)).is_ok()
    }
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate(..)")
    }
}

/// The server's certificate resolver: the real certificate for a dialer the [`Gate`] allows, a
/// throwaway one (made on first use) for any other.
#[derive(Debug)]
pub(super) struct Gated {
    /// This device's certificate and key.
    pub(super) real: Arc<SingleCertAndKey>,
    /// Who gets it.
    pub(super) gate: Arc<Gate>,
    /// A certificate of no device for everybody else, and the UTC day it is for: made again each day,
    /// like the discovery ids, so a stranger cannot link a device's days by its stand-in.
    decoy: Mutex<Option<(u32, Arc<SingleCertAndKey>)>>,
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
}

impl ResolvesServerCert for Gated {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        if self.gate.allows(hello.server_name().unwrap_or("")) {
            return self.real.resolve(hello);
        }
        let day = today();
        let mut decoy = self.decoy.relock();
        let key = match decoy.as_ref() {
            Some((d, key)) if *d == day => key.clone(),
            _ => {
                let key = Identity::generate().and_then(|id| id.resolver()).ok()?;
                *decoy = Some((day, key.clone()));
                key
            }
        };
        key.resolve(hello)
    }
}

#[cfg(test)]
mod tests;
