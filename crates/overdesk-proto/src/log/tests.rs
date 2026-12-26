use super::*;

#[test]
fn one_huge_line_is_cut_on_a_char_boundary() {
    let long = "é".repeat(10_000);
    let what = cut(&long);
    assert_eq!(what.chars().count(), MAX_LINE_CHARS);
    assert_eq!(cut("short"), "short");
}

#[cfg(unix)]
#[test]
fn folders_made_for_the_log_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let dir = root.join("store").join("logs");
    private_dirs(&dir).unwrap();
    for d in [&dir, dir.parent().unwrap()] {
        assert_eq!(std::fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[cfg(unix)]
#[test]
fn the_log_file_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    append(&mut Sink::default(), dir, "x\n", LIMIT).unwrap();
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
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let mut sink = Sink::default();
    for n in 0..10 {
        append(&mut sink, dir, &format!("line {n}\n"), 25).unwrap();
    }
    let new = std::fs::read_to_string(dir.join(FILE)).unwrap();
    let old = std::fs::read_to_string(dir.join(OLD)).unwrap();
    assert_eq!(new, "line 9\n");
    assert_eq!(old, "line 6\nline 7\nline 8\n");
    assert!(new.len() <= 25 && old.len() <= 25);
    assert_eq!(
        std::fs::read_dir(dir).unwrap().count(),
        3,
        "no log file but these two and the lock"
    );
}

#[test]
fn a_rotation_waits_for_the_other_process_and_never_replaces_its_fresh_file() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().to_owned();
    let mut sink = Sink::default();
    append(&mut sink, &dir, "app 1\n", 8).unwrap();
    // The other process holds the lock, mid-rotation: the app's next line passes the same-file check, then waits.
    let other = open(&dir.join(LOCK)).unwrap();
    other.lock().unwrap();
    let app = std::thread::spawn({
        let dir = dir.clone();
        // Room for the other's fresh line and this one, so a thread too slow to reach the lock ends the same.
        move || append(&mut sink, &dir, "app 2\n", 11).unwrap()
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!dir.join(OLD).exists(), "no rotation while the other holds the lock");
    std::fs::rename(dir.join(FILE), dir.join(OLD)).unwrap();
    // Lengths tell the files apart, as a full log and a fresh one always differ.
    std::fs::write(dir.join(FILE), "dmn\n").unwrap();
    other.unlock().unwrap();
    app.join().unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(OLD)).unwrap(), "app 1\n");
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "dmn\napp 2\n");
}

#[test]
fn a_rotation_by_the_other_process_is_not_undone() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let (mut app, mut daemon) = (Sink::default(), Sink::default());
    append(&mut app, dir, "app 1\n", 14).unwrap();
    append(&mut daemon, dir, "dmn 1\n", 14).unwrap();
    // The daemon rotates; the app's handle still points at what is now the old file.
    append(&mut daemon, dir, "dmn 2\n", 14).unwrap();
    // The app's next line goes to the daemon's fresh file, not the old one the next rotation replaces.
    append(&mut app, dir, "app 2\n", 14).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(OLD)).unwrap(), "app 1\ndmn 1\n");
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "dmn 2\napp 2\n");
    // The app's own count missed the daemon's line; the real size makes it rotate, not overfill.
    append(&mut app, dir, "app 3\n", 14).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(OLD)).unwrap(), "dmn 2\napp 2\n");
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "app 3\n");
}

#[cfg(unix)]
#[test]
fn a_fresh_file_as_long_as_the_old_one_is_not_taken_for_it() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let mut app = Sink::default();
    append(&mut app, dir, "app 1\n", 1024).unwrap();
    // The other process rotates, then its fresh file grows to exactly the old one's length.
    std::fs::rename(dir.join(FILE), dir.join(OLD)).unwrap();
    std::fs::write(dir.join(FILE), "dmn 1\n").unwrap();
    append(&mut app, dir, "app 2\n", 1024).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(OLD)).unwrap(), "app 1\n");
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "dmn 1\napp 2\n");
}

#[test]
fn a_handle_left_on_the_old_file_is_not_taken_for_a_fresh_file_as_long() {
    let scratch = tempfile::tempdir().unwrap();
    let (path, old) = (scratch.path().join(FILE), scratch.path().join(OLD));
    std::fs::write(&path, "same\n").unwrap();
    let ours = open(&path).unwrap();
    assert!(same_file(&ours, &path));
    // The other process rotated, so our handle is on the old file, and its fresh file has the same length.
    std::fs::rename(&path, &old).unwrap();
    std::fs::write(&path, "same\n").unwrap();
    assert!(!same_file(&ours, &path));
    assert!(same_file(&ours, &old));
    drop(ours);
    std::fs::remove_file(&path).unwrap();
    assert!(!same_file(&open(&old).unwrap(), &path), "nothing at the path");
}

#[test]
fn a_refused_rotation_drops_the_old_lines_and_logging_goes_on() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    // A non-empty folder in the old file's place makes the rename fail, as a scanner's lock does on Windows.
    std::fs::create_dir_all(dir.join(OLD).join("x")).unwrap();
    let mut sink = Sink::default();
    append(&mut sink, dir, "aaaa\n", 8).unwrap();
    append(&mut sink, dir, "bbbb\n", 8).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "bbbb\n");
}

#[cfg(unix)]
#[test]
fn a_file_that_can_be_neither_moved_nor_deleted_still_takes_the_line() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let mut sink = Sink::default();
    append(&mut sink, dir, "aaaa\n", 8).unwrap();
    // A folder without write access refuses both the rename and the delete, as a handle opened
    // without delete sharing does on Windows.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let second = append(&mut sink, dir, "bbbb\n", 8);
    let third = append(&mut sink, dir, "cccc\n", 8);
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    second.unwrap();
    third.unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "aaaa\nbbbb\ncccc\n");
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
    // A warning is formatted only when it is logged, so the count of formats is the count of lines.
    struct Counted(std::cell::Cell<u32>);
    impl std::fmt::Display for Counted {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.set(self.0.get() + 1);
            f.write_str("x")
        }
    }
    let (latch, what) = (Latch::default(), Counted(std::cell::Cell::new(0)));
    latch.warn_once(&what);
    latch.warn_once(&what);
    assert_eq!(what.0.get(), 1);
    latch.clear();
    latch.warn_once(&what);
    assert_eq!(what.0.get(), 2);
}

#[test]
fn a_missing_folder_is_an_error_not_a_panic() {
    assert!(append(&mut Sink::default(), Path::new("/nonexistent/overdesk"), "x\n", LIMIT).is_err());
}

#[test]
fn a_peer_id_is_shortened_to_eight_hex_digits() {
    assert_eq!(short_id(&PeerId([0xab; 16])), "abababab");
}

#[test]
fn a_store_that_cannot_hold_a_logs_folder_changes_nothing() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let file = dir.join("not-a-folder");
    std::fs::write(&file, b"x").unwrap();
    init(&file);
    assert!(!file.join("logs").exists());
}

#[test]
fn after_init_lines_land_in_the_logs_folder_and_a_repeat_is_counted_at_flush() {
    let scratch = tempfile::tempdir().unwrap();
    let store = scratch.path();
    init(store);
    // The folder is process-wide: the first init wins, so read wherever it went.
    let dir = dir().expect("a folder that can be made is used").to_path_buf();
    warn("disk nearly full");
    info("tick");
    info("tick");
    flush();
    let text: String = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
        .collect();
    assert!(text.contains("WARN disk nearly full"), "{text}");
    assert!(text.contains("INFO tick"), "{text}");
    assert!(text.contains("repeated"), "the second tick is told at flush: {text}");
}

/// A line the other process appends between our two reads leaves the file the same one, so it
/// neither delays a rotation nor reopens a good handle.
#[test]
fn a_file_that_grows_is_still_the_same_file() {
    use std::io::Write;
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join(FILE);
    let mut ours = open(&path).unwrap();
    assert!(same_file(&ours, &path));
    ours.write_all(b"line\n").unwrap();
    assert!(same_file(&ours, &path));
}

#[test]
fn causes_follow_the_chain_under_an_error() {
    #[derive(Debug)]
    struct Outer(std::io::Error);
    impl std::fmt::Display for Outer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("error sending request")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }
    let e = Outer(std::io::Error::other("handshake failed"));
    assert_eq!(super::causes(&e), "error sending request: handshake failed");
    assert_eq!(super::causes(&std::io::Error::other("alone")), "alone");
}
