// SPDX-License-Identifier: AGPL-3.0-only
//! Cost of what matters on the wire: writing a clipboard (one allocation at its exact size, whatever
//! the size), and writing and reading a motion datagram and a key (the per-event hot path).
#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use criterion::{Criterion, criterion_group, criterion_main};
use overdesk_proto::{Control, Motion, decode_motion, decode_payload, encode_frame, encode_motion};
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
    let datagram = encode_motion(&m);
    c.bench_function("decode_motion", |b| b.iter(|| decode_motion(black_box(&datagram))));
    let key = Control::Key {
        code: 0xE3,
        pressed: true,
    };
    c.bench_function("encode_frame key", |b| {
        b.iter(|| encode_frame(black_box(&key)).unwrap())
    });
    let frame = encode_frame(&key).unwrap();
    c.bench_function("decode_payload key", |b| {
        b.iter(|| decode_payload::<Control>(black_box(&frame[4..])).unwrap());
    });
}

criterion_group!(benches, wire);
criterion_main!(benches);
