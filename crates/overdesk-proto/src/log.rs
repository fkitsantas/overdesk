// SPDX-License-Identifier: AGPL-3.0-only
//! The one way a process tells the user (and, through a bug report, us) what it is doing:
//! timestamped lines in `<store dir>/logs/overdesk.log`, rotated at 1 MiB to `overdesk.log.1`.
//! Warnings also go to stderr; until a binary calls [`init`] (and whenever the file cannot be
//! written) every line does.
//! Library crates log through this module and never write to stdout or stderr themselves.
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
/// The empty file the app and the daemon lock while one of them rotates.
const LOCK: &str = "overdesk.log.lock";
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

/// The open log file and its size, so a line costs one write and two stats, not an open and close.
/// A second process on the same folder (the app and its daemon) writes to the file too, so
/// before each line [`append`] compares the handle's file with the one at the log's path (see
/// [`same_file`]): if they differ, the other process has rotated, and the line goes to its fresh file instead
/// of the old one, which the next rotation would delete. A rotation itself runs under a lock on
/// [`LOCK`] shared by both processes, so two never cross.
#[derive(Default)]
struct Sink {
    /// The current file, opened on the first line and again after a rotation.
    file: Option<std::fs::File>,
    /// Bytes in the current file.
    size: u64,
    /// The lock file, opened at the first rotation.
    lock: Option<std::fs::File>,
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
    sink: Sink {
        file: None,
        size: 0,
        lock: None,
    },
});

/// Writes the "repeated N times" line a run of identical lines still owes. Call before reading
/// the log (the diagnostics file does), so the newest line says how often it happened.
pub fn flush() {
    let late = {
        let mut st = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let State { collapse, sink } = &mut *st;
        let owed = collapse.take();
        if owed.is_some() {
            // The count line is now the file's last line, so the next line must be written in full.
            collapse.last = None;
        }
        owed.and_then(|what| emit(sink, "INFO", &what))
    };
    to_stderr(late);
}

/// Writes one line, unless it repeats the one before (see [`Collapse`]).
fn line(level: &'static str, what: &str) {
    // Only the written part is kept for the repeat check: a 1 MiB peer-sent name must not stay in `LAST`.
    let what = cut(what);
    let mut late = String::new();
    {
        let mut st = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let State { collapse, sink } = &mut *st;
        collapse.push(level, what, |l, w| late.extend(emit(sink, l, w)));
    }
    to_stderr(Some(late));
}

/// The first [`MAX_LINE_CHARS`] chars of `what`, cut on a char boundary. Made once, in [`line`],
/// before anything is kept for the repeat check or written.
fn cut(what: &str) -> &str {
    what.char_indices()
        .nth(MAX_LINE_CHARS)
        .map_or(what, |(end, _)| &what[..end])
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
        .map(|c| if crate::is_unsafe_char(c) { ' ' } else { c })
        .collect();
    format!("{} {level} {what}\n", utc(secs))
}

/// Appends `text` to `dir`'s log through `sink`, first moving the file to the old name if `text`
/// would push it past `limit` bytes. The file stays open between lines and is closed before
/// the rename, so a rotation never leaves a handle on the old file.
fn append(sink: &mut Sink, dir: &Path, text: &str, limit: u64) -> std::io::Result<()> {
    let path = dir.join(FILE);
    let over = |size: u64| size > 0 && size + text.len() as u64 > limit;
    if let Some(file) = &sink.file {
        // Not the same file means the other process rotated, leaving this handle on the old file.
        match (file.metadata(), std::fs::metadata(&path)) {
            (Ok(ours), Ok(current)) if same_file(&ours, &current, dir) => sink.size = ours.len(),
            _ => sink.file = None,
        }
    }
    if sink.file.is_none() {
        let file = open(&path)?;
        sink.size = file.metadata()?.len();
        sink.file = Some(file);
    }
    if over(sink.size) {
        // Without the lock both processes could pass the check above and the second rename would
        // move the first one's fresh file over the old lines. No lock file still rotates, unguarded.
        let lock = sink.lock.take().or_else(|| open(&dir.join(LOCK)).ok());
        let held = lock.as_ref().is_some_and(|l| l.lock().is_ok());
        let rotated = rotate(sink, dir, &path);
        if let Some(l) = lock.as_ref().filter(|_| held) {
            let _ = l.unlock();
        }
        sink.lock = lock;
        // A file that can be neither moved nor deleted (held open by another program) takes the
        // line anyway and grows past the limit; the next line tries the rotation again.
        let _ = rotated;
        return append(sink, dir, text, u64::MAX);
    }
    let file = sink.file.as_mut().expect("opened above");
    file.write_all(text.as_bytes())?;
    sink.size += text.len() as u64;
    Ok(())
}

/// Whether `a` and `b` describe one file. On Unix that is the same device and inode, so neither a
/// fresh file that has grown to the old one's length nor a line the other process appends between
/// the two reads changes the answer. Windows has no file index in [`std::fs::Metadata`] yet, so
/// there the test is `same_length`, against the old file in the log's folder `dir`.
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata, dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = dir;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        same_length(a.len(), b.len(), std::fs::metadata(dir.join(OLD)).ok().map(|o| o.len()))
    }
}

/// The Windows stand-in for a file index: our handle's file (`ours` bytes) is the one at the log's
/// path (`current` bytes) when the lengths match and the old file (`old` bytes, if any) is not as
/// long. A handle the other process's rotation left behind is on the old file, so it has exactly
/// the old length, even when the fresh file has since grown to it; without that second test such a
/// rotation would move the fresh file over the old one. A wrong "different" costs little: the log
/// is reopened, or a rotation waits for the next line. A line the other process appends between
/// the two reads still delays a rotation by one line.
#[cfg(any(not(unix), test))]
fn same_length(ours: u64, current: u64, old: Option<u64>) -> bool {
    ours == current && old != Some(ours)
}

/// Opens `path` to append, creating it private to the user: the log names devices and addresses.
fn open(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    // Read access too: Windows locks only a handle opened to read or write, and append alone is neither.
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Moves the full log at `path` to the old name, unless the other process already has: then the
/// line goes to its fresh file. Either way `sink` lets go of its handle. Call with the lock held.
fn rotate(sink: &mut Sink, dir: &Path, path: &Path) -> std::io::Result<()> {
    let ours = sink.file.take().and_then(|f| f.metadata().ok());
    // Re-read under the lock: the check in [`append`] ran before it was held.
    let current = std::fs::metadata(path).ok();
    if !ours.zip(current).is_some_and(|(a, b)| same_file(&a, &b, dir)) {
        return Ok(());
    }
    // Where the rename is refused (Windows, with a virus scanner holding the file) the old lines are dropped, so logging goes on.
    if std::fs::rename(path, dir.join(OLD)).is_err() {
        std::fs::remove_file(path)?;
    }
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
mod tests;
