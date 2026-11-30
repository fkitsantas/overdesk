// SPDX-License-Identifier: AGPL-3.0-only
//! Bug reports: the diagnostics file a person attaches, and the support link that opens prefilled.
//!
//! The file holds the same facts as the log and nothing the log may not (see
//! [`overdesk_proto::log`]): versions, OS, display, who is paired or nearby by short id and OS,
//! the connection state, then the newest log lines. The header has no device names, paths, keys,
//! PINs or codes; the log lines may name a peer by its device name, as the log does.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use overdesk_proto::log;
use overdeskd::controller::{AppState, Phase};

use crate::EditionReport;
use crate::sys;

/// The most bytes a diagnostics file holds, header included.
pub(crate) const MAX_BYTES: usize = 512 * 1024;
/// The support page the "Report a bug" item opens.
const SUPPORT: &str = "https://overdesk.org/support";
/// The most characters of any one value in the support link.
const MAX_VALUE: usize = 64;

/// What the UI thread knows that a report needs: the state's lines and the OS of each paired peer.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    /// What the build says about itself: version, edition and any extra header lines.
    pub(crate) edition: EditionReport,
    /// Header lines about the connection, the paired and nearby devices and the Desk.
    pub(crate) lines: Vec<String>,
    /// The OS ids of the paired peers whose OS is known, sorted, without repeats.
    pub(crate) peers: Vec<&'static str>,
    /// This computer's name and the peers' (paired, nearby, connected): hidden in the log tail.
    pub(crate) names: Vec<String>,
}

/// Facts from the controller's state (`None` before it started) and the build's report.
pub(crate) fn facts(state: Option<&AppState>, edition: EditionReport) -> Facts {
    let Some(state) = state else {
        return Facts {
            edition,
            lines: vec!["connection: controller not running".into()],
            peers: Vec::new(),
            names: Vec::new(),
        };
    };
    // A paired device's OS: live while connected, else as saved from its last session or announced.
    let os_of = |id| {
        let live = match &state.phase {
            Phase::Connected { peer, .. } if peer.id == id => Some(peer.os),
            _ => None,
        };
        live.or_else(|| state.paired.iter().find(|p| p.id == id).and_then(|p| p.os))
            .map(overdesk_proto::Os::id)
    };
    let connection = match &state.phase {
        Phase::Idle => "idle".to_owned(),
        Phase::Connecting { .. } => "connecting".into(),
        Phase::Pairing { .. } => "pairing".into(),
        Phase::Connected { mode, .. } => format!("connected (cursor: {mode:?})"),
        Phase::Lost { .. } => "lost the connection".into(),
        Phase::Error(_) => "error".into(), // the text may carry an address or a path
    };
    let mut lines = vec![
        format!("connection: {connection}"),
        format!(
            "this computer: {}, listening: {}",
            state.os.id(),
            if state.address.is_some() { "yes" } else { "no" }
        ),
    ];
    lines.extend(state.paired.iter().map(|p| {
        format!(
            "paired: {} {} {}",
            log::short_id(&p.id),
            os_of(p.id).unwrap_or("unknown"),
            if p.online { "online" } else { "offline" }
        )
    }));
    lines.extend(
        state
            .nearby
            .iter()
            .filter(|n| !n.paired)
            .map(|n| format!("nearby: {} {}", log::short_id(&n.id), n.os.id())),
    );
    lines.extend(
        state
            .desk
            .iter()
            .flat_map(|d| [("this computer", &d.me), ("peer", &d.peer)])
            .map(|(who, s)| format!("screen: {who} {}x{} at {},{}", s.w, s.h, s.x, s.y)),
    );
    let peers = state
        .paired
        .iter()
        .filter_map(|p| os_of(p.id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let names = std::iter::once(&state.name)
        .chain(state.paired.iter().map(|p| &p.name))
        .chain(state.nearby.iter().map(|n| &n.name))
        .chain(match &state.phase {
            Phase::Connected { peer, .. } => Some(&peer.name),
            _ => None,
        })
        .cloned()
        .collect();
    Facts {
        edition,
        lines,
        peers,
        names,
    }
}

/// The file's text: `header` as `# ` lines, then as many whole lines from the end of `logs` as fit
/// in `cap` bytes in all.
pub(crate) fn build(header: &[String], logs: &str, cap: usize) -> String {
    let mut out: String = header.iter().map(|h| format!("# {h}\n")).collect();
    out.push_str("# --- log, oldest first ---\n");
    let room = cap.saturating_sub(out.len());
    let mut used = 0;
    for line in logs.split_inclusive('\n').rev() {
        if used + line.len() > room {
            break;
        }
        used += line.len();
    }
    out.push_str(&logs[logs.len() - used..]);
    out
}

/// The old log then the current one, whole, however damaged (a bad byte becomes U+FFFD).
fn read_logs(dir: &Path) -> String {
    let read = |name| String::from_utf8_lossy(&std::fs::read(dir.join(name)).unwrap_or_default()).into_owned();
    let mut text = read(log::OLD);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text += &read(log::FILE);
    tail_lines(&text, MAX_BYTES).to_owned()
}

/// The last `max` bytes of `text`, starting at a line (so the scrub runs on what is kept, not on all of it).
fn tail_lines(text: &str, max: usize) -> &str {
    let bytes = text.as_bytes();
    let from = match text.len().checked_sub(max) {
        None | Some(0) => return text,
        Some(f) if bytes[f - 1] == b'\n' => f,
        // A cut mid-line moves on to the next line start (a newline is one byte, so a boundary).
        Some(f) => bytes[f..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |i| f + i + 1),
    };
    &text[from..]
}

/// `text` with each `from` as `to`, ignoring ASCII case when `ci` (Windows paths).
fn replace_all(text: &str, from: &str, to: &str, ci: bool) -> String {
    if !ci {
        return text.replace(from, to);
    }
    // ASCII lowercasing keeps every byte offset, so matches in the copy map onto `text`.
    let (hay, needle) = (text.to_ascii_lowercase(), from.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = hay[at..].find(&needle) {
        out.push_str(&text[at..at + i]);
        out.push_str(to);
        at += i + needle.len();
    }
    out + &text[at..]
}

/// `text` with each whole-word occurrence of `name`, any letter case (not touching a letter or digit either side)
/// as `<device>`, so a computer named "Mac" leaves "Machine" alone.
fn replace_word(text: &str, name: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (hay, needle) = (text.to_ascii_lowercase(), name.to_ascii_lowercase()); // same byte offsets
    let mut at = 0;
    while let Some(i) = hay[at..].find(&needle) {
        let (start, end) = (at + i, at + i + name.len());
        let word = !text[..start].chars().next_back().is_some_and(char::is_alphanumeric)
            && !text[end..].chars().next().is_some_and(char::is_alphanumeric);
        out.push_str(&text[at..start]);
        out.push_str(if word { "<device>" } else { &text[start..end] });
        at = end;
    }
    out + &text[at..]
}

/// `text` with each of `prefixes` (the store and home folders, which carry the user's name) as `~`,
/// each of `names` (device names, which the header leaves out) as `<device>` and every IP address,
/// with or without a port, as `<ip>`: the log names peers and paths a support file should not.
fn scrub(text: &str, prefixes: &[&Path], names: &[String]) -> String {
    // A peer's own introduction names it even when the current state forgot it (old, unpaired devices).
    let mut text: String = text
        .split_inclusive('\n')
        .map(|line| {
            let open = line
                .find("peer introduced: ")
                .and_then(|at| Some(at + line[at..].find('"')?));
            match (open, line.rfind("\", ")) {
                (Some(open), Some(close)) if open < close => format!("{}<device>{}", &line[..=open], &line[close..]),
                _ => line.to_owned(),
            }
        })
        .collect();
    for p in prefixes.iter().map(|p| p.to_string_lossy()).filter(|p| p.len() > 1) {
        // Also as `{:?}` escapes a Windows path (doubled backslashes) and as a forward-slash path.
        for form in [p.replace('\\', "\\\\"), p.replace('\\', "/"), p.to_string()] {
            text = replace_all(&text, &form, "~", cfg!(windows));
        }
    }
    // Longest first, so "Ada's Mac" goes whole before "Ada" could split it; a one or two letter
    // name would mangle the log, so it stays (shortcut: such a name still shows in the log tail).
    let mut names: Vec<&String> = names.iter().filter(|n| n.chars().count() > 2).collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for n in names {
        text = replace_word(&text, n);
    }
    let is_ip = |t: &str| {
        t.parse::<std::net::IpAddr>().is_ok()
            || t.rsplit_once(':')
                .is_some_and(|(ip, port)| !port.is_empty() && ip.parse::<std::net::Ipv4Addr>().is_ok())
    };
    let mut out = String::with_capacity(text.len());
    // Candidate tokens: runs of the characters an address is written with.
    for token in text.split_inclusive(|c: char| !(c.is_ascii_hexdigit() || c == ':' || c == '.')) {
        let (body, sep) = match token.char_indices().last() {
            Some((at, c)) if !(c.is_ascii_hexdigit() || c == ':' || c == '.') => token.split_at(at),
            _ => (token, ""),
        };
        let core = body.trim_end_matches(['.', ':']);
        // Letters glued to the left ("abc10.0.0.5") are hex digits to the split but not part of an address.
        let at = if is_ip(core) {
            0
        } else {
            core.rfind(|c: char| c.is_ascii_alphabetic()).map_or(0, |i| i + 1)
        };
        if at > 0 && is_ip(&core[at..]) || at == 0 && is_ip(core) {
            out.push_str(&core[..at]);
            out.push_str("<ip>");
            out.push_str(&body[core.len()..]);
        } else {
            out.push_str(body);
        }
        out.push_str(sep);
    }
    out
}

/// The user's Downloads folder from the environment: `XDG_DOWNLOAD_DIR` when absolute, else
/// `Downloads` in the home folder (`USERPROFILE` on Windows, `HOME` elsewhere).
fn downloads_from(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    get("XDG_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| get(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| PathBuf::from(h).join("Downloads")))
}

/// `arm64` for what Rust calls `aarch64`; any other architecture as Rust names it (`x86_64`).
fn arch_id(rust: &str) -> &str {
    if rust == "aarch64" { "arm64" } else { rust }
}

/// `value` cut to [`MAX_VALUE`] characters and percent-encoded (everything but `A-Za-z0-9-._~`).
fn encode(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut utf8 = [0; 4];
    for c in value.chars().take(MAX_VALUE) {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
            out.push(c);
        } else {
            for b in c.encode_utf8(&mut utf8).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// The OS ids joined with commas, cut between ids so none is half there.
fn peers_value(ids: &[&str]) -> String {
    let mut out = String::new();
    for id in ids {
        let add = id.len() + usize::from(!out.is_empty());
        if out.len() + add > MAX_VALUE {
            break;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(id);
    }
    out
}

/// The support page with what the user would otherwise be asked, each value encoded and at most
/// [`MAX_VALUE`] characters; empty ones are left out.
pub(crate) fn report_url(params: &[(&str, &str)]) -> String {
    let query: Vec<String> = params
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect();
    format!("{SUPPORT}?{}", query.join("&"))
}

/// A saved diagnostics file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Saved {
    /// The file's name.
    pub(crate) name: String,
    /// Where it is.
    pub(crate) path: PathBuf,
    /// Whether it is in the Downloads folder (else the store folder, as a fallback).
    pub(crate) in_downloads: bool,
    /// Whether the browser or file manager was asked to open and accepted.
    pub(crate) opened: bool,
    /// For a bug report, the link that was opened.
    pub(crate) url: Option<String>,
}

impl Saved {
    /// What the user reads once it is done.
    pub(crate) fn notice(&self) -> String {
        let place = if self.in_downloads {
            "Downloads".to_owned()
        } else {
            self.path.parent().map_or_else(String::new, |p| p.display().to_string())
        };
        let mut text = format!("Saved {} to {place}.", self.name);
        if self.url.is_some() {
            text.push_str(" Attach it to your report.");
        }
        if !self.opened {
            text.push_str(if self.url.is_some() {
                " Overdesk couldn't open your browser."
            } else {
                " Overdesk couldn't open it for you."
            });
            if self.url.is_some() {
                text.push_str(" Go to overdesk.org/support.");
            }
        }
        text
    }
}

/// Writes `text` as `name` in the first of `dirs` that takes it, noting whether that is Downloads.
fn write_first(dirs: &[(PathBuf, bool)], name: &str, text: &str) -> Result<(PathBuf, bool), String> {
    let mut last = String::from("no folder to save to");
    for (dir, downloads) in dirs {
        let path = dir.join(name);
        match std::fs::create_dir_all(dir)
            .map_err(|e| e.to_string())
            .and_then(|()| overdesk_net::store::write_private(&path, text.as_bytes()).map_err(|e| e.to_string()))
        {
            Ok(()) => return Ok((path, *downloads)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The file's name: fixed, so each save replaces the last instead of piling up.
const FILE_NAME: &str = "overdesk-diagnostics.txt";

/// The whole file: the header (versions, system, then the connection facts and the edition's own
/// lines) and the newest of `logs`, at most [`MAX_BYTES`].
fn compose(facts: &Facts, osv: &str, displays: &str, vpn: bool, now: u64, logs: &str) -> String {
    let mut header = vec![
        format!("Overdesk diagnostics, {}", log::utc(now)),
        format!("app: {}", facts.edition.version),
        format!("edition: {}", edition_id(&facts.edition)),
        format!("os: {osv}"),
        format!("arch: {}", arch_id(std::env::consts::ARCH)),
        format!("displays: {displays}"),
        format!("vpn active: {vpn}"),
    ];
    header.extend(facts.lines.iter().cloned());
    header.extend(facts.edition.lines.iter().cloned());
    build(&header, logs, MAX_BYTES)
}

/// `pro` or `free`, as the support link and the header say it.
fn edition_id(e: &EditionReport) -> &'static str {
    if e.pro { "pro" } else { "free" }
}

/// The Downloads folder, if this computer has one already. On Windows the system's known folder
/// comes first. Elsewhere an `XDG_DOWNLOAD_DIR` set in the environment wins (it overrides the
/// configuration, and the hand test relies on it), then `xdg-user-dir`'s answer from the user's
/// config (on Linux and the BSDs it is a config entry, rarely a variable), then `~/Downloads`.
fn downloads() -> Option<PathBuf> {
    // Windows' own answer first: the folder can be moved off `%USERPROFILE%\Downloads`.
    #[cfg(windows)]
    if let Some(known) = overdesk_platform::downloads_dir().filter(|d| d.is_dir()) {
        return Some(known);
    }
    #[cfg(free_unix)]
    let asked = std::process::Command::new("xdg-user-dir")
        .arg("DOWNLOAD")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| OsString::from(String::from_utf8_lossy(&o.stdout).trim()))
        // With none configured it answers the home folder, which is no place for a file.
        .filter(|p| std::env::var_os("HOME").as_ref() != Some(p));
    #[cfg(not(free_unix))]
    let asked: Option<OsString> = None;
    // A folder that does not exist is the wrong guess (a translated or moved Downloads), not one to create.
    downloads_from(|k| std::env::var_os(k).or_else(|| asked.clone().filter(|_| k == "XDG_DOWNLOAD_DIR")))
        .filter(|d| d.is_dir())
}

/// Saves the diagnostics file, then opens the support page (`report`) or shows the file in the
/// file manager. Blocking: it reads the OS version, the displays, the network and the log.
pub(crate) fn run(facts: Facts, store: &Path, report: bool) -> Result<Saved, String> {
    let osv = overdeskd::os_version();
    let displays = overdeskd::native::monitors()
        .iter()
        .map(|m| format!("{}x{}", m.w, m.h))
        .collect::<Vec<_>>()
        .join(", ");
    log::flush(); // a pending "repeated N times" belongs in what is read
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let logs = scrub(
        &read_logs(&log::dir().map_or_else(|| store.join("logs"), Path::to_path_buf)),
        &[store, home.as_deref().unwrap_or(Path::new(""))],
        &facts.names,
    );
    let text = compose(&facts, &osv, &displays, overdeskd::vpn_active(), log::now(), &logs);
    let name = FILE_NAME;
    let mut dirs: Vec<(PathBuf, bool)> = downloads().map(|d| (d, true)).into_iter().collect();
    dirs.push((store.to_path_buf(), false));
    let (path, in_downloads) = write_first(&dirs, name, &text)?;
    log::info(format_args!("diagnostics saved as {name} ({} bytes)", text.len()));
    let (opened, url) = if report {
        let url = report_url(&[
            ("from", "app"),
            ("app", facts.edition.version),
            ("edition", edition_id(&facts.edition)),
            ("os", std::env::consts::OS),
            ("osv", &osv),
            ("arch", arch_id(std::env::consts::ARCH)),
            ("peers", &peers_value(&facts.peers)),
            ("diag", name),
        ]);
        let opened = sys::open(&url);
        if let Err(e) = &opened {
            log::warn(format_args!("could not open the support page: {e}"));
        }
        (opened.is_ok(), Some(url))
    } else {
        (sys::reveal(&path).is_ok(), None)
    };
    Ok(Saved {
        name: name.to_owned(),
        path,
        in_downloads,
        opened,
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use overdesk_proto::{Os, PeerId};
    use overdeskd::controller::{NearbyDevice, PairedDevice};

    fn report(lines: &[&str]) -> EditionReport {
        EditionReport {
            pro: false,
            version: "0.1.0",
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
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
    fn the_file_has_its_header_lines_then_the_log_within_the_cap() {
        let facts = Facts {
            edition: EditionReport {
                pro: true,
                version: "9.9.9",
                lines: vec!["licence: Pro".into()],
            },
            lines: vec!["connection: idle".into()],
            peers: vec![],
            names: vec![],
        };
        let logs: String = (0..60_000)
            .map(|n| format!("2026-01-01T00:00:00Z INFO line {n}\n"))
            .collect();
        let text = compose(&facts, "macOS 15.2", "1440x900, 1920x1080", false, 1_000_000_000, &logs);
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
        assert!(text.len() <= MAX_BYTES && text.ends_with("INFO line 59999\n"));
    }

    #[test]
    fn without_a_controller_the_header_says_so() {
        let f = facts(None, report(&[]));
        assert_eq!(f.lines, ["connection: controller not running"]);
        assert!(f.peers.is_empty());
    }
}
