// SPDX-License-Identifier: AGPL-3.0-only
//! The plain-file key store, which this crate's unit tests replace with one in memory.
#![cfg(all(unix, feature = "test-keystore"))]

use overdesk_net::store::Store;

/// A FIFO planted as `key.der` while others could write the folder is still there once it is private.
#[test]
fn a_fifo_left_as_the_key_file_is_refused_and_never_hangs() {
    let dir = std::env::temp_dir().join(format!("overdesk-key-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    // Its own mode, or a umask of 002 has it refused as writable by others before it is read.
    let made = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(dir.join("key.der"))
        .status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo is part of every Unix");
    let (done, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(store.identity().err()));
    let refusal = rx.recv_timeout(std::time::Duration::from_secs(5));
    let refusal = refusal.expect("identity hung").expect("refused");
    assert!(refusal.to_string().contains("not a normal file"), "{refusal}");
    std::fs::remove_dir_all(dir).unwrap();
}
