use super::*;
use overdesk_proto::{Os, PeerId};
use overdeskd::controller::{NearbyDevice, PairedDevice};

fn report(lines: &[&str]) -> EditionReport {
    EditionReport {
        pro: false,
        version: "0.1.0",
        lines: lines.iter().map(|l| (*l).to_owned()).collect(),
        vpn: None,
    }
}

#[test]
fn the_newest_whole_lines_fit_under_the_cap_after_the_header() {
    let header = vec!["app: 1".to_owned()];
    let logs = "one\ntwo\nthree\nfour\n";
    let full = build(&header, logs, 10_000);
    assert!(full.starts_with("# app: 1\n"));
    assert!(full.ends_with("one\ntwo\nthree\nfour\n"));
    let base = build(&header, "", 10_000).len();
    // Room for exactly the last two lines ("three\nfour\n" is 11 bytes) and a byte to spare.
    let cut = build(&header, logs, base + 12);
    assert!(cut.ends_with("three\nfour\n") && !cut.contains("two"), "{cut}");
    assert!(cut.len() <= base + 12);
    // Not even one line fits: the header stands alone, never half a line.
    assert_eq!(build(&header, logs, base + 3), build(&header, "", 10_000));
}

#[test]
fn a_big_log_is_cut_to_the_cap_in_bytes_on_a_line_boundary() {
    let logs: String = (0..100_000).map(|n| format!("line {n} é✓\n")).collect();
    let text = build(&["x".to_owned()], &logs, MAX_BYTES);
    assert!(text.len() <= MAX_BYTES && text.len() > MAX_BYTES - 64);
    assert!(text.ends_with("line 99999 é✓\n"));
    assert!(text.lines().skip(2).all(|l| l.starts_with("line ")));
}

#[test]
fn the_logs_are_the_old_file_then_the_new_one_with_bad_bytes_replaced() {
    let dir = crate::scratch("diag-logs");
    std::fs::write(dir.join(log::OLD), b"old no newline").unwrap();
    std::fs::write(dir.join(log::FILE), b"new \xff\n").unwrap();
    assert_eq!(read_logs(&dir), "old no newline\nnew \u{fffd}\n");
    assert_eq!(read_logs(&dir.join("missing")), "");
}

#[test]
fn the_support_link_is_exactly_the_contract() {
    let url = report_url(&[
        ("from", "app"),
        ("app", "0.1.0"),
        ("edition", "free"),
        ("os", "macos"),
        ("osv", "macOS 15.2"),
        ("arch", "arm64"),
        ("peers", &peers_value(&["windows", "linux"])),
        ("diag", "overdesk-diagnostics-20261128-123456.txt"),
    ]);
    assert_eq!(
        url,
        "https://overdesk.org/support?from=app&app=0.1.0&edition=free&os=macos&osv=macOS%2015.2\
         &arch=arm64&peers=windows%2Clinux&diag=overdesk-diagnostics-20261128-123456.txt"
    );
}

#[test]
fn values_are_encoded_cut_to_64_characters_and_unknown_ones_left_out() {
    let long = "é".repeat(100);
    let url = report_url(&[("osv", &long), ("peers", ""), ("diag", "a&b=c#d")]);
    assert_eq!(url, format!("{SUPPORT}?osv={}&diag=a%26b%3Dc%23d", "%C3%A9".repeat(64)));
    assert_eq!(report_url(&[]), format!("{SUPPORT}?"));
    let many = [
        "macos", "windows", "freebsd", "openbsd", "android", "linux", "macos", "windows", "linux",
    ];
    let peers = peers_value(&many);
    assert!(
        peers.len() <= 64 && !peers.ends_with(',') && peers.starts_with("macos,windows"),
        "{peers}"
    );
    assert!(many.join(",").starts_with(&peers));
}

#[test]
fn the_architecture_is_arm64_or_as_rust_names_it() {
    assert_eq!((arch_id("aarch64"), arch_id("x86_64")), ("arm64", "x86_64"));
}

#[test]
fn windows_folders_go_in_debug_escaped_and_forward_slash_forms_too() {
    let home = Path::new(r"C:\Users\ana");
    let logs = r#"plain C:\Users\ana\x, debug "C:\\Users\\ana\\x", slashes C:/Users/ana/x"#;
    assert_eq!(scrub(logs, &[home], &[]), r#"plain ~\x, debug "~\\x", slashes ~/x"#);
}

#[test]
fn the_log_tail_loses_addresses_and_the_user_folder() {
    let home = Path::new("/home/ada");
    let store = Path::new("/srv/ov");
    let logs = "incoming connection from 192.168.1.20:24801.\nto [fe80::1]:7 and 2001:db8::5, v1.2.3\n\
                could not start: open /home/ada/.overdesk/x and /srv/ov/id\nat 12:30:45 ok\n";
    assert_eq!(
        scrub(logs, &[store, home, Path::new("")], &[]),
        "incoming connection from <ip>.\nto [<ip>]:7 and <ip>, v1.2.3\n\
         could not start: open ~/.overdesk/x and ~/id\nat 12:30:45 ok\n"
    );
}

#[test]
fn the_log_tail_loses_device_names_longest_first_and_paths_in_any_case() {
    let names = ["Ada".to_owned(), "Ada's Mac".to_owned(), "PC".to_owned()];
    assert_eq!(
        scrub("paired Ada's Mac, Ada, PC ok", &[], &names),
        "paired <device>, <device>, PC ok"
    );
    let mac = ["Mac".to_owned()];
    assert_eq!(
        scrub("Mac, Machine, a Mac.", &[], &mac),
        "<device>, Machine, a <device>."
    );
    assert_eq!(
        replace_all(r"C:\USERS\Ada\x c:\users\ada", r"C:\Users\Ada", "~", true),
        r"~\x ~"
    );
    assert_eq!(
        replace_all("/Users/ada /users/ada", "/Users/ada", "~", false),
        "~ /users/ada"
    );
}

#[test]
fn an_introduced_peer_loses_its_name_even_when_no_state_knows_it() {
    let line = "12:00 peer introduced: ab12 \"Old Laptop\", Windows, screen 1x1\nnext \"Old Laptop\"\n";
    assert_eq!(
        scrub(line, &[], &[]),
        "12:00 peer introduced: ab12 \"<device>\", Windows, screen 1x1\nnext \"Old Laptop\"\n"
    );
}

#[test]
fn names_match_in_any_case_and_an_address_glued_to_letters_still_goes() {
    let names = vec!["Ada's Mac".to_string()];
    assert_eq!(scrub("paired ADA'S MAC ok", &[], &names), "paired <device> ok");
    assert_eq!(scrub("from abc10.0.0.5 ok", &[], &[]), "from abc<ip> ok");
    assert_eq!(scrub("at x10.0.0.5:24801.", &[], &[]), "at x<ip>.");
    assert_eq!(scrub("beef ab1c 10.0.0.5", &[], &[]), "beef ab1c <ip>");
}

#[test]
fn logs_are_cut_to_the_newest_whole_lines_before_scrubbing() {
    assert_eq!(tail_lines("a\nb\n", 10), "a\nb\n");
    assert_eq!(tail_lines("aaa\nbbb\nccc\n", 8), "bbb\nccc\n", "on a line start");
    assert_eq!(tail_lines("aaa\nbbb\nccc\n", 7), "ccc\n", "mid-line moves on");
    assert_eq!(tail_lines("ééé", 3), "", "never inside a character");
    assert_eq!(tail_lines("x\n", 0), "");
}

#[test]
fn scrub_handles_overlapping_special_empty_and_cased_names() {
    let both = ["Mac".to_owned(), "Mac mini".to_owned()];
    assert_eq!(scrub("Mac mini and Mac", &[], &both), "<device> and <device>");
    let odd = ["a.*b(c)".to_owned(), "[x]+$".to_owned()];
    assert_eq!(
        scrub("saw a.*b(c) and axxb(c) and [x]+$", &[], &odd),
        "saw <device> and axxb(c) and <device>"
    );
    let empty = [String::new(), "   ".to_owned()];
    assert_eq!(scrub("nothing changes here", &[], &empty), "nothing changes here");
    assert_eq!(replace_all(r"c:\users\ADA\x", r"C:\Users\Ada", "~", true), r"~\x");
}

#[test]
fn downloads_honours_xdg_when_absolute_else_the_home_folder() {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    };
    let xdg = if cfg!(windows) { r"C:\dl" } else { "/dl" };
    assert_eq!(
        downloads_from(env(Box::leak(Box::new([("XDG_DOWNLOAD_DIR", xdg), (home, "/h")])))),
        Some(PathBuf::from(xdg))
    );
    let relative = downloads_from(env(Box::leak(Box::new([("XDG_DOWNLOAD_DIR", "rel"), (home, "/h")]))));
    assert_eq!(relative, Some(PathBuf::from("/h").join("Downloads")));
    assert_eq!(downloads_from(env(&[])), None);
}

#[test]
fn the_file_goes_to_the_first_folder_that_takes_it() {
    let base = crate::scratch("diag-save");
    let blocked = base.join("file");
    std::fs::write(&blocked, b"x").unwrap(); // a file cannot be a folder
    let (path, downloads) = write_first(
        &[(blocked.join("dl"), true), (base.join("store"), false)],
        "d.txt",
        "hi",
    )
    .unwrap();
    assert!(!downloads);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "hi");
    assert!(write_first(&[(blocked.join("dl"), true)], "d.txt", "hi").is_err());
}

#[cfg(unix)]
#[test]
fn saving_replaces_a_planted_link_and_an_old_loose_mode_without_following_it() {
    use std::os::unix::fs::PermissionsExt;
    let base = crate::scratch("diag-link");
    let (target, file) = (base.join("target"), base.join("d.txt"));
    std::fs::write(&target, "mine").unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    write_first(&[(base.clone(), false)], "d.txt", "hi").unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "mine",
        "the link was not followed"
    );
    std::fs::write(&file, "old").unwrap(); // a plain file now, in an old loose mode
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_first(&[(base.clone(), false)], "d.txt", "new").unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn the_notice_names_downloads_only_when_the_file_is_there() {
    let saved = |in_downloads, opened| Saved {
        name: "f.txt".into(),
        path: PathBuf::from("/store/f.txt"),
        in_downloads,
        opened,
        url: None,
    };
    assert_eq!(saved(true, true).notice(), "Saved f.txt to Downloads.");
    assert!(saved(false, true).notice().starts_with("Saved f.txt to /store."));
    assert!(saved(true, false).notice().ends_with("couldn't open it for you."));
    let report = Saved {
        url: Some("https://overdesk.org/support".into()),
        ..saved(true, false)
    };
    assert!(report.notice().contains("Attach it to your report."));
    assert!(report.notice().ends_with("Go to overdesk.org/support."));
    assert!(report.notice().contains("couldn't open your browser."));
}

#[test]
fn the_header_has_peers_by_short_id_and_os_and_never_a_code_a_pin_or_a_name() {
    let id = PeerId([0xab; 16]);
    let state = AppState {
        phase: Phase::Pairing {
            peer: "10.0.0.2".into(),
            code: 123_456,
        },
        paired: vec![PairedDevice {
            id,
            name: "Ada's private laptop".into(),
            online: true,
            os: Some(Os::Windows),
        }],
        nearby: vec![NearbyDevice {
            name: "Ada's private laptop".into(),
            os: Os::Windows,
            address: "10.0.0.2:24801".parse().unwrap(),
            id,
            paired: true,
        }],
        ..AppState::new("Ada's Mac".into(), Os::MacOs)
    };
    let f = facts(Some(&state), report(&[]));
    let text = f.lines.join("\n");
    assert!(text.contains("paired: abababab windows online"), "{text}");
    assert!(text.contains("connection: pairing"));
    assert_eq!(f.peers, ["windows"]);
    // A paired computer that is away still reports the OS saved from its last session.
    let away = AppState {
        paired: vec![PairedDevice {
            id,
            name: "Ada's private laptop".into(),
            online: false,
            os: Some(Os::Linux),
        }],
        nearby: vec![],
        ..state.clone()
    };
    let f = facts(Some(&away), report(&[]));
    assert!(f.lines.join("\n").contains("paired: abababab linux offline"));
    assert_eq!(f.peers, ["linux"]);
    for secret in ["123456", "Ada"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    // No address, nor free text, whatever the phase.
    assert!(!text.contains("10.0.0.2"), "{text}");
    for phase in [
        Phase::Connecting {
            host: "10.9.8.7".into(),
            inbound: false,
        },
        Phase::Error("cannot reach 10.9.8.7 /home/ada/key".into()),
    ] {
        let st = AppState {
            phase,
            address: Some("10.1.1.1:24801".parse().unwrap()),
            ..away.clone()
        };
        let t = facts(Some(&st), report(&[])).lines.join("\n");
        assert!(!t.contains("10.") && !t.contains("ada"), "{t}");
    }
}

#[test]
fn the_file_has_its_header_lines_then_the_log_within_the_cap_once_scrubbed() {
    let facts = Facts {
        edition: EditionReport {
            pro: true,
            version: "9.9.9",
            lines: vec!["licence: Pro".into()],
            vpn: None,
        },
        lines: vec!["connection: idle".into()],
        peers: vec![],
        names: vec!["Mac".into()], // shorter than its placeholder, so the scrub makes the log longer
    };
    let logs: String = (0..60_000)
        .map(|n| format!("2026-01-01T00:00:00Z INFO Mac line {n}\n"))
        .collect();
    let clean = |text: &str| scrub(text, &[], &facts.names);
    let displays = "1440x900, 1920x1080";
    let text = compose(&facts, "macOS 15.2", displays, false, 1_000_000_000, &logs, clean);
    let head: Vec<&str> = text.lines().take(9).collect();
    assert_eq!(
        head,
        [
            "# Overdesk diagnostics, 2001-09-09T01:46:40Z",
            "# app: 9.9.9",
            "# edition: pro",
            "# os: macOS 15.2",
            &format!("# arch: {}", arch_id(std::env::consts::ARCH)),
            "# displays: 1440x900, 1920x1080",
            "# vpn active: false",
            "# connection: idle",
            "# licence: Pro",
        ]
    );
    assert!(text.len() <= MAX_BYTES && text.ends_with("INFO <device> line 59999\n"));
}

#[test]
fn without_a_controller_the_header_says_so() {
    let f = facts(None, report(&[]));
    assert_eq!(f.lines, ["connection: controller not running"]);
    assert!(f.peers.is_empty());
}
#[test]
fn the_header_names_each_phase_the_screens_and_what_is_nearby_without_names() {
    let peer = |mode| Phase::Connected {
        peer: overdeskd::controller::PeerView {
            id: PeerId([1; 16]),
            name: "Ada's PC".into(),
            os: Os::Windows,
            features: 0,
        },
        mode,
    };
    let block = |id: u8, name: &str, w, online| overdeskd::controller::BlockView {
        id: PeerId([id; 16]),
        name: name.into(),
        os: None,
        monitors: vec![overdesk_proto::Rect { x: 0, y: 10, w, h: 900 }],
        online,
        placement: None,
    };
    let state = AppState {
        phase: peer(overdeskd::Mode::Driving),
        desk: Some(overdeskd::controller::DeskView {
            me: block(9, "x", 1440, true),
            other: Some(block(1, "x", 1920, true)),
        }),
        nearby: vec![
            NearbyDevice {
                name: "Lab Linux".into(),
                os: Os::Linux,
                address: "10.0.0.9:24801".parse().unwrap(),
                id: PeerId([0xcd; 16]),
                paired: false,
            },
            NearbyDevice {
                name: "Paired one".into(),
                os: Os::Windows,
                address: "10.0.0.8:24801".parse().unwrap(),
                id: PeerId([1; 16]),
                paired: true,
            },
        ],
        paired: vec![PairedDevice {
            id: PeerId([1; 16]),
            name: "Ada's PC".into(),
            online: true,
            os: None,
        }],
        ..AppState::new("Ada's Mac".into(), Os::MacOs)
    };
    let f = facts(Some(&state), report(&[]));
    assert_eq!(
        f.lines,
        [
            "connection: connected (cursor: Driving)",
            "this computer: macos, listening: no",
            "paired: 01010101 windows online",
            "nearby: cdcdcdcd linux",
            "screen: this computer 1440x900 at 0,10",
            "screen: peer 1920x900 at 0,10",
        ]
    );
    assert_eq!(f.peers, ["windows"], "the live connection supplies the OS");
    // Nearby names are anyone's announcement: one called "error" must not blank the log's errors.
    assert_eq!(f.names, ["Ada's Mac", "Ada's PC", "Ada's PC"]);
    for (phase, word) in [
        (Phase::Idle, "idle"),
        (
            Phase::Lost {
                peer: "Ada's PC".into(),
            },
            "lost the connection",
        ),
    ] {
        let f = facts(Some(&AppState { phase, ..state.clone() }), report(&[]));
        assert_eq!(f.lines[0], format!("connection: {word}"));
        assert_eq!(f.names.len(), 2, "only a live connection adds its peer's name again");
    }
}

#[test]
fn a_long_peer_list_is_cut_between_ids() {
    let many = [
        "macos", "windows", "freebsd", "openbsd", "android", "linux", "macos", "windows", "linux", "x",
    ];
    assert_eq!(
        peers_value(&many),
        "macos,windows,freebsd,openbsd,android,linux,macos,windows,linux"
    );
}

#[test]
fn the_support_link_carries_the_edition_the_system_and_the_peers() {
    let facts = Facts {
        edition: EditionReport {
            pro: true,
            version: "2.0.1",
            lines: vec![],
            vpn: None,
        },
        lines: vec![],
        peers: vec!["linux", "windows"],
        names: vec![],
    };
    let url = support_url(&facts, "macOS 15");
    assert_eq!(
        url,
        format!(
            "https://overdesk.org/support?from=app&app=2.0.1&edition=pro&os={}&osv=macOS%2015&arch={}\
             &peers=linux%2Cwindows&diag=overdesk-diagnostics.txt",
            std::env::consts::OS,
            arch_id(std::env::consts::ARCH)
        )
    );
}

#[test]
fn a_saved_report_has_the_header_and_a_scrubbed_log_and_lands_where_asked() {
    let base = crate::scratch("diag-run");
    let (store, downloads) = (base.join("store"), base.join("Downloads"));
    std::fs::create_dir_all(store.join("logs")).unwrap();
    std::fs::write(
        store.join("logs").join(log::FILE),
        format!(
            "t INFO dialled 192.168.1.20:24801 for Ada's Mac\nt WARN open {}/id failed\n",
            store.display()
        ),
    )
    .unwrap();
    let facts = Facts {
        edition: report(&["note: kept"]),
        lines: vec![
            "connection: idle".into(),
            format!("route: 10.1.2.3 via {}", store.display()),
        ],
        peers: vec![],
        names: vec!["Ada's Mac".into()],
    };
    let saved = save(&facts, "TestOS 1", &store, Some(downloads.clone())).unwrap();
    assert_eq!(saved.path, downloads.join(FILE_NAME));
    assert_eq!(saved.name, FILE_NAME);
    assert!(saved.in_downloads && !saved.opened && saved.url.is_none());
    let text = std::fs::read_to_string(&saved.path).unwrap();
    assert!(
        text.contains("# os: TestOS 1\n") && text.contains("# connection: idle\n# route: <ip> via ~\n# note: kept\n")
    );
    assert!(text.contains("t INFO dialled <ip> for <device>\n"), "{text}");
    assert!(text.contains("t WARN open ~/id failed\n"), "{text}");
    // The edition's own VPN answer is what gets written; both values, so this computer's network cannot
    // make the check pass by itself.
    for vpn in [true, false] {
        let mut facts = facts.clone();
        facts.edition.vpn = Some(vpn);
        let saved = save(&facts, "TestOS 1", &store, Some(downloads.clone())).unwrap();
        let text = std::fs::read_to_string(&saved.path).unwrap();
        assert!(text.contains(&format!("# vpn active: {vpn}\n")), "{text}");
    }
    // With no Downloads folder the file goes to the store, and says so.
    let saved = save(&facts, "TestOS 1", &store, None).unwrap();
    assert_eq!(saved.path, store.join(FILE_NAME));
    assert!(!saved.in_downloads);
    // A store that cannot be written is an error, not a lost file.
    let blocked = base.join("blocked");
    std::fs::write(&blocked, b"x").unwrap();
    assert!(save(&facts, "TestOS 1", &blocked.join("s"), None).is_err());
    let _ = std::fs::remove_dir_all(&base);
}
/// Runs [`run_with`] on a scratch store with openers that only record what they were asked.
fn run_recorded(name: &str, send_report: bool, accept: bool) -> (Result<Saved, String>, Vec<String>, PathBuf) {
    let base = crate::scratch(name);
    let asked = std::cell::RefCell::new(Vec::new());
    let outcome = |what: String| {
        asked.borrow_mut().push(what);
        if accept {
            Ok(())
        } else {
            Err(std::io::Error::other("no opener"))
        }
    };
    let facts = Facts {
        edition: report(&[]),
        lines: vec![],
        peers: vec!["linux"],
        names: vec![],
    };
    let saved = run_with(
        facts,
        &base.join("store"),
        send_report,
        Some(base.join("Downloads")),
        &|url| outcome(url.to_owned()),
        &|file| outcome(file.display().to_string()),
    );
    (saved, asked.into_inner(), base)
}

#[test]
fn a_bug_report_saves_the_file_then_opens_the_support_page_with_the_facts() {
    let (saved, asked, base) = run_recorded("diag-open-ok", true, true);
    let saved = saved.unwrap();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].starts_with("https://overdesk.org/support?from=app&app=0.1.0&edition=free&os="),
        "{asked:?}"
    );
    assert!(
        asked[0].ends_with("&peers=linux&diag=overdesk-diagnostics.txt"),
        "{asked:?}"
    );
    assert_eq!((saved.opened, saved.url.as_deref()), (true, Some(asked[0].as_str())));
    assert!(base.join("Downloads").join(FILE_NAME).is_file());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_browser_that_will_not_open_is_reported_and_the_link_kept_for_the_user() {
    let (saved, _, base) = run_recorded("diag-open-no", true, false);
    let saved = saved.unwrap();
    assert!(!saved.opened && saved.url.is_some());
    assert!(saved.notice().ends_with("Go to overdesk.org/support."));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn saving_without_a_report_shows_the_file_in_the_file_manager() {
    let (saved, asked, base) = run_recorded("diag-reveal-ok", false, true);
    let saved = saved.unwrap();
    assert_eq!(asked, [base.join("Downloads").join(FILE_NAME).display().to_string()]);
    assert!(saved.opened && saved.url.is_none());
    let (saved, _, base2) = run_recorded("diag-reveal-no", false, false);
    assert!(!saved.unwrap().opened);
    let _ = (std::fs::remove_dir_all(&base), std::fs::remove_dir_all(&base2));
}

#[test]
fn the_downloads_folder_is_one_that_exists_or_none() {
    assert!(downloads().is_none_or(|d| d.is_absolute() && d.is_dir()));
}

#[test]
fn a_log_that_cannot_be_read_is_named_not_left_out() {
    let dir = crate::scratch("diag-unreadable");
    // A directory where the log file belongs: reading it fails, and it is not NotFound.
    std::fs::create_dir(dir.join(log::FILE)).unwrap();
    let text = read_logs(&dir);
    assert!(text.starts_with("# log unreadable: "), "{text}");
    assert!(!text.contains(dir.to_str().unwrap()));
}
