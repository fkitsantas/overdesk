// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper works end to end when its parent is the same executable
//! (the `keychain_parent` example), against a scratch account that the example removes.
#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
fn the_app_reaches_the_keychain_through_its_own_helper_child() {
    // Cargo builds examples before integration tests; the profile folder is a sibling of `tmp`.
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let example = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("..")
        .join(profile)
        .join("examples/keychain_parent");
    let dir = std::env::temp_dir().join(format!("overdesk-helper-parent-{}", std::process::id()));
    let out = Command::new(example).arg(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok", "{:?}", out);
}
