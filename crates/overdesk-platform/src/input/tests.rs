use super::*;

use Desktop::{Other, Windows};

#[test]
fn a_peers_scroll_delta_is_limited_to_64_notches() {
    assert_eq!(cap_scroll(i32::MAX, i32::MIN, ScrollUnit::Notch120), (7680, -7680));
    assert_eq!(cap_scroll(i32::MAX, i32::MIN, ScrollUnit::Pixel), (3840, -3840));
    assert_eq!(cap_scroll(-120, 17, ScrollUnit::Notch120), (-120, 17));
    assert_eq!(cap_scroll(-3, 3840, ScrollUnit::Pixel), (-3, 3840));
    assert_eq!(pinch_wheel(Gesture::Magnify { milli: i32::MAX }), Some(7680));
}

#[test]
fn the_chords_escape_never_reaches_local_apps_but_the_next_one_does() {
    let mut local = LocalDowns::default();
    let esc = Held::Key(0x29);
    local.swallow_until_release(esc);
    assert!(!local.deliver_locally(esc, true, false), "repeat");
    assert!(!local.deliver_locally(esc, false, false), "release");
    assert!(local.deliver_locally(esc, true, false), "a later press is ordinary");
    assert!(local.deliver_locally(esc, false, false));
    // Capture was off when the key was let go.
    local.deliver_locally(Held::Key(4), true, false);
    local.swallow_until_release(esc);
    local.forget_swallowed();
    assert!(
        local.deliver_locally(esc, true, false),
        "its release was missed, so this press is ordinary"
    );
    assert!(
        local.deliver_locally(Held::Key(4), false, true),
        "what is down locally is kept"
    );
}

#[test]
fn a_seeded_key_releases_locally_while_swallowing_but_an_unseen_one_stays_hidden() {
    let mut local = LocalDowns::default();
    local.seed(Held::Key(0xE0));
    assert!(
        local.deliver_locally(Held::Key(0xE0), false, true),
        "held before the hook"
    );
    assert!(!local.deliver_locally(Held::Key(0xE0), false, true), "recorded once");
    assert!(
        !local.deliver_locally(Held::Key(4), false, true),
        "the peer's key stays hidden"
    );
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn a_capture_lost_tells_the_engine_even_when_not_swallowing() {
    let (sink, rx) = Sink::channel();
    let swallow = AtomicBool::new(false);
    sink.capture_lost(&swallow);
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
    swallow.store(true, Ordering::Relaxed);
    sink.capture_lost(&swallow);
    assert!(!swallow.load(Ordering::Relaxed));
    assert_eq!(rx.try_recv(), Ok(Captured::Escape));
}

#[test]
fn absolute_reports_scale_to_the_screen_and_only_differences_move() {
    assert_eq!(scale_abs(0, 0, 1920), 0);
    assert_eq!(scale_abs(65535, 0, 1920), 1920);
    assert_eq!(scale_abs(32768, -1000, 2000), 0);
    assert_eq!(scale_abs(-5, 10, 100), 10, "out of range is clamped");
    assert_eq!(scale_abs(70000, 0, 100), 100);
    let mut last = None;
    assert_eq!(
        abs_delta(&mut last, (100, 50)),
        (0, 0),
        "the first report only says where"
    );
    assert_eq!(abs_delta(&mut last, (130, 40)), (30, -10));
    assert_eq!(abs_delta(&mut last, (130, 40)), (0, 0));
    assert_eq!(
        abs_delta_unless_own(&mut last, (500, 400), true),
        (0, 0),
        "the app's own warp"
    );
    assert_eq!(
        abs_delta_unless_own(&mut last, (510, 400), false),
        (10, 0),
        "re-based on it"
    );
}

#[test]
fn a_chord_presses_in_order_and_releases_in_reverse() {
    let chord = |a: GestureAction, r| a.chord(r).unwrap();
    let ev = chord_events(chord(GestureAction::PreviousDesktop, Windows), |_| false);
    assert_eq!(
        ev,
        [
            (0xE0, true),
            (0xE3, true),
            (0x50, true),
            (0x50, false),
            (0xE3, false),
            (0xE0, false)
        ]
    );
    assert_eq!(
        chord_events(chord(GestureAction::Overview, Windows), |_| false).len(),
        4
    );
    // A modifier the remote user already holds is neither pressed nor released.
    let ev = chord_events(chord(GestureAction::PreviousDesktop, Windows), |c| c == 0xE0);
    assert_eq!(ev, [(0xE3, true), (0x50, true), (0x50, false), (0xE3, false)]);
    assert!(chord_events(chord(GestureAction::Nothing, Other), |_| false).is_empty());
}

/// A stand-in injector that logs every key and button edge.
#[derive(Default)]
struct Fake {
    keys: Pressed<u32>,
    buttons: Pressed<Button>,
    log: Vec<String>,
}

impl Fake {
    fn key(&mut self, code: u32, down: bool) -> bool {
        self.keys.set(code, down);
        self.log.push(format!("k{code}{}", if down { "+" } else { "-" }));
        true
    }
    fn button(&mut self, b: Button, down: bool) {
        self.buttons.set(b, down);
        self.log.push(format!("{b:?}{}", if down { "+" } else { "-" }));
    }
    fn before(&mut self) {
        self.log.push("pre".into());
    }
    fn after(&mut self) {
        self.log.push("post".into());
    }
}

tracked_injector!(Fake, pre = before, post = after);

#[test]
fn release_all_frees_keys_newest_first_then_buttons_between_its_hooks() {
    let mut f = Fake::default();
    f.key(1, true);
    f.key(2, true);
    f.button(Button::Left, true);
    f.log.clear();
    f.release_all();
    assert_eq!(f.log, ["pre", "k2-", "k1-", "Left-", "post"]);
    assert!(f.keys.as_slice().is_empty() && f.buttons.as_slice().is_empty());
}

#[test]
fn with_ctrl_leaves_a_held_ctrl_alone() {
    let mut f = Fake::default();
    with_ctrl(&mut f, false, Fake::key, |s| s.log.push("body".into()));
    assert_eq!(f.log, [format!("k{CTRL_KEY}+"), "body".into(), format!("k{CTRL_KEY}-")]);
    f.log.clear();
    with_ctrl(&mut f, true, Fake::key, |s| s.log.push("body".into()));
    assert_eq!(f.log, ["body"]);
}

#[test]
fn type_chord_skips_keys_already_held() {
    let mut f = Fake::default();
    f.key(7, true);
    f.log.clear();
    f.chord(&[7, 8]);
    assert_eq!(f.log, ["k8+", "k8-"]);
}

const L_CTRL: u32 = 0xE0;
const L_ALT: u32 = 0xE2;
const L_GUI: u32 = 0xE3;
const R_GUI: u32 = 0xE7;
const ESC: u32 = 0x29;

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// Whether a plain local move ending at `(x, y)` can matter to the engine: false only when the
/// point is at least `margin` pixels inside some monitor on every side (no monitors: it matters).
fn move_matters(monitors: &[Rect], margin: i32, x: i32, y: i32) -> bool {
    edge_slack(monitors, margin, x, y) < 0
}

#[test]
fn a_move_deep_inside_a_monitor_does_not_matter_but_edges_and_beyond_do() {
    let one = [rect(0, 0, 1000, 800)];
    assert!(!move_matters(&one, 8, 500, 400));
    assert!(!move_matters(&one, 8, 8, 8), "exactly the margin in is still inside");
    assert!(!move_matters(&one, 8, 991, 791));
    assert!(move_matters(&one, 8, 7, 400), "within the margin of the left edge");
    assert!(move_matters(&one, 8, 500, 792), "within the margin of the bottom edge");
    assert!(move_matters(&one, 8, 999, 400), "on the right edge");
    // A flick from the middle across the edge in one event ends at or past it.
    assert!(move_matters(&one, 8, 1200, 400));
    assert!(move_matters(&one, 8, -300, 400));
    assert!(move_matters(&[], 8, 500, 400), "no monitors: everything matters");
}

#[test]
fn a_seam_between_monitors_and_a_hole_edge_count_as_edges() {
    // Two side by side, and a third lower down that leaves a hole under the first.
    let m = [
        rect(0, 0, 1000, 800),
        rect(1000, 0, 1000, 800),
        rect(1000, 800, 1000, 400),
    ];
    assert!(move_matters(&m, 8, 997, 400), "the seam, left side");
    assert!(move_matters(&m, 8, 1003, 400), "the seam, right side");
    assert!(move_matters(&m, 8, 500, 795), "above the hole");
    assert!(!move_matters(&m, 8, 1500, 1000), "inside the third");
    assert!(move_matters(&m, 8, 500, 1000), "inside the hole itself");
}

/// A filter's `wants_at` at time 1 (the first mid-screen move of a test is due).
fn at(f: &MoveFilter, dx: i32, x: i32, y: i32, swallowing: bool, t: u64) -> bool {
    f.wants_at(dx, 0, x, y, swallowing, t)
}

#[test]
fn the_filter_forwards_everything_until_a_set_is_published_and_while_swallowing() {
    let f = MoveFilter::default();
    assert!(at(&f, 1, 500, 400, false, 1), "nothing published");
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(at(&f, 1, 500, 400, false, 1), "the first mid-screen move is due");
    assert!(!at(&f, 1, 500, 400, false, 2));
    assert!(at(&f, 1, 500, 400, true, 2), "swallowing forwards all");
    assert!(at(&f, 1, 3, 400, false, 2));
    f.set(None);
    assert!(at(&f, 1, 500, 400, false, 2), "withdrawn");
    f.set(Some(&[]));
    assert!(at(&f, 1, 500, 400, false, 2), "an empty set is no set");
}

#[test]
fn one_mid_screen_move_per_interval_is_let_through() {
    let f = MoveFilter::default();
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(at(&f, 1, 500, 400, false, 10));
    assert!(!at(&f, 1, 500, 400, false, 10 + MID_SCREEN_EVERY_MS - 1));
    assert!(at(&f, 1, 500, 400, false, 10 + MID_SCREEN_EVERY_MS));
}

#[test]
fn a_mouse_that_reports_one_unit_at_a_time_is_seen_three_times_in_half_a_second() {
    let f = MoveFilter::default();
    f.set(Some(&[rect(0, 0, 10_000, 800)]));
    let passed = (1..500)
        .filter(|&t| !f.skips_at(1, 0, false, t) && at(&f, 1, 4000 + t as i32, 400, false, t))
        .count();
    assert!(passed >= 3, "the engine needs three units in 500 ms, got {passed}");
}

#[test]
fn the_cursor_is_where_it_was_just_put_and_soon_after_where_the_system_says() {
    let t = Instant::now();
    assert_eq!(cursor_after(None, t, || 2), 2);
    assert_eq!(cursor_after(Some((1, t)), t + POSTED_FOR / 2, || 2), 1);
    assert_eq!(cursor_after(Some((1, t)), t + POSTED_FOR, || 2), 2);
}

#[test]
fn an_idle_filter_drops_plain_moves_but_never_swallowed_ones() {
    let f = MoveFilter::default();
    f.set_idle(true);
    assert!(f.skips_at(1, 0, false, 5));
    assert!(!f.wants_at(1, 0, 500, 400, false, 5));
    assert!(!f.skips_at(1, 0, true, 5) && f.wants_at(1, 0, 500, 400, true, 5));
    f.set_idle(false);
    assert!(f.wants_at(1, 0, 500, 400, false, 5), "no set: forward everything");
}

#[test]
fn the_idle_watch_runs_once_per_change_and_can_be_cleared() {
    let f = Arc::new(MoveFilter::default());
    let n = Arc::new(AtomicI32::new(0));
    let n2 = n.clone();
    let guard = f.watch_idle(Box::new(move || {
        n2.fetch_add(1, Ordering::Relaxed);
    }));
    f.set_idle(true);
    f.set_idle(true);
    assert!(f.is_idle() && n.load(Ordering::Relaxed) == 1, "a repeat is no change");
    f.set_idle(false);
    assert!(!f.is_idle() && n.load(Ordering::Relaxed) == 2);
    drop(guard);
    f.set_idle(true);
    assert_eq!(n.load(Ordering::Relaxed), 2);
}

#[test]
fn a_dropped_idle_guard_leaves_a_newer_watch_alone() {
    let f = Arc::new(MoveFilter::default());
    let (old, new) = (Arc::new(AtomicI32::new(0)), Arc::new(AtomicI32::new(0)));
    let (o, n) = (old.clone(), new.clone());
    let first = f.watch_idle(Box::new(move || {
        o.fetch_add(1, Ordering::Relaxed);
    }));
    let _second = f.watch_idle(Box::new(move || {
        n.fetch_add(1, Ordering::Relaxed);
    }));
    drop(first);
    f.set_idle(true);
    assert_eq!((old.load(Ordering::Relaxed), new.load(Ordering::Relaxed)), (0, 1));
}

#[test]
fn short_moves_are_skipped_without_a_cursor_query_only_while_safe() {
    let f = MoveFilter::default();
    assert!(!f.skips_at(1, 0, false, 5), "no set: query");
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(!f.skips_at(1, 0, false, 5), "nothing known yet: query");
    assert!(at(&f, 1, 500, 400, false, 5), "known mid-screen, forwarded once");
    assert!(
        f.skips_at(1, 0, false, 6),
        "deep inside and a mid-screen move was lately"
    );
    assert!(!f.skips_at(1, 0, true, 6), "swallowing: query");
    assert!(
        !f.skips_at(1, 0, false, 5 + MID_SCREEN_EVERY_MS),
        "another is due: query"
    );
    // Walk toward the left edge with 1 px steps: it must ask again before the margin.
    let f = MoveFilter::default();
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(at(&f, 1, 30, 400, false, 5));
    let skipped = (0..40).take_while(|_| f.skips_at(1, 0, false, 6)).count();
    assert!(
        skipped < 22,
        "30 px in, margin 8: at most 22 px of travel unseen, got {skipped}"
    );
    assert!(skipped > 0);
}

#[test]
fn a_jump_longer_than_the_margin_cap_uses_up_its_whole_distance() {
    let f = MoveFilter::default();
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(at(&f, 1, 500, 400, false, 5), "mid-screen: about 490 px of room");
    assert!(
        !f.skips_at(600, 0, false, 6),
        "600 px may reach the edge: ask where the cursor is"
    );
}

#[test]
fn the_margin_grows_with_the_largest_step_seen_and_is_capped() {
    let f = MoveFilter::default();
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(at(&f, 1, 20, 400, false, 1), "the first mid-screen move is due");
    assert!(!at(&f, 1, 20, 400, false, 2), "20 px in, margin 8");
    assert!(!at(&f, 30, 500, 400, false, 3));
    assert!(at(&f, 1, 20, 400, false, 3), "a 30 px step was seen: margin 30");
    at(&f, 100_000, 500, 400, false, 3);
    assert!(at(&f, 1, 127, 400, false, 3), "capped at 128, not 100000");
    assert!(!at(&f, 1, 129, 400, false, 4));
    f.set(Some(&[rect(0, 0, 1000, 800)]));
    assert!(!at(&f, 1, 20, 400, false, 5), "republishing forgets the steps");
}

#[test]
fn a_pinch_is_due_as_whole_notches_only() {
    let mut pinch = Notches::default();
    assert_eq!(
        pinch_notches(&mut pinch, Gesture::Magnify { milli: 50 }),
        None,
        "half a notch waits"
    );
    assert_eq!(pinch_notches(&mut pinch, Gesture::Magnify { milli: 50 }), Some(1));
    assert_eq!(pinch_notches(&mut pinch, Gesture::Rotate { millideg: 9 }), None);
    assert_eq!(
        pinch_notches(&mut pinch, Gesture::Magnify { milli: i32::MAX }),
        Some(64)
    );
}

#[test]
fn mac_media_keys_have_a_consumer_twin() {
    assert_eq!(consumer_twin(0x80), Some(overdesk_proto::PAGE_CONSUMER | 0xE9));
    assert_eq!(consumer_twin(0x04), None);
}

#[test]
fn unforwarded_releases_always_pass() {
    assert!(passes_unforwarded(true, true));
    assert!(passes_unforwarded(false, false));
    assert!(!passes_unforwarded(false, true));
}

#[test]
fn a_stamped_value_expires() {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let ttl = Duration::from_secs(1);
    let mut s = Stamped::new();
    assert_eq!(s.get(t0, ttl), None);
    s.set(5, t0);
    assert_eq!(s.get(t0 + ttl / 2, ttl), Some(5));
    assert_eq!(s.get(t0 + ttl, ttl), None);
}

#[test]
fn mac_pixels_become_smooth_wheel_units() {
    assert_eq!(to_units(-30, ScrollUnit::Pixel), -60, "half a notch down");
    assert_eq!(to_units(PX_PER_NOTCH, ScrollUnit::Pixel), 120, "one notch");
    assert_eq!(to_units(-120, ScrollUnit::Notch120), -120, "notches pass through");
}

#[test]
fn notches_collect_and_a_direction_change_drops_the_rest() {
    let mut n = Notches::default();
    let px = ScrollUnit::Pixel;
    assert_eq!(n.feed(0, -20, px), (0, 0));
    assert_eq!(n.feed(0, -20, px), (0, 0));
    assert_eq!(n.feed(0, -20, px), (0, -1), "60 px is one notch down");
    assert_eq!(n.feed(90, 0, px), (1, 0));
    assert_eq!(n.feed(30, 0, px), (1, 0), "the half notch carried over");
    let mut n = Notches::default();
    let w = ScrollUnit::Notch120;
    assert_eq!(n.feed(0, 150, w), (0, 1)); // 30 left
    assert_eq!(n.feed(0, -40, w), (0, 0)); // direction change drops the 30
    assert_eq!(n.feed(0, -80, w), (0, -1));
    assert_eq!(n.feed(240, 0, w), (2, 0));
}

#[test]
fn subpixel_accumulates_fractions_and_passes_whole_deltas() {
    let mut s = Subpixel::default();
    // Exactly representable fractions, so the expectation is exact.
    assert_eq!(s.feed(0.375, 0.0), (0, 0));
    assert_eq!(s.feed(0.375, 0.0), (0, 0));
    assert_eq!(s.feed(0.375, 0.0), (1, 0));
    assert_eq!(s.feed(-0.625, -0.625), (0, 0));
    assert_eq!(s.feed(-0.625, -0.625), (-1, -1));
    assert_eq!(Subpixel::default().feed(-42.0, 9.0), (-42, 9));
}

#[test]
fn a_channel_sink_delivers_in_order_and_reports_a_gone_consumer() {
    let (sink, rx) = Sink::channel();
    assert!(sink.send(Captured::Escape).is_ok());
    assert!(sink.send(Captured::Key { code: 4, pressed: true }).is_ok());
    assert_eq!(rx.recv().unwrap(), Captured::Escape);
    assert_eq!(rx.recv().unwrap(), Captured::Key { code: 4, pressed: true });
    drop(rx);
    assert_eq!(sink.send(Captured::Escape), Err(Captured::Escape));
}

#[test]
fn chord_fires_once_on_escape_with_all_three_modifiers() {
    let mut c = EscapeChord::default();
    assert!(!c.key(L_CTRL, true));
    assert!(!c.key(L_ALT, true));
    assert!(!c.key(R_GUI, true));
    assert!(c.key(ESC, true));
    assert!(!c.key(ESC, true), "key repeat must not re-fire");
    assert!(!c.key(ESC, false));
    assert!(c.key(ESC, true), "a fresh press fires again");
}

#[test]
fn keys_held_across_a_long_silence_are_forgotten() {
    let (mut c, t0) = (EscapeChord::default(), Instant::now());
    for k in [L_CTRL, L_ALT, R_GUI] {
        c.key_at(k, true, t0);
    }
    let later = t0 + CHORD_STALE_AFTER + Duration::from_secs(1);
    assert!(
        !c.key_at(ESC, true, later),
        "the releases may have been missed in sleep"
    );
    c.key_at(ESC, false, later);
    for k in [L_CTRL, L_ALT, R_GUI] {
        c.key_at(k, true, later);
    }
    assert!(c.key_at(ESC, true, later));
}

#[test]
fn partial_chords_do_nothing() {
    let mut c = EscapeChord::default();
    c.key(L_ALT, true);
    c.key(L_GUI, true);
    assert!(!c.key(ESC, true), "Cmd+Opt+Esc is Force Quit, not ours");
    c.key(L_CTRL, true);
    c.key(L_GUI, false);
    c.key(ESC, false);
    assert!(!c.key(ESC, true), "Command was released");
}

#[test]
fn box_relative_moves_the_origin_to_the_box_corner() {
    assert_eq!(box_relative(&[]), vec![]);
    let two = [rect(-1280, -200, 1280, 1024), rect(0, 0, 1920, 1080)];
    assert_eq!(
        box_relative(&two),
        vec![rect(0, 0, 1280, 1024), rect(1280, 200, 1920, 1080)]
    );
}

#[test]
fn to_local_measures_from_a_negative_origin() {
    assert_eq!(to_local(-1280, -1280), 0);
}

#[test]
fn pinch_maps_to_wheel_and_other_gestures_do_not() {
    assert_eq!(pinch_wheel(Gesture::Magnify { milli: 100 }), Some(120));
    assert_eq!(pinch_wheel(Gesture::Magnify { milli: -50 }), Some(-60));
    assert_eq!(pinch_wheel(Gesture::Rotate { millideg: 5000 }), None);
    assert_eq!(pinch_wheel(Gesture::SmartZoom), None);
}

#[test]
fn every_warning_says_what_happened() {
    let all = [
        (Warning::DpiAwarenessRefused, "DPI awareness"),
        (Warning::GrabRefused, "grab"),
        (
            Warning::PortalEnded {
                what: "capture",
                error: "gone".into(),
            },
            "Wayland capture ended: gone",
        ),
        (
            Warning::RestoreTokenNotSaved("disk full".into()),
            "restore token: disk full",
        ),
        (Warning::SecureInputActive, "Secure Event Input"),
    ];
    for (warning, words) in all {
        assert!(warning.to_string().contains(words), "{warning:?}");
    }
}

#[test]
fn a_sink_carries_its_move_filter_and_warnings() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let filter = Arc::new(MoveFilter::default());
    let (sink, _rx) = Sink::channel();
    let sink = sink
        .with_move_filter(filter.clone())
        .with_warnings(Warnings::new(move |w| log.lock().unwrap().push(w)));
    assert!(
        !sink.skips_move(1, 1, false) && sink.wants_move(1, 1, 5, 5, false),
        "no filter set: all moves"
    );
    #[cfg(any(windows, free_unix, target_os = "macos"))]
    assert!(
        Arc::ptr_eq(sink.filter(), &filter),
        "the backend follows the same filter"
    );
    filter.set_idle(true);
    assert!(
        sink.skips_move(1, 1, false) && !sink.wants_move(1, 1, 5, 5, false),
        "nobody listens: none"
    );
    assert!(
        !sink.skips_move(1, 1, true) && sink.wants_move(1, 1, 5, 5, true),
        "swallowing: all"
    );
    sink.warnings().raise(Warning::GrabRefused);
    Warnings::default().raise(Warning::GrabRefused); // dropped, not a panic
    assert_eq!(*seen.lock().unwrap(), [Warning::GrabRefused]);
}

#[test]
fn the_idle_watch_prints_without_its_callback() {
    assert_eq!(format!("{:?}", IdleWatch::default()), "IdleWatch");
}

#[test]
fn only_the_mute_and_volume_keys_have_a_consumer_twin() {
    let page = overdesk_proto::PAGE_CONSUMER;
    assert_eq!(
        [0x7F, 0x80, 0x81, 0x04].map(consumer_twin),
        [Some(page | 0xE2), Some(page | 0xE9), Some(page | 0xEA), None]
    );
}

#[test]
fn an_empty_cache_is_the_default_and_reads_fresh() {
    let cache: Mutex<Stamped<u8>> = Mutex::new(Stamped::default());
    assert_eq!(Stamped::cached(&cache, std::time::Duration::from_secs(60), || 7), 7);
    assert_eq!(
        Stamped::cached(&cache, std::time::Duration::from_secs(60), || 8),
        7,
        "still fresh"
    );
    assert_eq!(Stamped::cached(&cache, std::time::Duration::ZERO, || 9), 9, "expired");
}

#[test]
fn an_endless_ttl_keeps_a_stale_reading_without_reading() {
    // The X11 input path reads the desktop this way, so it never waits on the X server.
    let now = std::time::Instant::now();
    let cache = Mutex::new(Stamped::new());
    cache.lock().unwrap().set(
        7u8,
        now.checked_sub(std::time::Duration::from_secs(3600)).unwrap_or(now),
    );
    let read = || -> u8 { panic!("a stale reading was read again") };
    assert_eq!(Stamped::cached(&cache, std::time::Duration::MAX, read), 7);
}

#[test]
fn a_huge_or_infinite_delta_cannot_overflow_the_remainder() {
    let mut sub = Subpixel::default();
    for d in [f64::INFINITY, f64::NEG_INFINITY, f64::MAX, f64::MIN, f64::NAN] {
        // Twice, so a remainder left by the first is added to by the second.
        for _ in 0..2 {
            let (x, y) = sub.feed(d, -d);
            assert!(x.unsigned_abs() <= i32::MAX as u32 && y.unsigned_abs() <= i32::MAX as u32);
        }
    }
    assert_eq!(
        Subpixel::default().feed(f64::INFINITY, f64::NEG_INFINITY),
        (i32::MAX, i32::MIN + 1)
    );
    assert_eq!(Subpixel::default().feed(f64::NAN, 0.0), (0, 0));
}

#[test]
fn a_poisoned_cache_still_reads_but_remembers_nothing() {
    let cache = Arc::new(Mutex::new(Stamped::<u8>::new()));
    let held = cache.clone();
    let _ = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        panic!("poison the cache");
    })
    .join();
    assert!(cache.is_poisoned());
    let ttl = std::time::Duration::MAX;
    assert_eq!(Stamped::cached(&cache, ttl, || 1), 1);
    assert_eq!(Stamped::cached(&cache, ttl, || 2), 2, "nothing was cached");
}
