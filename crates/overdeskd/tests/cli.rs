// SPDX-License-Identifier: AGPL-3.0-only
//! The `overdeskd` command line, run as a real process on a scratch `OVERDESK_HOME`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// A running `overdeskd` whose standard output arrives line by line; killed on drop.
struct Daemon {
    child: Child,
    lines: Receiver<String>,
    seen: Vec<String>,
    home: tempfile::TempDir,
}

impl Daemon {
    fn start(args: &[&str]) -> Self {
        Self::start_with(args, false)
    }

    /// As [`Daemon::start`]; with `debug` the session trace (`OVERDESK_DEBUG`) is kept to be read.
    fn start_with(args: &[&str], debug: bool) -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_overdeskd"))
            .args(args)
            .env("OVERDESK_HOME", home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if debug { Stdio::piped() } else { Stdio::null() })
            .envs(debug.then_some(("OVERDESK_DEBUG", "1")))
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || out.lines().map_while(Result::ok).for_each(|l| drop(tx.send(l))));
        Self {
            child,
            lines,
            seen: vec![],
            home,
        }
    }

    /// Waits for an output line containing `what` and returns it.
    fn expect(&mut self, what: &str) -> String {
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("no output line with {what:?}; saw {:?}", self.seen));
            self.seen.push(line.clone());
            if line.contains(what) {
                return line;
            }
        }
    }

    /// Waits until the daemon's log says it listens, so a dialer started next finds it, and returns where.
    fn listening(&self) -> String {
        for _ in 0..600 {
            let log = std::fs::read_to_string(self.home.path().join("logs/overdesk.log")).unwrap_or_default();
            if let Some((addr, _)) = log
                .split_once("controller listening on ")
                .and_then(|(_, rest)| rest.split_once(';'))
            {
                return addr.into();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = std::fs::read_to_string(self.home.path().join("logs/overdesk.log")).unwrap_or_default();
        panic!("the daemon never started listening; log:\n{log}");
    }

    fn type_line(&mut self, text: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{text}").unwrap();
        stdin.flush().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// A UDP port nobody holds right now.
fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn a_bad_command_line_exits_with_status_2() {
    let mut d = Daemon::start(&["connect", "not-an-address"]);
    assert_eq!(d.child.wait().unwrap().code(), Some(2));
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn exit_after_says_goodbye_and_exits_cleanly() {
    let mut d = Daemon::start(&["listen", "127.0.0.1:0", "--headless", "--exit-after", "1"]);
    d.expect("--exit-after 1s reached; exiting.");
    assert!(d.child.wait().unwrap().success());
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn it_exits_while_standard_input_stays_open_as_at_a_terminal() {
    let mut d = Daemon::start(&["listen", "127.0.0.1:0", "--headless", "--exit-after", "1"]);
    d.expect("--exit-after 1s reached; exiting.");
    // Not `wait`, which closes the child's standard input first.
    for _ in 0..400 {
        if let Some(status) = d.child.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("still running with its standard input open");
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn without_headless_it_starts_the_real_input_adapter_or_says_why_it_cannot() {
    let mut d = Daemon::start(&["listen", "127.0.0.1:0", "--exit-after", "1"]);
    let status = d.child.wait().unwrap();
    if status.success() {
        d.expect("--exit-after 1s reached; exiting.");
    } else {
        // No permission, no display or no input device: it says so and fails instead of running without input.
        assert_eq!(status.code(), Some(1));
        let log = std::fs::read_to_string(d.home.path().join("logs/overdesk.log")).unwrap_or_default();
        assert!(log.contains("Couldn't start keyboard and mouse sharing"), "{log}");
    }
}

#[test]
fn a_port_already_in_use_says_so_and_fails() {
    let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = held.local_addr().unwrap().to_string();
    let mut d = Daemon::start(&["listen", &addr, "--headless"]);
    assert_eq!(d.child.wait().unwrap().code(), Some(1));
    let log = std::fs::read_to_string(d.home.path().join("logs/overdesk.log")).unwrap_or_default();
    assert!(
        log.contains("Couldn't listen for other devices"),
        "the log says why: {log}"
    );
}

#[test]
fn connecting_to_nobody_fails() {
    let addr = format!("127.0.0.1:{}", free_port());
    let mut d = Daemon::start(&["connect", &addr, "--headless", "--exit-after", "60"]);
    assert_eq!(d.child.wait().unwrap().code(), Some(1));
}

#[cfg(unix)]
#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn ctrl_c_and_a_terminate_signal_say_goodbye_before_the_process_ends() {
    for signal in ["-INT", "-TERM"] {
        let mut listener = Daemon::start(&["listen", "127.0.0.1:0", "--pair", "--headless", "--name", "lis"]);
        let addr = listener.listening();
        let mut dialer = Daemon::start(&["connect", &addr, "--pair", "--headless"]);
        for d in [&mut listener, &mut dialer] {
            d.expect("Pairing request from");
            d.type_line("y");
        }
        listener.expect("Connected to");
        dialer.expect("Connected to");
        let pid = listener.child.id().to_string();
        assert!(Command::new("kill").args([signal, &pid]).status().unwrap().success());
        dialer.expect("lis disconnected.");
        listener.expect("Stopped.");
        assert!(listener.child.wait().unwrap().success(), "{signal}");
    }
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn two_daemons_pair_when_both_answer_yes_and_the_dialer_exits_on_disconnect() {
    // Port 0, and the real address from the log: a port picked beforehand and released can be taken
    // by another process (a parallel test's daemon or dialer) before this daemon, slow under load, binds it.
    let mut listener = Daemon::start(&[
        "listen",
        "127.0.0.1:0",
        "--pair",
        "--headless",
        "--name",
        "lis",
        "--exit-after",
        "12",
    ]);
    let addr = listener.listening();
    let mut dialer = Daemon::start_with(&["connect", &addr, "--pair", "--headless", "--name", "dia"], true);
    let code_a = listener.expect("Pairing request from");
    let code_b = dialer.expect("Pairing request from");
    assert_eq!(
        code_a.split("Code: ").nth(1).map(|s| &s[..7]),
        code_b.split("Code: ").nth(1).map(|s| &s[..7]),
        "both screens show the same code"
    );
    assert!(code_a.ends_with("[y/N]"));
    listener.type_line("Y");
    dialer.type_line("y");
    assert!(listener.expect("Connected to").contains("dia"));
    assert!(dialer.expect("Connected to").contains("lis"));
    // The listener's time runs out and it says goodbye; the dialer reports it and ends cleanly.
    dialer.expect("lis disconnected.");
    dialer.expect("Disconnected.");
    assert!(dialer.child.wait().unwrap().success());
    let mut trace = String::new();
    std::io::Read::read_to_string(dialer.child.stderr.as_mut().unwrap(), &mut trace).unwrap();
    assert!(
        trace.contains("[debug] Local <- "),
        "the session trace names the engine's mode and events: {trace}"
    );
    assert!(listener.child.wait().unwrap().success());
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn refusing_the_code_fails_the_dialer() {
    let mut listener = Daemon::start(&["listen", "127.0.0.1:0", "--pair", "--headless", "--exit-after", "12"]);
    let addr = listener.listening();
    let mut dialer = Daemon::start(&["connect", &addr, "--pair", "--headless", "--exit-after", "60"]);
    listener.expect("Pairing request from");
    dialer.expect("Pairing request from");
    dialer.type_line("n");
    listener.type_line("y");
    assert_eq!(dialer.child.wait().unwrap().code(), Some(1));
    // The listener outlives the failed attempt and says what went wrong.
    let said = listener.expect("");
    assert!(said.contains("Pairing"), "{said}");
    assert!(
        listener.child.try_wait().unwrap().is_none(),
        "the listener keeps running"
    );
    listener.expect("--exit-after 12s reached");
    assert!(listener.child.wait().unwrap().success());
}

#[test]
#[ignore = "a listening daemon announces itself on the real LAN"]
fn with_its_standard_input_closed_the_listener_declines_a_code_at_once() {
    let mut listener = Daemon::start(&["listen", "127.0.0.1:0", "--pair", "--headless", "--exit-after", "90"]);
    drop(listener.child.stdin.take());
    let addr = listener.listening();
    // Sooner than a pairing times out: a dialer left waiting would end here, and with success.
    let mut dialer = Daemon::start(&["connect", &addr, "--pair", "--headless", "--exit-after", "30"]);
    listener.expect("Pairing request from");
    // Not `wait`, which would close the dialer's own standard input and so decline the code there.
    for _ in 0..800 {
        if let Some(status) = dialer.child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(1), "declined, not left waiting");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the dialer still waits");
}

#[test]
fn without_a_home_folder_it_says_what_to_set_and_fails() {
    let out = Command::new(env!("CARGO_BIN_EXE_overdeskd"))
        .args(["listen", "--headless"])
        .env("OVERDESK_HOME", "")
        .env_remove("HOME")
        .env_remove("APPDATA")
        .env_remove("LOCALAPPDATA")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Set OVERDESK_HOME"));
}
