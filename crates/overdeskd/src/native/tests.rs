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
        [Some(
            "Another app is holding the keyboard or mouse, so they stay on this computer."
        )]
    );
    // A running controller shows it to its user, and stops listening once it has ended.
    let dir = std::env::temp_dir().join(format!("overdesk-native-notice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (commands, mut state) = crate::controller::spawn(
        crate::controller::Config {
            store_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            discovery: false,
            admit: None,
            me: crate::Me {
                name: "notice".into(),
                os: overdesk_proto::Os::Linux,
                width: 1,
                height: 1,
                features: 0,
            },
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
fn a_full_injector_queue_drops_only_moves_and_never_blocks() {
    let (q, rx) = InjectQueue::new();
    for x in 0..INJECT_QUEUE as i32 + 5 {
        assert!(queue_inject(&q, mv(x)), "a dropped move is not an error");
    }
    let key = Inject::Key {
        code: 4,
        pressed: false,
    };
    assert!(queue_inject(&q, key.clone()), "a key is queued at once, never waits");
    let got: Vec<Inject> = rx.try_iter().collect();
    assert_eq!(got.len(), INJECT_QUEUE + 1);
    assert_eq!(got.last(), Some(&key));
    drop(rx);
    assert!(!queue_inject(&q, Inject::ReleaseAll));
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
    assert!(batch.is_empty());
    assert_eq!(coalesce_moves(&mut Vec::new()).count(), 0);
}

#[cfg(target_os = "macos")]
#[test]
fn only_a_missing_permission_is_a_denial() {
    use overdesk_platform::mac::ffi::MacError;
    assert!(denied(&MacError::NoListenPermission));
    assert!(denied(&MacError::NoPostPermission));
}

#[test]
fn a_flood_of_scroll_steps_is_capped_but_a_scrolls_begin_and_end_always_get_through() {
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
        INJECT_QUEUE + 2,
        "steps past the cap are dropped; begin and end are not"
    );
    assert_eq!(got.last(), Some(&scroll(overdesk_proto::Phase::Ended)));
}
