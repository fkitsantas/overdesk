// SPDX-License-Identifier: AGPL-3.0-only
//! The log end to end: `init`, then `info` and `warn` through the process-wide state. One test, in
//! its own process, because `init` is once per process.

use overdesk_proto::log;

#[test]
fn lines_reach_the_file_in_the_logs_folder_with_a_utc_time_and_a_level() {
    let scratch = tempfile::tempdir().unwrap();
    let store = scratch.path();
    log::init(store);
    log::info("started \u{1F680}");
    log::warn(format_args!("careful {}", 7));
    let text = std::fs::read_to_string(store.join("logs").join(log::FILE)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (line, rest) in lines.iter().zip(["INFO started \u{1F680}", "WARN careful 7"]) {
        let (time, level_and_text) = line.split_once(' ').unwrap();
        assert!(
            time.len() == 20 && time.ends_with('Z') && time.as_bytes()[10] == b'T',
            "{time}"
        );
        assert_eq!(level_and_text, rest);
    }
    assert_eq!(log::dir(), Some(store.join("logs").as_path()));
    // A repeated line is counted, not written, until the count is asked for.
    log::warn(format_args!("careful {}", 7));
    log::warn(format_args!("careful {}", 7));
    let file = store.join("logs").join(log::FILE);
    assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2);
    log::flush();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.lines()
            .last()
            .unwrap()
            .ends_with("INFO last line repeated 2 times"),
        "{text}"
    );
    log::flush();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "owed once");
    // After the count line, the same line again is written in full, not counted against it.
    log::warn(format_args!("careful {}", 7));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.lines().last().unwrap().ends_with("WARN careful 7"), "{text}");
    // A second init changes nothing.
    log::init(&store.join("elsewhere"));
    assert_eq!(log::dir(), Some(store.join("logs").as_path()));
}
