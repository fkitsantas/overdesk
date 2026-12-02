// SPDX-License-Identifier: AGPL-3.0-only
//! The one way a process tells the user (and, through a bug report, us) what it is doing:
//! timestamped lines in `<store dir>/logs/overdesk.log`, rotated at 1 MiB to `overdesk.log.1`.
//! Warnings also go to stderr; until a binary calls [`init`] (and whenever the file cannot be
//! written) every line does.
//! Library crates never print; they return the condition and the binary hands it here.
//!
//! # What may be logged
//!
//! Lifecycle and outcomes only: versions, OS names, display sizes, short peer ids, device
//! names, addresses, phases and reasons. Never keystrokes, pointer coordinates per event,
//! clipboard contents, PINs or pairing codes, licence keys, lease tokens or email addresses:
//! callers pass this module only text they built from those safe parts, never a `{:?}` of a
//! state, command or configuration type that carries any of them. The file is read by whoever
//! the user sends it to, so assume it is public.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::{PeerId, hex};

/// The current log file's name.
pub const FILE: &str = "overdesk.log";
/// The previous log file's name, replaced at every rotation.
pub const OLD: &str = "overdesk.log.1";
/// Longest message in characters; the rest is cut, so one huge line cannot fill the file and rotate away the log.
const MAX_LINE_CHARS: usize = 512;
/// Size at which the current file becomes the old one.
const LIMIT: u64 = 1 << 20;

/// The folder of the log files, set once by [`init`].
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Starts logging to `<store>/logs/`. Call once, first thing in a binary; later calls and a
/// folder that cannot be created change nothing (lines then go to stderr).
pub fn init(store: &Path) {
    let dir = store.join("logs");
    if private_dirs(&dir).is_ok() {
        let _ = DIR.set(dir);
    }
}

/// Creates `dir` and its missing parents private to the user on Unix: on a first run this is the
/// store folder's first creation, and it must not be left readable by others.
pub fn private_dirs(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// The folder [`init`] chose, if it did.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// Records a problem that does not stop the process.
pub fn warn(what: impl std::fmt::Display) {
    line("WARN", &what.to_string());
}

/// Records something that happened: a lifecycle event or the outcome of an action.
pub fn info(what: impl std::fmt::Display) {
    line("INFO", &what.to_string());
}

/// Logs a recurring problem once, not on every occurrence: a `static` or a field per problem.
/// [`clear`](Self::clear) re-arms it, for when the problem is over.
pub struct Latch(AtomicBool);

impl Latch {
    /// A latch that has not fired.
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Logs `what` as a warning, unless it already did since the last [`clear`](Self::clear).
    pub fn warn_once(&self, what: impl std::fmt::Display) {
        if !self.0.swap(true, Ordering::Relaxed) {
            warn(what);
        }
    }

    /// Lets the next [`warn_once`](Self::warn_once) log again.
    pub fn clear(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Default for Latch {
    fn default() -> Self {
        Self::new()
    }
}

/// The first four bytes of `id` in hex: enough to tell peers apart in a log, not to name one.
pub fn short_id(id: &PeerId) -> String {
    hex::hex(&id.0[..4])
}

/// Collapses a run of identical lines: the first is written, the rest are only counted.
#[derive(Default)]
struct Collapse {
    /// The level and text of the last line seen.
    last: Option<(&'static str, String)>,
    /// How many identical lines followed it and were not written.
    repeats: u64,
}

impl Collapse {
    /// Hands `write` the lines for a new `what` at `level`: nothing for a repeat, else the pending
    /// repeat count (if any) and then the new line. The last text's buffer is reused.
    fn push(&mut self, level: &'static str, what: &str, mut write: impl FnMut(&str, &str)) {
        if self.last.as_ref().is_some_and(|(l, w)| *l == level && w == what) {
            self.repeats += 1;
            return;
        }
        if let Some(owed) = self.take() {
            write("INFO", &owed);
        }
        write(level, what);
        match &mut self.last {
            Some((l, w)) => {
                *l = level;
                w.clear();
                w.push_str(what);
            }
            None => self.last = Some((level, what.to_owned())),
        }
    }

    /// The pending repeat count as an INFO line's text, and the count reset.
    fn take(&mut self) -> Option<String> {
        match std::mem::take(&mut self.repeats) {
            0 => None,
            1 => Some("last line repeated once".to_owned()),
            n => Some(format!("last line repeated {n} times")),
        }
    }
}

/// The open log file and its size, so a line costs one write, not a stat, open and close.
/// A second process on the same folder (the app and its daemon) counts its own bytes and may
/// rotate a little early or late; its stale handle only ever appends to the old file.
#[derive(Default)]
struct Sink {
    /// The current file, opened on the first line and again after a rotation.
    file: Option<std::fs::File>,
    /// Bytes in the current file.
    size: u64,
}

/// Everything one log line touches, behind one lock: held while writing, so lines stay in order
/// and file writes and rotation never overlap.
struct State {
    /// Repeat tracking.
    collapse: Collapse,
    /// The file.
    sink: Sink,
}

/// What has been logged last and where it goes.
static LAST: Mutex<State> = Mutex::new(State {
    collapse: Collapse { last: None, repeats: 0 },
    sink: Sink { file: None, size: 0 },
});

/// Writes the "repeated N times" line a run of identical lines still owes. Call before reading
/// the log (the diagnostics file does), so the newest line says how often it happened.
pub fn flush() {
    let late = {
        let mut st = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let State { collapse, sink } = &mut *st;
        collapse.take().and_then(|what| emit(sink, "INFO", &what))
    };
    to_stderr(late);
}

/// Writes one line, unless it repeats the one before (see [`Collapse`]).
fn line(level: &'static str, what: &str) {
    // Only the written part is kept for the repeat check: a 1 MiB peer-sent name must not stay in `LAST`.
    let what = what
        .char_indices()
        .nth(MAX_LINE_CHARS)
        .map_or(what, |(end, _)| &what[..end]);
    let mut late = String::new();
    {
        let mut st = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let State { collapse, sink } = &mut *st;
        collapse.push(level, what, |l, w| late.extend(emit(sink, l, w)));
    }
    to_stderr(Some(late));
}

/// Writes `text` to stderr, after the `LAST` guard is dropped so a slow terminal never holds it.
/// Not eprint!: it panics on a closed stderr (EPIPE), and the panic hook logs through `LAST`.
fn to_stderr(text: Option<String>) {
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
}

/// Writes one line to the file. Returns the text for stderr when it is a warning (a terminal run, or a
/// startup error before anything else is up, still shows it) or when there is no file to write.
fn emit(sink: &mut Sink, level: &str, what: &str) -> Option<String> {
    let text = format_line(now(), level, what);
    let filed = DIR.get().is_some_and(|dir| append(sink, dir, &text, LIMIT).is_ok());
    (level == "WARN" || !filed).then_some(text)
}

/// Seconds since the Unix epoch now; 0 if the clock is before it.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `<UTC time> <LEVEL> <what>\n`, with every control or invisible (bidi, zero-width) character of `what` made a space: a device
/// name chosen by someone else on the network must not forge a second line.
fn format_line(secs: u64, level: &str, what: &str) -> String {
    let what: String = what
        .chars()
        .take(MAX_LINE_CHARS)
        .map(|c| if crate::is_unsafe_char(c) { ' ' } else { c })
        .collect();
    format!("{} {level} {what}\n", utc(secs))
}

/// Appends `text` to `dir`'s log through `sink`, first moving the file to the old name if `text`
/// would push it past `limit` bytes. The file stays open between lines and is closed before
/// the rename, so a rotation never leaves a handle on the old file.
fn append(sink: &mut Sink, dir: &Path, text: &str, limit: u64) -> std::io::Result<()> {
    let path = dir.join(FILE);
    if sink.file.is_none() {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        // The log names devices and addresses: the owner only.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path)?;
        sink.size = file.metadata()?.len();
        sink.file = Some(file);
    }
    if sink.size > 0 && sink.size + text.len() as u64 > limit {
        sink.file = None;
        // Where the rename is refused (Windows, with a virus scanner holding the file) the old lines are dropped, so logging goes on.
        if std::fs::rename(&path, dir.join(OLD)).is_err() {
            std::fs::remove_file(&path)?;
        }
        return append(sink, dir, text, u64::MAX);
    }
    let file = sink.file.as_mut().expect("opened above");
    file.write_all(text.as_bytes())?;
    sink.size += text.len() as u64;
    Ok(())
}

/// Year, month, day, hour, minute and second (UTC) of `secs` since the epoch.
fn civil(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a calendar date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day, rest / 3_600, rest % 3_600 / 60, rest % 60)
}

/// `secs` since the epoch as `2026-11-28T12:34:56Z`.
pub fn utc(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh empty folder.
    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overdesk-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn one_huge_line_is_cut_on_a_char_boundary() {
        let line = format_line(0, "INFO", &"é".repeat(10_000));
        assert!(line.len() < 2 * MAX_LINE_CHARS + 40, "{}", line.len());
        assert!(line.ends_with("é\n"));
    }

    #[cfg(unix)]
    #[test]
    fn folders_made_for_the_log_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("private");
        let dir = root.join("store").join("logs");
        private_dirs(&dir).unwrap();
        for d in [&dir, dir.parent().unwrap()] {
            assert_eq!(std::fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_log_file_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("mode");
        append(&mut Sink::default(), &dir, "x\n", LIMIT).unwrap();
        let mode = std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn times_are_utc_including_leap_days_and_year_ends() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_000_000_000), "2001-09-09T01:46:40Z");
        assert_eq!(utc(1_767_225_599), "2025-12-31T23:59:59Z");
    }

    #[test]
    fn a_line_cannot_be_split_by_what_it_carries() {
        let line = format_line(0, "INFO", "peer \"A\r\nFAKE\" \u{1b}[31mred \u{202E}rtl\u{200B}");
        assert!(!line.contains('\u{202E}') && !line.contains('\u{200B}'));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.ends_with('\n') && !line.contains('\r') && !line.contains('\u{1b}'));
        assert!(line.starts_with("1970-01-01T00:00:00Z INFO peer"));
    }

    #[test]
    fn the_file_rotates_at_the_limit_and_keeps_one_old_file() {
        let dir = temp("rotate");
        let mut sink = Sink::default();
        for n in 0..10 {
            append(&mut sink, &dir, &format!("line {n}\n"), 25).unwrap();
        }
        let new = std::fs::read_to_string(dir.join(FILE)).unwrap();
        let old = std::fs::read_to_string(dir.join(OLD)).unwrap();
        assert_eq!(new, "line 9\n");
        assert_eq!(old, "line 6\nline 7\nline 8\n");
        assert!(new.len() <= 25 && old.len() <= 25);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "no third file");
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_rotation_drops_the_old_lines_and_logging_goes_on() {
        let dir = temp("refused");
        // A non-empty folder in the old file's place makes the rename fail, as a scanner's lock does on Windows.
        std::fs::create_dir_all(dir.join(OLD).join("x")).unwrap();
        let mut sink = Sink::default();
        append(&mut sink, &dir, "aaaa\n", 8).unwrap();
        append(&mut sink, &dir, "bbbb\n", 8).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "bbbb\n");
    }

    #[test]
    fn identical_lines_in_a_row_are_written_once_then_counted() {
        let mut c = Collapse::default();
        let push = |c: &mut Collapse, l, w| {
            let mut out = Vec::new();
            c.push(l, w, |l, w| out.push(format!("{l} {w}")));
            out
        };
        assert_eq!(push(&mut c, "WARN", "down"), ["WARN down"]);
        assert!(push(&mut c, "WARN", "down").is_empty());
        assert!(push(&mut c, "WARN", "down").is_empty());
        // Same text at another level, or other text, ends the run and reports it.
        assert_eq!(
            push(&mut c, "INFO", "down"),
            ["INFO last line repeated 2 times", "INFO down"]
        );
        assert_eq!(push(&mut c, "INFO", "up"), ["INFO up"], "no repeats, nothing owed");
        assert_eq!(c.take(), None);
        assert!(push(&mut c, "INFO", "up").is_empty());
        assert_eq!(c.take().as_deref(), Some("last line repeated once"));
        assert_eq!(c.take(), None, "reported once");
    }

    #[test]
    fn a_latch_fires_once_until_cleared() {
        let latch = Latch::new();
        assert!(!latch.0.load(Ordering::Relaxed));
        latch.warn_once("x");
        assert!(latch.0.load(Ordering::Relaxed));
        latch.warn_once("x");
        latch.clear();
        assert!(!latch.0.load(Ordering::Relaxed));
    }

    #[test]
    fn a_missing_folder_is_an_error_not_a_panic() {
        assert!(append(&mut Sink::default(), Path::new("/nonexistent/overdesk"), "x\n", LIMIT).is_err());
    }

    #[test]
    fn a_peer_id_is_shortened_to_eight_hex_digits() {
        assert_eq!(short_id(&PeerId([0xab; 16])), "abababab");
    }
}
