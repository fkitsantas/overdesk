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
    /// This computer's name and the peers' (paired, connected): hidden in the log tail. A nearby
    /// stranger's name is not: it could name a word the log needs, like "error".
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
    lines.extend(state.desk.iter().flat_map(|d| {
        let peer = d
            .other
            .iter()
            .map(|o| (if o.online { "peer" } else { "peer (offline)" }, o));
        [("this computer", &d.me)].into_iter().chain(peer).flat_map(|(who, b)| {
            b.monitors
                .iter()
                .map(move |r| format!("screen: {who} {}x{} at {},{}", r.w, r.h, r.x, r.y))
        })
    }));
    let peers = state
        .paired
        .iter()
        .filter_map(|p| os_of(p.id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let names = std::iter::once(&state.name)
        .chain(state.paired.iter().map(|p| &p.name))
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
    // A missing log is normal; any other failure is named in the file, so a log-less report says why.
    let read = |name| match std::fs::read(dir.join(name)) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            log::warn(format_args!("could not read a log for the diagnostics: {e}"));
            format!("# log unreadable: {:?}\n", e.kind())
        }
    };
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
        .map(|(k, v)| format!("{k}={}", overdesk_proto::hex::percent_encode(v, MAX_VALUE)))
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
            Err(e) => {
                log::warn(format_args!("could not save in {}: {e}", dir.display()));
                last = e;
            }
        }
    }
    Err(last)
}

/// The file's name: fixed, so each save replaces the last instead of piling up.
const FILE_NAME: &str = "overdesk-diagnostics.txt";

/// The whole file: the header (versions, system, then the connection facts and the edition's own
/// lines) and the newest of `logs`, at most [`MAX_BYTES`]. `clean` (see [`scrub`]) runs on each part
/// before the cut, as a placeholder can be longer than what it hides.
fn compose(
    facts: &Facts,
    osv: &str,
    displays: &str,
    vpn: bool,
    now: u64,
    logs: &str,
    clean: impl Fn(&str) -> String,
) -> String {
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
    let header: Vec<String> = header.iter().map(|h| clean(h)).collect();
    build(&header, &clean(logs), MAX_BYTES)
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

/// The support page for `facts` on a system that calls itself `osv`: what the user would otherwise be asked.
fn support_url(facts: &Facts, osv: &str) -> String {
    report_url(&[
        ("from", "app"),
        ("app", facts.edition.version),
        ("edition", edition_id(&facts.edition)),
        ("os", std::env::consts::OS),
        ("osv", osv),
        ("arch", arch_id(std::env::consts::ARCH)),
        ("peers", &peers_value(&facts.peers)),
        ("diag", FILE_NAME),
    ])
}

/// Writes the diagnostics file into `downloads` (when this computer has one) or else `store`, with the
/// log (read from the log folder, scrubbed) after the header; nothing is opened yet.
fn save(facts: &Facts, osv: &str, store: &Path, downloads: Option<PathBuf>) -> Result<Saved, String> {
    let displays = crate::sys::displays_text(&overdeskd::native::monitors());
    log::flush(); // a pending "repeated N times" belongs in what is read
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    // The scrub covers the header (the system, the network and the edition's lines can carry addresses and
    // paths too) and the log tail, which `read_logs` has already cut to a bounded size.
    let logs = read_logs(&log::dir().map_or_else(|| store.join("logs"), Path::to_path_buf));
    let prefixes = [store, home.as_deref().unwrap_or(Path::new(""))];
    let clean = |text: &str| scrub(text, &prefixes, &facts.names);
    let vpn = facts.edition.vpn.unwrap_or_else(overdeskd::vpn_active);
    let text = compose(facts, osv, &displays, vpn, log::now(), &logs, clean);
    let mut dirs: Vec<(PathBuf, bool)> = downloads.into_iter().map(|d| (d, true)).collect();
    dirs.push((store.to_path_buf(), false));
    let (path, in_downloads) = write_first(&dirs, FILE_NAME, &text)?;
    log::info(format_args!("diagnostics saved as {FILE_NAME} ({} bytes)", text.len()));
    Ok(Saved {
        name: FILE_NAME.to_owned(),
        path,
        in_downloads,
        opened: false,
        url: None,
    })
}

/// Saves the diagnostics file, then opens the support page (`report`) or shows the file in the
/// file manager. Blocking: it reads the OS version, the displays, the network and the log, and gives the opener a
/// moment to fail.
pub(crate) fn run(facts: Facts, store: &Path, report: bool) -> Result<Saved, String> {
    // An opener with no handler exits with a failure at once; the window then comes forward to say so.
    let patience = std::time::Duration::from_secs(2);
    let open = |url: &str| sys::spawn_checked(sys::opener(url)?, patience);
    let reveal = |file: &Path| sys::spawn_checked(sys::reveal_command(file), patience);
    run_with(facts, store, report, downloads(), &open, &reveal)
}

/// [`run`] with the Downloads folder and the two ways to show the result given: `open` takes the support
/// link, `reveal` the file.
fn run_with(
    facts: Facts,
    store: &Path,
    report: bool,
    downloads: Option<PathBuf>,
    open: &dyn Fn(&str) -> std::io::Result<()>,
    reveal: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Result<Saved, String> {
    let osv = overdeskd::os_version();
    let mut saved = save(&facts, &osv, store, downloads)?;
    if report {
        let url = support_url(&facts, &osv);
        let opened = open(&url);
        if let Err(e) = &opened {
            log::warn(format_args!("could not open the support page: {e}"));
        }
        (saved.opened, saved.url) = (opened.is_ok(), Some(url));
    } else {
        let shown = reveal(&saved.path);
        if let Err(e) = &shown {
            log::warn(format_args!("could not show the diagnostics file: {e}"));
        }
        saved.opened = shown.is_ok();
    }
    Ok(saved)
}

#[cfg(test)]
mod tests;
