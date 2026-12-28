// SPDX-License-Identifier: AGPL-3.0-only
//! On-disk device identity and pinned peers.
//!
//! The directory is 0700 on Unix. The certificate (`cert.der`) and the pins
//! (`pins.txt`) are plain files; the private key is held by the OS where it can be: the
//! macOS Keychain, a Windows DPAPI blob (`key.dpapi`), or the Secret Service on Linux, FreeBSD and OpenBSD.
//! iOS keeps it in the Keychain too. Other platforms keep `key.der` with mode 0600. On Linux, FreeBSD and OpenBSD a `key.der` kept while no
//! Secret Service was reachable is moved into it later, and kept if that fails.
//!
//! `pins.txt` also holds each paired device's pairing key (the secret behind its rotating discovery
//! id and dial name) in plain hex, 0600 like the rest of the folder, not in the OS key store and not
//! wiped from memory. Whoever reads it can follow that device on the LAN; it cannot authenticate as
//! it, because the pin needs the private key. A privacy trade-off taken to keep one small file.

mod keystore;

#[cfg(all(target_os = "macos", feature = "test-keystore"))]
#[doc(hidden)]
pub use keystore::helper_probe;
#[doc(hidden)]
pub use keystore::keychain_helper_main;
#[doc(hidden)]
pub use keystore::stdio_socket_detached;
#[cfg(feature = "test-keystore")]
#[doc(hidden)]
pub use keystore::use_real as use_real_keystore;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::pairing::{Fingerprint, PairKey, peer_id};
use crate::transport::{Identity, NetError, io};
use overdesk_proto::PeerId;
use overdesk_proto::hex::{hex, unhex};
use overdesk_proto::sync::Relock;

/// The pinned peers and the key each was paired with; `None` for a pin without one, which discovery
/// does not recognise (the user pairs again).
pub type PinMap = BTreeMap<Fingerprint, Option<PairKey>>;

/// A directory holding this device's certificate (`cert.der`), its private key (see the
/// module docs for where) and its pinned peers (`pins.txt`, one line per peer: the hex fingerprint,
/// then the hex pairing key).
///
/// Where the key is a plain file (`key.der`), anyone who can read the directory can impersonate this
/// device; anyone who can write it can add a trusted peer. So it is kept owner-only.
pub struct Store {
    /// Canonical path of the store directory; it names the OS key store entry.
    dir: PathBuf,
    /// What the key store worked around since the last [`Store::take_warnings`].
    warnings: std::sync::Mutex<Vec<StoreWarning>>,
}

/// Something the key store coped with that its user may want to know about: a legacy `key.der`
/// that could not be cleaned up, or an import that was not completed. The store carries on (the
/// key is never lost), so these are reported through [`Store::take_warnings`], not as errors.
/// [`StoreWarning::PinsOpenToOthers`] and [`StoreWarning::PinsOwnedByOther`] are the exception:
/// they are never warnings, only the text of the [`NetError::Io`] that [`Store::identity`],
/// [`Store::pin_map`] and the store lock return when they refuse the folder.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreWarning {
    /// A file (`key.der` or a named secret's) that only duplicates what the OS store holds could not
    /// be deleted, so it was emptied. Loads pass over an emptied file; the next save of the same key
    /// or secret tries to delete it again.
    #[error("stale key file emptied but not removed, will retry: {0}")]
    StaleKeyFile(String),
    /// The key or a named secret was moved into the OS store but its old file could not be deleted.
    #[error("key migrated but its file not removed: {0}")]
    MigratedKeyFileKept(String),
    /// The OS store accepted the key or secret but did not give it back; its file is kept.
    #[error("key import did not read back; keeping its file")]
    ImportNotReadBack,
    /// The OS store refused the key or secret; its file is kept.
    #[error("key import failed, keeping its file: {0}")]
    ImportFailed(String),
    /// A `key.der` that is not this device's key, or that others could have written, was left
    /// alone: the key in the system keyring stays in use.
    #[error("a stray key.der differs from the keyring key and was ignored; delete it if it is not yours")]
    StrayKeyFile,
    /// The system keyring could not be used, so a secret is kept in a private file instead.
    #[error("The system keyring could not be reached, so a secret is kept in a private file instead.")]
    KeptInFile,
    /// The store folder or a file in it (`pins.txt`, `cert.der`, `key.der`) can be written by other
    /// users, so nobody there can be trusted to have left the pins or the device identity alone:
    /// none are loaded. Remove their write permission to pair again.
    #[error(
        "Other users on this computer can change Overdesk's settings folder, so Overdesk won't trust it or its paired devices. Run: chmod -R go-w '{}'",
        .0.display().to_string().replace('\'', r"'\''")
    )]
    PinsOpenToOthers(PathBuf),
    /// The store folder or a file in it (`pins.txt`, the device identity) belongs to another user, so
    /// a chmod cannot fix it: none are loaded. A run with sudo can leave a root-owned file behind, so
    /// the text gives the folder back to the user.
    #[error(
        "Overdesk's settings folder, or a file in it, belongs to another user, so Overdesk won't trust it or its paired devices. Make it yours again: sudo chown -R \"$USER\" '{}'",
        .0.display().to_string().replace('\'', r"'\''")
    )]
    PinsOwnedByOther(PathBuf),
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

/// Why `paths` (the store folder and a file in it) cannot be trusted by `me`: one belongs to another
/// user, or is writable by group or others, so someone else may have written it. Paths that do not
/// exist are skipped.
#[cfg(unix)]
fn shared_with_others(paths: &[PathBuf], me: u32) -> Option<StoreWarning> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metas: Vec<_> = paths.iter().filter_map(|p| std::fs::metadata(p).ok()).collect();
    if metas.iter().any(|m| m.uid() != me) {
        Some(StoreWarning::PinsOwnedByOther(paths[0].clone()))
    } else if metas.iter().any(|m| m.permissions().mode() & 0o022 != 0) {
        Some(StoreWarning::PinsOpenToOthers(paths[0].clone()))
    } else {
        None
    }
}

/// Whether the folder `dir` can be trusted by this process: it is owned by the effective user and not
/// writable by group or others, so nobody else could have written what it holds. Returns the reason
/// when it cannot. A folder that does not exist passes, and on Windows (where the folder is the
/// user's own by its access list) it always does.
///
/// Extension API used by Overdesk Pro, whose settings folder holds files it later acts on.
#[doc(hidden)]
#[must_use]
pub fn folder_shared_with_others(dir: &Path) -> Option<StoreWarning> {
    #[cfg(unix)]
    return shared_with_others(&[dir.to_path_buf()], effective_uid());
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Largest `pins.txt` read: some 500 keyed pins (130 bytes a line), far more than a desk has.
const MAX_PINS_BYTES: u64 = 64 * 1024;

/// Whether `dir` lies under none of the profile `roots`; no root at all counts as outside.
#[cfg_attr(not(windows), allow(dead_code))] // Only Windows reports it; the logic is tested everywhere.
fn outside_profile(dir: &Path, roots: &[PathBuf]) -> bool {
    !roots.iter().any(|root| dir.starts_with(root))
}

/// Makes a store folder whose only fault is that others can read it private again: 0700 for the
/// folder, 0600 for `pins.txt`. Only a folder that holds `cert.der` is treated as a store (never a
/// home folder it merely sits in), only when this user owns the folder, `cert.der` and a plain
/// `pins.txt` (opened without following a link, changed through the open file), and never when the
/// folder or `pins.txt` is writable by group or others: someone else may have written the pins, so
/// they stay refused. Every file is opened with `open` (`File::open`; a test opens another file, as a
/// swap between the checks would).
#[cfg(unix)]
fn tighten_own_store(dir: &Path, open: impl Fn(&Path) -> std::io::Result<std::fs::File>) {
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
        Ok(m) if m.is_file() && owned(m) => open(&pins).ok(),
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
    let chmod_dir = open(dir).and_then(|d| {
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

/// Creates `path`, which must not exist, for writing; on Unix with mode 0600, so the contents are
/// never briefly readable by others.
///
/// # Errors
///
/// Returns [`NetError::Io`] if the file exists or cannot be created.
pub fn create_private(path: &Path) -> Result<std::fs::File, NetError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path).map_err(io)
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
        let mut f = create_private(&tmp)?;
        std::io::Write::write_all(&mut f, bytes).map_err(io)?;
        f.sync_all().map_err(io)?;
        rename_retrying(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return written;
    }
    #[cfg(unix)]
    // The rename already happened: a failed sync only risks the new name after a power cut,
    // so it is logged, not reported as a failed write.
    if let Some(Err(e)) = path
        .parent()
        .map(|parent| std::fs::File::open(parent).and_then(|d| d.sync_all()))
    {
        overdesk_proto::log::warn(format!("could not sync the folder of {}: {e}", path.display()));
    }
    Ok(())
}

/// Refuses what is at `path` unless it is a plain file, a link to one or nothing: opening a FIFO hangs
/// for ever, and one planted while others could write the folder is still there once it is private.
fn plain_or_missing(path: &Path) -> Result<(), NetError> {
    if std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(io(format!(
            "{} is not a normal file. Delete it, then start Overdesk again.",
            path.display()
        )));
    }
    Ok(())
}

/// The bytes of the plain file at `path`, `None` if it does not exist. Read in one piece of its own
/// size, so a key leaves no unwiped copies of a growing buffer behind.
fn read_plain(path: &Path) -> Result<Option<Vec<u8>>, NetError> {
    plain_or_missing(path)?;
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}

/// The bytes of the file at `path`, `None` if it does not exist.
///
/// # Errors
///
/// [`NetError::Io`], naming the file, if it is not a plain file, cannot be read or is longer than
/// `cap` bytes: an error, not a truncation, so a partial read is never rewritten over the real file.
pub fn read_capped(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, NetError> {
    use std::io::Read;
    plain_or_missing(path)?;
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
    let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der)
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
            tighten_own_store(&dir, |p| std::fs::File::open(p));
        }
        #[cfg(not(unix))]
        let _ = existed;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut warnings = Vec::new();
        // No ACL code: a folder outside the profile is only reported (the profile's own are per-user).
        #[cfg(windows)]
        {
            let roots: Vec<PathBuf> = ["LOCALAPPDATA", "APPDATA", "USERPROFILE"]
                .iter()
                .filter_map(std::env::var_os)
                .filter_map(|root| std::fs::canonicalize(root).ok())
                .collect();
            if outside_profile(&dir, &roots) {
                warnings.push(StoreWarning::OutsideProfile(dir.clone()));
            }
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
    /// files untouched for a minute, so a writer in another process is not cut off. A folder others can
    /// write is left alone, as [`Store::open_lock`] refuses it.
    fn sweep_temp_files(&self) {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let stale = |name: &str| {
            let mut parts = name.strip_suffix(".tmp").unwrap_or("").rsplitn(3, '.');
            matches!((parts.next(), parts.next(), parts.next()), (Some(n), Some(pid), Some(f)) if digits(n) && digits(pid) && !f.is_empty())
        };
        // No `.lock` yet means nothing has written under it, so there is nothing to sweep.
        let Ok(lock) = self.open_lock(false) else {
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
    /// This does blocking file and OS key store I/O (on Linux, FreeBSD and OpenBSD it talks to the Secret
    /// Service on a helper thread); call it at startup or from `spawn_blocking`, not on
    /// a runtime worker.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if generation fails or the stored key is corrupt,
    /// [`NetError::KeyStore`] if the key store cannot read or keep the key or the certificate
    /// exists without a key, and [`NetError::Io`] if the folder cannot be locked, the certificate
    /// cannot be read or written, or (Unix) the store folder belongs to or can be written by
    /// another user.
    pub fn identity(&self) -> Result<Identity, NetError> {
        let _dir = self.lock_dir()?;
        // Warnings are collected apart and merged after: the mutex is not held across a Keychain
        // wait (a prompt may take a person's time), and the directory lock is, so two processes
        // still cannot generate two identities.
        self.warned(|w| self.identity_locked(w))
    }

    /// Runs `f` with a list for the key store's warnings and keeps them for [`Store::take_warnings`]
    /// once it returns, so the mutex is never held across a key store wait.
    fn warned<T>(&self, f: impl FnOnce(&mut Vec<StoreWarning>) -> T) -> T {
        let mut w = Vec::new();
        let result = f(&mut w);
        self.warnings.relock().append(&mut w);
        result
    }

    /// The body of [`Store::identity`], with the directory lock held by the caller.
    fn identity_locked(&self, w: &mut Vec<StoreWarning>) -> Result<Identity, NetError> {
        // Refused like the pins: another user who can write the folder or a key file could plant, delete or swap the identity.
        #[cfg(unix)]
        if let Some(warning) = shared_with_others(
            &[self.dir.clone(), self.dir.join("cert.der"), self.dir.join("key.der")],
            effective_uid(),
        ) {
            return Err(io(warning.to_string()));
        }
        let cert_path = self.dir.join("cert.der");
        let cert = read_plain(&cert_path)?;
        let key = keystore::load(&self.dir, None, w).map_err(key_store)?;
        match (cert, key) {
            (Some(cert), Some(key)) => {
                if !key_matches_cert(&cert, &key)? {
                    return Err(NetError::Tls("stored device key does not match cert.der".into()));
                }
                Ok(Identity::from_der(cert, key))
            }
            (Some(_), None) => Err(NetError::KeyStore(format!(
                "cert.der exists but its private key was not found (keyring locked or unreachable, or the \
                 entry was removed); not regenerating, as that would orphan every pairing{}",
                moved_folder_hint(&self.dir)
            ))),
            (None, _) => {
                let id = Identity::generate()?;
                let (cert, key) = id.to_der();
                // Key first: a crash between the writes then leaves no certificate, so the
                // next run regenerates instead of loading a certificate without its key.
                keystore::save(&self.dir, None, &key, w).map_err(key_store)?;
                write_private(&cert_path, &cert)?;
                Ok(id)
            }
        }
    }

    /// Keeps `secret` under `name` in the same protected place as the device key: the macOS or iOS
    /// Keychain, a Windows DPAPI blob, the Secret Service on Linux, FreeBSD and OpenBSD, else a 0600 file. It replaces
    /// any earlier secret of that name. For small secrets other Overdesk modules own (a key seed);
    /// the device key itself is [`Store::identity`]'s.
    ///
    /// `name` is 1 to 64 characters of `a-z`, `0-9`, `-` and `_`, as it becomes part of a file name.
    /// Blocking I/O, as [`Store::identity`].
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed, the secret cannot be protected or written,
    /// or (Unix) the store folder belongs to or can be written by another user.
    pub fn save_secret(&self, name: &str, secret: &[u8]) -> Result<(), NetError> {
        check_secret_name(name)?;
        // The two processes share the store: a load moving a file copy into the keyring must not
        // land after a newer save.
        let _dir = self.lock_dir()?;
        self.warned(|w| keystore::save(&self.dir, Some(name), secret, w))
    }

    /// The secret kept under `name`, or `None` if there is none (including a locked or
    /// unreachable Linux, FreeBSD or OpenBSD keyring with no file). Blocking I/O.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed, the store cannot be read,
    /// or (Unix) the store folder belongs to or can be written by another user.
    pub fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, NetError> {
        check_secret_name(name)?;
        let _dir = self.lock_dir()?;
        // Moves the buffer out, so the caller owns the one copy (it is not wiped from here).
        let result = self.warned(|w| keystore::load(&self.dir, Some(name), w));
        result.map(|s| s.map(|mut s| std::mem::take(&mut *s)))
    }

    /// Forgets the secret kept under `name`; there being none is not an error. Blocking I/O.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] if `name` is not allowed, the store refuses the removal,
    /// or (Unix) the store folder belongs to or can be written by another user.
    pub fn delete_secret(&self, name: &str) -> Result<(), NetError> {
        check_secret_name(name)?;
        let _dir = self.lock_dir()?;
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
        // Never on Windows, whose profile folder is already per-user.
        #[cfg(unix)]
        if let Some(warning) = self.pins_refusal() {
            return Err(io(warning.to_string()));
        }
        self.read_pins()
    }

    /// Why the pins are not trusted, if another user could add one: the folder or `pins.txt` belongs
    /// to someone else (who can always change it), or is writable by group or others.
    #[cfg(unix)]
    fn pins_refusal(&self) -> Option<StoreWarning> {
        self.pins_refusal_for(effective_uid())
    }

    /// [`Self::pins_refusal`] for the user `me`.
    #[cfg(unix)]
    fn pins_refusal_for(&self, me: u32) -> Option<StoreWarning> {
        shared_with_others(&[self.dir.clone(), self.dir.join("pins.txt")], me)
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
    /// processes sharing this directory cannot generate mismatched keys, lose a pin or bring back an
    /// older secret.
    fn lock_dir(&self) -> Result<std::fs::File, NetError> {
        let f = self.open_lock(true)?;
        f.lock().map_err(io)?;
        Ok(f)
    }

    /// Opens `<dir>/.lock`, making it first when `create`. A folder another user owns or can write is
    /// refused before anything in it is opened: they could swap `.lock` for a FIFO and hang the open.
    fn open_lock(&self, create: bool) -> Result<std::fs::File, NetError> {
        #[cfg(unix)]
        if let Some(warning) = shared_with_others(std::slice::from_ref(&self.dir), effective_uid()) {
            return Err(io(warning.to_string()));
        }
        let path = self.dir.join(".lock");
        plain_or_missing(&path)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)
            .map_err(io)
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

/// The end of the missing-key error: on macOS the Keychain item is named by the folder's path, so a
/// moved or renamed folder no longer finds it.
#[cfg(target_os = "macos")]
fn moved_folder_hint(dir: &Path) -> String {
    format!(
        ". If this folder was moved or renamed, delete cert.der and pins.txt in {} to start over (you'll pair again).",
        dir.display()
    )
}

/// The end of the missing-key error elsewhere: the key is not named by the folder's path.
#[cfg(not(target_os = "macos"))]
fn moved_folder_hint(_dir: &Path) -> String {
    String::new()
}

/// Marks a key store I/O failure as the key store's, so a caller can tell it from a folder fault
/// without reading its text; any other error (a corrupt key) is kept as it is.
fn key_store(e: NetError) -> NetError {
    match e {
        NetError::Io(m) => NetError::KeyStore(m),
        e => e,
    }
}

#[cfg(test)]
mod tests;
