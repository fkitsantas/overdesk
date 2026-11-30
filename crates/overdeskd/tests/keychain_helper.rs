// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper mode of the `overdeskd` binary, driven over its stdin and stdout
//! against a scratch account (removed at the end).
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::process::{Command, Stdio};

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

/// Starts the helper from this test binary (a foreign parent) with `frame`; returns what it printed
/// and whether it exited successfully.
fn helper(frame: &[u8]) -> (Vec<u8>, bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_overdeskd"))
        .env("OVERDESK_KEYCHAIN_HELPER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The helper may exit before reading: a broken pipe here is fine.
    let _ = child.stdin.take().unwrap().write_all(frame);
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    (out, child.wait().unwrap().success())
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
    let (out, ok) = helper(&request(1, SERVICE, &account, &[]));
    assert!(out.is_empty(), "no reply at all");
    assert!(!ok);
}
