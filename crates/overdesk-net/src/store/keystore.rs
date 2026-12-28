// SPDX-License-Identifier: AGPL-3.0-only
//! Where the device's private key (PKCS#8 DER) lives.
//!
//! - macOS: a Keychain generic password, service [`SERVICE`], account = store directory.
//! - Windows: a DPAPI blob (current user) in `key.dpapi` inside the store directory.
//! - Linux, FreeBSD and OpenBSD: the freedesktop Secret Service (GNOME Keyring, KWallet) item
//!   `service = SERVICE, store = <store directory>`. When no Secret Service is usable
//!   (headless, no session bus, keyring locked) the 0600 `key.der` file is used instead,
//!   and a `key.der` from such a run is moved into the Secret Service on the next load
//!   that finds one (stored, read back, then deleted; the key bytes never change).
//! - iOS: a Keychain generic password in the access group the app shares with its extensions,
//!   readable after the first unlock and never leaving the device. The account is the store
//!   directory's name for the device key, and the hash of its `cert.der` for a named secret. The
//!   files of the file store are moved in on the next load (stored, read back, then deleted).
//! - Elsewhere: the plain `key.der` file with mode 0600.

use std::path::Path;

use super::StoreWarning;
use crate::transport::NetError;
use zeroize::Zeroizing;

/// Keychain service name of the device key on macOS and iOS.
#[cfg(any(target_os = "macos", target_os = "ios", free_unix, test))]
const SERVICE: &str = "org.overdesk.Overdesk.device-key";

/// Service name of the named secrets (`Store::save_secret`), apart from the device key's.
#[cfg(any(target_os = "macos", target_os = "ios", free_unix, test))]
const SECRETS: &str = "org.overdesk.Overdesk.secret";

/// Deletes the `key.der` of `dir`, which only duplicates the key the OS store holds. A failed
/// delete (a missing file is fine) is a warning, and the file is emptied instead. An emptied file
/// stays in place: loads pass over it as no key, so its old key is never taken for a newer one,
/// and only the next save of the device key tries to delete it again.
#[cfg(all(unix, any(free_unix, test)))]
pub(super) fn remove_stale_key_file(dir: &Path, w: &mut Vec<StoreWarning>) {
    if let Err(e) = std::fs::remove_file(dir.join("key.der"))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        w.push(StoreWarning::StaleKeyFile(e.to_string()));
        let _ = empty_plain_file(&dir.join("key.der"));
    }
}

/// Empties `path` only when it is a plain file: a link, a FIFO or a missing file is left alone (the
/// warning is already given). It is seen by lstat, opened without creating, and seen again; the same
/// inode both times means the descriptor is that plain file and not a link swapped in meanwhile.
/// Gives whether the file was emptied.
#[cfg(all(unix, any(free_unix, target_os = "ios", test)))]
fn empty_plain_file(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(before) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !before.is_file() {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return false;
    };
    file.metadata()
        .is_ok_and(|m| (m.dev(), m.ino()) == (before.dev(), before.ino()))
        && file.set_len(0).is_ok()
}

/// Ends the move of a key or secret `file` into the OS store. `read_back` is what reading the
/// store after saving `key` gave: only the identical bytes let the file go, and in every other
/// case the file stays and the reason is a warning, so the key is never lost.
#[cfg(any(free_unix, target_os = "ios", all(unix, test)))]
pub(super) fn finish_import(
    file: &Path,
    key: &[u8],
    read_back: Result<Option<Zeroizing<Vec<u8>>>, String>,
    w: &mut Vec<StoreWarning>,
) {
    match read_back {
        Ok(Some(back)) if back.as_slice() == key => {
            if let Err(e) = std::fs::remove_file(file) {
                w.push(StoreWarning::MigratedKeyFileKept(e.to_string()));
            }
        }
        Ok(_) => w.push(StoreWarning::ImportNotReadBack),
        Err(e) => w.push(StoreWarning::ImportFailed(e)),
    }
}

// Each backend (`imp`) provides the same three functions. `name` is `None` for the device
// key and `Some(secret name)` for a named secret (already checked by `Store::save_secret`).
//
// - `load(dir, name, w)`: reads it; `Ok(None)` if none is stored (or, on Linux, FreeBSD and OpenBSD, none is
//   reachable: a locked or absent Secret Service with no file). The caller must therefore
//   never treat `None` as licence to replace an existing certificate; see `Store::identity`.
//   Errors are `NetError::Io`: the store cannot be read or (Windows) the blob cannot be
//   unprotected.
// - `save(dir, name, secret, w)`: stores it, replacing any previous one; `NetError::Io` if it
//   cannot be protected or written.
// - `delete(dir, name)`: removes it; a missing one is not an error. `NetError::Io` if the
//   store refuses the removal.
#[cfg(any(test, feature = "test-keystore"))]
pub use fake::use_real;
#[cfg(any(test, feature = "test-keystore"))]
pub(super) use fake::{delete, load, save};
#[cfg(not(any(test, feature = "test-keystore")))]
pub(super) use imp::{delete, load, save};

/// Tests only (this crate's own, or another crate's with the `test-keystore` feature, which only
/// `[dev-dependencies]` turn on): a key store that never touches the user's real one, so a test run
/// leaves nothing in the Keychain, Credential store or Secret Service. Here it is in memory, so the
/// many Store tests do not each pay for the real one (about a second per test on the macOS
/// Keychain); under the feature it is the 0600 files of [`file`], which a daemon started by a test
/// shares with it. A test calls [`use_real`] to run on `imp`.
#[cfg(any(test, feature = "test-keystore"))]
mod fake {
    use super::{NetError, Path, StoreWarning, Zeroizing, imp};
    use std::cell::Cell;

    #[cfg(not(test))]
    use super::file as backend;
    #[cfg(test)]
    use mem as backend;

    thread_local!(static REAL: Cell<bool> = const { Cell::new(false) });

    /// Puts the real platform store behind this test thread's [`load`], [`save`] and [`delete`].
    pub fn use_real() {
        REAL.set(true);
    }

    /// Stand-in for [`imp::load`].
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        if REAL.get() {
            return imp::load(dir, name, w);
        }
        backend::load(dir, name, w)
    }

    /// Stand-in for [`imp::save`].
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        if REAL.get() {
            return imp::save(dir, name, secret, w);
        }
        backend::save(dir, name, secret, w)
    }

    /// Stand-in for [`imp::delete`].
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        if REAL.get() {
            return imp::delete(dir, name);
        }
        backend::delete(dir, name)
    }

    /// The in-memory store of this crate's own tests.
    #[cfg(test)]
    mod mem {
        use super::{NetError, Path, StoreWarning, Zeroizing};
        use std::path::PathBuf;
        use std::sync::Mutex;

        /// A store entry: its directory and name (`None` is the device key).
        type Entry = (PathBuf, Option<String>);

        /// Every entry's secret.
        static MEM: Mutex<Vec<(Entry, Vec<u8>)>> = Mutex::new(Vec::new());

        /// The [`Entry`] of a store entry.
        fn entry(dir: &Path, name: Option<&str>) -> Entry {
            (dir.to_path_buf(), name.map(str::to_owned))
        }

        /// The secret of an entry, if any.
        pub(super) fn load(
            dir: &Path,
            name: Option<&str>,
            _w: &mut Vec<StoreWarning>,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
            let e = entry(dir, name);
            let mem = MEM.lock().unwrap();
            Ok(mem
                .iter()
                .find(|(k, _)| *k == e)
                .map(|(_, v)| Zeroizing::new(v.clone())))
        }

        /// Stores a secret, replacing any previous one.
        pub(super) fn save(
            dir: &Path,
            name: Option<&str>,
            secret: &[u8],
            _w: &mut Vec<StoreWarning>,
        ) -> Result<(), NetError> {
            delete(dir, name)?;
            MEM.lock().unwrap().push((entry(dir, name), secret.to_vec()));
            Ok(())
        }

        /// Removes an entry; a missing one is not an error.
        pub(super) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
            let e = entry(dir, name);
            MEM.lock().unwrap().retain(|(k, _)| *k != e);
            Ok(())
        }
    }
}

/// The frames between the app and its short-lived Keychain helper process (macOS). The first
/// Keychain call makes the Security framework read the whole login keychain file into memory
/// and keep it, so the calls run in a child of the same executable whose memory dies with it.
///
/// Challenge (helper to parent): [`NONCE`] random bytes, sent once the parent has passed the first check.
/// Request (socket): the challenge echoed, then `op u8, service u16+bytes, account u16+bytes, secret u32+bytes`.
/// Reply (same socket): `status u8, payload u32+bytes`. Integers are big-endian.
#[cfg(any(target_os = "macos", test))]
mod helper {
    use super::{SECRETS, SERVICE};
    use std::io::Read;
    use zeroize::Zeroizing;

    /// Most bytes of a secret or reply payload; a PKCS#8 key is about 140.
    pub(super) const MAX: usize = 16 * 1024;
    /// Bytes of the helper's challenge.
    #[cfg(target_os = "macos")]
    pub(super) const NONCE: usize = 16;

    /// The reply status of a success.
    pub(super) const OK: u8 = 0;
    /// The reply status of "no such item".
    pub(super) const NOT_FOUND: u8 = 1;
    /// The reply status of a failure; the payload is the message.
    pub(super) const FAILED: u8 = 2;

    /// What the helper does.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Op {
        /// Read the item.
        Load = 1,
        /// Create or replace the item.
        Save = 2,
        /// Remove the item.
        Delete = 3,
    }

    /// One validated request.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Request {
        /// The operation.
        pub op: Op,
        /// The Keychain service: always [`SERVICE`] or [`SECRETS`].
        pub service: String,
        /// The Keychain account: an absolute store path, as the code builds it.
        pub account: String,
        /// The secret to save; empty otherwise.
        pub secret: Zeroizing<Vec<u8>>,
    }

    /// Appends `bytes` with a length prefix of `N` bytes.
    fn put<const N: usize>(out: &mut Vec<u8>, bytes: &[u8]) {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes();
        out.extend_from_slice(&len[4 - N..]);
        out.extend_from_slice(bytes);
    }

    /// Encodes a request.
    pub(super) fn encode_request(op: Op, service: &str, account: &str, secret: &[u8]) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(vec![op as u8]);
        put::<2>(&mut out, service.as_bytes());
        put::<2>(&mut out, account.as_bytes());
        put::<4>(&mut out, secret);
        out
    }

    /// Reads a length prefix of `N` bytes and then that many bytes, at most `max`.
    fn take<const N: usize>(r: &mut impl Read, max: usize) -> Result<Zeroizing<Vec<u8>>, String> {
        let mut len = [0u8; 4];
        r.read_exact(&mut len[4 - N..]).map_err(|e| e.to_string())?;
        let len = u32::from_be_bytes(len) as usize;
        if len > max {
            return Err("frame too large".into());
        }
        let mut v = Zeroizing::new(vec![0u8; len]);
        r.read_exact(&mut v).map_err(|e| e.to_string())?;
        Ok(v)
    }

    /// Decodes a request, refusing any service but the two this code uses, and any account that
    /// is not an absolute path (the helper can then read no item the app does not own).
    pub(super) fn decode_request(mut r: impl Read) -> Result<Request, String> {
        let mut op = [0u8; 1];
        r.read_exact(&mut op).map_err(|e| e.to_string())?;
        let op = match op[0] {
            1 => Op::Load,
            2 => Op::Save,
            3 => Op::Delete,
            _ => return Err("unknown operation".into()),
        };
        let text = |v: Zeroizing<Vec<u8>>| String::from_utf8(v.to_vec()).map_err(|_| "not text".to_owned());
        let service = text(take::<2>(&mut r, 256)?)?;
        if service != SERVICE && service != SECRETS {
            return Err("service refused".into());
        }
        let account = text(take::<2>(&mut r, 4096)?)?;
        if !account.starts_with('/') {
            return Err("account refused".into());
        }
        let secret = take::<4>(&mut r, MAX)?;
        Ok(Request {
            op,
            service,
            account,
            secret,
        })
    }

    /// Encodes a reply.
    pub(super) fn encode_reply(status: u8, payload: &[u8]) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(vec![status]);
        put::<4>(&mut out, payload);
        out
    }

    /// Decodes a reply into its status and payload; trailing bytes are an error.
    pub(super) fn decode_reply(bytes: &[u8]) -> Result<(u8, Zeroizing<Vec<u8>>), String> {
        let mut r = bytes;
        let mut status = [0u8; 1];
        r.read_exact(&mut status).map_err(|e| e.to_string())?;
        let payload = take::<4>(&mut r, MAX)?;
        if r.is_empty() {
            Ok((status[0], payload))
        } else {
            Err("trailing bytes".into())
        }
    }
}

/// Environment variable that makes a process the Keychain helper (see [`keychain_helper_main`]).
#[cfg(target_os = "macos")]
const HELPER_ENV: &str = "OVERDESK_KEYCHAIN_HELPER";

/// Whether the process called [`keychain_helper_main`], so its own executable can serve as the
/// helper. Test binaries and examples never do, and use the Keychain in-process.
#[cfg(target_os = "macos")]
static HELPER_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Call first thing in `main` of every binary that opens a [`Store`](super::Store).
///
/// On macOS the Security framework keeps the whole login keychain in memory after the first
/// call, so the app runs its Keychain calls in a short-lived child of its own executable. The
/// child is started with `OVERDESK_KEYCHAIN_HELPER` set and a Unix socket (from the parent's
/// `socketpair`) as stdin and stdout. Here it checks that the process at the socket's other end
/// (on Darwin the last one to send on it, as it is now) is its own parent and runs this very code
/// (by its audit token and the code signature). Only then does it send a random challenge, which
/// the request must echo, so the request was written after the parent was already our code. It
/// checks the peer again after the request, right before acting on it, does the one operation
/// requested, replies on the socket and exits. Any other peer gets no reply and exit code 1. In
/// any other process this points any stdin, stdout or stderr that is a socket at `/dev/null`, so
/// this code never sends on a socket it inherited and cannot become the last sender after someone
/// else answered the challenge; if that fails, the process exits at once. Then it marks the
/// executable as able to be the helper. On other platforms it does nothing.
#[doc(hidden)]
pub fn keychain_helper_main() {
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os(HELPER_ENV).is_some() {
            // Anyone can set the variable: only a peer that is this very code gets a reply.
            std::process::exit(if imp::serve() { 0 } else { 1 });
        }
        imp::detach_inherited_sockets();
        HELPER_READY.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether [`keychain_helper_main`] found a socket on stdin, stdout or stderr and pointed it at
/// `/dev/null`, so that the program can put it in its log. Always false off macOS.
#[doc(hidden)]
pub fn stdio_socket_detached() -> bool {
    STDIO_DETACHED.load(std::sync::atomic::Ordering::Relaxed)
}

/// What [`stdio_socket_detached`] reports.
static STDIO_DETACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests only: sends this executable's helper child a request it refuses before any Keychain call
/// (its account is no absolute path), so a test can run the whole exchange, challenge included,
/// without the Keychain. Returns the helper's answer text, or why there was none.
#[cfg(all(target_os = "macos", feature = "test-keystore"))]
#[doc(hidden)]
pub fn helper_probe() -> Result<String, String> {
    probe_with(&std::env::current_exe().map_err(|e| e.to_string())?)
}

/// [`helper_probe`] with the helper started from `exe`.
#[cfg(all(target_os = "macos", feature = "test-keystore"))]
fn probe_with(exe: &Path) -> Result<String, String> {
    let req = helper::Request {
        op: helper::Op::Load,
        service: SERVICE.into(),
        account: "not-absolute".into(),
        secret: Zeroizing::new(Vec::new()),
    };
    match imp::via_child(exe, &req, imp::TIMEOUT) {
        Ok((_, text)) => Ok(String::from_utf8_lossy(&text).into_owned()),
        Err(imp::ChildError::Unavailable(m) | imp::ChildError::Failed(m)) => Err(m),
    }
}

/// macOS: Keychain generic password, through the helper process.
#[cfg(target_os = "macos")]
mod imp {
    use super::helper::{self, FAILED, NOT_FOUND, OK, Op};
    use super::{HELPER_ENV, HELPER_READY, NetError, Path, SECRETS, SERVICE, StoreWarning, Zeroizing};
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::sync::{Once, atomic::Ordering, mpsc};
    use std::time::Duration;

    /// `errSecItemNotFound`.
    const NOT_FOUND_CODE: i32 = -25300;

    /// How long the helper may take; an unlock prompt left unanswered ends this way.
    pub(super) const TIMEOUT: Duration = Duration::from_secs(120);

    /// The Keychain service and account: the device key's are the store's directory path,
    /// a named secret's add `#name` under its own service.
    pub(super) fn target(dir: &Path, name: Option<&str>) -> (&'static str, String) {
        let account = dir.to_string_lossy().into_owned();
        match name {
            None => (SERVICE, account),
            Some(name) => (SECRETS, format!("{account}#{name}")),
        }
    }

    /// Runs one request in this process: the helper's work, and the fallback. An item that is not
    /// there is [`NOT_FOUND`] for every operation (deleting nothing is a success to [`unit`]).
    pub(super) fn direct(req: &helper::Request) -> (u8, Zeroizing<Vec<u8>>) {
        let empty = || Zeroizing::new(Vec::new());
        let done = match req.op {
            Op::Load => get_generic_password(&req.service, &req.account).map(Zeroizing::new),
            Op::Save => set_generic_password(&req.service, &req.account, &req.secret).map(|()| empty()),
            Op::Delete => delete_generic_password(&req.service, &req.account).map(|()| empty()),
        };
        status(done)
    }

    /// The reply for the Keychain's answer: a missing item is [`NOT_FOUND`], any other error [`FAILED`] with its text.
    pub(super) fn status(
        done: Result<Zeroizing<Vec<u8>>, security_framework::base::Error>,
    ) -> (u8, Zeroizing<Vec<u8>>) {
        match done {
            Ok(payload) => (OK, payload),
            Err(e) if e.code() == NOT_FOUND_CODE => (NOT_FOUND, Zeroizing::new(Vec::new())),
            Err(e) => (FAILED, Zeroizing::new(format!("io: keychain: {e}").into_bytes())),
        }
    }

    pub(super) use peer::challenge;
    pub(super) use peer::detach_inherited_sockets;
    #[cfg(test)]
    pub(super) use peer::detach_with;

    /// Checks of the process on the other end of a socket, by its audit token and code signature.
    #[allow(unsafe_code)] // hand-declared Security/CoreFoundation calls; every reference is released
    mod peer {
        use std::ffi::c_void;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::ptr::{null, null_mut};

        /// A CoreFoundation or Security object pointer.
        type Ref = *const c_void;

        /// `SOL_LOCAL` and `LOCAL_PEERTOKEN` of `<sys/un.h>`.
        const SOL_LOCAL: i32 = 0;
        /// See [`SOL_LOCAL`].
        const LOCAL_PEERTOKEN: i32 = 6;
        /// `PROC_PIDLISTFDS` (libproc): the open descriptors, as `proc_fdinfo` records of 8 bytes.
        const PROC_PIDLISTFDS: i32 = 1;
        /// `PROX_FDTYPE_SOCKET` (libproc): a `proc_fdinfo` type.
        const PROX_FDTYPE_SOCKET: i32 = 2;
        /// `sizeof(audit_token_t)`: eight `u32`.
        const TOKEN_LEN: usize = 32;

        // Both frameworks are linked already, by `security-framework`.
        unsafe extern "C" {
            static kSecGuestAttributeAudit: Ref;
            static kCFTypeDictionaryKeyCallBacks: u8;
            static kCFTypeDictionaryValueCallBacks: u8;
            fn CFRelease(r: Ref);
            fn CFDataCreate(alloc: Ref, bytes: *const u8, len: isize) -> Ref;
            fn CFDictionaryCreate(
                alloc: Ref,
                keys: *const Ref,
                values: *const Ref,
                n: isize,
                key_callbacks: *const c_void,
                value_callbacks: *const c_void,
            ) -> Ref;
            fn SecCodeCopySelf(flags: u32, out: *mut Ref) -> i32;
            fn SecCodeCopyDesignatedRequirement(code: Ref, flags: u32, out: *mut Ref) -> i32;
            fn SecCodeCopyGuestWithAttributes(host: Ref, attrs: Ref, flags: u32, out: *mut Ref) -> i32;
            fn SecCodeCheckValidity(code: Ref, flags: u32, requirement: Ref) -> i32;
            fn getsockopt(fd: i32, level: i32, name: i32, val: *mut c_void, len: *mut u32) -> i32;
            fn dup2(from: i32, to: i32) -> i32;
            fn close(fd: i32) -> i32;
            fn getpid() -> i32;
            fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
            fn getentropy(buf: *mut c_void, len: usize) -> i32;
        }

        /// Lets go of every socket this process was started with: 0, 1 and 2 are pointed at
        /// `/dev/null`, any other is closed. A process could start a helper, exec into Overdesk
        /// (same pid, still the helper's parent) holding the helper's socket on any descriptor,
        /// and have another process answer the challenge: one write of ours on that socket (a log
        /// line on stderr, or one through a planted `/dev/fd/N` link) would make us the last sender
        /// and the request pass [`is_our_code`]. This runs before anything of ours is open (each
        /// `main` calls [`crate::store::keychain_helper_main`] before it builds a runtime), so a
        /// socket here is always inherited. Listing descriptors and asking their type sends
        /// nothing, so it changes no last sender. Pipes, files and terminals are left alone, so
        /// terminal and launchd runs keep their output. A list or swap that fails ends the process
        /// silently: it must not write to a socket it could not let go of.
        pub(in super::super) fn detach_inherited_sockets() {
            let list = |fds: Option<&mut [[i32; 2]]>| match fds {
                // SAFETY: a null buffer asks proc_pidinfo only for the size the list needs.
                None => unsafe { proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) },
                Some(fds) => {
                    let size = i32::try_from(fds.len() * 8).unwrap_or(i32::MAX);
                    // SAFETY: `fds` is a writable buffer of `size` bytes of proc_fdinfo records (fd, type).
                    unsafe { proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), size) }
                }
            };
            // SAFETY: `detach_with` passes only a listed socket past stdio: inherited, and used by nothing here.
            let shut = |fd| unsafe { close(fd) } == 0;
            let swap = |from, to| {
                super::super::STDIO_DETACHED.store(true, std::sync::atomic::Ordering::Relaxed);
                // SAFETY: `detach_with` passes the open /dev/null and a listed socket on stdio; dup2 swaps `to`
                // in one step and touches no memory.
                unsafe { dup2(from, to) == to }
            };
            let null = || std::fs::OpenOptions::new().read(true).write(true).open("/dev/null");
            if !detach_with(list, shut, swap, null) {
                std::process::exit(1);
            }
        }

        /// The work of [`detach_inherited_sockets`], its system calls passed in: `list` fills the
        /// buffer with (fd, type) records and gives the bytes written (asked with `None`, the bytes
        /// it needs), `close` and `dup2` say whether they succeeded, and `open_null` opens
        /// `/dev/null`. False when a call failed or the list may be cut short: the process must end.
        pub(in super::super) fn detach_with(
            mut list: impl FnMut(Option<&mut [[i32; 2]]>) -> i32,
            mut close: impl FnMut(i32) -> bool,
            mut dup2: impl FnMut(i32, i32) -> bool,
            open_null: impl Fn() -> std::io::Result<std::fs::File>,
        ) -> bool {
            let Ok(need) = usize::try_from(list(None)) else {
                return false;
            };
            // Room for more than asked: nothing opens a descriptor in between, but a short list must never be trusted.
            let mut fds = vec![[0i32; 2]; need / 8 + 16];
            let Ok(got) = usize::try_from(list(Some(&mut fds))) else {
                return false;
            };
            if got == 0 || got >= fds.len() * 8 {
                return false; // no list, or one that may have been cut short
            }
            let mut null = None;
            for &[fd, kind] in &fds[..got / 8] {
                if kind != PROX_FDTYPE_SOCKET {
                    continue;
                }
                if fd > 2 {
                    if !close(fd) {
                        return false;
                    }
                    continue;
                }
                let Ok(null) = null.get_or_insert_with(&open_null).as_ref() else {
                    return false;
                };
                if !dup2(null.as_raw_fd(), fd) {
                    return false;
                }
            }
            true
        }

        /// A fresh random challenge, `None` if the system has no randomness to give.
        pub(in super::super) fn challenge() -> Option<[u8; super::helper::NONCE]> {
            let mut nonce = [0u8; super::helper::NONCE];
            // SAFETY: `nonce` is a writable buffer of the length given (at most 256, as getentropy allows).
            (unsafe { getentropy(nonce.as_mut_ptr().cast(), nonce.len()) } == 0).then_some(nonce)
        }

        /// An owned reference, released on drop.
        struct Owned(Ref);

        impl Drop for Owned {
            fn drop(&mut self) {
                // SAFETY: the pointer came from a Create/Copy call that returned it to us, once.
                unsafe { CFRelease(self.0) };
            }
        }

        /// Runs a Copy-style call that fills one out pointer; `None` on a non-zero status.
        fn copy(f: impl FnOnce(*mut Ref) -> i32) -> Option<Owned> {
            let mut out: Ref = null();
            (f(&raw mut out) == 0 && !out.is_null()).then(|| Owned(out))
        }

        /// Whether the process at `sock`'s other end is `pid` and is running this process's code.
        ///
        /// The peer is identified by its audit token (`LOCAL_PEERTOKEN`: on Darwin that of the
        /// process that last sent on the peer end, as that pid is now, so a process that has
        /// exec'd since resolves to its new code). That code is then checked against this
        /// process's own designated requirement (the signature identity, or the code hash for an
        /// ad-hoc build). Any failure is "no". The pid matters because the last sender need not be
        /// who wrote the request: another process could queue a request, then hand the socket to a
        /// signed app that sends after it. Darwin also counts a read on the peer end as use, so a
        /// peer that is reading while another process writes is still named: the check holds only
        /// while no other process has the socket open. Neither check alone proves the request is ours: a
        /// parent can queue one and then exec into Overdesk. [`super::serve_on`]'s challenge and
        /// [`detach_inherited_sockets`] close that.
        pub(super) fn is_our_code(sock: &UnixStream, pid: i32) -> bool {
            check(sock, pid).unwrap_or(false)
        }

        /// [`is_our_code`], `None` where any of the system calls fails or the peer is another pid.
        fn check(sock: &UnixStream, pid: i32) -> Option<bool> {
            let mut token = [0u32; TOKEN_LEN / 4];
            let mut len = TOKEN_LEN as u32;
            // SAFETY: `token` is a writable buffer of `len` bytes; getsockopt keeps no pointer.
            let got = unsafe {
                getsockopt(
                    sock.as_raw_fd(),
                    SOL_LOCAL,
                    LOCAL_PEERTOKEN,
                    token.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            // The token's sixth word is the pid (`audit_token_to_pid`).
            if got != 0 || len as usize != TOKEN_LEN || token[5].cast_signed() != pid {
                return None;
            }
            // SAFETY: each call gets live arguments (the token buffer, references owned above it),
            // the callbacks statics are the system's own, and every result is released by `Owned`.
            unsafe {
                let data = copy(|o| {
                    *o = CFDataCreate(null(), token.as_ptr().cast(), TOKEN_LEN as isize);
                    0
                })?;
                let (keys, values) = ([kSecGuestAttributeAudit], [data.0]);
                let attrs = copy(|o| {
                    *o = CFDictionaryCreate(
                        null(),
                        keys.as_ptr(),
                        values.as_ptr(),
                        1,
                        (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                        (&raw const kCFTypeDictionaryValueCallBacks).cast(),
                    );
                    0
                })?;
                let guest = copy(|o| SecCodeCopyGuestWithAttributes(null_mut::<c_void>().cast_const(), attrs.0, 0, o))?;
                let me = copy(|o| SecCodeCopySelf(0, o))?;
                let requirement = copy(|o| SecCodeCopyDesignatedRequirement(me.0, 0, o))?;
                Some(SecCodeCheckValidity(guest.0, 0, requirement.0) == 0)
            }
        }
    }

    /// The helper process: the socket is its stdin and stdout. The peer must be this process's
    /// parent (only [`via_child`] starts a helper on its own socket; a helper reparented to
    /// launchd fails). It is checked before the challenge is sent and again after the request, with nothing
    /// between that check and the Keychain call; a failed check ends it silently. Returns whether
    /// it answered. Nothing is logged.
    #[allow(unsafe_code)] // adopting descriptor 0, and one argument-less libc call
    pub(super) fn serve() -> bool {
        use std::os::fd::FromRawFd;
        unsafe extern "C" {
            fn getppid() -> i32;
        }
        // SAFETY: `getppid` takes nothing, touches no memory and always succeeds.
        let parent = unsafe { getppid() };
        // SAFETY: descriptor 0 is open and owned by this process, which exits after this call;
        // if it is no socket, the peer check fails.
        serve_on(unsafe { UnixStream::from_raw_fd(0) }, parent, challenge)
    }

    /// [`serve`] on any socket, whose peer must be process `pid`, with challenges from `challenge`
    /// ([`peer::challenge`]; `None` when the system has no randomness).
    pub(super) fn serve_on(
        mut sock: UnixStream,
        pid: i32,
        challenge: impl FnOnce() -> Option<[u8; helper::NONCE]>,
    ) -> bool {
        if !peer::is_our_code(&sock, pid) {
            return false;
        }
        // The parent is our code now; a request that echoes a challenge sent only now was written
        // since, so not by whatever ran under its pid before an exec.
        let Some(nonce) = challenge() else {
            return false;
        };
        let mut echo = [0u8; helper::NONCE];
        if sock.write_all(&nonce).is_err() || sock.read_exact(&mut echo).is_err() || echo != nonce {
            return false;
        }
        let request = helper::decode_request(&mut sock);
        if !peer::is_our_code(&sock, pid) {
            return false;
        }
        let (status, payload) = match request {
            Ok(req) => direct(&req),
            Err(e) => (FAILED, Zeroizing::new(e.into_bytes())),
        };
        sock.write_all(&helper::encode_reply(status, &payload)).is_ok()
    }

    /// Why [`via_child`] gave no reply.
    pub(super) enum ChildError {
        /// The helper did not start, refused (it exited without a reply, as after an update
        /// replaced the executable on disk) or is not our code: the caller may use the Keychain in-process.
        Unavailable(String),
        /// The helper ran and failed.
        Failed(String),
    }

    /// Runs one request in a child of `exe` (this executable) and returns its reply; a child silent for `timeout` fails.
    ///
    /// The child must be our own code ([`peer::is_our_code`]) once it has sent the challenge, while it waits for
    /// the request; one that is not is ended, and the caller uses the Keychain in-process. That stops a plain
    /// swapped executable from reading a secret being saved or feeding back one being loaded. It does not stop
    /// one that sends the challenge, hands its socket to a forked process and then execs into Overdesk under the
    /// same pid: the forked process reads the request. The helper's own check of us closes that by echoing a
    /// challenge it sent; this side has no such step. Nor is the reply checked, as the helper has exited by then.
    pub(super) fn via_child(
        exe: &Path,
        req: &helper::Request,
        timeout: Duration,
    ) -> Result<(u8, Zeroizing<Vec<u8>>), ChildError> {
        let unavailable = |e: &dyn std::fmt::Display| ChildError::Unavailable(e.to_string());
        // This process holds the other end and writes the request: that is what the helper authenticates.
        let (mut mine, theirs) = UnixStream::pair().map_err(|e| unavailable(&e))?;
        let theirs_out = theirs.try_clone().map_err(|e| unavailable(&e))?;
        let mut child = Command::new(exe)
            .env(HELPER_ENV, "1")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::from(OwnedFd::from(theirs_out)))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| unavailable(&e))?;
        let end = |child: &mut std::process::Child, e: ChildError| {
            let _ = child.kill();
            let _ = child.wait();
            e
        };
        // The challenge first: none at all means the helper refused (or is gone), and the caller may fall back.
        let _ = mine.set_read_timeout(Some(timeout));
        let mut nonce = Vec::with_capacity(helper::NONCE);
        match (&mut mine).take(helper::NONCE as u64).read_to_end(&mut nonce) {
            Ok(0) => return Err(end(&mut child, unavailable(&"refused (no reply)"))),
            Ok(n) if n == helper::NONCE => {}
            Ok(_) => {
                return Err(end(
                    &mut child,
                    ChildError::Failed("keychain helper: short challenge".into()),
                ));
            }
            Err(_) => return Err(end(&mut child, ChildError::Failed("keychain helper: timed out".into()))),
        }
        // The request may carry a secret: only our own code gets it (see the limits above).
        let ours = i32::try_from(child.id()).is_ok_and(|pid| peer::is_our_code(&mine, pid));
        if !ours {
            return Err(end(&mut child, unavailable(&"not our code")));
        }
        let _ = mine.set_read_timeout(None); // the reply has its own timeout below
        let mut frame = Zeroizing::new(nonce);
        frame.extend_from_slice(&helper::encode_request(req.op, &req.service, &req.account, &req.secret));
        let _ = mine.set_write_timeout(Some(timeout));
        if mine.write_all(&frame).is_err() {
            // A helper that refused has already gone, so the write fails.
            return Err(end(&mut child, unavailable(&"request not delivered")));
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // Sized for the largest reply, so reading never reallocates and leaves a copy behind.
            let mut buf = Zeroizing::new(Vec::with_capacity(helper::MAX + 16));
            let r = mine.take(helper::MAX as u64 + 16).read_to_end(&mut buf);
            let _ = tx.send(r.map(|_| buf));
        });
        let bytes = match rx.recv_timeout(timeout) {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => return Err(end(&mut child, ChildError::Failed(format!("keychain helper: {e}")))),
            Err(_) => return Err(end(&mut child, ChildError::Failed("keychain helper: timed out".into()))),
        };
        let exited_ok = child.wait().is_ok_and(|s| s.success());
        if bytes.is_empty() || !exited_ok {
            return Err(unavailable(&"refused (no reply)"));
        }
        helper::decode_reply(&bytes).map_err(|e| ChildError::Failed(format!("keychain helper: {e}")))
    }

    /// Runs one request: in the helper when this process can have one (it called [`keychain_helper_main`]
    /// and knows its own path), in-process otherwise.
    fn run(op: Op, dir: &Path, name: Option<&str>, secret: &[u8]) -> Result<(u8, Zeroizing<Vec<u8>>), NetError> {
        let (service, account) = target(dir, name);
        let req = helper::Request {
            op,
            service: service.to_owned(),
            account,
            secret: Zeroizing::new(secret.to_vec()),
        };
        let exe = HELPER_READY.load(Ordering::Relaxed).then(std::env::current_exe);
        answer(exe.and_then(Result::ok).as_deref(), &req)
    }

    /// Answers `req` in a child of `exe` if there is one, in-process if there is none or it cannot start.
    pub(super) fn answer(exe: Option<&Path>, req: &helper::Request) -> Result<(u8, Zeroizing<Vec<u8>>), NetError> {
        if let Some(exe) = exe {
            match via_child(exe, req, TIMEOUT) {
                Ok(reply) => return Ok(reply),
                Err(ChildError::Failed(m)) => return Err(NetError::Io(m)),
                Err(ChildError::Unavailable(m)) => {
                    static ONCE: Once = Once::new();
                    ONCE.call_once(|| {
                        overdesk_proto::log::warn(format_args!(
                            "keychain helper unavailable ({m}); using the Keychain in-process"
                        ));
                    });
                }
            }
        }
        Ok(direct(req))
    }

    /// Maps a reply that should carry no payload to a result.
    pub(super) fn unit((status, payload): (u8, Zeroizing<Vec<u8>>)) -> Result<(), NetError> {
        match status {
            OK | NOT_FOUND => Ok(()),
            _ => Err(NetError::Io(String::from_utf8_lossy(&payload).into_owned())),
        }
    }

    /// Backend of [`super::load`]; the Keychain has nothing to warn about.
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        _w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        secret(run(Op::Load, dir, name, &[])?)
    }

    /// Maps a [`Op::Load`] reply to the secret, `None` when there is none.
    pub(super) fn secret((status, payload): (u8, Zeroizing<Vec<u8>>)) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        match status {
            OK => Ok(Some(payload)),
            NOT_FOUND => Ok(None),
            _ => Err(NetError::Io(String::from_utf8_lossy(&payload).into_owned())),
        }
    }

    /// Backend of [`super::save`]; the Keychain has nothing to warn about.
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        _w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        unit(run(Op::Save, dir, name, secret)?)
    }

    /// Backend of [`super::delete`].
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        unit(run(Op::Delete, dir, name, &[])?)
    }
}

/// Windows: DPAPI blob in `key.dpapi`.
#[cfg(windows)]
#[allow(unsafe_code)] // FFI to DPAPI; every call is wrapped and its buffers are owned here.
mod imp {
    use super::{NetError, Path, StoreWarning, Zeroizing};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    /// Wraps a message as [`NetError::Io`].
    fn err(m: impl std::fmt::Display) -> NetError {
        NetError::Io(format!("dpapi: {m}"))
    }

    /// Borrows `b` as a DPAPI blob; `b` must outlive the blob.
    fn blob(b: &[u8]) -> Result<CRYPT_INTEGER_BLOB, NetError> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(b.len()).map_err(err)?,
            pbData: b.as_ptr().cast_mut(),
        })
    }

    /// Copies a DPAPI-allocated output blob into a `Vec` that wipes itself on drop, and frees it.
    ///
    /// # Safety
    ///
    /// `out` must be a blob filled in by a successful DPAPI call, not yet freed.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
        // A null pointer has nothing to read or free (a null slice pointer is undefined even for length 0).
        if out.pbData.is_null() {
            return Zeroizing::new(Vec::new());
        }
        let len = out.cbData as usize;
        // SAFETY: per the contract, pbData points to cbData readable bytes (none when empty).
        let v = Zeroizing::new(unsafe { std::slice::from_raw_parts(out.pbData, len) }.to_vec());
        // The buffer may hold a plaintext key: wipe it (volatile, so the compiler keeps the writes).
        for i in 0..len {
            // SAFETY: `i < len` bytes of the DPAPI allocation, which this function owns until freed below.
            unsafe { out.pbData.add(i).write_volatile(0) };
        }
        // SAFETY: DPAPI allocates the output with LocalAlloc, even when empty; freed exactly once here.
        unsafe { LocalFree(out.pbData.cast()) };
        v
    }

    /// Encrypts `plain` for the current user.
    fn protect(plain: &[u8]) -> Result<Vec<u8>, NetError> {
        let input = blob(plain)?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: `input` borrows `plain` for the call; `out` is a valid out-pointer.
        let ok = unsafe {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        // SAFETY: the call succeeded, so `out` is a fresh DPAPI allocation.
        Ok(unsafe { take(out) }.to_vec())
    }

    /// Decrypts a blob made by [`protect`]; garbage or another user's blob is an error.
    fn unprotect(blob_bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, NetError> {
        let input = blob(blob_bytes)?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: `input` borrows `blob_bytes` for the call; `out` is a valid out-pointer.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        // SAFETY: the call succeeded, so `out` is a fresh DPAPI allocation.
        Ok(unsafe { take(out) })
    }

    /// The DPAPI file of the device key or of a named secret.
    fn path(dir: &Path, name: Option<&str>) -> std::path::PathBuf {
        dir.join(name.map_or_else(|| "key.dpapi".to_owned(), |n| format!("secret-{n}.dpapi")))
    }

    /// Backend of [`super::load`]; DPAPI has nothing to warn about.
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        _w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        match std::fs::read(path(dir, name)) {
            Ok(b) => unprotect(&b).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    /// Backend of [`super::save`]; DPAPI has nothing to warn about.
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        _w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        super::super::write_private(&path(dir, name), &protect(secret)?)
    }

    /// Backend of [`super::delete`].
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        match std::fs::remove_file(path(dir, name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e)),
            _ => Ok(()),
        }
    }
}

/// What [`plan`] tells the Linux backend to do with the key it found.
#[cfg(any(free_unix, test))]
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The Secret Service holds the key; use it.
    UseSecretService,
    /// A `key.der` exists and the Secret Service is empty: move the file's key in.
    Migrate,
    /// The Secret Service is unusable: the file is the store (or there is no key yet).
    UseFile,
}

/// Chooses the backend from what was found. `ss` is `None` when the Secret Service is
/// unreachable or locked, `Some(key)` otherwise; `file` is the `key.der` key, if any. A `key.der`
/// that differs from the Secret Service key was saved while the keyring was locked, so it is the
/// newer (a reset then leaves the old key behind there): it is moved in, over the stale one or into an
/// empty keyring, but only when `file_trusted` (see [`file_may_replace`]); otherwise the Secret Service
/// key stays, or with an empty keyring the file stays the store, untouched.
#[cfg(any(free_unix, test))]
fn plan(ss: Option<Option<&[u8]>>, file: Option<&[u8]>, file_trusted: bool) -> Plan {
    match ss {
        Some(Some(key)) if file.is_none_or(|f| f == key) || !file_trusted => Plan::UseSecretService,
        Some(_) if file.is_some() && file_trusted => Plan::Migrate,
        _ => Plan::UseFile,
    }
}

/// Whether a Secret Service delete left no copy behind, from what the Linux `with_collection` saw:
/// outer `None` when there was no service or no default collection, so no item to remove; inner
/// `None` when it was locked or an item would not go, so a copy may remain.
#[cfg(any(free_unix, test))]
fn ss_cleared(reached: Option<Option<()>>) -> bool {
    reached.is_none_or(|done| done.is_some())
}

/// Runs `f` on a thread of its own and waits at most `limit` for what it returns. `None` if it took
/// longer (the thread is left to itself, so `f` owns all it uses) or panicked.
#[cfg(any(free_unix, test))]
fn within<T: Send + 'static>(limit: std::time::Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(limit).ok()
}

/// The `key.der` found next to a Secret Service key `held`. One identical to it is a leftover of an
/// interrupted migration: removed, or emptied if that fails, after which loads pass over it. A
/// different one that was not trusted is left alone, and said so.
#[cfg(all(unix, any(free_unix, test)))]
fn settle_key_file(dir: &Path, file: Option<&[u8]>, held: Option<&[u8]>, w: &mut Vec<StoreWarning>) {
    match file {
        None => {}
        Some(f) if Some(f) == held => {
            remove_stale_key_file(dir, w);
        }
        Some(_) => w.push(StoreWarning::StrayKeyFile),
    }
}

/// Whether a `key.der` holding `key` may replace a different Secret Service key: it matches
/// `cert.der` and nobody else could have written it. A stale or planted file fails.
#[cfg(all(unix, any(free_unix, test)))]
fn file_may_replace(dir: &Path, key: &[u8]) -> bool {
    let path = dir.join("key.der");
    std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        && super::shared_with_others(&[dir.to_path_buf(), path], super::effective_uid()).is_none()
        && std::fs::read(dir.join("cert.der")).is_ok_and(|c| matches!(super::key_matches_cert(&c, key), Ok(true)))
}

/// Whether the named secret's file in `dir` may be believed: its folder and itself belong to this user and
/// nobody else can write them, as for [`file_may_replace`].
#[cfg(all(unix, any(free_unix, test)))]
fn secret_file_is_ours(dir: &Path, name: &str) -> bool {
    let path = dir.join(format!("secret-{name}.bin"));
    super::shared_with_others(&[dir.to_path_buf(), path], super::effective_uid()).is_none()
}

/// Linux, FreeBSD and OpenBSD: Secret Service, with the 0600 `key.der` file as the fallback.
#[cfg(free_unix)]
mod imp {
    use super::{
        NetError, Path, Plan, SECRETS, SERVICE, StoreWarning, Zeroizing, empty_plain_file, file, file_may_replace,
        finish_import, plan, remove_stale_key_file, secret_file_is_ours, settle_key_file, ss_cleared, within,
    };
    use crate::transport::io;
    use secret_service::EncryptionType;
    use secret_service::blocking::{Collection, SecretService};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// How long the Secret Service may take: zbus waits for an answer without end, and a daemon that
    /// hangs or asks a question nobody sees never gives one. A locked keyring is skipped before any prompt, so
    /// this bounds a hung daemon, with room left for the first-run prompt that creates the default collection.
    const TIMEOUT: Duration = Duration::from_secs(30);

    /// Runs `f` against the default collection on a fresh thread, so the blocking zbus
    /// calls can never run inside the caller's tokio runtime (that would panic). Outer `None`
    /// if the service is unreachable or has no default collection; inner `None` if the
    /// collection is locked (unlocking could pop an interactive prompt, so a locked keyring
    /// counts as unavailable), `f` gave up, the thread panicked, or it all took longer than
    /// [`TIMEOUT`]. The DH session is used so the secret is encrypted on the bus. While an earlier call
    /// is still running (a hung daemon), it answers inner `None` at once, so a hung daemon leaves at
    /// most one blocked thread behind.
    fn with_collection<T: Send + 'static>(
        f: impl FnOnce(&Collection<'_>) -> Option<T> + Send + 'static,
    ) -> Option<Option<T>> {
        /// Whether a call's thread is still running; cleared when it ends, even by a panic.
        static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        if IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return Some(None);
        }
        let started = Instant::now();
        within(TIMEOUT, move || {
            let _done = Done;
            let ss = SecretService::connect(EncryptionType::Dh).ok()?;
            // Never `get_any_collection`: it falls back to the volatile `session` collection, whose
            // key vanishes at logout after the 0600 file was already deleted.
            let col = ss.get_default_collection().ok()?;
            let locked = col.is_locked().unwrap_or(true);
            // A daemon that wakes up after the caller gave up must not have an old change made to it.
            Some(if locked || started.elapsed() >= TIMEOUT {
                None
            } else {
                f(&col)
            })
        })
        .unwrap_or(Some(None))
    }

    /// The item attributes identifying this store's key, or its named secret.
    fn attrs(dir: &Path, name: Option<&str>) -> HashMap<&'static str, String> {
        // A different service, so a search for the device key never finds a named secret.
        let mut a = HashMap::from([
            ("service", name.map_or(SERVICE, |_| SECRETS).to_owned()),
            ("store", dir.to_string_lossy().into_owned()),
        ]);
        if let Some(name) = name {
            a.insert("secret", name.to_owned());
        }
        a
    }

    /// Borrows owned attributes in the form the Secret Service API takes.
    fn borrowed<'a>(a: &'a HashMap<&'static str, String>) -> HashMap<&'static str, &'a str> {
        a.iter().map(|(k, v)| (*k, v.as_str())).collect()
    }

    /// Reads the key: outer `None` = Secret Service unusable, inner `None` = no item.
    fn ss_get(dir: &Path, name: Option<&str>) -> Option<Option<Zeroizing<Vec<u8>>>> {
        let a = attrs(dir, name);
        with_collection(move |c| {
            let items = c.search_items(borrowed(&a)).ok()?;
            match items.first() {
                Some(i) => i.get_secret().ok().map(|s| Some(Zeroizing::new(s))),
                None => Some(None),
            }
        })
        .flatten()
    }

    /// Stores the key and reads it back; `true` only if it came back identical.
    fn ss_set(dir: &Path, name: Option<&str>, key: &[u8]) -> bool {
        let a = attrs(dir, name);
        let label = name.map_or_else(|| "Overdesk device key".to_owned(), |n| format!("Overdesk {n}"));
        let secret = Zeroizing::new(key.to_vec());
        let stored = with_collection(move |c| {
            c.create_item(&label, borrowed(&a), &secret, true, "application/octet-stream")
                .ok()
                .map(|_| ())
        });
        stored.flatten().is_some() && ss_get(dir, name).is_some_and(|k| k.is_some_and(|k| k.as_slice() == key))
    }

    /// Removes every Secret Service item of the device key or of a named secret. `false` if the
    /// keyring is locked or an item could not be removed, so a secret may remain. No service at all
    /// is `true`: a machine with no keyring daemon keeps its secrets in files only. If the daemon
    /// is merely down while an older copy sits in the keyring, that copy comes back on the next load.
    fn ss_delete(dir: &Path, name: Option<&str>) -> bool {
        let a = attrs(dir, name);
        ss_cleared(with_collection(move |c| {
            for i in c.search_items(borrowed(&a)).ok()? {
                i.delete().ok()?;
            }
            Some(())
        }))
    }

    /// Backend of [`super::load`]. A named secret is the Secret Service's, else the file's;
    /// the device key also migrates a `key.der` into the Secret Service.
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        if name.is_some() {
            // A file means the secret was saved while the keyring was out of reach, so it is newer
            // than any Secret Service copy: use it, and move it in (then drop it) once that works.
            // ... unless someone else could have written it, or it is empty (a save that could not
            // delete it emptied it): then the keyring's copy stands.
            if let Some(secret) =
                file::load(dir, name, w)?.filter(|s| !s.is_empty() && name.is_some_and(|n| secret_file_is_ours(dir, n)))
            {
                if ss_set(dir, name, &secret) {
                    let _ = file::delete(dir, name); // a file left behind is retried on the next load
                }
                return Ok(Some(secret));
            }
            return Ok(ss_get(dir, name).flatten());
        }
        let ss = ss_get(dir, None);
        let file_key = file::load(dir, None, w)?.filter(|k| !k.is_empty()); // an emptied one is no key
        let held = ss.as_ref().and_then(|k| k.as_ref());
        let trusted = file_key.as_ref().is_some_and(|f| file_may_replace(dir, f));
        match plan(
            ss.as_ref().map(|k| k.as_ref().map(|k| k.as_slice())),
            file_key.as_ref().map(|k| k.as_slice()),
            trusted,
        ) {
            Plan::UseSecretService => {
                settle_key_file(
                    dir,
                    file_key.as_deref().map(Vec::as_slice),
                    held.map(|k| k.as_slice()),
                    w,
                );
                Ok(ss.flatten())
            }
            Plan::Migrate => {
                if let Some(key) = &file_key {
                    // `ss_set` already read the key back.
                    let stored = if ss_set(dir, None, key) {
                        Ok(Some(key.clone()))
                    } else {
                        Err("the Secret Service did not take the key".to_owned())
                    };
                    finish_import(&dir.join("key.der"), key, stored, w);
                }
                Ok(file_key)
            }
            Plan::UseFile => Ok(file_key),
        }
    }

    /// Backend of [`super::save`]: the Secret Service, else the 0600 file.
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        if ss_set(dir, name, secret) {
            // The file would only hold a stale copy of the secret now, and a load would take it for
            // a newer one. One that cannot go is emptied instead, which a load passes over.
            if name.is_some() {
                if let Err(e) = file::delete(dir, name) {
                    if !empty_plain_file(&file::path(dir, name)) {
                        return Err(e);
                    }
                    w.push(StoreWarning::StaleKeyFile(e.to_string()));
                }
                return Ok(());
            }
            // The keyring holds the key now; a key.der that cannot go is only a warning.
            remove_stale_key_file(dir, w);
            return Ok(());
        }
        w.push(StoreWarning::KeptInFile);
        file::save(dir, name, secret, w)
    }

    /// Backend of [`super::delete`]: from both places.
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        let ss_clean = ss_delete(dir, name);
        file::delete(dir, name)?;
        if ss_clean {
            Ok(())
        } else {
            Err(io(
                "the Secret Service is locked or could not be cleared; the secret may remain",
            ))
        }
    }
}

/// iOS: Keychain generic password, in-process. No access group is named: an item goes to the
/// first `keychain-access-groups` entry of the process, which the app and its Share extension
/// have in common, and reads search every group the process has.
#[cfg(target_os = "ios")]
mod imp {
    use super::{NetError, Path, SECRETS, SERVICE, StoreWarning, Zeroizing, empty_plain_file, file, finish_import};
    use security_framework::access_control::{ProtectionMode, SecAccessControl};
    use security_framework::base::Error;
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, get_generic_password, set_generic_password,
        set_generic_password_options,
    };

    /// `errSecItemNotFound`.
    const NOT_FOUND_CODE: i32 = -25300;

    /// The Keychain service and account. The device key's account is the store folder's name, not
    /// its path: iOS can give the app group's folder a new path, and the key must still be found.
    ///
    /// Items outlive a deleted app, the folder does not. A reinstall overwrites the device key,
    /// but a named secret (a licence key, its token) belongs to the old one: its account is the
    /// hash of `cert.der`, so a new identity never sees it. An error without a `cert.der`.
    fn item(dir: &Path, name: Option<&str>) -> Result<(&'static str, String), NetError> {
        let Some(name) = name else {
            let folder = dir.file_name().unwrap_or_default().to_string_lossy();
            return Ok((SERVICE, folder.into_owned()));
        };
        let Some(cert) = super::super::read_plain(&dir.join("cert.der"))? else {
            return Err(NetError::Io("keychain: the store has no identity yet".into()));
        };
        let owner = overdesk_proto::hex::hex(&crate::pairing::fingerprint(&cert));
        Ok((SECRETS, format!("{owner}#{name}")))
    }

    /// Wraps a Keychain error as [`NetError::Io`].
    fn failed(e: Error) -> NetError {
        NetError::Io(format!("keychain: {e}"))
    }

    /// The item's secret, `None` when there is none.
    fn get(dir: &Path, name: Option<&str>) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        let (service, account) = item(dir, name)?;
        match get_generic_password(service, &account) {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(e) if e.code() == NOT_FOUND_CODE => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    /// Creates or updates the item. A new one can be read once the device has been unlocked after
    /// a start (the app works in the background) and is never restored onto another device.
    fn put(dir: &Path, name: Option<&str>, secret: &[u8]) -> Result<(), NetError> {
        let (service, account) = item(dir, name)?;
        // An update keeps the protection the item was made with; the query of one must not carry it.
        if get(dir, name)?.is_some() {
            return set_generic_password(service, &account, secret).map_err(failed);
        }
        let mut options = PasswordOptions::new_generic_password(service, &account);
        let protection = ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly;
        options.set_access_control(SecAccessControl::create_with_protection(Some(protection), 0).map_err(failed)?);
        set_generic_password_options(secret, options).map_err(failed)
    }

    /// Backend of [`super::load`]. A file of the file store is newer than any item (one left by
    /// an earlier install of the app), so it is used and moved in; it stays until that works.
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        // An emptied file (a save could not delete it) is no secret.
        let Some(secret) = file::load(dir, name, w)?.filter(|s| !s.is_empty()) else {
            return get(dir, name);
        };
        let read_back = put(dir, name, &secret)
            .and_then(|()| get(dir, name))
            .map_err(|e| e.to_string());
        finish_import(&file::path(dir, name), &secret, read_back, w);
        Ok(Some(secret))
    }

    /// Backend of [`super::save`]: the Keychain only.
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        put(dir, name, secret)?;
        // A file left now would be taken for a newer secret: one that cannot go is emptied.
        if let Err(e) = file::delete(dir, name) {
            if !empty_plain_file(&file::path(dir, name)) {
                return Err(e);
            }
            w.push(StoreWarning::StaleKeyFile(e.to_string()));
        }
        Ok(())
    }

    /// Backend of [`super::delete`]: the item and any file not yet moved in.
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        file::delete(dir, name)?;
        let (service, account) = item(dir, name)?;
        match delete_generic_password(service, &account) {
            Err(e) if e.code() != NOT_FOUND_CODE => Err(failed(e)),
            _ => Ok(()),
        }
    }
}

/// Platforms with no OS key store: the file is the store.
#[cfg(not(any(target_os = "macos", target_os = "ios", windows, free_unix)))]
use file as imp;

/// The 0600 `key.der` file.
#[cfg(any(not(any(target_os = "macos", windows)), all(feature = "test-keystore", not(test))))]
mod file {
    use super::{NetError, Path, StoreWarning, Zeroizing};
    use crate::transport::io;

    /// The 0600 file of the device key or of a named secret.
    pub(super) fn path(dir: &Path, name: Option<&str>) -> std::path::PathBuf {
        dir.join(name.map_or_else(|| "key.der".to_owned(), |n| format!("secret-{n}.bin")))
    }

    /// Backend of [`super::load`]; a plain file has nothing to warn about.
    pub(crate) fn load(
        dir: &Path,
        name: Option<&str>,
        _w: &mut Vec<StoreWarning>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, NetError> {
        Ok(super::super::read_plain(&path(dir, name))?.map(Zeroizing::new))
    }

    /// Backend of [`super::save`]; a plain file has nothing to warn about. iOS only reads these
    /// files, but for the test key store.
    #[cfg(any(not(target_os = "ios"), all(feature = "test-keystore", not(test))))]
    pub(crate) fn save(
        dir: &Path,
        name: Option<&str>,
        secret: &[u8],
        _w: &mut Vec<StoreWarning>,
    ) -> Result<(), NetError> {
        super::super::write_private(&path(dir, name), secret)
    }

    /// Backend of [`super::delete`].
    pub(crate) fn delete(dir: &Path, name: Option<&str>) -> Result<(), NetError> {
        match std::fs::remove_file(path(dir, name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
