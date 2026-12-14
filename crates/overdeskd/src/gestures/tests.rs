use super::*;

#[test]
fn settings_round_trip_and_unknown_lines_keep_their_defaults() {
    let mut s = Settings::default();
    s.map.set(Trigger::DoubleTap, GestureAction::ShowDesktop);
    s.map.set(Trigger::SmartZoom, GestureAction::Back);
    s.seen = Some("MacBook".into());
    s.zoom = 2;
    assert_eq!(Settings::parse(&s.render()), s);
    assert_eq!(s.scale(), 1.5);
    assert_eq!(
        Settings::parse("zoom=200\n").zoom,
        ZOOM_MAX,
        "never past twice the size"
    );
    assert_eq!(Settings::parse("zoom=-1\n"), Settings::default());
    let odd = Settings::parse("double-tap=launch-missiles\nswipe-left=back\nnonsense\nfuture=1\nseen=\n=x\n");
    assert_eq!(
        odd.map.get(Trigger::DoubleTap, Desktop::Windows),
        GestureAction::Overview
    );
    assert_eq!(odd.map.get(Trigger::SwipeLeft, Desktop::Windows), GestureAction::Back);
    assert_eq!(odd.seen, None);
    assert_eq!(Settings::parse(""), Settings::default());
}

#[test]
fn settings_save_to_the_store() {
    // The live choices start as the defaults, and a trigger's number is its slot.
    assert!(Trigger::ALL.into_iter().enumerate().all(|(i, t)| t as usize == i));
    let dir = crate::testing::scratch("gestures");
    let mut s = Settings::default();
    s.map.set(Trigger::SwipeRight, GestureAction::Forward);
    s.save(&dir).unwrap();
    assert_eq!(Settings::load(&dir).unwrap(), s);
    set_live(s.map);
    // The chord follows the live choice on whatever desktop runs the test.
    let want = s.map.get(Trigger::SwipeRight, desktop()).chord(desktop());
    assert_eq!(chord_for(Gesture::TwoFingerSwipe { right: true }), want);
    assert_eq!(Settings::load(&dir.join("missing")).unwrap(), Settings::default());
    // A file grown past the cap is damaged: an error, so nobody takes it for an empty one.
    let huge = s.render() + &"x\n".repeat(32 * 1024 + 1);
    std::fs::write(dir.join(GESTURES_FILE), huge).unwrap();
    assert!(Settings::load(&dir).is_err());
    set_live(GestureMap::default());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn defaults_follow_macos_spaces_and_pinches_are_not_mapped() {
    let d = GestureMap::default();
    let w = Desktop::Windows;
    assert_eq!(d.get(Trigger::DoubleTap, w), GestureAction::Overview);
    assert_eq!(d.get(Trigger::SwipeRight, w), GestureAction::PreviousDesktop);
    assert_eq!(d.get(Trigger::SwipeLeft, w), GestureAction::NextDesktop);
    assert_eq!(d.get(Trigger::SmartZoom, w), GestureAction::Nothing);
    // A Mac types its own Mission Control and Space shortcuts; an unknown Linux desktop has none.
    assert_eq!(
        d.get(Trigger::DoubleTap, Desktop::Mac).chord(Desktop::Mac),
        Some(&[0xE0, 0x52][..])
    );
    assert_eq!(d.get(Trigger::DoubleTap, Desktop::Other), GestureAction::Nothing);
    // A choice this desktop lacks falls back to the default.
    let mut m = GestureMap::default();
    m.set(Trigger::SwipeLeft, GestureAction::Minimize);
    assert_eq!(m.get(Trigger::SwipeLeft, Desktop::Gnome), GestureAction::NextDesktop);
    assert_eq!(m.get(Trigger::SwipeLeft, Desktop::Windows), GestureAction::Minimize);
    assert_eq!(Trigger::of(Gesture::Magnify { milli: 5 }), None);
    for (i, t) in Trigger::ALL.into_iter().enumerate() {
        assert_eq!(t as usize, i, "the map is indexed by trigger");
    }
}

#[test]
fn only_a_mac_with_a_pointing_device_reports_pointing() {
    assert!(reports_pointing(Os::MacOs, FEATURE_MAGIC_MOUSE));
    assert!(!reports_pointing(Os::MacOs, 0));
    assert!(!reports_pointing(Os::Windows, FEATURE_TRACKPAD));
}

#[test]
fn every_gesture_has_a_trigger_with_a_label_and_a_saved_word() {
    let of = |g| Trigger::of(g).unwrap();
    assert_eq!(of(Gesture::TwoFingerDoubleTap), Trigger::DoubleTap);
    assert_eq!(of(Gesture::TwoFingerSwipe { right: false }), Trigger::SwipeLeft);
    assert_eq!(of(Gesture::TwoFingerSwipe { right: true }), Trigger::SwipeRight);
    assert_eq!(of(Gesture::SmartZoom), Trigger::SmartZoom);
    assert_eq!(Trigger::of(Gesture::Rotate { millideg: 1 }), None);
    let labels: Vec<_> = Trigger::ALL.map(Trigger::label).into();
    assert_eq!(
        labels,
        ["Two-finger double-tap", "Swipe left", "Swipe right", "Smart zoom"]
    );
    assert_eq!(Trigger::SwipeLeft.id(), "swipe-left");
}

#[test]
fn a_mac_has_no_picker_and_replays_smart_zoom_itself() {
    assert_eq!(has_picker(), desktop() != Desktop::Mac);
    assert_eq!(chord_for(Gesture::SmartZoom).is_none(), cfg!(target_os = "macos"));
    assert_eq!(chord_for(Gesture::Magnify { milli: 5 }), None);
    // On any computer: only a Mac replays smart zoom; elsewhere it types its chord, none until chosen.
    assert_eq!(chord_on(Gesture::SmartZoom, Desktop::Mac), None);
    assert_eq!(chord_on(Gesture::SmartZoom, Desktop::Windows), Some(&[][..]));
}

#[test]
fn a_read_that_fails_for_a_moment_is_tried_again_and_one_that_never_works_is_an_error() {
    let failing = |times: u32| {
        let mut tries = 0;
        let read = retrying(|| {
            tries += 1;
            if tries > times {
                Ok(tries)
            } else {
                Err(NetError::Io("held".into()))
            }
        });
        (read.ok(), tries)
    };
    assert_eq!(failing(0), (Some(1), 1));
    assert_eq!(failing(3), (Some(4), 4));
    assert_eq!(failing(9), (None, 4));
}

#[test]
fn each_os_has_its_own_desktop_and_only_linux_goes_by_the_variable() {
    assert_eq!(desktop_of(Os::Windows, "GNOME"), Desktop::Windows);
    assert_eq!(desktop_of(Os::MacOs, "GNOME"), Desktop::Mac);
    assert_eq!(desktop_of(Os::Linux, "ubuntu:GNOME"), Desktop::Gnome);
    assert_eq!(desktop_of(Os::Linux, ""), Desktop::Other);
}

#[test]
fn the_default_table_is_each_triggers_default_action_at_its_index() {
    assert_eq!(GestureMap::default().0, Trigger::ALL.map(Trigger::default_action));
    for t in Trigger::ALL {
        assert_eq!(GestureMap::DEFAULT.0[t as usize], t.default_action());
    }
}
