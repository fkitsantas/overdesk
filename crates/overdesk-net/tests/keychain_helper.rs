// SPDX-License-Identifier: AGPL-3.0-only
//! The macOS Keychain helper works end to end when its parent is the same code (this very test
//! binary, which is why it has no harness: a helper child is a second run of it), against a scratch
//! account that is removed again, and answers nobody else. Only the first check touches the real login
//! Keychain, so it runs only with `OVERDESK_REAL_KEYCHAIN=1` (`scripts/coverage.sh` sets it); the
//! others make no Keychain call and always run.

/// Runs the checks on macOS; elsewhere there is no helper to check.
fn main() {
    #[cfg(target_os = "macos")]
    macos::main();
}

/// Everything of the test that needs the Keychain.
#[cfg(target_os = "macos")]
mod macos {
    use overdesk_net::store::{Store, keychain_helper_main};
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};

    /// The argument that makes this binary stand in for the app in
    /// [`the_helper_refuses_a_request_queued_before_an_exec_into_our_code`] and
    /// [`our_code_never_writes_on_an_inherited_socket`].
    const WRITER: &str = "--stderr-writer";

    /// The one check that uses the real Keychain.
    const REAL_KEYCHAIN_CHECK: &str = "the_app_reaches_the_keychain_through_its_own_helper_child";

    /// A helper child of this binary ends in [`keychain_helper_main`]; the parent runs each check
    /// whose name contains the first argument (all of them without one).
    pub fn main() {
        keychain_helper_main();
        let arg = std::env::args().nth(1).unwrap_or_default();
        if arg == WRITER {
            // Like the app's first warning: stderr, then "go" on stdout, then wait for stdin to close.
            eprintln!("a line our code writes to stderr");
            // Like a log file planted as a link to an inherited descriptor: nothing may arrive.
            if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/fd/3") {
                let _ = std::io::Write::write_all(&mut f, b"a line through /dev/fd/3");
            }
            println!("go");
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            return;
        }
        // A flag of the test runner (`--nocapture`) is no name: it runs every check.
        let filter = if arg.starts_with("--") { String::new() } else { arg };
        // With the `test-keystore` feature (a workspace test run turns it on) the store is a file; these
        // checks are about the Keychain itself.
        #[cfg(feature = "test-keystore")]
        overdesk_net::store::use_real_keystore();
        let real_keychain = std::env::var_os("OVERDESK_REAL_KEYCHAIN").is_some_and(|v| v == "1");
        let mut ran = 0;
        for (name, check) in [
            (
                REAL_KEYCHAIN_CHECK,
                the_app_reaches_the_keychain_through_its_own_helper_child as fn(),
            ),
            (
                "the_helper_refuses_a_socket_made_by_other_code",
                the_helper_refuses_a_socket_made_by_other_code,
            ),
            (
                "the_helper_refuses_a_request_queued_before_an_exec_into_our_code",
                the_helper_refuses_a_request_queued_before_an_exec_into_our_code,
            ),
            (
                "our_code_never_writes_on_an_inherited_socket",
                our_code_never_writes_on_an_inherited_socket,
            ),
            (
                "our_code_never_writes_on_an_inherited_socket_past_stdio",
                our_code_never_writes_on_an_inherited_socket_past_stdio,
            ),
            #[cfg(feature = "test-keystore")]
            (
                "the_helper_answers_its_own_parent_through_the_challenge",
                the_helper_answers_its_own_parent_through_the_challenge,
            ),
        ] {
            if !name.contains(&filter) {
                continue;
            }
            // Only this check writes to the real login Keychain (and may prompt): it needs an explicit opt-in.
            if name == REAL_KEYCHAIN_CHECK && !real_keychain {
                println!(
                    "test {name} ... SKIPPED, set OVERDESK_REAL_KEYCHAIN=1 to run it against the real login Keychain"
                );
                continue;
            }
            check();
            ran += 1;
            println!("test {name} ... ok");
        }
        assert!(ran > 0, "no check matches {filter:?}");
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

    /// Perl starts the helper, queues a request on its socket (with a guess at the challenge) and
    /// then execs into this binary (same pid, still the helper's parent): the helper's first check
    /// now sees our code. The request was written before the challenge existed, so the helper
    /// refuses and sends nothing but the challenge. The reader waits for the helper to exit (a pipe
    /// only the helper holds) before it touches the socket. No Keychain call is made either way
    /// (the request's account is refused before any).
    fn the_helper_refuses_a_request_queued_before_an_exec_into_our_code() {
        let script = r#"
            use Socket; use Fcntl; $SIG{PIPE} = "IGNORE";
            socketpair(my $a, my $b, AF_UNIX, SOCK_STREAM, PF_UNSPEC) or die;
            pipe(my $go_r, my $go_w) or die;     # the exec'd binary's "go" line starts the helper
            pipe(my $done_r, my $done_w) or die; # closed once the reply is read: the binary exits
            pipe(my $exit_r, my $exit_w) or die; # only the helper keeps the write end: EOF when it exits
            if (!fork()) {
                close $go_w; <$go_r>; fcntl($exit_w, F_SETFD, 0) or die;
                open(STDIN, "<&", $b) or die; open(STDOUT, ">&", $b) or die;
                $ENV{OVERDESK_KEYCHAIN_HELPER} = "1";
                exec($ARGV[0], "/nonexistent") or exit 127;
            }
            if (!fork()) {
                close $b; close $go_r; close $go_w; close $done_r; close $exit_w;
                my $x = <$exit_r>; local $/; my $reply = <$a>;
                print length($reply // ""), "\n";
                exit 0;
            }
            close $b; close $go_r; close $done_w; close $exit_r; close $exit_w;
            my $svc = "org.overdesk.Overdesk.device-key";
            syswrite($a, ("\0" x 16) . pack("C n a* n a* N", 1, length($svc), $svc, 1, "a", 0)) or die;
            open(STDIN, "<&", $done_r) or die; open(STDOUT, ">&", $go_w) or die;
            exec($ARGV[0], $ARGV[1]) or exit 127;
        "#;
        let out = Command::new("/usr/bin/perl")
            .arg("-e")
            .arg(script)
            .arg(std::env::current_exe().unwrap())
            .arg(WRITER)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "16",
            "only the challenge, no answer to a request written before the exec: {out:?}"
        );
    }

    /// Our code started with a socket as stderr sends nothing on it: its stderr line goes to
    /// `/dev/null`, so it can never be the last sender on a helper's socket that it inherited.
    fn our_code_never_writes_on_an_inherited_socket() {
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .arg(WRITER)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(OwnedFd::from(theirs)))
            .status()
            .unwrap();
        assert!(status.success());
        let mut got = Vec::new();
        mine.read_to_end(&mut got).unwrap();
        assert_eq!(String::from_utf8_lossy(&got), "", "written on the inherited socket");
    }

    /// The same with the socket on descriptor 3, reached through `/dev/fd/3` as a planted log link
    /// would be: every inherited socket is let go of, not only stdio.
    #[allow(unsafe_code)] // pre_exec, to hand the child a socket on descriptor 3
    fn our_code_never_writes_on_an_inherited_socket_past_stdio() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        unsafe extern "C" {
            fn dup2(from: i32, to: i32) -> i32;
        }
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        let fd = theirs.as_raw_fd();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg(WRITER)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: dup2 is async-signal-safe and touches no memory; it runs in the child before exec.
        unsafe {
            cmd.pre_exec(move || {
                if dup2(fd, 3) == 3 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        let status = cmd.status().unwrap();
        drop(theirs);
        assert!(status.success());
        let mut got = Vec::new();
        mine.read_to_end(&mut got).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&got),
            "",
            "written on an inherited socket past stdio"
        );
    }

    /// The app's own helper child answers it through the challenge: a request the helper refuses
    /// before any Keychain call comes back with the helper's own words, not as a fallback.
    #[cfg(feature = "test-keystore")]
    fn the_helper_answers_its_own_parent_through_the_challenge() {
        assert_eq!(overdesk_net::store::helper_probe(), Ok("account refused".to_owned()));
    }
}
