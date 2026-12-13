use super::*;
use crate::input::clamp;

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
    assert_eq!(clamp_to_zones(&flat[..1], (99.0, 99.0)), (14.0, 5.0), "no panic");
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
fn barriers_sit_on_the_outer_edges_of_the_union() {
    let right = Rect {
        x: 1920,
        y: 0,
        w: 1280,
        h: 1024,
    };
    let b = plan_barriers(&[Z, right], Some([true; 4]));
    let find = |e: Edge| b.iter().filter(|b| b.edge == e).collect::<Vec<_>>();
    // The shared edge is interior; along the top each zone has its own barrier, as the portal wants.
    let top: Vec<_> = find(Edge::Top).iter().map(|t| (t.x1, t.y1, t.x2, t.y2, t.id)).collect();
    assert_eq!(top, [(0, 0, 1919, 0, 3), (1920, 0, 3199, 0, 7)]);
    // Of the taller zone's right edge only the part below the other zone is an outer one.
    let r: Vec<_> = find(Edge::Right).iter().map(|b| (b.x1, b.y1, b.x2, b.y2)).collect();
    assert_eq!(r, [(1920, 1024, 1920, 1079), (3200, 0, 3200, 1023)]);
    // Each zone's bottom has nothing below it, the shorter one's too.
    let bottom: Vec<_> = find(Edge::Bottom).iter().map(|b| (b.x1, b.y1, b.x2, b.y2)).collect();
    assert_eq!(bottom, [(0, 1080, 1919, 1080), (1920, 1024, 3199, 1024)]);
    assert_eq!(plan_barriers(&[Z], Some([true; 4])).len(), 4);
    let only_right = plan_barriers(&[Z], Some([false, true, false, false]));
    assert_eq!(only_right.iter().map(|b| b.edge).collect::<Vec<_>>(), [Edge::Right]);
    assert!(plan_barriers(&[Z], Some([false; 4])).is_empty());
    assert!(
        plan_barriers(&[Z], None).is_empty(),
        "with no session every edge is left alone"
    );
}

#[test]
fn barriers_leave_out_what_lies_across_another_zone() {
    // Stacked right column of two zones with a gap, which the left zone looks into.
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
    let b = plan_barriers(&zones, Some([true; 4]));
    let on = |e: Edge| {
        let one = b.iter().filter(|b| b.edge == e);
        one.map(|b| (b.x1, b.y1, b.x2, b.y2, b.id)).collect::<Vec<_>>()
    };
    assert_eq!(
        on(Edge::Right),
        [
            (1000, 400, 1000, 499, 2),
            (2000, 0, 2000, 399, 6),
            (2000, 600, 2000, 999, 10)
        ]
    );
    assert_eq!(on(Edge::Left), [(0, 0, 0, 499, 1), (1000, 600, 1000, 999, 5)]);
    // One pixel looks into the gap: no line.
    let close = [left, Rect { h: 499, ..top_r }];
    let right = plan_barriers(&close, Some([false, true, false, false]));
    assert_eq!(right.iter().map(|b| b.x1).collect::<Vec<_>>(), [2000]);
}

/// A laptop beside a taller display: above the laptop is a notch, and another computer may sit in it.
const NOTCH: [Rect; 2] = [
    Rect {
        x: 0,
        y: 540,
        w: 1440,
        h: 900,
    },
    Rect {
        x: 1440,
        y: 0,
        w: 2560,
        h: 1440,
    },
];

#[test]
fn a_computer_in_the_notch_of_uneven_monitors_is_reached_from_both() {
    let b = plan_barriers(&NOTCH, Some([true, false, true, false]));
    let lines: Vec<_> = b.iter().map(|b| (b.x1, b.y1, b.x2, b.y2, b.id)).collect();
    // The laptop's top is free as a whole, so it is one barrier; of the display's left only a part is.
    assert_eq!(
        lines,
        [
            (0, 540, 0, 1439, 1),
            (1440, 0, 1440, 539, 5),
            (0, 540, 1439, 540, 3),
            (1440, 0, 3999, 0, 7)
        ]
    );
    let hit = |barrier, pos| armed(&NOTCH).step(0, Input::Activated { id: 1, pos, barrier });
    let push = |dx, dy, x, y| Out::Emit(Captured::Moved { dx, dy, x, y });
    // KDE adds the motion to the position: it may lie in the notch, nearer the other monitor.
    assert_eq!(
        hit(Some(3), (1400.0, 300.0)),
        [Out::Landing((1400.0, 541.0)), push(0, -1, 1400, 540)]
    );
    assert_eq!(
        hit(Some(5), (1300.0, 535.0)),
        [Out::Landing((1441.0, 535.0)), push(-1, 0, 1440, 535)]
    );
    assert_eq!(
        hit(None, (1440.0, 200.0)),
        [Out::Landing((1441.0, 200.0)), push(-1, 0, 1440, 200)],
        "the nearest barrier when the compositor does not say"
    );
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
fn a_crossing_by_an_injected_step_is_taken_back_and_the_engine_never_hears_of_it() {
    let mut m = armed(&[Z]);
    let mut out = cross(&mut m, 0, Edge::Right, (1920.0, 540.0));
    m.refuse(&mut out);
    let at = (1918.0, 540.0);
    assert_eq!(out, [Out::Landing(at), Out::Release { id: 7, at }]);
    assert!(!m.is_active());
    // Only for a moment after the step: later it is the user's mouse.
    let mut p = Pointer::default();
    p.set((5.0, 5.0));
    assert!(!p.stepped_lately(Instant::now()));
    p.stepped();
    let t = p.stepped_at.unwrap();
    assert_eq!(p.get(), None, "nobody knows where the step began");
    assert!(p.stepped_lately(t));
    assert!(!p.stepped_lately(t + Duration::from_millis(ARBITRATION_MS)));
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
    assert_eq!(home_corner(&l, Some([false, false, false, true])), (3359.0, 0.0));
    let l = [z(0, 0, 1440, 900), z(1440, 0, 1920, 1080)];
    assert_eq!(home_corner(&l, Some([false, true, false, true])), (0.0, 0.0));
    assert_eq!(
        home_corner(&l, None),
        (3359.0, 1079.0),
        "away from GNOME's hot corner and top bar"
    );
    // Negative origin: corners are box-relative.
    assert_eq!(
        home_corner(&[z(-100, -50, 100, 50), z(0, 0, 100, 100)], None),
        (199.0, 149.0)
    );
    assert_eq!(home_corner(&[], None), (0.0, 0.0));
}

/// Two or more monitors as `(x, y, w, h)`.
type Desk = &'static [(i32, i32, u32, u32)];

/// Desks on which homing arrives from everywhere. The box of each starts at 0, 0.
const DESKS: [(&str, Desk); 9] = [
    ("side by side", &[(0, 0, 1920, 1080), (1920, 0, 1920, 1080)]),
    (
        "three in a row",
        &[(0, 0, 1920, 1080), (1920, 0, 1920, 1080), (3840, 0, 1920, 1080)],
    ),
    ("a notch", &[(0, 540, 1440, 900), (1440, 0, 2560, 1440)]),
    ("stacked", &[(0, 0, 1920, 1080), (0, 1080, 1920, 1080)]),
    ("small and stacked", &[(0, 0, 960, 540), (0, 540, 960, 540)]),
    (
        "L-shape",
        &[(0, 0, 1920, 1080), (0, 1080, 1920, 1080), (1920, 1080, 1920, 1080)],
    ),
    (
        "staircase down",
        &[(0, 0, 1920, 1080), (1920, 540, 1920, 1080), (3840, 1080, 1920, 1080)],
    ),
    (
        "staircase up",
        &[(0, 1080, 1920, 1080), (1920, 540, 1920, 1080), (3840, 0, 1920, 1080)],
    ),
    (
        "different sizes",
        &[(0, 0, 3840, 2160), (3840, 1440, 1280, 720), (5120, 1440, 1080, 1920)],
    ),
];

fn zones(desk: Desk) -> Vec<Rect> {
    desk.iter().map(|&(x, y, w, h)| Rect { x, y, w, h }).collect()
}

/// Whether `d` is a long move of homing, which `merge` in `wayland` never folds.
fn long(d: &(f64, f64)) -> bool {
    d.0.abs().max(d.1.abs()) >= HOME
}

/// The corners and the middle of `z`.
fn starts(z: &Rect) -> [(f64, f64); 5] {
    let (l, t) = (f64::from(z.x), f64::from(z.y));
    let (r, b) = ((z.right() - 1) as f64, (z.bottom() - 1) as f64);
    [
        (l, t),
        (r, t),
        (l, b),
        (r, b),
        (((l + r) / 2.0).floor(), ((t + b) / 2.0).floor()),
    ]
}

/// Mutter's `meta_seat_impl_filter_relative_motion` (with one `scale` on every monitor) and
/// `constrain_to_viewports`: a move that ends on no monitor is clamped to the one it started on.
fn mutter(zones: &[Rect], scale: f64, p: (f64, f64), d: (f64, f64)) -> (f64, f64) {
    let to = (p.0 + d.0 * scale, p.1 + d.1 * scale);
    if zones.iter().any(|z| contains(z, to)) {
        return to;
    }
    zones.iter().find(|z| contains(z, p)).map_or(to, |z| clamp(z, to))
}

/// KWin's `PointerInputRedirection::updatePosition` and `applyEdgeBarrier`, with its default settings.
#[derive(Default)]
struct Kwin {
    /// `m_movementInEdgeBarrier`.
    held: (f64, f64),
    /// `m_lastEdgeBarrierType`, as whether it was the corner one.
    corner: bool,
}

impl Kwin {
    fn moved(&mut self, zones: &[Rect], p: (f64, f64), d: (f64, f64)) -> (f64, f64) {
        // `Workspace::outputAt`.
        let at = |p| {
            zones
                .iter()
                .min_by(|a, b| distance(p, clamp(a, p)).total_cmp(&distance(p, clamp(b, p))))
        };
        let to = (p.0 + d.0, p.1 + d.1);
        let (last, next) = (at(p).unwrap(), at(to).unwrap());
        let to = clamp(next, to);
        let mut new = to;
        if contains(next, p) {
            self.held = (0.0, 0.0);
        } else {
            new = clamp(last, to);
            let corner = [f64::from(last.x), last.right() as f64].into_iter().any(|x| {
                [f64::from(last.y), last.bottom() as f64]
                    .into_iter()
                    .any(|y| (new.0 - x).abs() + (new.1 - y).abs() <= 15.0)
            });
            if corner != self.corner {
                self.held = (0.0, 0.0);
            }
            self.corner = corner;
            let width = if corner { 2000.0 } else { 100.0 };
            self.held = (self.held.0 + to.0 - new.0, self.held.1 + to.1 - new.1);
            let len = self.held.0.hypot(self.held.1);
            if len > width {
                let part = 1.0 - width / len;
                new = (new.0 + self.held.0 * part, new.1 + self.held.1 * part);
                self.held = (0.0, 0.0);
            }
        }
        // `screenContainsPos`: a step into a gap is not made at all.
        if zones.iter().any(|z| contains(z, new)) { new } else { p }
    }
}

#[test]
fn homing_ends_in_its_corner_from_any_monitor_of_any_desk() {
    for (name, desk) in DESKS {
        let zones = zones(desk);
        // Every set of guarded edges, so every corner of the box that has a monitor.
        for guarded in (0..16).map(|n| std::array::from_fn(|i| n >> i & 1 == 1)) {
            let mut pointer = Pointer::default();
            pointer.set_desk(&zones, Some(guarded));
            let home = pointer.home;
            let homing = moves(&mut pointer, home.0, home.1);
            // A guarded first pixel adds one last move, away from it.
            let homing = &homing[..=homing.iter().rposition(long).unwrap()];
            for start in zones.iter().flat_map(starts) {
                for scale in [1.0, 2.0, 4.0] {
                    let end = homing.iter().fold(start, |p, d| mutter(&zones, scale, p, *d));
                    assert_eq!(end, home, "GNOME, {name}, scale {scale}, from {start:?}");
                }
                let mut kwin = Kwin::default();
                let end = homing.iter().fold(start, |p, d| kwin.moved(&zones, p, *d));
                assert_eq!(end, home, "KDE, {name}, from {start:?}");
            }
        }
    }
}

#[test]
fn homing_gets_stuck_on_gnome_behind_a_short_monitor_between_two_taller_ones() {
    let zones = zones(&[(0, 0, 1920, 1440), (1920, 400, 1280, 720), (3200, 200, 1920, 1080)]);
    let mut pointer = Pointer::default();
    pointer.set_desk(&zones, None);
    let home = pointer.home;
    let homing = moves(&mut pointer, home.0, home.1);
    let end = |start| homing.iter().fold(start, |p, d| mutter(&zones, 1.0, p, *d));
    assert_eq!(home, (0.0, 1439.0));
    assert_eq!(end((3300.0, 600.0)), home, "beside the short one");
    assert_eq!(end((3300.0, 250.0)), (3200.0, 1279.0), "the documented limit");
}

#[test]
fn the_move_after_homing_ends_where_it_should_on_every_monitor() {
    for (name, desk) in DESKS {
        let zones = zones(desk);
        for (start, to) in zones
            .iter()
            .flat_map(|a| zones.iter().map(|b| (starts(a)[4], starts(b)[4])))
        {
            let mut pointer = Pointer::default();
            pointer.set_desk(&zones, None);
            let all = moves(&mut pointer, to.0, to.1);
            let end = all.iter().fold(start, |p, d| mutter(&zones, 1.0, p, *d));
            assert_eq!(end, to, "GNOME, {name}, from {start:?}");
        }
    }
}

#[test]
fn every_short_step_of_homing_stands_between_two_long_ones_and_all_of_it_fits_in_the_queue() {
    for (n, calls) in [(1, 2), (2, 38), (3, 56), (40, 182)] {
        let row: Vec<Rect> = (0..n).map(|i| Rect { x: i * 1920, ..Z }).collect();
        let mut pointer = Pointer::default();
        pointer.set_desk(&row, None);
        let all = moves(&mut pointer, 5.0, 6.0);
        assert!(all_fit(all.len(), QUEUE), "{n} monitors");
        let homing = &all[..all.len() - 1];
        assert_eq!(homing.len(), calls);
        assert!(long(&homing[0]) && long(&homing[homing.len() - 1]));
        assert!(
            homing.windows(2).all(|w| w.iter().any(long)),
            "two short steps would fold"
        );
    }
}

#[test]
fn homing_keeps_away_from_guarded_edges_when_it_can() {
    // Guarded edges: left, right, top, bottom.
    let home = |edges| home_corner(&[Z], Some(edges));
    assert_eq!(home([false; 4]), (1919.0, 1079.0), "far from GNOME's hot corner");
    assert_eq!(home([false, true, false, false]), (0.0, 1079.0));
    assert_eq!(home([true, false, false, true]), (1919.0, 0.0));
    assert_eq!(home([false, true, false, true]), (0.0, 0.0));
    assert_eq!(
        home([true, true, false, true]),
        (1919.0, 0.0),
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
    assert_eq!(home_corner(&l, Some([true, false, false, false])), (0.0, 1079.0));
}

#[test]
fn injected_moves_stay_off_a_guarded_left_or_top_edge() {
    let mut p = Pointer::default();
    p.set_desk(&[Z], Some([true, false, false, true]));
    assert_eq!(
        moves(&mut p, 0.0, 40.0),
        vec![(HOME, 0.0), (0.0, -HOME), (-1918.0, 40.0)]
    );
    assert_eq!(p.get(), Some((1.0, 40.0)));
    assert!(moves(&mut p, 0.0, 40.0).is_empty(), "already as far as it goes");
    assert_eq!(moves(&mut p, 1919.0, 0.0), vec![(1918.0, -40.0)], "the top is free");
    p.set_desk(&[Z], Some([false, false, true, false]));
    assert_eq!(moves(&mut p, 0.0, 0.0), vec![(-1919.0, 1.0)], "now the left is");
    p.set_desk(&[Z], None);
    assert_eq!(moves(&mut p, 0.0, 0.0), vec![(0.0, -1.0)], "no session, no barrier");
    // Also on an edge inside the box, and only along the barrier. The box does not start at 0, 0.
    let away = NOTCH.map(|z| Rect { x: z.x - 1440, ..z });
    p.set_desk(&away, Some([true, false, true, false]));
    for (to, at) in [
        ((1440.0, 100.0), (1441.0, 100.0)),
        ((1440.0, 539.0), (1441.0, 539.0)),
        ((1440.0, 540.0), (1440.0, 540.0)),
        ((700.0, 540.0), (700.0, 541.0)),
        ((1440.0, 0.0), (1441.0, 1.0)),
    ] {
        moves(&mut p, to.0, to.1);
        assert_eq!(p.get(), Some(at));
    }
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
    assert_eq!(
        moves(&mut p, 100.0, 50.0),
        vec![(-HOME, 0.0), (0.0, -HOME), (100.0, 50.0)]
    );
    assert_eq!(moves(&mut p, 90.0, 60.0), vec![(-10.0, 10.0)]);
    assert!(moves(&mut p, 90.0, 60.0).is_empty());
    let mut known = Pointer::default();
    known.set((10.0, 10.0));
    assert_eq!(moves(&mut known, 15.0, 10.0), vec![(5.0, 0.0)]);
    assert_eq!(known.get(), Some((15.0, 10.0)));
    known.forget();
    assert_eq!(
        moves(&mut known, 15.0, 10.0),
        vec![(-HOME, 0.0), (0.0, -HOME), (15.0, 10.0)]
    );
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
    assert!(all_fit(2 * piece, QUEUE), "an empty queue takes a full piece");
    assert!(all_fit(2 * piece, RESERVE + 2 * piece));
    assert!(
        !all_fit(2 * piece, RESERVE + 2 * piece - 1),
        "it would eat into the reserve"
    );
    assert!(!all_fit(2, RESERVE));
    assert!(all_fit(0, 0), "nothing to type always fits");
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

#[test]
fn new_zones_during_a_capture_keep_it_running() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    assert!(m.step(1, Input::Armed(vec![Z])).is_empty());
    assert!(m.is_active(), "re-arming must not drop the activation unreleased");
}

#[test]
fn a_compositor_end_before_the_claim_says_nothing_to_the_engine() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    assert!(
        m.step(1, Input::Deactivated(None)).is_empty(),
        "the engine never left local"
    );
    assert!(!m.is_active());
}

#[test]
fn an_activation_without_zones_is_ignored() {
    let mut m = armed(&[]);
    assert!(cross(&mut m, 0, Edge::Left, (0.0, 0.0)).is_empty());
    assert!(!m.is_active());
}

#[test]
fn unknown_buttons_and_keys_and_unclaimed_scrolls_are_dropped() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    assert!(m.step(1, Input::ScrollSmooth(0.0, 9.0)).is_empty(), "not claimed yet");
    assert!(m.step(1, Input::ScrollDiscrete(0, 120)).is_empty(), "not claimed yet");
    m.step(2, Input::Swallow(true));
    assert!(m.step(3, Input::Button(0xffff, true)).is_empty());
    assert!(m.step(3, Input::Key(u32::MAX, true)).is_empty(), "no overflow, no key");
    assert!(m.step(3, Input::ScrollSmooth(0.0, 0.0)).is_empty(), "nothing whole yet");
    assert!(m.is_active());
}

#[test]
fn a_timed_out_capture_without_a_desk_box_stays_put() {
    let mut m = armed(&[Z]);
    cross(&mut m, 0, Edge::Right, (1920.0, 5.0));
    m.step(1, Input::Armed(Vec::new()));
    assert!(
        m.step(ARBITRATION_MS + 1, Input::Tick).is_empty(),
        "no landing, no release"
    );
    assert!(m.is_active());
}
