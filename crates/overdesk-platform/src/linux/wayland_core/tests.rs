use super::*;

#[test]
fn openbsd_is_x11_only() {
    assert!(!wayland_supported_on("openbsd"));
    assert!(wayland_supported_on("freebsd") && wayland_supported_on("linux"));
}

#[test]
fn hint_mime_marks_private() {
    assert!(offers_private_hint(&["text/plain", "x-kde-passwordManagerHint"]));
    assert!(!offers_private_hint(&["text/plain", "text/html"]));
    assert!(!offers_private_hint::<&str>(&[]));
}

const Z: Rect = Rect {
    x: 0,
    y: 0,
    w: 1920,
    h: 1080,
};

impl Machine {
    fn step(&mut self, now_ms: u64, input: Input) -> Vec<Out> {
        let mut out = Vec::new();
        self.step_into(now_ms, input, &mut out);
        out
    }
}

fn moves(p: &mut Pointer, x: f64, y: f64) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    p.move_to(x, y, &mut v);
    v
}

fn scrolled(n: &mut Notches, dx: i32, dy: i32, unit: ScrollUnit) -> Vec<ScrollOut> {
    let mut v = Vec::new();
    scroll_out(n, dx, dy, unit, &mut v);
    v
}

fn armed(zones: &[Rect]) -> Machine {
    let mut m = Machine::default();
    m.step(0, Input::Armed(zones.to_vec()));
    m
}

#[test]
fn a_release_while_disarmed_does_not_arm_the_machine() {
    let mut m = armed(&[Z]);
    m.step(1, Input::Disabled);
    assert!(m.step(2, Input::Swallow(false)).is_empty());
    assert!(matches!(m.state, State::Disarmed), "still waiting for the next arming");
}

#[test]
fn an_empty_zone_is_dropped_so_clamping_never_panics() {
    let empty = Rect {
        x: 5,
        y: 5,
        w: 0,
        h: 10,
    };
    let m = armed(&[empty, Z]);
    assert_eq!(m.zones.len(), 1);
    assert_eq!(clamp_to_zones(&m.zones, (-9.0, 9999.0)), (0.0, 1079.0));
    let mut flat = vec![Rect { w: 10, h: 0, ..empty }, Z, Rect { w: 0, h: 0, ..empty }];
    drop_empty(&mut flat);
    assert_eq!(flat, [Z], "a zero height or both go too");
}

fn cross(m: &mut Machine, now: u64, edge: Edge, pos: (f32, f32)) -> Vec<Out> {
    m.step(
        now,
        Input::Activated {
            id: 7,
            pos,
            barrier: Some(edge.barrier_id()),
        },
    )
}

#[test]
fn session_detection_and_error_text() {
    assert_eq!(session_kind(Some("wayland-0"), None), SessionKind::Wayland);
    assert_eq!(session_kind(None, Some("wayland")), SessionKind::Wayland);
    assert_eq!(session_kind(Some(""), Some("x11")), SessionKind::X11);
    assert!(portal_unavailable("no InputCapture", Some(":0")).contains("only reaches XWayland windows"));
    assert!(portal_unavailable("no InputCapture", None).contains("no XWayland"));
}

#[test]
fn barrier_ids_map_back_to_edges() {
    for e in EDGES {
        assert_eq!(Edge::from_barrier_id(e.barrier_id()), Some(e));
    }
    assert_eq!(Edge::from_barrier_id(0), None);
    assert_eq!(
        Edge::from_barrier_id(5),
        Some(Edge::Left),
        "extra runs of an edge map back to it"
    );
}

#[test]
fn barriers_sit_on_the_outer_edges_of_the_union() {
    let right = Rect {
        x: 1920,
        y: 0,
        w: 1280,
        h: 1024,
    };
    let b = plan_barriers(desk_bounds(&[Z, right]).unwrap(), &[Z, right], Some([true; 4]));
    let find = |e: Edge| b.iter().filter(|b| b.edge == e).collect::<Vec<_>>();
    // The shared edge is interior; along the top each zone has its own barrier, as the portal wants.
    let top: Vec<_> = find(Edge::Top).iter().map(|t| (t.x1, t.y1, t.x2, t.y2, t.id)).collect();
    assert_eq!(top, [(0, 0, 1919, 0, 3), (1920, 0, 3199, 0, 7)]);
    let r = find(Edge::Right)[0];
    assert_eq!((r.x1, r.y1, r.x2, r.y2), (3200, 0, 3200, 1023));
    // The bottom box edge (1080) lies only on the left zone.
    let bt = find(Edge::Bottom)[0];
    assert_eq!((bt.x1, bt.y1, bt.x2, bt.y2), (0, 1080, 1919, 1080));
    assert_eq!(plan_barriers(Z, &[Z], Some([true; 4])).len(), 4);
    let only_right = plan_barriers(Z, &[Z], Some([false, true, false, false]));
    assert_eq!(only_right.iter().map(|b| b.edge).collect::<Vec<_>>(), [Edge::Right]);
    assert!(plan_barriers(Z, &[Z], Some([false; 4])).is_empty());
    assert!(
        plan_barriers(Z, &[Z], None).is_empty(),
        "with no session every edge is left alone"
    );
}

#[test]
fn barriers_skip_box_edges_no_zone_touches_and_gaps_between_zones() {
    // Stacked right column of two zones with a gap, left zone shorter than the box.
    let left = Rect {
        x: 0,
        y: 0,
        w: 1000,
        h: 500,
    };
    let top_r = Rect {
        x: 1000,
        y: 0,
        w: 1000,
        h: 400,
    };
    let low_r = Rect {
        x: 1000,
        y: 600,
        w: 1000,
        h: 400,
    };
    let zones = [left, top_r, low_r];
    let b = plan_barriers(desk_bounds(&zones).unwrap(), &zones, Some([true; 4]));
    let right: Vec<_> = b.iter().filter(|b| b.edge == Edge::Right).collect();
    assert_eq!(right.len(), 2, "two zones on the right edge");
    assert_eq!((right[0].y1, right[0].y2, right[0].id), (0, 399, 2));
    assert_eq!((right[1].y1, right[1].y2, right[1].id), (600, 999, 6));
    assert_eq!(Edge::from_barrier_id(6), Some(Edge::Right));
    // Only `left` reaches the box's left edge, and only its own rows are guarded.
    let l = b.iter().find(|b| b.edge == Edge::Left).unwrap();
    assert_eq!((l.y1, l.y2), (0, 499));
}

#[test]
fn desk_is_the_bounding_box_with_negative_origin() {
    let other = Rect {
        x: -1000,
        y: 0,
        w: 1000,
        h: 800,
    };
    assert_eq!(
        desk_bounds(&[other, Z]),
        Some(Rect {
            x: -1000,
            y: 0,
            w: 2920,
            h: 1080
        })
    );
    assert_eq!(desk_bounds(&[other]), Some(other));
    assert_eq!(desk_bounds(&[]), None);
}

#[test]
fn crossing_and_motion_stay_on_real_zones_and_report_box_relative_positions() {
    let left = Rect {
        x: -1000,
        y: 0,
        w: 1000,
        h: 800,
    };
    let mut m = armed(&[left, Z]);
    // Cross the left edge of the union at a row below the left zone: pinned into a zone.
    let out = cross(&mut m, 0, Edge::Left, (-1000.0, 900.0));
    // Box origin is -1000, so the entry (-1000, 799) is local (0, 799).
    assert_eq!(
        out,
        vec![
            Out::Landing((1.0, 799.0)),
            Out::Emit(Captured::Moved {
                dx: -1,
                dy: 0,
                x: 0,
                y: 799
            })
        ]
    );
    m.step(1, Input::Swallow(true));
    // Pushing down inside the left zone clamps at its bottom row, not the box's.
    let out = m.step(2, Input::Motion(0.0, 500.0));
    assert_eq!(
        out,
        vec![Out::Emit(Captured::Moved {
            dx: 0,
            dy: 500,
            x: 0,
            y: 799
        })]
    );
}

#[test]
fn activation_reports_an_outward_push_at_the_edge() {
    let mut m = armed(&[Z]);
    let out = cross(&mut m, 10, Edge::Right, (1920.0, 400.4));
    assert_eq!(
        out,
        vec![
            Out::Landing((1918.0, f64::from(400.4_f32))),
            Out::Emit(Captured::Moved {
                dx: 1,
                dy: 0,
                x: 1919,
                y: 400
            })
        ]
    );
    let out = cross(&mut armed(&[Z]), 0, Edge::Top, (300.0, 0.0));
    assert_eq!(
        out,
        vec![
            Out::Landing((300.0, 1.0)),
            Out::Emit(Captured::Moved {
                dx: 0,
                dy: -1,
                x: 300,
                y: 0
            })
        ]
    );
}

#[test]
fn unknown_barrier_falls_back_to_the_nearest_edge() {
    let mut m = armed(&[Z]);
    let out = m.step(
        0,
        Input::Activated {
            id: 1,
            pos: (3.0, 500.0),
            barrier: None,
        },
    );
    assert_eq!(
        out,
        vec![
            Out::Landing((1.0, 500.0)),
            Out::Emit(Captured::Moved {
                dx: -1,
                dy: 0,
                x: 0,
                y: 500
            })
        ]
    );
}

#[test]
fn unclaimed_activation_is_released_after_the_arbitration_window() {
    let mut m = armed(&[Z]);
    cross(&mut m, 100, Edge::Right, (1920.0, 540.0));
    assert!(m.step(100 + ARBITRATION_MS - 1, Input::Tick).is_empty());
    let out = m.step(100 + ARBITRATION_MS, Input::Tick);
    assert_eq!(
        out,
        vec![
            Out::Landing((1918.0, 540.0)),
            Out::Release {
                id: 7,
                at: (1918.0, 540.0)
            }
        ],
        "where the cursor is comes again: injected moves changed it meanwhile"
    );
    assert!(!m.is_active());
}

#[test]
fn only_an_unclaimed_activation_has_a_deadline() {
    let mut m = armed(&[Z]);
    assert_eq!(m.next_deadline(), None, "idle sleeps until an event");
    cross(&mut m, 100, Edge::Right, (1920.0, 540.0));
    assert_eq!(m.next_deadline(), Some(100 + ARBITRATION_MS));
    m.step(101, Input::Swallow(true));
    assert_eq!(m.next_deadline(), None, "claimed: never times out");
}

#[test]
fn swallow_claims_the_activation_and_forwards_input() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 540.0));
    assert!(m.step(1, Input::Swallow(true)).is_empty());
    assert!(m.step(9999, Input::Tick).is_empty(), "claimed, never timed out");
    // Entry is at x = 1919; motion to the right is clamped to the zone for x, y moves on.
    assert_eq!(
        m.step(2, Input::Motion(5.0, -3.0)),
        vec![Out::Emit(Captured::Moved {
            dx: 5,
            dy: -3,
            x: 1919,
            y: 537
        })]
    );
    assert_eq!(
        m.step(3, Input::Button(0x110, true)),
        vec![Out::Emit(Captured::Button {
            button: Button::Left,
            pressed: true
        })]
    );
    assert_eq!(
        m.step(3, Input::Key(30, true)),
        vec![Out::Emit(Captured::Key {
            code: 0x04,
            pressed: true
        })]
    );
    let out = m.step(4, Input::Swallow(false));
    assert!(
        matches!(out.as_slice(), [Out::Release { id: 7, .. }]),
        "no landing: the injector may be moving home already"
    );
    assert!(m.step(5, Input::Motion(1.0, 1.0)).is_empty(), "idle input is dropped");
}

#[test]
fn a_release_without_a_known_desk_box_keeps_the_activation() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Left, (0.0, 10.0));
    m.primary = None;
    assert!(m.release().is_none());
    assert!(
        m.is_active(),
        "dropping it unreleased would leave the compositor capturing"
    );
}

#[test]
fn input_before_the_engine_claims_is_not_forwarded() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Left, (0.0, 10.0));
    assert!(m.step(1, Input::Motion(-4.0, 0.0)).is_empty());
    assert!(m.step(1, Input::Key(30, true)).is_empty());
}

#[test]
fn keys_and_buttons_before_the_claim_are_sent_when_it_comes() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Key(30, true));
    m.step(1, Input::Button(0x110, true));
    m.step(1, Input::Key(30, false));
    let out = m.step(2, Input::Swallow(true));
    assert!(matches!(
        out.as_slice(),
        [
            Out::Emit(Captured::Key { pressed: true, .. }),
            Out::Emit(Captured::Button { pressed: true, .. }),
            Out::Emit(Captured::Key { pressed: false, .. })
        ]
    ));
    assert!(m.step(3, Input::Swallow(false)).len() == 1, "only the release");
    // A release without a claim drops what was held.
    cross(&mut m, 4, Edge::Right, (1920.0, 5.0));
    m.step(5, Input::Key(30, true));
    m.step(6, Input::Swallow(false));
    cross(&mut m, 7, Edge::Right, (1920.0, 5.0));
    assert!(m.step(8, Input::Swallow(true)).is_empty());
}

#[test]
fn at_most_32_keys_wait_for_the_claim() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    for _ in 0..100 {
        m.step(1, Input::Key(30, true));
    }
    assert_eq!(m.step(2, Input::Swallow(true)).len(), 32);
}

#[test]
fn dead_reckoning_crosses_zones_and_clamps_outside() {
    let right = Rect {
        x: 1920,
        y: 0,
        w: 1280,
        h: 1024,
    };
    let zs = [Z, right];
    assert_eq!(clamp_to_zones(&zs, (2000.0, 10.0)), (2000.0, 10.0));
    assert_eq!(clamp_to_zones(&zs, (5000.0, 2000.0)), (3199.0, 1023.0));
    assert_eq!(clamp_to_zones(&zs, (-9.0, 5.0)), (0.0, 5.0));
}

#[test]
fn escape_chord_from_eis_keys_releases_and_tells_the_engine() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Swallow(true));
    // Evdev: left ctrl 29, left alt 56, left meta 125, escape 1.
    for k in [29, 56, 125] {
        m.step(2, Input::Key(k, true));
    }
    let out = m.step(3, Input::Key(1, true));
    assert!(matches!(
        out.as_slice(),
        [Out::Release { .. }, Out::Emit(Captured::Escape)]
    ));
    assert!(!m.is_active());
}

#[test]
fn chord_is_fresh_in_the_next_session() {
    let mut m = armed(&[Z]);
    for end in [false, true] {
        cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
        m.step(1, Input::Swallow(true));
        // Esc held when capture ends; its release is never seen.
        m.step(2, Input::Key(1, true));
        if end {
            m.step(3, Input::Deactivated(Some(7)));
        } else {
            m.step(3, Input::Swallow(false));
        }
    }
    cross(&mut m, 4, Edge::Right, (1920.0, 5.0));
    m.step(5, Input::Swallow(true));
    for k in [29, 56, 125] {
        m.step(6, Input::Key(k, true));
    }
    let out = m.step(7, Input::Key(1, true));
    assert!(matches!(
        out.as_slice(),
        [Out::Release { .. }, Out::Emit(Captured::Escape)]
    ));
}

#[test]
fn a_new_activation_over_a_swallowing_one_tells_the_engine() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Swallow(true));
    let out = cross(&mut m, 2, Edge::Right, (1920.0, 5.0));
    assert_eq!(out[0], Out::Emit(Captured::Escape));
    assert!(m.is_active());
}

#[test]
fn chord_held_across_the_crossing_counts() {
    let mut m = armed(&[Z]);
    for k in [29, 56, 125] {
        m.step(0, Input::Key(k, true));
    }
    cross(&mut m, 1, Edge::Right, (1920.0, 5.0));
    let out = m.step(3, Input::Key(1, true));
    assert!(matches!(
        out.as_slice(),
        [Out::Release { .. }, Out::Emit(Captured::Escape)]
    ));
}

#[test]
fn chord_works_even_before_the_engine_claims() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    for k in [29, 56, 125] {
        m.step(2, Input::Key(k, true));
    }
    let out = m.step(3, Input::Key(1, true));
    assert!(matches!(
        out.as_slice(),
        [Out::Release { .. }, Out::Emit(Captured::Escape)]
    ));
}

#[test]
fn compositor_side_end_returns_the_engine_to_local() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Swallow(true));
    assert_eq!(
        m.step(2, Input::Deactivated(Some(7))),
        vec![Out::Emit(Captured::Escape)]
    );
    // A stale id must not end a newer activation.
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    assert!(m.step(1, Input::Deactivated(Some(99))).is_empty());
    assert!(m.is_active());
}

#[test]
fn disabled_and_zone_changes_escape_and_rearm() {
    for ev in [Input::Disabled, Input::ZonesChanged] {
        let mut m = armed(&[Z]);
        cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
        m.step(1, Input::Swallow(true));
        assert_eq!(m.step(2, ev.clone()), vec![Out::Emit(Captured::Escape), Out::Rearm]);
        let stray = Input::Activated {
            id: 8,
            pos: (0.0, 0.0),
            barrier: Some(1),
        };
        assert!(m.step(3, stray).is_empty(), "no activation while disarmed");
        let bigger = Rect {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        m.step(4, Input::Armed(vec![bigger]));
        assert!(!cross(&mut m, 5, Edge::Left, (0.0, 1.0)).is_empty());
    }
    let mut idle = armed(&[Z]);
    assert_eq!(idle.step(0, Input::Disabled), vec![Out::Rearm]);
}

#[test]
fn failure_always_sends_escape_and_swallow_without_capture_does_too() {
    let mut m = armed(&[Z]);
    assert_eq!(m.step(0, Input::Failed), vec![Out::Emit(Captured::Escape)]);
    let mut m = armed(&[Z]);
    assert_eq!(m.step(0, Input::Swallow(true)), vec![Out::Emit(Captured::Escape)]);
}

#[test]
fn scroll_from_eis_flips_to_up_positive() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Swallow(true));
    assert_eq!(
        m.step(2, Input::ScrollDiscrete(0, 120)),
        vec![Out::Emit(Captured::Scroll {
            dx: 0,
            dy: -120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None
        })]
    );
    assert_eq!(
        m.step(2, Input::ScrollSmooth(4.0, 10.0)),
        vec![Out::Emit(Captured::Scroll {
            dx: 4,
            dy: -10,
            unit: ScrollUnit::Pixel,
            phase: Phase::None
        })]
    );
}

#[test]
fn homing_picks_a_corner_that_lies_on_a_zone() {
    let z = |x, y, w, h| Rect { x, y, w, h };
    // Laptop low-left beside a taller display: top-left is a hole.
    let l = [z(0, 180, 1440, 900), z(1440, 0, 1920, 1080)];
    assert_eq!(home_corner(&l, None), (3359.0, 0.0));
    let l = [z(0, 0, 1440, 900), z(1440, 0, 1920, 1080)];
    assert_eq!(home_corner(&l, None), (0.0, 0.0));
    // Negative origin: corners are box-relative.
    assert_eq!(
        home_corner(&[z(-100, -50, 100, 50), z(0, 0, 100, 100)], None),
        (0.0, 0.0)
    );
    assert_eq!(home_corner(&[], None), (0.0, 0.0));
    let mut p = Pointer::default();
    p.set_desk(&[z(0, 180, 1440, 900), z(1440, 0, 1920, 1080)], None);
    assert_eq!(moves(&mut p, 3359.0, 10.0), vec![(HOME, -HOME), (0.0, 10.0)]);
}

#[test]
fn homing_keeps_away_from_guarded_edges_when_it_can() {
    // Guarded edges: left, right, top, bottom.
    let home = |edges| home_corner(&[Z], Some(edges));
    assert_eq!(home([false, true, false, false]), (0.0, 0.0));
    assert_eq!(home([true, false, false, false]), (1919.0, 0.0));
    assert_eq!(home([false, false, true, false]), (0.0, 1079.0));
    assert_eq!(home([true, false, true, false]), (1919.0, 1079.0));
    assert_eq!(
        home([true, true, true, false]),
        (0.0, 1079.0),
        "one guarded edge, not two"
    );
    // Top-right is the only corner away from the left edge and it is a hole: a zone comes first.
    let l = [
        Rect { w: 1000, ..Z },
        Rect {
            x: 1000,
            y: 100,
            w: 500,
            h: 500,
        },
    ];
    assert_eq!(home_corner(&l, Some([true, false, false, false])), (0.0, 0.0));
}

#[test]
fn injected_moves_stay_off_a_guarded_left_or_top_edge() {
    let mut p = Pointer::default();
    p.set_desk(&[Z], Some([true, false, false, true]));
    assert_eq!(moves(&mut p, 0.0, 40.0), vec![(HOME, -HOME), (-1918.0, 40.0)]);
    assert_eq!(p.get(), Some((1.0, 40.0)));
    assert!(moves(&mut p, 0.0, 40.0).is_empty(), "already as far as it goes");
    assert_eq!(moves(&mut p, 1919.0, 0.0), vec![(1918.0, -40.0)], "the top is free");
    p.set_desk(&[Z], Some([false, false, true, false]));
    assert_eq!(moves(&mut p, 0.0, 0.0), vec![(-1919.0, 1.0)], "now the left is");
    p.set_desk(&[Z], None);
    assert_eq!(moves(&mut p, 0.0, 0.0), vec![(0.0, -1.0)], "no session, no barrier");
}

#[test]
fn new_edges_release_a_capture_before_the_barriers_are_set_again() {
    let run = |on, edges_changed| {
        let mut m = armed(&[Z]);
        cross(&mut m, 0, Edge::Right, (1920.0, 540.0));
        m.step(1, Input::Swallow(true));
        let mut out = Vec::new();
        for input in wishes(on, edges_changed) {
            m.step_into(2, input, &mut out);
        }
        out
    };
    let release = || Out::Release {
        id: 7,
        at: (1918.0, 540.0),
    };
    assert_eq!(run(false, false), [release()]);
    assert_eq!(run(true, false), []);
    assert_eq!(run(false, true), [release(), Out::Rearm]);
    assert_eq!(
        run(true, true),
        [release(), Out::Rearm, Out::Emit(Captured::Escape)],
        "nothing is captured any more, and the engine must know"
    );
}

#[test]
fn pointer_homes_once_then_moves_relatively() {
    let mut p = Pointer::default();
    assert_eq!(moves(&mut p, 100.0, 50.0), vec![(-HOME, -HOME), (100.0, 50.0)]);
    assert_eq!(moves(&mut p, 90.0, 60.0), vec![(-10.0, 10.0)]);
    assert!(moves(&mut p, 90.0, 60.0).is_empty());
    let mut known = Pointer::default();
    known.set((10.0, 10.0));
    assert_eq!(moves(&mut known, 15.0, 10.0), vec![(5.0, 0.0)]);
    assert_eq!(known.get(), Some((15.0, 10.0)));
    known.forget();
    assert_eq!(moves(&mut known, 15.0, 10.0), vec![(-HOME, -HOME), (15.0, 10.0)]);
}

#[test]
fn scroll_out_maps_units_and_directions() {
    let mut n = Notches::default();
    assert_eq!(
        scrolled(&mut n, 5, 10, ScrollUnit::Pixel),
        vec![ScrollOut::Smooth(5.0, -10.0)]
    );
    assert_eq!(
        scrolled(&mut n, 120, 240, ScrollUnit::Notch120),
        vec![
            ScrollOut::Steps {
                horizontal: true,
                steps: 1
            },
            ScrollOut::Steps {
                horizontal: false,
                steps: -2
            }
        ]
    );
    assert!(scrolled(&mut n, 0, 60, ScrollUnit::Notch120).is_empty());
    assert_eq!(
        scrolled(&mut n, 0, 60, ScrollUnit::Notch120),
        vec![ScrollOut::Steps {
            horizontal: false,
            steps: -1
        }]
    );
}

#[test]
fn buttons_round_trip() {
    for b in [
        Button::Left,
        Button::Right,
        Button::Middle,
        Button::Back,
        Button::Forward,
    ] {
        assert_eq!(button_from_evdev(evdev_from_button(b)), Some(b));
    }
    assert_eq!(button_from_evdev(1), None);
}

#[test]
fn a_piece_of_text_is_queued_whole_or_not_at_all() {
    let piece = crate::typing::MAX_CHARS;
    assert!(text_fits(piece, QUEUE), "an empty queue takes a full piece");
    assert!(text_fits(piece, RESERVE + 2 * piece));
    assert!(
        !text_fits(piece, RESERVE + 2 * piece - 1),
        "it would eat into the reserve"
    );
    assert!(!text_fits(1, RESERVE));
    assert!(text_fits(0, 0), "nothing to type always fits");
}

#[test]
fn text_waits_for_room_until_there_is_some_or_the_task_ends_or_the_wait_is_over() {
    // The slots left at each look (the last one stays), and how many looks were made.
    let wait = |bound, looks: &[Option<usize>]| {
        let n = std::cell::Cell::new(0);
        let fits = room_for_text(64, bound, || {
            n.set(n.get() + 1);
            looks[(n.get() - 1).min(looks.len() - 1)]
        });
        (fits, n.get())
    };
    let long = Duration::from_secs(5);
    assert_eq!(wait(long, &[Some(128), Some(150), Some(192)]), (true, 3));
    assert_eq!(wait(long, &[Some(128), None]), (false, 2), "the portal task ended");
    assert_eq!(wait(Duration::ZERO, &[Some(128)]), (false, 1), "the wait is over");
    assert!(room_for_text(0, long, || None), "refused text needs no room");
}
