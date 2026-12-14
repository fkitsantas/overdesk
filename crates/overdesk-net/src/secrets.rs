// SPDX-License-Identifier: AGPL-3.0-only
//! Secret material: where a small secret is kept, and the system's random source.

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
/// What [`SecretStore::load`] hands back; re-exported so an implementer needs no `zeroize` of its own.
pub use zeroize::Zeroizing;

use crate::store::Store;
#[cfg(any(test, feature = "test-keystore"))]
use overdesk_proto::sync::Relock;

/// Where a small secret is kept: the OS key store ([`Store`]) in production, memory in tests.
pub trait SecretStore: Send + Sync {
    /// Keeps `secret` under `name`, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Why it could not be kept.
    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String>;
    /// The secret under `name`, if there is one. On Linux and BSD a locked or unreachable keyring with
    /// no file reads as `None`, as [`Store::load_secret`] says, so there `None` can also mean a secret that
    /// could not be read.
    ///
    /// # Errors
    ///
    /// Why the store could not be read.
    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    /// Forgets the secret under `name`; there being none is not an error.
    ///
    /// # Errors
    ///
    /// Why it could not be removed.
    fn delete(&self, name: &str) -> Result<(), String>;
}

impl SecretStore for Store {
    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        self.save_secret(name, secret).map_err(|e| e.to_string())
    }

    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        self.load_secret(name)
            .map(|s| s.map(Zeroizing::new))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.delete_secret(name).map_err(|e| e.to_string())
    }
}

/// A [`SecretStore`] in memory, for tests that must never touch the real key store.
///
/// The map is public so a test can look at what was kept.
#[cfg(any(test, feature = "test-keystore"))]
#[derive(Default)]
pub struct MemoryStore(pub std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>);

#[cfg(any(test, feature = "test-keystore"))]
impl SecretStore for MemoryStore {
    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        self.0.relock().insert(name.into(), secret.to_vec());
        Ok(())
    }

    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(self.0.relock().get(name).cloned().map(Zeroizing::new))
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.0.relock().remove(name);
        Ok(())
    }
}

/// `N` bytes from the operating system's CSPRNG; `None` if it cannot be read, so a caller never
/// falls back to a weaker source.
#[must_use]
pub fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests;
