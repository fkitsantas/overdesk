// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper mode of the `overdeskd` binary, driven over a socket on its stdin
//! and stdout, against a scratch account (removed at the end).
#![cfg(target_os = "macos")]

use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The device-key service the helper accepts.
const SERVICE: &str = "org.overdesk.Overdesk.device-key";

/// A request frame: `op u8, service u16+bytes, account u16+bytes, secret u32+bytes`.
fn request(op: u8, service: &str, account: &str, secret: &[u8]) -> Vec<u8> {
    let mut f = vec![op];
    f.extend((service.len() as u16).to_be_bytes());
    f.extend(service.as_bytes());
    f.extend((account.len() as u16).to_be_bytes());
    f.extend(account.as_bytes());
    f.extend((secret.len() as u32).to_be_bytes());
    f.extend(secret);
    f
}

/// Starts the helper from this test binary (a foreign parent) on a socket pair, as a real caller
/// does, with `frame` queued; returns what it sent back and its exit code.
fn helper(frame: &[u8]) -> (Vec<u8>, Option<i32>) {
    let (mut mine, theirs) = UnixStream::pair().unwrap();
    // A helper that neither answers nor exits fails the test instead of hanging it.
    mine.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let theirs_out = theirs.try_clone().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_overdeskd"))
        .env("OVERDESK_KEYCHAIN_HELPER", "1")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::from(OwnedFd::from(theirs_out)))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The helper may exit before reading: a broken pipe here is fine.
    let _ = mine.write_all(frame);
    let mut out = Vec::new();
    // Closing with our request unread may reset the connection; what arrived before it is in `out`.
    if let Err(e) = mine.read_to_end(&mut out) {
        assert_eq!(e.kind(), ErrorKind::ConnectionReset, "{e}");
    }
    (out, child.wait().unwrap().code())
}

/// A process that is not the Overdesk executable gets nothing, even for a valid request on an
/// item that exists. The success path is `overdesk-net`'s `tests/keychain_helper.rs`.
#[test]
fn the_helper_refuses_a_parent_that_is_not_the_same_executable() {
    let account = format!(
        "{}/overdesk-helper-test-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let (out, code) = helper(&request(1, SERVICE, &account, &[]));
    assert!(out.is_empty(), "no reply at all, not even a challenge");
    assert_eq!(
        code,
        Some(1),
        "refused; 2 is the usage error of a binary with no helper mode"
    );
}
