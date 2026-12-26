// SPDX-License-Identifier: AGPL-3.0-only
//! Hand test for the Linux X11 adapter. Never swallows input and always exits by itself.
//!
//!   cargo run -p overdesk-platform --example linux_probe -- listen [secs]   # print captured input (default 10 s)
//!   cargo run -p overdesk-platform --example linux_probe -- inject   # draw a small square, left-click, scroll, tap Shift and A
//!   cargo run -p overdesk-platform --example linux_probe -- roundtrip   # inject, then check capture saw it
//!       (needs OVERDESK_X11_CAPTURE_XTEST=1: capture ignores XTest input otherwise)
//!   cargo run -p overdesk-platform --example linux_probe -- swallow   # grab for 3 s, then release

#[cfg(free_unix)]
mod common;

/// Runs the subcommand named by the first argument.
#[cfg(free_unix)]
fn main() {
    use overdesk_platform::input::{Captured, Sink, Warnings};
    use overdesk_platform::linux::ffi::{Capture, Injector};
    use overdesk_proto::{Button, Phase, ScrollUnit};
    use std::time::{Duration, Instant};

    /// Where the Wayland restore token is kept: `OVERDESK_HOME`, else a fresh owner-only folder
    /// (never an existing one: the temp folder is world-writable).
    fn dir() -> std::path::PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        std::env::var_os("OVERDESK_HOME").map_or_else(
            || {
                let d = std::env::temp_dir().join(format!("overdesk-probe-{}", std::process::id()));
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&d)
                    .expect("private probe folder");
                d
            },
            Into::into,
        )
    }

    /// Draws the square, a click, a scroll and taps of Shift and A with `inj`.
    fn demo(inj: &mut Injector) {
        crate::common::square(|x, y| inj.pointer(x, y), Injector::cursor);
        inj.button(Button::Left, true);
        inj.button(Button::Left, false);
        inj.scroll(0, -120, ScrollUnit::Pixel, Phase::Changed);
        inj.scroll(60, 0, ScrollUnit::Pixel, Phase::Changed);
        inj.key(0xE1, true);
        inj.key(0xE1, false);
        inj.key(0x04, true);
        inj.key(0x04, false);
    }

    match std::env::args().nth(1).as_deref() {
        Some("listen") => {
            let (sink, rx) = Sink::channel();
            let _capture = Capture::start_with(sink).expect("capture");
            crate::common::listen(&rx);
        }
        Some("inject") => {
            demo(&mut Injector::new(&dir(), Warnings::default()).expect("injector"));
            println!("Injected square, click, scroll, Shift and A taps.");
        }
        Some("roundtrip") => {
            let (sink, rx) = Sink::channel();
            let _capture = Capture::start_with(sink).expect("capture");
            demo(&mut Injector::new(&dir(), Warnings::default()).expect("injector"));
            // The capture thread queries the pointer per move, so let it drain until idle.
            let mut events = Vec::new();
            while let Ok(e) = rx.recv_timeout(Duration::from_millis(500)) {
                events.push(e);
            }
            let count = |f: fn(&Captured) -> bool| events.iter().filter(|e| f(e)).count();
            let moved = count(|e| matches!(e, Captured::Moved { .. }));
            let buttons = count(|e| matches!(e, Captured::Button { .. }));
            let scrolls = count(|e| matches!(e, Captured::Scroll { .. }));
            let keys = count(|e| matches!(e, Captured::Key { .. }));
            println!("captured: {moved} moves, {buttons} button edges, {scrolls} scrolls, {keys} key edges");
            for e in events.iter().filter(|e| !matches!(e, Captured::Moved { .. })) {
                println!("{e:?}");
            }
            // Wheel clicks are reported only while input is swallowed, and here it is not.
            let ok = moved > 0 && buttons == 2 && scrolls == 0 && keys == 4;
            println!("roundtrip {}", if ok { "OK" } else { "FAILED" });
            std::process::exit(i32::from(!ok));
        }
        Some("swallow") => {
            let (sink, rx) = Sink::channel();
            let capture = Capture::start_with(sink).expect("capture");
            capture.set_swallow(true);
            println!("Input is grabbed for 3 s (Ctrl+Alt+Super+Esc releases it)...");
            let end = Instant::now() + Duration::from_secs(3);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                if let Ok(ev) = rx.recv_timeout(left) {
                    println!("{ev:?}");
                    if ev == Captured::Escape {
                        break;
                    }
                }
            }
            capture.set_swallow(false);
            println!("Released.");
        }
        _ => println!("usage: linux_probe listen|inject|roundtrip|swallow"),
    }
}

/// Stub so the example builds, and `--all-targets` checks pass, on other systems.
#[cfg(not(free_unix))]
fn main() {
    println!("linux_probe runs on Linux only");
}
