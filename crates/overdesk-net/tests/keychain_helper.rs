// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper works end to end when its parent is the same code
//! (the `keychain_parent` example), against a scratch account that the example removes, and
//! answers nobody else.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::process::Command;

/// The built `keychain_parent` example (Cargo builds examples before integration tests): found by
/// walking up from this test binary, which sits in `target/<profile>/deps` or, with a separate
/// build dir, deeper under `target/<profile>/build`; either way `examples/` is an ancestor's child.
fn example() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|a| a.join("examples/keychain_parent"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("example keychain_parent not built; searched above {}", exe.display()))
}

#[test]
fn the_app_reaches_the_keychain_through_its_own_helper_child() {
    let dir = std::env::temp_dir().join(format!("overdesk-helper-parent-{}", std::process::id()));
    let out = Command::new(example()).arg(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok", "{:?}", out);
}

/// Perl creates the socket pair, starts the helper on it and sends a (well-formed, harmless
/// Load) request: Perl is not Overdesk's code, so the helper must exit 1 and send nothing.
/// Perl is the other end for the first test of the same kind too: a foreign parent.
#[test]
fn the_helper_refuses_a_socket_made_by_other_code() {
    let script = r#"
        use Socket; $SIG{PIPE} = "IGNORE";
        socketpair(my $a, my $b, AF_UNIX, SOCK_STREAM, PF_UNSPEC) or die;
        my $pid = fork();
        if (!$pid) {
            open(STDIN, "<&", $b) or die; open(STDOUT, ">&", $b) or die; close $a;
            $ENV{OVERDESK_KEYCHAIN_HELPER} = "1";
            exec($ARGV[0], "/nonexistent") or exit 127;
        }
        close $b;
        my $acct = "/overdesk-refusal-test-not-a-real-account";
        print $a pack("C n a* n a* N", 1, 20, "overdesk-device-key", length($acct), $acct, 0);
        local $/; my $reply = <$a>; waitpid($pid, 0);
        print length($reply // ""), " ", $? >> 8, "\n";
    "#;
    let out = Command::new("/usr/bin/perl")
        .arg("-e")
        .arg(script)
        .arg(example())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "0 1",
        "exit 127 means the exec failed, 1 means the helper refused: {:?}",
        out
    );
}
