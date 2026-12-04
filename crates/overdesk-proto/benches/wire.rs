// SPDX-License-Identifier: AGPL-3.0-only
//! Cost of writing the two frames that matter on the wire: a clipboard (one allocation at its
//! exact size, whatever the size) and a motion datagram (the per-event hot path).
#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use criterion::{Criterion, criterion_group, criterion_main};
use overdesk_proto::{Control, Motion, encode_frame, encode_motion};
use std::hint::black_box;

fn wire(c: &mut Criterion) {
    for (name, len) in [("100 B", 100), ("64 KiB", 64 << 10), ("1 MiB - 16", (1 << 20) - 16)] {
        let msg = Control::Clipboard { text: "a".repeat(len) };
        c.bench_function(&format!("encode_frame clipboard {name}"), |b| {
            b.iter(|| encode_frame(black_box(&msg)).unwrap());
        });
    }
    let m = Motion {
        seq: 7,
        x: -1234,
        y: 5678,
    };
    c.bench_function("encode_motion", |b| b.iter(|| encode_motion(black_box(&m))));
}

criterion_group!(benches, wire);
criterion_main!(benches);
