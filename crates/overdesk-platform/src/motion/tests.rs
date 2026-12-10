use super::*;

#[test]
fn asking_twice_gives_the_same_answer_in_bounded_time() {
    // The setting does not change within a test; the D-Bus path on Linux and the BSDs is capped at one second.
    let started = std::time::Instant::now();
    let first = reduce_motion();
    assert_eq!(reduce_motion(), first);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_answers_from_the_workspace_setting() {
    let asked = objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    });
    assert_eq!(reduce_motion(), asked);
}

#[cfg(free_unix)]
#[test]
fn reading_the_setting_leaves_the_shared_portal_connection_open() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if rt.block_on(ashpd::zbus::Connection::session()).is_err() {
        eprintln!("skipped: no session bus");
        return;
    }
    reduce_motion();
    let alive = async {
        // `new` takes the shared connection, as the Wayland adapters do. The bus itself answers, so no portal is needed.
        let shared = ashpd::desktop::settings::Settings::new().await.unwrap();
        let bus = ashpd::zbus::fdo::DBusProxy::new(shared.connection()).await.unwrap();
        bus.get_id().await.unwrap();
    };
    // On a closed connection these calls may wait without end instead of failing.
    rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(10), alive).await })
        .expect("the shared connection is closed");
}
