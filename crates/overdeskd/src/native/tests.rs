use super::*;

/// One test raises every warning: the notice is process-wide, so two tests would trample each other.
#[tokio::test]
async fn warnings_that_explain_missing_input_reach_every_window_and_others_only_the_log() {
    use overdesk_platform::input::Warning;
    let mut seen = notices();
    warnings().raise(Warning::SecureInputActive);
    assert!(seen.has_changed().unwrap());
    assert!(
        seen.borrow_and_update()
            .is_some_and(|t| t.contains("Secure Keyboard Entry"))
    );
    assert!(user_text(&Warning::RestoreTokenNotSaved("x".into())).is_none());
    // A window listening is handed what is raised, until it says it is gone.
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    let forwarding = tokio::spawn(crate::forward_notices(move |text| {
        log.relock().push(text);
        false
    }));
    tokio::task::yield_now().await; // let it subscribe before the warning
    warnings().raise(Warning::GrabRefused);
    tokio::time::timeout(std::time::Duration::from_secs(5), forwarding)
        .await
        .expect("it stops once told to")
        .unwrap();
    assert_eq!(
        *heard.relock(),
        ["Another app is holding the keyboard or mouse, so they stay on this computer."]
    );
    // A running controller shows it to its user, and stops listening once it has ended.
    let dir = crate::testing::scratch("native-notice");
    let (commands, mut state) = crate::controller::spawn(
        crate::controller::Config {
            store_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            discovery: false,
            admit: None,
            me: crate::Me::new("notice", overdesk_proto::Os::Linux, 1, 1),
        },
        crate::testing::Silent,
    )
    .await
    .unwrap();
    tokio::task::yield_now().await; // let it subscribe before the warning
    warnings().raise(Warning::GrabRefused);
    let shown = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        state.wait_for(|s| s.notice.is_some()),
    )
    .await
    .expect("the window hears it")
    .unwrap()
    .notice
    .clone();
    assert_eq!(
        shown.as_deref(),
        Some("Another app is holding the keyboard or mouse, so they stay on this computer.")
    );
    drop((commands, state));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_full_injector_queue_drops_moves_and_presses_but_a_held_keys_release_never_and_never_blocks() {
    let (q, rx) = InjectQueue::new();
    let key = |pressed| Inject::Key { code: 4, pressed };
    assert!(queue_inject(&q, key(true)));
    for x in 0..INJECT_QUEUE as i32 + 5 {
        assert!(queue_inject(&q, mv(x)), "a dropped move is not an error");
    }
    assert!(
        queue_inject(&q, Inject::Key { code: 5, pressed: true }),
        "a dropped press is not an error"
    );
    assert!(queue_inject(&q, key(false)), "a release is queued at once, never waits");
    assert!(queue_inject(
        &q,
        Inject::Key {
            code: 5,
            pressed: false
        }
    ));
    let got: Vec<Inject> = rx.try_iter().collect();
    assert_eq!(
        got.len(),
        INJECT_QUEUE + 1,
        "the press, the moves up to the cap, no more"
    );
    assert!(got.contains(&key(false)), "the held key's release got through");
    assert!(
        !got.contains(&Inject::Key {
            code: 5,
            pressed: false
        }),
        "the release of the dropped press did not"
    );
    drop(rx);
    assert!(!queue_inject(&q, Inject::ReleaseAll));
}

#[test]
fn releases_and_ends_of_what_is_not_held_are_dropped_so_a_peer_cannot_grow_the_queue() {
    use overdesk_proto::{Button, Phase};
    let (q, rx) = InjectQueue::new();
    let scroll = |phase| Inject::Scroll {
        dx: 0,
        dy: 1,
        unit: overdesk_proto::ScrollUnit::Pixel,
        phase,
    };
    for i in 0..10_000 {
        queue_inject(
            &q,
            Inject::Key {
                code: i,
                pressed: false,
            },
        );
        queue_inject(
            &q,
            Inject::Button {
                button: Button::Left,
                pressed: false,
            },
        );
        queue_inject(&q, scroll(Phase::Ended));
        queue_inject(&q, scroll(Phase::MomentumEnded));
    }
    assert_eq!(rx.try_iter().count(), 0);
    // Steps of a scroll or gesture whose begin was dropped are dropped, and pass once it began.
    let gesture = |phase| Inject::Gesture {
        gesture: overdesk_proto::Gesture::Magnify { milli: 1 },
        phase,
    };
    for a in [scroll(Phase::Changed), scroll(Phase::Momentum), gesture(Phase::Changed)] {
        assert!(queue_inject(&q, a));
    }
    assert_eq!(rx.try_iter().count(), 0);
    for a in [
        scroll(Phase::Began),
        scroll(Phase::Changed),
        gesture(Phase::Began),
        gesture(Phase::Changed),
    ] {
        queue_inject(&q, a);
    }
    assert_eq!(rx.try_iter().count(), 4);
    queue_inject(&q, scroll(Phase::Ended));
    queue_inject(&q, gesture(Phase::Ended));
    assert_eq!(rx.try_iter().count(), 2);
    // A pinch and a twist overlap, and a late momentum end follows a new scroll's begin: each
    // kind ends on its own, so none closes another.
    let twist = |phase| Inject::Gesture {
        gesture: overdesk_proto::Gesture::Rotate { millideg: 1 },
        phase,
    };
    for a in [
        gesture(Phase::Began),
        twist(Phase::Began),
        gesture(Phase::Ended),
        twist(Phase::Changed),
        twist(Phase::Ended),
        scroll(Phase::MomentumBegan),
        scroll(Phase::Began),
        scroll(Phase::MomentumEnded),
        scroll(Phase::Changed),
        scroll(Phase::Ended),
    ] {
        queue_inject(&q, a);
    }
    assert_eq!(rx.try_iter().count(), 10, "no event of an open kind was dropped");
    // Presses past the held cap are dropped; ReleaseAll always goes through and forgets them all.
    for code in 0..HELD_MAX as u32 + 10 {
        queue_inject(&q, Inject::Key { code, pressed: true });
    }
    assert_eq!(rx.try_iter().count(), HELD_MAX);
    assert!(queue_inject(&q, Inject::ReleaseAll));
    assert!(queue_inject(
        &q,
        Inject::Key {
            code: 1,
            pressed: false
        }
    ));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Inject::ReleaseAll]);
}

fn mv(x: i32) -> Inject {
    Inject::Move { x, y: 0 }
}

#[test]
fn a_run_of_moves_keeps_only_the_last_and_clicks_keep_their_place() {
    let click = Inject::Button {
        button: overdesk_proto::Button::Left,
        pressed: true,
    };
    let mut batch = vec![mv(1), mv(2), click.clone(), mv(3), mv(4), mv(5), Inject::ReleaseAll];
    let out: Vec<_> = coalesce_moves(&mut batch).collect();
    assert_eq!(out, vec![mv(2), click, mv(5), Inject::ReleaseAll]);
    // A step counts from where the move before it went, and no step replaces another.
    let by = |dx| Inject::MoveBy { dx, dy: 0 };
    let all = vec![mv(1), by(2), by(3), mv(4)];
    assert_eq!(coalesce_moves(&mut all.clone()).collect::<Vec<_>>(), all);
    assert!(
        droppable(&by(1)),
        "a flood of steps must not grow the queue without end"
    );
    assert!(batch.is_empty());
    assert_eq!(coalesce_moves(&mut Vec::new()).count(), 0);
}

#[cfg(target_os = "macos")]
#[test]
fn only_a_missing_permission_is_a_denial() {
    use overdesk_platform::mac::ffi::MacError;
    assert!(denied(&MacError::NoListenPermission));
    assert!(denied(&MacError::NoPostPermission));
    assert!(!denied(&MacError::TapCreateFailed));
    assert!(!denied(&MacError::SourceCreateFailed));
}

#[test]
fn a_flood_of_scroll_steps_is_capped_but_a_scrolls_end_always_gets_through() {
    let (q, rx) = InjectQueue::new();
    let scroll = |phase| Inject::Scroll {
        dx: 0,
        dy: 1,
        unit: overdesk_proto::ScrollUnit::Pixel,
        phase,
    };
    assert!(queue_inject(&q, scroll(overdesk_proto::Phase::Began)));
    for _ in 0..INJECT_QUEUE + 5 {
        assert!(
            queue_inject(&q, scroll(overdesk_proto::Phase::Changed)),
            "a dropped step is not an error"
        );
    }
    assert!(queue_inject(&q, scroll(overdesk_proto::Phase::Ended)));
    let got: Vec<Inject> = rx.try_iter().collect();
    assert_eq!(
        got.len(),
        INJECT_QUEUE + 1,
        "steps past the cap are dropped; the end of the open scroll is not"
    );
    assert_eq!(got.last(), Some(&scroll(overdesk_proto::Phase::Ended)));
}

/// Which arboard errors are "no text" and which a failed read.
#[test]
fn a_text_that_can_never_convert_is_no_text_and_a_held_clipboard_is_a_failed_read() {
    use arboard::Error;
    assert_eq!(text_reading(Ok("t".into())), Some(Some("t".into())));
    assert_eq!(text_reading(Err(Error::ContentNotAvailable)), Some(None));
    assert_eq!(
        text_reading(Err(Error::ConversionFailure)),
        Some(None),
        "not UTF-8 stays so; retrying it only waits"
    );
    assert_eq!(text_reading(Err(Error::ClipboardOccupied)), None);
    assert_eq!(
        text_reading(Err(Error::Unknown {
            description: "x".into()
        })),
        None
    );
}

/// One rebuild at a time, and not again within the interval after it.
#[test]
fn a_revival_is_one_at_a_time_and_spaced() {
    let mut r = Revival::default();
    assert!(r.due(), "the first one may start at once");
    r.last = std::time::Instant::now().checked_sub(REBUILD_EVERY * 2);
    assert!(!r.due(), "not while one runs, however long ago it began");
    r.finish();
    assert!(r.due(), "an old one that ended allows the next");
    r.finish();
    assert!(!r.due(), "but not right after");
    r.last = std::time::Instant::now().checked_sub(REBUILD_EVERY * 2);
    assert!(r.due(), "once the interval has passed");
}

/// A panic while the rebuilt capture is put in place still ends the revival.
#[test]
fn a_panic_while_a_rebuild_is_put_in_place_still_ends_the_revival() {
    let r = Arc::new(Rebuild::default());
    assert!(r.gate.relock().due());
    let held = r.clone();
    let _ = std::thread::spawn(move || {
        let _end = EndRebuild(held);
        panic!("boom");
    })
    .join();
    assert!(!r.gate.relock().building);
}

/// A rebuild that panics still ends: `done` runs with nothing, so the revival is not stuck.
#[test]
fn a_rebuild_that_panics_still_reports_back() {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = rebuild_on_thread::<(), String>(
        "test-rebuild",
        "thing",
        || panic!("boom"),
        move |r| {
            let _ = tx.send(r);
        },
    );
    assert!(spawned);
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(None));
}

#[cfg(feature = "pro-clipboard")]
#[test]
fn a_clipboard_image_over_the_cap_is_refused() {
    assert!(image_within_cap(4096, 4096));
    assert!(!image_within_cap(4096, 4097));
    assert!(
        !image_within_cap(usize::MAX, usize::MAX),
        "no overflow wraps it under the cap"
    );
}

#[cfg(feature = "pro-clipboard")]
#[test]
fn an_image_over_the_cap_is_reported_by_its_size_alone() {
    let img = |width, height| arboard::ImageData {
        width,
        height,
        bytes: (&[7u8; 4][..]).into(),
    };
    assert_eq!(image_reading(img(1, 1)), (1, 1, vec![7; 4]));
    assert_eq!(image_reading(img(6016, 3384)), (6016, 3384, Vec::new()));
    assert_eq!(image_reading(img(usize::MAX, 1)), (u32::MAX, 1, Vec::new()));
}
