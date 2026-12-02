// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper works end to end when its parent is the same code (this very test
//! binary, which is why it has no harness: a helper child is a second run of it), against a scratch
//! account that is removed again, and answers nobody else.

/// Runs the checks on macOS; elsewhere there is no helper to check.
fn main() {
    #[cfg(target_os = "macos")]
    macos::main();
}

/// Everything of the test that needs the Keychain.
#[cfg(target_os = "macos")]
mod macos {
    use overdesk_net::store::{Store, keychain_helper_main};
    use std::process::Command;

    /// A helper child of this binary ends in [`keychain_helper_main`]; the parent runs each check.
    pub fn main() {
        keychain_helper_main();
        // With the `test-keystore` feature (a workspace test run turns it on) the store is a file; these
        // checks are about the Keychain itself.
        #[cfg(feature = "test-keystore")]
        overdesk_net::store::use_real_keystore();
        for (name, check) in [
            (
                "the_app_reaches_the_keychain_through_its_own_helper_child",
                the_app_reaches_the_keychain_through_its_own_helper_child as fn(),
            ),
            (
                "the_helper_refuses_a_socket_made_by_other_code",
                the_helper_refuses_a_socket_made_by_other_code,
            ),
        ] {
            check();
            println!("test {name} ... ok");
        }
    }

    /// A secret saved, read, replaced and deleted through the child, on a scratch store folder.
    fn the_app_reaches_the_keychain_through_its_own_helper_child() {
        let dir = std::env::temp_dir().join(format!("overdesk-helper-parent-{}", std::process::id()));
        let store = Store::open(&dir).unwrap();
        let result = std::panic::catch_unwind(|| {
            assert_eq!(store.load_secret("probe").unwrap(), None);
            store.save_secret("probe", b"secret bytes").unwrap();
            store.save_secret("probe", b"newer bytes").unwrap();
            assert_eq!(
                store.load_secret("probe").unwrap().as_deref(),
                Some(&b"newer bytes"[..])
            );
            assert_eq!(
                store.load_secret("other").unwrap(),
                None,
                "one name never reads another"
            );
            store.delete_secret("probe").unwrap();
            assert_eq!(store.load_secret("probe").unwrap(), None);
        });
        let _ = store.delete_secret("probe");
        let _ = std::fs::remove_dir_all(&dir);
        result.unwrap();
    }

    /// Perl creates the socket pair, starts the helper on it and sends a (well-formed, harmless
    /// Load) request: Perl is not Overdesk's code, so the helper must exit 1 and send nothing.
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
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "0 1",
            "exit 127 means the exec failed, 1 means the helper refused: {out:?}"
        );
    }
}
