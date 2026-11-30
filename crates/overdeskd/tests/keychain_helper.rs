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

/// Runs the helper on one request; returns the reply's status and payload.
fn helper(frame: &[u8]) -> (u8, Vec<u8>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_overdeskd"))
        .env("OVERDESK_KEYCHAIN_HELPER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(frame).unwrap();
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        out.len(),
        5 + u32::from_be_bytes(out[1..5].try_into().unwrap()) as usize
    );
    (out[0], out[5..].to_vec())
}

#[test]
fn the_helper_saves_loads_and_deletes_one_item_and_refuses_other_services() {
    let account = format!(
        "{}/overdesk-helper-test-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let (load, save, delete) = (1, 2, 3);
    assert_eq!(helper(&request(load, SERVICE, &account, &[])).0, 1, "not found first");
    assert_eq!(helper(&request(save, SERVICE, &account, b"key bytes")).0, 0);
    let got = helper(&request(load, SERVICE, &account, &[]));
    assert_eq!(got, (0, b"key bytes".to_vec()));
    // Another service is refused before the Keychain is touched.
    assert_eq!(helper(&request(load, "com.apple.other", &account, &[])).0, 2);
    assert_eq!(helper(&request(delete, SERVICE, &account, &[])).0, 0);
    assert_eq!(helper(&request(load, SERVICE, &account, &[])).0, 1, "gone");
}
