// SPDX-License-Identifier: AGPL-3.0-only
//! Per-event cost of the handoff engine, and per-drag-step cost of the desk arranger.
#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use criterion::{Criterion, criterion_group, criterion_main};
use overdesk_core::Rect;
use overdesk_core::arrange::{Block, Placement, Side};
use overdesk_core::engine::{Action, Engine, Event, Local};
use overdesk_proto::{Desk, DeskScreen, Os, PeerId};
use std::hint::black_box;

const ME: PeerId = PeerId([1; 16]);
const PEER: PeerId = PeerId([2; 16]);

fn screen(peer: PeerId, name: &str, x: i32) -> DeskScreen {
    DeskScreen {
        peer,
        name: name.into(),
        x,
        y: 0,
        w: 1920,
        h: 1080,
    }
}

fn engine() -> Engine {
    let desk = Desk {
        version: 1,
        author: ME,
        screens: vec![screen(ME, "a", 0), screen(PEER, "b", 1920)],
    };
    Engine::new((ME, Os::MacOs), (PEER, Os::Windows), &desk).unwrap()
}

fn handle(c: &mut Criterion) {
    let mv = |x| {
        Event::Local(Local::Move {
            dx: 3,
            dy: 0,
            x,
            y: 500,
        })
    };
    let mut out: Vec<Action> = Vec::with_capacity(8);
    // Cursor far from the edge: the common case, no crossing.
    let mut e = engine();
    c.bench_function("handle_into move inside", |b| {
        b.iter(|| {
            out.clear();
            e.handle_into(black_box(mv(500)), 1, &mut out);
        });
    });
    // A key press on the local computer.
    let key = Event::Local(Local::Key { code: 4, pressed: true });
    c.bench_function("handle_into key", |b| {
        b.iter(|| {
            out.clear();
            e.handle_into(black_box(key.clone()), 1, &mut out);
        });
    });
    // Pushing on the edge: crosses to the peer and back (Escape returns), so each lap repeats.
    c.bench_function("handle_into cross edge and return", |b| {
        b.iter(|| {
            out.clear();
            e.handle_into(black_box(mv(1919)), 10_000, &mut out);
            e.handle_into(Event::Escape, 10_001, &mut out);
        });
    });
}

fn monitors(n: usize, w: u32) -> Block {
    Block::new(
        (0..n)
            .map(|i| Rect {
                x: i as i32 * w as i32,
                y: 0,
                w,
                h: 1080,
            })
            .collect(),
    )
    .unwrap()
}

fn arrange(c: &mut Criterion) {
    for n in [1, 4] {
        let (mine, theirs) = (monitors(n, 1920), monitors(n, 1440));
        let p = Placement::from_side(Side::Right, &mine, &theirs);
        c.bench_function(&format!("Placement::snap {n} monitors"), |b| {
            b.iter(|| Placement::snap(&mine, &theirs, black_box((n as i32 * 1920 + 200, 300))));
        });
        c.bench_function(&format!("Placement::step {n} monitors"), |b| {
            b.iter(|| black_box(p).step(&mine, &theirs, black_box(Side::Below), false));
        });
    }
}

criterion_group!(benches, handle, arrange);
criterion_main!(benches);
