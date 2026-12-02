// SPDX-License-Identifier: AGPL-3.0-only
//! What the two hand-test probes share: the square sweep and the listen loop.

use overdesk_platform::input::Captured;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Sweeps a 100-point square with `pointer`, checking after each side that `cursor` is at its corner.
pub fn square(mut pointer: impl FnMut(f64, f64), cursor: impl Fn() -> (f64, f64)) {
    let corners = [
        (400.0, 400.0),
        (500.0, 400.0),
        (500.0, 500.0),
        (400.0, 500.0),
        (400.0, 400.0),
    ];
    for w in corners.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        for i in 0..=50 {
            let t = f64::from(i) / 50.0;
            pointer(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
            std::thread::sleep(Duration::from_millis(4));
        }
        std::thread::sleep(Duration::from_millis(30));
        let (cx, cy) = cursor();
        let ok = (cx - x1).abs() < 1.0 && (cy - y1).abs() < 1.0;
        println!(
            "corner ({x1}, {y1}) -> cursor at ({cx:.0}, {cy:.0}) {}",
            if ok { "OK" } else { "MISMATCH" }
        );
    }
}

/// Prints what `rx` receives for the number of seconds in the second argument (default 10).
pub fn listen(rx: &Receiver<Captured>) {
    let secs: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(10);
    let end = Instant::now() + Duration::from_secs(secs);
    println!("Listening for {secs} s (input still reaches apps)...");
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(ev) = rx.recv_timeout(left) {
            println!("{ev:?}");
        }
    }
}
