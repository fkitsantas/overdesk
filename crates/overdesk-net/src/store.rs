// SPDX-License-Identifier: AGPL-3.0-only
//! On-disk device identity and pinned peers.
//!
//! The directory is 0700 on Unix. The certificate (`cert.der`) and the pins
//! (`pins.txt`) are plain files; the private key is held by the OS where it can be: the
//! macOS Keychain, or a Windows DPAPI blob (`key.dpapi`). Other platforms keep `key.der`
//! with mode 0600. On Linux a `key.der` kept while no Secret Service was reachable is moved into
//! it later, and kept if that fails.

mod keystore;

#[doc(hidden)]
pub use keystore::keychain_helper_main;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::pairing::{Fingerprint, PairKey, peer_id};
use crate::sync::Relock;
use crate::transport::{Identity, NetError, io};
use overdesk_proto::PeerId;
use overdesk_proto::hex::{hex, unhex};

/// The pinned peers and the key each was paired with; `None` for a pin without one, which discovery
/// does not recognise (the user pairs again).
pub type PinMap = BTreeMap<Fingerprint, Option<PairKey>>;

/// A directory holding this device's certificate (`cert.der`), its private key (see the
/// module docs for where) and its pinned peers (`pins.txt`, one line per peer: the hex fingerprint,
/// then the hex pairing key).
///
/// Anyone who can read the directory can impersonate this device, and anyone who can
/// write it can add a trusted peer, so it is kept owner-only.
pub struct Store {
    /// Canonical path of the store directory; it names the OS key store entry.
    dir: PathBuf,
    /// What the key store worked around since the last [`Store::take_warnings`].
    warnings: std::sync::Mutex<Vec<StoreWarning>>,
}

/// Something the key store coped with that its user may want to know about: a legacy `key.der`
/// that could not be cleaned up, or an import that was not completed. The store carries on (the
/// key is never lost), so these are reported through [`Store::take_warnings`], not as errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreWarning {
    /// A `key.der` that only duplicates the key in the OS store could not be deleted; the next
    /// load tries again.
    #[error("stale key.der not removed, will retry: {0}")]
    StaleKeyFile(String),
    /// The key was moved into the OS store but the old `key.der` could not be deleted.
    #[error("key migrated but key.der not removed: {0}")]
    MigratedKeyFileKept(String),
    /// The OS store accepted the key but did not give it back; `key.der` is kept.
    #[error("key import did not read back; keeping key.der")]
    ImportNotReadBack,
    /// The OS store refused the key; `key.der` is kept.
    #[error("key import failed, keeping key.der: {0}")]
    ImportFailed(String),
    /// The system keyring could not be used, so a secret is kept in a private file instead.
    #[error("The system keyring could not be reached, so a secret is kept in a private file instead.")]
    KeptInFile,
    /// The store folder or `pins.txt` can be written by other users, so nobody there can be trusted
    /// to have left the pins alone: none are loaded. Remove their write permission to pair again.
    #[error(
        "Other users on this computer can change Overdesk's settings folder, so paired devices aren't trusted. Run: chmod -R go-w '{}'",
        .0.display().to_string().replace('\'', r"'\''")
    )]
    PinsOpenToOthers(PathBuf),
    /// The store folder or `pins.txt` belongs to another user, so permissions cannot fix it: none
    /// are loaded. The user needs a settings folder of their own.
    #[error(
        "Overdesk's settings folder belongs to another user, so paired devices aren't trusted. Use your own settings folder."
    )]
    PinsOwnedByOther,
    /// The store folder is outside the user's profile (Windows), so other accounts may be able to
    /// change it, pins included. Overdesk cannot check that itself.
    #[error(
        "Overdesk's settings folder {} is outside your user folder, so other users of this computer may be able to change it.",
        .0.display()
    )]
    OutsideProfile(PathBuf),
}

/// The effective user id of this process.
#[cfg(unix)]
#[allow(unsafe_code)] // one argument-less libc call that cannot fail
fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid` takes nothing, touches no memory and always succeeds.
    unsafe { geteuid() }
}

/// Largest `pins.txt` read: some 900 pins, far more than a desk has.
const MAX_PINS_BYTES: u64 = 64 * 1024;

/// Makes a store folder whose only fault is that others can read it private again: 0700 for the
/// folder, 0600 for `pins.txt`. Only a folder that holds `cert.der` is treated as a store (never a
/// home folder it merely sits in), only when this user owns the folder, `cert.der` and a plain
/// `pins.txt` (opened without following a link, changed through the open file), and never when the
/// folder or `pins.txt` is writable by group or others: someone else may have written the pins, so
/// they stay refused.
#[cfg(unix)]
fn tighten_own_store(dir: &Path) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (me, pins) = (effective_uid(), dir.join("pins.txt"));
    let owned = |m: &std::fs::Metadata| m.uid() == me;
    let Ok(dm) = std::fs::metadata(dir) else { return };
    let mode = |m: &std::fs::Metadata| m.permissions().mode() & 0o777;
    // Before `pins.txt` is opened at all: in a folder others can write, they could swap it for a
    // FIFO and hang the open.
    if !dm.is_dir() || !owned(&dm) || mode(&dm) & 0o022 != 0 {
        return;
    }
    let cert_ok = std::fs::symlink_metadata(dir.join("cert.der")).is_ok_and(|m| m.is_file() && owned(&m));
    // No O_NOFOLLOW (its value differs per platform and there is no libc here): a plain file is
    // seen by lstat, opened, and seen again; the same inode both times means the descriptor is
    // that plain file and not a link swapped in meanwhile. Later changes go through the descriptor.
    let first = std::fs::symlink_metadata(&pins);
    let pins_file = match &first {
        Ok(m) if m.is_file() && owned(m) => std::fs::File::open(&pins).ok(),
        _ => None,
    };
    let pm = match (&first, &pins_file) {
        (Err(e), _) if e.kind() == std::io::ErrorKind::NotFound => None,
        (Ok(m), Some(f)) => match (f.metadata(), std::fs::symlink_metadata(&pins)) {
            (Ok(fm), Ok(again)) if again.is_file() && (fm.dev(), fm.ino()) == (m.dev(), m.ino()) => Some(fm),
            _ => return,
        },
        _ => return,
    };
    let writable_by_others = pm.as_ref().is_some_and(|m| mode(m) & 0o022 != 0);
    let loose = mode(&dm) & 0o077 != 0 || pm.as_ref().is_some_and(|m| mode(m) & 0o077 != 0);
    if !cert_ok || writable_by_others || !loose {
        return;
    }
    // Through a handle of the folder just checked, not its path: a swap since then is refused.
    let chmod_dir = std::fs::File::open(dir).and_then(|d| {
        let m = d.metadata()?;
        if (m.dev(), m.ino()) != (dm.dev(), dm.ino()) {
            return Err(std::io::ErrorKind::Other.into());
        }
        d.set_permissions(std::fs::Permissions::from_mode(0o700))
    });
    let chmod_pins = pins_file
        .as_ref()
        .map(|f| f.set_permissions(std::fs::Permissions::from_mode(0o600)));
    if chmod_dir.is_ok() && chmod_pins.is_none_or(|r| r.is_ok()) {
        overdesk_proto::log::warn(format!(
            "the store folder {} was open to other users; made it private",
            dir.display()
        ));
    }
}

/// Writes via a uniquely named temp file and rename, so a crash mid-write never leaves a
/// half file and concurrent writers never share a temp file. On Unix the file is created
/// with mode 0600, so the key is never briefly readable by others, and the directory is
/// synced (best effort) after the rename so the new name survives a power cut. The temp file is removed
/// on failure.
///
/// # Errors
///
/// Returns [`NetError::Io`] if the file cannot be written, synced or renamed.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), NetError> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{n}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let written = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp).map_err(io)?;
        std::io::Write::write_all(&mut f, bytes).map_err(io)?;
        f.sync_all().map_err(io)?;
        rename_retrying(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return written;
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        // The rename already happened: a failed sync only risks the new name after a power cut,
        // so it is logged, not reported as a failed write.
        if let Err(e) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
            overdesk_proto::log::warn(format!("could not sync the folder of {}: {e}", path.display()));
        }
    }
    Ok(())
}

/// The bytes of the file at `path`, `None` if it does not exist.
///
/// # Errors
///
/// [`NetError::Io`], naming the file, if it cannot be read or is longer than `cap` bytes: an error,
/// not a truncation, so a partial read is never rewritten over the real file.
pub fn read_capped(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, NetError> {
    use std::io::Read;
    let named = |e: &dyn std::fmt::Display| {
        io(format!(
            "{}: {e}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ))
    };
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(named(&e)),
    };
    let mut bytes = Vec::new();
    f.take(cap + 1).read_to_end(&mut bytes).map_err(|e| named(&e))?;
    if bytes.len() as u64 > cap {
        return Err(named(&"too large"));
    }
    Ok(Some(bytes))
}

/// Renames `from` over `to`, trying again a few times: on Windows a virus scanner or indexer
/// holding either file fails the rename for a moment. Blocks, like the rest of the write.
fn rename_retrying(from: &Path, to: &Path) -> Result<(), NetError> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(_) if tries < 3 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            done => return done.map_err(io),
        }
    }
}

/// Accepts only names that are safe as a file name and a key store attribute.
fn check_secret_name(name: &str) -> Result<(), NetError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(io(format!("bad secret name: {name:?}")))
    }
}

/// Whether `key` is the private half of `cert`: the key's public key (SPKI) must appear in
/// the certificate. The key is parsed once, borrowed, so no unwiped copy is made. A key whose
/// public half cannot be derived is given the benefit of the doubt, since it parses.
///
/// # Errors
///
/// Returns [`NetError::Tls`] if `key` is not a usable PKCS#8 private key, so a damaged key
/// store entry is an error instead of surfacing later as a failed handshake.
fn key_matches_cert(cert: &[u8], key: &[u8]) -> Result<bool, NetError> {
    let der = rustls::pki_types::PrivateKeyDer::Pkcs8(key.into());
    let signer = rustls::crypto::ring::sign::any_supported_type(&der)
        .map_err(|e| NetError::Tls(format!("stored device key is unusable: {e}")))?;
    Ok(signer
        .public_key()
        .is_none_or(|spki| cert.windows(spki.as_ref().len()).any(|w| w == spki.as_ref())))
}

impl Store {
    /// Opens (creating if needed) the store directory, owner-only.
    ///
    /// The path is canonicalised once the directory exists, so the Keychain account and
    /// Secret Service attribute do not change with how the caller spelled the path
    /// (relative, symlinked, trailing slash).
    ///
    /// On Unix a directory this call creates is made 0700. An existing one is warned about in the
    /// log if group or others can enter it, and made 0700 (and `pins.txt` 0600) only when it holds
    /// `cert.der` and belongs to this user; otherwise it is never changed (it may be the user's home).
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the directory cannot be created or its permissions
    /// set.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, NetError> {
        let given = dir.into();
        let existed = given.is_dir();
        overdesk_proto::log::private_dirs(&given).map_err(io)?; // private from creation, no open window
        let dir = std::fs::canonicalize(&given).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if existed && std::fs::metadata(&dir).map_err(io)?.permissions().mode() & 0o077 != 0 {
                overdesk_proto::log::warn(format!("the store folder {} is open to other users", dir.display()));
            }
            tighten_own_store(&dir);
        }
        #[cfg(not(unix))]
        let _ = existed;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut warnings = Vec::new();
        // No ACL code: a folder outside the profile is only reported (the profile's own are per-user).
        #[cfg(windows)]
        if !["APPDATA", "USERPROFILE"]
            .iter()
            .filter_map(std::env::var_os)
            .any(|root| dir.starts_with(std::fs::canonicalize(root).unwrap_or_default()))
        {
            warnings.push(StoreWarning::OutsideProfile(dir.clone()));
        }
        let store = Self {
            dir,
            warnings: std::sync::Mutex::new(warnings),
        };
        store.sweep_temp_files();
        Ok(store)
    }

    /// Deletes what a crash left of [`write_private`]: `<file>.<pid>.<n>.tmp`, which can hold a
    /// plaintext key on file backends. Only with the folder lock free (never waits for it) and only
    /// files untouched for a minute, so a writer in another process is not cut off.
    fn sweep_temp_files(&self) {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let stale = |name: &str| {
            let mut parts = name.strip_suffix(".tmp").unwrap_or("").rsplitn(3, '.');
            matches!((parts.next(), parts.next(), parts.next()), (Some(n), Some(pid), Some(f)) if digits(n) && digits(pid) && !f.is_empty())
        };
        // No `.lock` yet means nothing has written under it, so there is nothing to sweep.
        let Ok(lock) = std::fs::OpenOptions::new().write(true).open(self.dir.join(".lock")) else {
            return;
        };
        if lock.try_lock().is_err() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let old = e.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|a| a.as_secs() >= 60)
            });
            if old && e.file_name().to_str().is_some_and(stale) && std::fs::remove_file(e.path()).is_ok() {
                overdesk_proto::log::warn(format!("removed a leftover temporary file in {}", self.dir.display()));
            }
        }
    }

    /// Loads this device's identity, generating and saving one on first run.
    ///
    /// Generation happens only when there is no `cert.der` at all. A certificate whose key
    /// cannot be found (a locked or unreachable keyring, a deleted entry) is an error and
    /// is never overwritten: regenerating would change this device's fingerprint, force
    /// every peer to pair again, and leave a key that no longer matches the old pins.
    ///
    /// This does blocking file and OS key store I/O (on Linux it talks to the Secret
    /// Service on a helper thread); call it at startup or from `spawn_blocking`, not on
    /// a runtime worker.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if generation fails or the stored key is corrupt, and
    /// [`NetError::Io`] if the certificate or key store cannot be read, the certificate
    /// exists without a key, or the new identity cannot be saved.
    pub fn identity(&self) -> Result<Identity, NetError> {
        let _dir = self.lock_dir()?;
        // Warnings are collected apart and merged after: the mutex is not held across a Keychain
        // wait (a prompt may take a person's time), and the directory lock is, so two processes
        // still cannot generate two identities.
        let mut w = Vec::new();
        let result = self.identity_locked(&mut w);
        self.warnings.relock().append(&mut w);
        result
    }

    /// The body of [`Store::identity`], with the directory lock held by the caller.
    fn identity_locked(&self, w: &mut Vec<StoreWarning>) -> Result<Identity, NetError> {
        let cert_path = self.dir.join("cert.der");
        let cert = match std::fs::read(&cert_path) {
            Ok(c) => Some(c),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io(e)),
        };
        let key = keystore::load(&self.dir, None, w)?;
        match (cert, key) {
            (Some(cert), Some(key)) => {
                if !key_matches_cert(&cert, &key)? {
                    return Err(NetError::Tls("stored device key does not match cert.der".into()));
                }
                Ok(Identity::from_der(cert, key))
            }
            (Some(_), None) => Err(io(format!(
                "cert.der exists but its private key was not found (keyring locked or unreachable, or the \
                 entry was removed); not regenerating, as that would orphan every pairing{}",
                if cfg!(target_os = "macos") {
                    format!(
                        ". If this folder was moved or renamed, delete cert.der and pins.txt in {} to start over (you'll pair again).",
                        self.dir.display()
                    )
                } else {
                    String::new()
                }
            ))),
            (None, _) => {
                let id = Identity::generate()?;
                let (cert, key) = id.to_der();
                // Key first: a crash between the writes then leaves no certificate, so the
                // next run regenerates instead of loading a certificate without its key.
                keystore::save(&self.dir, None, &key, w)?;
                write_private(&cert_path, &cert)?;
                Ok(id)
            }
        }
    }

    /// Keeps `secret` under `name` in the same protected place as the device key: the macOS
    /// Keychain, a Windows DPAPI blob, the Linux Secret Service, else a 0600 file. It replaces
    /// any earlier secret of that name. For small secrets other Overdesk modules own (a key seed);
    /// the device key itself is [`Store::identity`]'s.
    ///
    /// `name` is 1 to 64 characters of `a-z`, `0-9`, `-` and `_`, as it becomes part of a file name.
    /// Blocking I/O, as [`Store::identity`].
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed or the secret cannot be protected or written.
    pub fn save_secret(&self, name: &str, secret: &[u8]) -> Result<(), NetError> {
        check_secret_name(name)?;
        let mut w = Vec::new();
        let result = keystore::save(&self.dir, Some(name), secret, &mut w);
        self.warnings.relock().append(&mut w);
        result
    }

    /// The secret kept under `name`, or `None` if there is none (including a locked or
    /// unreachable Linux keyring with no file). Blocking I/O.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed or the store cannot be read.
    pub fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, NetError> {
        check_secret_name(name)?;
        // Moves the buffer out, so the caller owns the one copy (it is not wiped from here).
        let mut w = Vec::new();
        let result = keystore::load(&self.dir, Some(name), &mut w);
        self.warnings.relock().append(&mut w);
        result.map(|s| s.map(|mut s| std::mem::take(&mut *s)))
    }

    /// Forgets the secret kept under `name`; there being none is not an error. Blocking I/O.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed or the store refuses the removal.
    pub fn delete_secret(&self, name: &str) -> Result<(), NetError> {
        check_secret_name(name)?;
        keystore::delete(&self.dir, Some(name))
    }

    /// Hands over, and forgets, what the key store worked around in [`Store::identity`] and
    /// the secret calls since the last call. Log them (`overdesk_proto::log::warn`) once the
    /// call that caused them has returned.
    pub fn take_warnings(&self) -> Vec<StoreWarning> {
        std::mem::take(&mut *self.warnings.relock())
    }

    /// The set of pinned peer fingerprints; empty if nothing has been pinned yet.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the file cannot be read, or if the folder or `pins.txt` can be
    /// written by other users (no pins are trusted then, and the caller can say why). A malformed line is logged and
    /// skipped (an unreadable pin is simply not trusted), so one bad line never blocks
    /// [`Store::pin`] and [`Store::unpin`].
    pub fn pins(&self) -> Result<BTreeSet<Fingerprint>, NetError> {
        Ok(self.pin_map()?.into_keys().collect())
    }

    /// [`Store::pins`] with the pairing key of each, for the ids discovery announces and recognises.
    ///
    /// # Errors
    ///
    /// As [`Store::pins`].
    pub fn pin_map(&self) -> Result<PinMap, NetError> {
        // An error, never an empty set, when they are not loaded, so a rewrite cannot drop the ones there.
        if let Some(warning) = self.pins_refusal() {
            return Err(io(warning.to_string()));
        }
        self.read_pins()
    }

    /// Why the pins are not trusted, if another user could add one: the folder or `pins.txt` belongs
    /// to someone else (who can always change it), or is writable by group or others.
    #[cfg(unix)]
    fn pins_refusal(&self) -> Option<StoreWarning> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let me = effective_uid();
        let paths = [self.dir.clone(), self.dir.join("pins.txt")];
        let metas: Vec<_> = paths.iter().filter_map(|p| std::fs::metadata(p).ok()).collect();
        if metas.iter().any(|m| m.uid() != me) {
            Some(StoreWarning::PinsOwnedByOther)
        } else if metas.iter().any(|m| m.permissions().mode() & 0o022 != 0) {
            Some(StoreWarning::PinsOpenToOthers(self.dir.clone()))
        } else {
            None
        }
    }

    /// Why the pins are not trusted; never on Windows, whose profile folder is already per-user.
    #[cfg(not(unix))]
    fn pins_refusal(&self) -> Option<StoreWarning> {
        None
    }

    /// Reads `pins.txt` whatever its permissions.
    fn read_pins(&self) -> Result<PinMap, NetError> {
        let Some(bytes) = read_capped(&self.dir.join("pins.txt"), MAX_PINS_BYTES)? else {
            return Ok(PinMap::new());
        };
        // Lossy: a stray non-UTF-8 byte spoils only its own line, which is skipped below.
        let text = String::from_utf8_lossy(&bytes);
        Ok(text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| {
                let mut fields = l.split_whitespace();
                let pin = fields.next().and_then(unhex);
                if pin.is_none() {
                    overdesk_proto::log::warn(format!("ignoring a malformed line in pins.txt ({} bytes)", l.len()));
                }
                // A missing or malformed key leaves a pin discovery does not recognise.
                Some((pin?, fields.next().and_then(unhex).map(PairKey::from_bytes)))
            })
            .collect())
    }

    /// Takes an exclusive lock on `<dir>/.lock`, held until the returned file drops, so that two
    /// processes sharing this directory cannot generate mismatched keys or lose a pin.
    fn lock_dir(&self) -> Result<std::fs::File, NetError> {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(".lock"))
            .map_err(io)?;
        f.lock().map_err(io)?;
        Ok(f)
    }

    /// Rewrites `pins.txt` atomically with `pins`, one line per peer.
    fn write_pins(&self, pins: &PinMap) -> Result<(), NetError> {
        let text: String = pins
            .iter()
            .map(|(fp, key)| key.map_or_else(|| hex(fp) + "\n", |k| format!("{} {}\n", hex(fp), hex(k.as_bytes()))))
            .collect();
        write_private(&self.dir.join("pins.txt"), text.as_bytes())
    }

    /// Adds `fp` to the pinned peers, without a pairing key (a pin already there keeps its own), and
    /// rewrites the file atomically.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the current pins cannot be read or the file cannot
    /// be written.
    pub fn pin(&self, fp: Fingerprint) -> Result<(), NetError> {
        self.put(fp, None)
    }

    /// Pins `fp` with the `key` its pairing produced, replacing any older key, and rewrites the file
    /// atomically.
    ///
    /// # Errors
    ///
    /// As [`Store::pin`].
    pub fn pin_keyed(&self, fp: Fingerprint, key: PairKey) -> Result<(), NetError> {
        self.put(fp, Some(key))
    }

    /// The shared body of [`Store::pin`] and [`Store::pin_keyed`].
    fn put(&self, fp: Fingerprint, key: Option<PairKey>) -> Result<(), NetError> {
        let _dir = self.lock_dir()?;
        let mut pins = self.pin_map()?;
        let key = key.or_else(|| pins.get(&fp).copied().flatten());
        pins.insert(fp, key);
        self.write_pins(&pins)
    }

    /// Removes the pin of `peer`, with its key (a pin id is the first 16 bytes of the fingerprint, so at
    /// most one matches), and rewrites the file atomically, all under the store lock. Returns whether
    /// a pin was removed; there being none is not an error.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Io`] if the current pins cannot be read or the file cannot
    /// be written.
    pub fn unpin(&self, peer: PeerId) -> Result<bool, NetError> {
        let _dir = self.lock_dir()?;
        let mut pins = self.pin_map()?;
        let Some(fp) = pins.keys().find(|fp| peer_id(fp) == peer).copied() else {
            return Ok(false);
        };
        pins.remove(&fp);
        self.write_pins(&pins)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_matches_cert_parses_once_and_tells_mismatch_from_unusable() {
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let ((cert_a, key_a), (_, key_b)) = (a.to_der(), b.to_der());
        assert!(matches!(key_matches_cert(&cert_a, &key_a), Ok(true)));
        assert!(matches!(key_matches_cert(&cert_a, &key_b), Ok(false)));
        assert!(matches!(key_matches_cert(&cert_a, b"junk"), Err(NetError::Tls(_))));
    }

    /// A fresh, unique store path; also the Keychain account on macOS.
    fn temp_dir(name: &str) -> PathBuf {
        // Canonical, because `Store::open` canonicalises and the key store entry is named by it.
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let d = base.join(format!("overdesk-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A delete must succeed, except on Linux, where it reports a missing Secret Service (a
    /// headless box) as an error even though the file store is gone.
    fn removed(r: Result<(), NetError>) {
        if cfg!(not(free_unix)) {
            r.unwrap();
        }
    }

    /// Removes the protected key entry and the directory.
    fn cleanup(dir: PathBuf) {
        removed(keystore::delete(&dir, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn secrets_round_trip_replace_and_delete_apart_from_the_identity() {
        let dir = temp_dir("secret");
        let store = Store::open(&dir).unwrap();
        let fp = store.identity().unwrap().fingerprint();
        assert_eq!(store.load_secret("seed-a").unwrap(), None);
        store.save_secret("seed-a", b"one").unwrap();
        store.save_secret("seed-b", b"two").unwrap();
        store.save_secret("seed-a", b"three").unwrap();
        assert_eq!(store.load_secret("seed-a").unwrap().as_deref(), Some(&b"three"[..]));
        assert_eq!(store.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
        // Reopened (as after a restart) and next to an untouched identity.
        let again = Store::open(&dir).unwrap();
        assert_eq!(again.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
        assert_eq!(again.identity().unwrap().fingerprint(), fp);
        removed(again.delete_secret("seed-a"));
        removed(again.delete_secret("seed-a")); // already gone: fine
        assert_eq!(again.load_secret("seed-a").unwrap(), None);
        assert_eq!(again.load_secret("seed-b").unwrap().as_deref(), Some(&b"two"[..]));
        removed(again.delete_secret("seed-b"));
        cleanup(dir);
    }

    #[test]
    fn unpin_removes_only_that_fingerprint() {
        let dir = temp_dir("unpin");
        let store = Store::open(&dir).unwrap();
        store.pin([1; 32]).unwrap();
        store.pin([2; 32]).unwrap();
        assert!(!store.unpin(PeerId([3; 16])).unwrap(), "not pinned: fine");
        assert!(store.unpin(PeerId([1; 16])).unwrap());
        assert_eq!(store.pins().unwrap(), BTreeSet::from([[2; 32]]));
        assert!(store.unpin(PeerId([2; 16])).unwrap());
        assert!(store.pins().unwrap().is_empty());
        cleanup(dir);
    }

    #[test]
    fn secret_names_cannot_escape_the_directory() {
        let dir = temp_dir("secret-name");
        let store = Store::open(&dir).unwrap();
        for bad in ["", "../x", "a/b", "A", "x.y", &"n".repeat(65)] {
            assert!(store.save_secret(bad, b"x").is_err(), "{bad:?}");
            assert!(store.load_secret(bad).is_err());
            assert!(store.delete_secret(bad).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn identity_survives_restart() {
        keystore::use_real();
        let dir = temp_dir("id");
        let first = Store::open(&dir).unwrap().identity().unwrap().fingerprint();
        let again = Store::open(&dir).unwrap().identity().unwrap().fingerprint();
        assert_eq!(first, again);
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_folder_keeps_its_mode_and_a_new_one_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("existing");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        Store::open(&dir).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&dir),
            0o755,
            "a folder that was already there is not the store's to chmod"
        );
        let fresh = dir.join("fresh");
        Store::open(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o700);
        cleanup(dir);
    }

    #[test]
    fn separate_handles_on_one_directory_neither_split_the_identity_nor_lose_pins() {
        let dir = temp_dir("race");
        let stores: Vec<Store> = (0..4).map(|_| Store::open(&dir).unwrap()).collect();
        let fps: Vec<_> = std::thread::scope(|sc| {
            let hs: Vec<_> = stores
                .iter()
                .enumerate()
                .map(|(i, st)| {
                    sc.spawn(move || {
                        let fp = st.identity().unwrap().fingerprint();
                        st.pin([i as u8; 32]).unwrap();
                        fp
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(fps.iter().all(|f| *f == fps[0]));
        assert_eq!(stores[0].pins().unwrap().len(), 4);
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn directory_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perm");
        Store::open(&dir).unwrap().identity().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        // Only the file backend keeps key.der: the OS stores hold the key elsewhere.
        #[cfg(not(any(target_os = "macos", windows)))]
        if dir.join("key.der").exists() {
            assert_eq!(mode(&dir.join("key.der")), 0o600);
        }
        cleanup(dir);
    }

    #[test]
    fn cert_without_its_key_is_an_error_and_is_never_regenerated() {
        let dir = temp_dir("nokey");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        let cert = std::fs::read(s.dir.join("cert.der")).unwrap();
        removed(keystore::delete(&s.dir, None));
        assert!(s.identity().is_err());
        assert_eq!(std::fs::read(s.dir.join("cert.der")).unwrap(), cert);
        cleanup(dir);
    }

    #[test]
    fn a_key_for_another_certificate_is_refused() {
        let dir = temp_dir("mismatch");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        keystore::save(&s.dir, None, &Identity::generate().unwrap().to_der().1, &mut Vec::new()).unwrap();
        assert!(matches!(s.identity(), Err(NetError::Tls(_))));
        cleanup(dir);
    }

    #[test]
    fn unreadable_cert_is_an_error_not_absent() {
        let dir = temp_dir("certdir");
        let s = Store::open(&dir).unwrap();
        std::fs::create_dir(s.dir.join("cert.der")).unwrap(); // reading a directory fails, not NotFound
        assert!(s.identity().is_err());
        std::fs::remove_dir(s.dir.join("cert.der")).unwrap();
        cleanup(dir);
    }

    #[test]
    fn an_oversized_pins_file_is_an_error_not_a_truncation() {
        let dir = temp_dir("bigpins");
        let s = Store::open(&dir).unwrap();
        std::fs::write(s.dir.join("pins.txt"), vec![b'a'; MAX_PINS_BYTES as usize + 1]).unwrap();
        assert!(s.read_pins().is_err());
        cleanup(dir);
    }

    #[test]
    fn a_non_utf8_byte_spoils_only_its_own_line_and_the_error_names_the_file() {
        let dir = temp_dir("lossy");
        let s = Store::open(&dir).unwrap();
        let mut text = format!("{}\n", hex(&[5; 32])).into_bytes();
        text.extend_from_slice(b"\xff\xfe junk\n");
        std::fs::write(s.dir.join("pins.txt"), text).unwrap();
        assert_eq!(s.pins().unwrap(), BTreeSet::from([[5; 32]]));
        std::fs::write(s.dir.join("pins.txt"), vec![b'a'; MAX_PINS_BYTES as usize + 1]).unwrap();
        assert!(s.pins().unwrap_err().to_string().contains("pins.txt"));
        cleanup(dir);
    }

    #[test]
    fn open_sweeps_old_crash_leftovers_and_only_those() {
        let dir = temp_dir("sweep");
        let s = Store::open(&dir).unwrap();
        s.pin([1; 32]).unwrap(); // makes `.lock`
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let make = |name: &str, aged: bool| {
            let p = dir.join(name);
            std::fs::write(&p, b"k").unwrap();
            if aged {
                std::fs::File::options()
                    .write(true)
                    .open(&p)
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        };
        make("key.der.123.4.tmp", true);
        make("key.der.123.5.tmp", false); // maybe a live writer
        make("notes.tmp", true);
        make("key.der.x.4.tmp", true);
        Store::open(&dir).unwrap();
        let left: BTreeSet<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert_eq!(
            left,
            ["key.der.123.5.tmp", "key.der.x.4.tmp", "notes.tmp"]
                .map(String::from)
                .into()
        );
        cleanup(dir);
    }

    #[test]
    fn open_canonicalises_the_directory() {
        let dir = temp_dir("canon");
        let spelled = dir.join("sub").join("..");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let s = Store::open(&spelled).unwrap();
        assert_eq!(s.dir, std::fs::canonicalize(&dir).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_pins_are_all_kept_and_leave_no_temp_files() {
        let dir = temp_dir("racepins");
        let s = std::sync::Arc::new(Store::open(&dir).unwrap());
        let threads: Vec<_> = (0..8u8)
            .map(|i| {
                let s = s.clone();
                std::thread::spawn(move || s.pin([i; 32]).unwrap())
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(s.pins().unwrap().len(), 8);
        assert!(
            std::fs::read_dir(&s.dir)
                .unwrap()
                .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_key_entry_is_an_error_not_a_panic() {
        let dir = temp_dir("badkey");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        keystore::save(&dir, None, b"junk", &mut Vec::new()).unwrap();
        assert!(s.identity().is_err());
        cleanup(dir);
    }

    #[cfg(windows)]
    #[test]
    fn corrupt_dpapi_blob_is_an_error_not_a_panic() {
        let dir = temp_dir("baddpapi");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        std::fs::write(dir.join("key.dpapi"), b"not a blob").unwrap();
        assert!(s.identity().is_err());
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn pins_in_a_folder_others_can_write_are_not_loaded_and_not_rewritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("openpins");
        let s = Store::open(&dir).unwrap();
        s.pin([7; 32]).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        let e = s
            .pins()
            .expect_err("an error, so the caller reports it and never caches an empty set");
        assert!(e.to_string().contains("chmod -R go-w '"), "{e}");
        assert!(s.pin([9; 32]).is_err() && s.unpin(PeerId([7; 16])).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(s.pins().unwrap(), BTreeSet::from([[7; 32]]), "nothing was lost");
        std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(s.pins().is_err());
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_own_store_that_others_can_only_read_is_made_private_and_its_pins_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("tighten");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        s.pin([7; 32]).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = Store::open(&dir).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("pins.txt"))), (0o700, 0o600));
        assert_eq!(again.pins().unwrap(), BTreeSet::from([[7; 32]]));
        assert!(again.take_warnings().is_empty());
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_pins_file_swapped_for_a_fifo_in_a_folder_others_can_write_never_hangs_the_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("fifo");
        Store::open(&dir).unwrap().identity().unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        if !std::process::Command::new("mkfifo")
            .arg(dir.join("pins.txt"))
            .status()
            .is_ok_and(|s| s.success())
        {
            return cleanup(dir);
        }
        let d = dir.clone();
        let (done, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(Store::open(&d).is_ok()));
        assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "open hung");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_others_can_write_stays_refused_and_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        for (dir_mode, pins_mode) in [(0o775, 0o600), (0o700, 0o660), (0o755, 0o666)] {
            let dir = temp_dir("tighten-writable");
            let s = Store::open(&dir).unwrap();
            s.identity().unwrap();
            s.pin([7; 32]).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(dir_mode)).unwrap();
            std::fs::set_permissions(dir.join("pins.txt"), std::fs::Permissions::from_mode(pins_mode)).unwrap();
            let again = Store::open(&dir).unwrap();
            assert_eq!((mode(&dir), mode(&dir.join("pins.txt"))), (dir_mode, pins_mode));
            assert!(again.pins().is_err());
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            cleanup(dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_open_folder_without_a_certificate_is_not_the_stores_to_chmod() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("nocert");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        Store::open(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o775);
        cleanup(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_pins_file_is_not_blessed_by_tightening_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("linkpins");
        let s = Store::open(&dir).unwrap();
        s.identity().unwrap();
        let elsewhere = temp_dir("linkpins-target");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("pins.txt"), "").unwrap();
        std::fs::set_permissions(elsewhere.join("pins.txt"), std::fs::Permissions::from_mode(0o666)).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("pins.txt"), dir.join("pins.txt")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let again = Store::open(&dir).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(&elsewhere.join("pins.txt")), 0o666);
        assert!(again.pins().is_err());
        cleanup(dir);
        cleanup(elsewhere);
    }

    #[test]
    fn the_chmod_hint_survives_a_quote_in_the_path() {
        let text = StoreWarning::PinsOpenToOthers(PathBuf::from("/a'b")).to_string();
        assert!(text.ends_with(r"chmod -R go-w '/a'\''b'"), "{text}");
    }

    #[test]
    fn pins_round_trip_and_dedupe() {
        let dir = temp_dir("pins");
        let s = Store::open(&dir).unwrap();
        assert!(s.pins().unwrap().is_empty());
        s.pin([7; 32]).unwrap();
        s.pin([7; 32]).unwrap();
        s.pin([9; 32]).unwrap();
        assert_eq!(
            Store::open(&dir).unwrap().pins().unwrap(),
            BTreeSet::from([[7; 32], [9; 32]])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pairing_key_lives_beside_its_pin_and_goes_with_it() {
        let dir = temp_dir("pinkeys");
        let s = Store::open(&dir).unwrap();
        let (k1, k2) = (PairKey::from_bytes([0xaa; 32]), PairKey::from_bytes([0xbb; 32]));
        s.pin_keyed([1; 32], k1).unwrap();
        s.pin([1; 32]).unwrap(); // a plain pin never drops the key already there
        s.pin([2; 32]).unwrap(); // no key: a pin discovery does not recognise
        s.pin_keyed([3; 32], k1).unwrap();
        s.pin_keyed([3; 32], k2).unwrap(); // pairing again replaces it
        let reopened = Store::open(&dir).unwrap().pin_map().unwrap();
        assert_eq!(
            reopened,
            PinMap::from([([1; 32], Some(k1)), ([2; 32], None), ([3; 32], Some(k2))])
        );
        assert_eq!(s.pins().unwrap().len(), 3);
        assert!(s.unpin(PeerId([1; 16])).unwrap());
        assert!(
            !std::fs::read_to_string(dir.join("pins.txt"))
                .unwrap()
                .contains(&hex(&[0xaa; 32]))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_pin_lines_are_skipped_and_pinning_still_works() {
        let dir = temp_dir("corrupt");
        let s = Store::open(&dir).unwrap();
        std::fs::write(dir.join("pins.txt"), "not hex\n").unwrap();
        assert!(s.pins().unwrap().is_empty());
        s.pin([5; 32]).unwrap();
        assert_eq!(s.pins().unwrap(), BTreeSet::from([[5; 32]]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
