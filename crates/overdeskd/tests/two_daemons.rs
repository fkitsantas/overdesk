// SPDX-License-Identifier: AGPL-3.0-only
//! Two daemon sessions over real loopback QUIC, each on a fake platform.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use overdesk_core::engine::Inject;
use overdesk_net::pairing::Fingerprint;
use overdesk_net::session::Me;
use overdesk_net::transport::{CloseReason, Link};
use overdesk_net::transport::{Identity, Node};
use overdesk_platform::input::Captured;
use overdesk_proto::{ClipItem, ClipKind, Control, Os};
use overdeskd::testing::{Recording, wait_for};
use overdeskd::{
    Admit, AdmitFuture, Clipboard, DaemonError, Ended, Introduced, Layout, Mode, Platform, Session, Side, establish,
    run_with,
};
use tokio::sync::mpsc::UnboundedReceiver;

/// A session on `platform` with the layout read now and no notices.
async fn run(
    session: Session,
    local: UnboundedReceiver<Captured>,
    platform: impl Platform + Send + Sync + 'static,
    on_mode: impl FnMut(Mode) + Send,
) -> Ended {
    let layout = Layout::read_now(&platform);
    run_with(session, local, platform, layout, on_mode, |_| {}).await
}

#[tokio::test]
async fn mac_drives_pc_and_pc_cleans_up_when_mac_vanishes() {
    let (mac_link, pc_link, mac_fp, pc_fp) = linked().await;
    let mac_me = me("mac", Os::MacOs);
    let pc_me = Me {
        name: "pc".into(),
        os: Os::Windows,
        width: 1920,
        height: 1080,
        features: 0,
    };
    let (mac, pc) = tokio::join!(
        establish(mac_link, |fp| *fp == pc_fp, &mac_me, Side::Right, None, vec![]),
        establish(pc_link, |fp| *fp == mac_fp, &pc_me, Side::Right, None, vec![]),
    );
    let (mac, pc) = (mac.unwrap(), pc.unwrap());
    assert_eq!((mac.peer_name.as_str(), pc.peer_name.as_str()), ("pc", "mac"));

    let (mac_fake, pc_fake) = (Recording::default(), Recording::default());
    let (mac_local, mac_capture) = tokio::sync::mpsc::unbounded_channel();
    let (_pc_local, pc_capture) = tokio::sync::mpsc::unbounded_channel();
    let mac_task = tokio::spawn(run(mac, mac_capture, mac_fake.clone(), |_| {}));
    let pc_task = tokio::spawn(run(pc, pc_capture, pc_fake.clone(), |_| {}));

    // Push past the Mac's right edge, then press Command.
    mac_local
        .send(Captured::Moved {
            dx: 5,
            dy: 0,
            x: 1439,
            y: 450,
        })
        .unwrap();
    mac_local
        .send(Captured::Key {
            code: 0xE3,
            pressed: true,
        })
        .unwrap();

    let pc_log = pc_fake.log.clone();
    wait_for("PC to inject the entry point", || {
        pc_log.lock().unwrap().contains(&Inject::Move { x: 4, y: 540 })
    })
    .await;
    // From then on the Mac's moves travel as motion datagrams and land on the PC's screen.
    mac_local
        .send(Captured::Moved {
            dx: 10,
            dy: 0,
            x: 1449,
            y: 450,
        })
        .unwrap();
    wait_for("PC to follow the Mac's pointer", || {
        pc_log.lock().unwrap().contains(&Inject::Move { x: 14, y: 540 })
    })
    .await;
    wait_for("PC to inject Cmd as Ctrl", || {
        pc_log.lock().unwrap().contains(&Inject::Key {
            code: 0xE0,
            pressed: true,
        })
    })
    .await;
    assert!(
        *mac_fake.swallowing.lock().unwrap(),
        "Mac swallows while driving the PC"
    );

    // The Mac disappears without a goodbye: the PC must let go of everything.
    mac_task.abort();
    wait_for("PC to release all", || {
        pc_log.lock().unwrap().contains(&Inject::ReleaseAll)
    })
    .await;
    tokio::time::timeout(Duration::from_secs(5), pc_task)
        .await
        .expect("PC session ends")
        .unwrap();
}

#[tokio::test]
async fn clipboard_text_follows_copies_without_echo() {
    let (a, b) = pair_sessions().await;
    let (a_fake, b_fake) = (Recording::default(), Recording::default());
    // Copied before the session: must stay private.
    *a_fake.clipboard.lock().unwrap() = Some("before".into());
    let (_a_local, a_capture) = tokio::sync::mpsc::unbounded_channel();
    let (_b_local, b_capture) = tokio::sync::mpsc::unbounded_channel();
    let _a = tokio::spawn(run(a, a_capture, a_fake.clone(), |_| {}));
    let _b = tokio::spawn(run(b, b_capture, b_fake.clone(), |_| {}));

    // Let both sessions take their baseline reading before the first in-session copy.
    tokio::time::sleep(Duration::from_millis(200)).await;
    *a_fake.clipboard.lock().unwrap() = Some("hello".into());
    let b_clip = b_fake.clipboard.clone();
    wait_for("B to receive the text", || {
        b_clip.lock().unwrap().as_deref() == Some("hello")
    })
    .await;

    // B changed locally after receiving; if A's text had echoed, this would be overwritten.
    *b_fake.clipboard.lock().unwrap() = Some("reply".into());
    let a_clip = a_fake.clipboard.clone();
    wait_for("A to receive the reply", || {
        a_clip.lock().unwrap().as_deref() == Some("reply")
    })
    .await;
    assert_ne!(b_fake.clipboard.lock().unwrap().as_deref(), Some("before"));
}

#[tokio::test]
async fn free_daemon_ignores_image_and_file_offers() {
    let (mut a, b) = pair_sessions().await;
    // Only B runs the daemon; A is a bare peer that sends what a Pro peer would.
    let b_fake = Recording::default();
    let (_b_local, b_capture) = tokio::sync::mpsc::unbounded_channel();
    let b_task = tokio::spawn(run(b, b_capture, b_fake.clone(), |_| {}));
    for msg in [
        Control::ClipOffer {
            id: [1; 16],
            kind: ClipKind::Files,
            items: vec![ClipItem {
                name: "a.txt".into(),
                size: 5,
            }],
        },
        Control::ClipGet { id: [1; 16] },
        Control::ClipCancel { id: [1; 16] },
    ] {
        a.tx.send_control(&msg).await.unwrap();
    }
    // The session still works afterwards: text arrives and the daemon is still running.
    a.tx.send_control(&Control::Clipboard {
        text: "still here".into(),
    })
    .await
    .unwrap();
    let b_clip = b_fake.clipboard.clone();
    wait_for("B to receive text after the offers", || {
        b_clip.lock().unwrap().as_deref() == Some("still here")
    })
    .await;
    assert!(!b_task.is_finished(), "the offers ended the session");
}

/// Two ends linked over loopback QUIC, each pinning the other: `(dialer, listener, dialer fingerprint,
/// listener fingerprint)`.
async fn linked() -> (Link, Link, Fingerprint, Fingerprint) {
    let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (a_fp, b_fp) = (a_id.fingerprint(), b_id.fingerprint());
    let a_node = Node::bind(&a_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    let b_node = Node::bind(&b_id, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = b_node.local_addr().unwrap();
    let (a_link, b_link) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    (a_link.unwrap(), b_link.unwrap(), a_fp, b_fp)
}

/// A computer called `name` with a 1440x900 screen, on `os`.
fn me(name: &str, os: Os) -> Me {
    Me {
        name: name.into(),
        os,
        width: 1440,
        height: 900,
        features: 0,
    }
}

/// Sets up an established pair over loopback: `(a, b)` sessions.
async fn pair_sessions() -> (overdeskd::Session, overdeskd::Session) {
    let (a_link, b_link, a_fp, b_fp) = linked().await;
    let (a_me, b_me) = (me("a", Os::MacOs), me("b", Os::MacOs));
    let (a, b) = tokio::join!(
        establish(a_link, |fp| *fp == b_fp, &a_me, Side::Right, None, vec![]),
        establish(b_link, |fp| *fp == a_fp, &b_me, Side::Right, None, vec![]),
    );
    (a.unwrap(), b.unwrap())
}

/// A platform whose clipboard writes are slow and which notes whether two ever overlapped.
#[derive(Clone, Default)]
struct SlowClip {
    busy: Arc<std::sync::atomic::AtomicBool>,
    overlapped: Arc<std::sync::atomic::AtomicBool>,
    written: Arc<Mutex<Vec<String>>>,
}

impl Clipboard for SlowClip {
    fn set_clipboard_text(&self, text: &str) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.busy.swap(true, SeqCst) {
            self.overlapped.store(true, SeqCst);
        }
        std::thread::sleep(Duration::from_millis(40));
        self.written.lock().unwrap().push(text.into());
        self.busy.store(false, SeqCst);
    }
}

impl Platform for SlowClip {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: Inject) {}
}

#[tokio::test]
async fn clipboard_writes_never_overlap_and_end_on_the_newest_text() {
    let (mut a, b) = pair_sessions().await;
    let fake = SlowClip::default();
    let (_local, capture) = tokio::sync::mpsc::unbounded_channel();
    let _b = tokio::spawn(run(b, capture, fake.clone(), |_| {}));
    for i in 0..6 {
        a.tx.send_control(&Control::Clipboard { text: format!("t{i}") })
            .await
            .unwrap();
    }
    wait_for("the newest text to be written", || {
        fake.written.lock().unwrap().last().map(String::as_str) == Some("t5")
    })
    .await;
    assert!(
        !fake.overlapped.load(std::sync::atomic::Ordering::SeqCst),
        "one writer at a time"
    );
}

#[tokio::test]
async fn aborting_a_session_still_hands_input_back() {
    let (_a, b) = pair_sessions().await;
    let fake = Recording::default();
    *fake.swallowing.lock().unwrap() = true; // as if the cursor were on the peer when it dies
    let (_local, capture) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(run(b, capture, fake.clone(), |_| {}));
    tokio::time::sleep(Duration::from_millis(100)).await;
    task.abort();
    let _ = task.await;
    assert!(!*fake.swallowing.lock().unwrap());
    assert!(fake.log.lock().unwrap().contains(&Inject::ReleaseAll));
}

/// A dialer that completes `Hello`, then sends `desk_for(dialer, listener)` instead of an honest Desk;
/// returns what the listener's `establish` made of it.
async fn listener_gets(
    desk_for: impl FnOnce(overdesk_proto::PeerId, overdesk_proto::PeerId) -> Option<overdesk_proto::Desk>,
) -> Result<overdeskd::Session, overdeskd::DaemonError> {
    let (a_link, b_link, a_fp, b_fp) = linked().await;
    let (a_me, b_me) = (me("a", Os::MacOs), me("b", Os::MacOs));
    let (ids, b) = (
        (
            overdesk_net::pairing::peer_id(&a_fp),
            overdesk_net::pairing::peer_id(&b_fp),
        ),
        establish(b_link, |fp| *fp == a_fp, &b_me, Side::Right, None, vec![]),
    );
    let dialer = async {
        let mut link = a_link;
        overdeskd::introduce(&mut link, |fp| *fp == b_fp, &a_me).await.unwrap();
        if let Some(desk) = desk_for(ids.0, ids.1) {
            link.send_control(&Control::Desk(desk)).await.unwrap();
        }
        link // kept open so the listener sees a stall, not a close
    };
    let (b, _link) = tokio::join!(b, dialer);
    b
}

/// A Desk of the two peers, side by side, with the given sizes.
fn desk_of(a: overdesk_proto::PeerId, b: overdesk_proto::PeerId, sizes: [(u32, u32); 2]) -> overdesk_proto::Desk {
    let screen = |peer, x, (w, h)| overdesk_proto::DeskScreen {
        peer,
        name: peer.to_hex(),
        x,
        y: 0,
        w,
        h,
    };
    overdesk_proto::Desk {
        version: 1,
        author: a,
        screens: vec![screen(a, 0, sizes[0]), screen(b, sizes[0].0 as i32, sizes[1])],
    }
}

#[tokio::test]
async fn a_desk_whose_sizes_differ_from_hello_is_refused() {
    let honest = listener_gets(|a, b| Some(desk_of(a, b, [(1440, 900), (1440, 900)]))).await;
    assert!(honest.is_ok());
    for sizes in [
        [(1441, 900), (1440, 900)],
        [(1440, 900), (1440, 901)],
        [(1440, 900), (0, 0)],
    ] {
        let r = listener_gets(|a, b| Some(desk_of(a, b, sizes))).await;
        assert!(matches!(r, Err(overdeskd::DaemonError::DeskMismatch)), "{sizes:?}");
    }
}

#[tokio::test]
async fn establish_gives_up_on_a_peer_that_never_sends_the_desk() {
    let started = std::time::Instant::now();
    let r = listener_gets(|_, _| None).await;
    assert!(matches!(
        r,
        Err(overdeskd::DaemonError::Session(
            overdesk_net::session::SessionError::TimedOut
        ))
    ));
    assert!(started.elapsed() < Duration::from_secs(15));
}

/// A hook that records whom it was asked about and answers as told.
struct Vet {
    seen: Mutex<Vec<(String, Fingerprint)>>,
    verdict: Result<(), CloseReason>,
}

impl Admit for Vet {
    fn admit<'a>(&'a self, _link: &'a mut Link, peer: &'a Introduced, fingerprint: &'a Fingerprint) -> AdmitFuture<'a> {
        self.seen.lock().unwrap().push((peer.name.clone(), *fingerprint));
        Box::pin(async move { self.verdict })
    }
}

/// Two linked, pinned ends: the hook runs on the first, which is the listener.
async fn admit_pair(
    vet: &Vet,
) -> (
    Result<overdeskd::Session, DaemonError>,
    Result<overdeskd::Session, DaemonError>,
    Fingerprint,
) {
    // The listener (first in the result) is the second end of `linked`.
    let (b_link, a_link, b_fp, a_fp) = linked().await;
    let (me_a, me_b) = (me("a", Os::Windows), me("b", Os::Windows));
    let (a, b) = tokio::join!(
        establish(a_link, |fp| *fp == b_fp, &me_a, Side::Right, Some(vet), vec![]),
        establish(b_link, |fp| *fp == a_fp, &me_b, Side::Right, None, vec![]),
    );
    (a, b, b_fp)
}

#[tokio::test]
async fn an_admit_hook_sees_the_peer_and_lets_it_in() {
    let vet = Vet {
        seen: Mutex::default(),
        verdict: Ok(()),
    };
    let (a, b, b_fp) = admit_pair(&vet).await;
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(*vet.seen.lock().unwrap(), vec![("b".to_owned(), b_fp)]);
}

#[tokio::test]
async fn an_admit_hook_that_refuses_closes_the_link_with_its_reason() {
    let vet = Vet {
        seen: Mutex::default(),
        verdict: Err(CloseReason::NeedsPro),
    };
    let (a, _dialer, _) = admit_pair(&vet).await;
    assert!(
        matches!(a, Err(DaemonError::Refused(CloseReason::NeedsPro))),
        "the typed reason"
    );
}

#[tokio::test]
async fn the_escape_chord_closes_a_link_whose_peer_stopped_reading() {
    let (mut a, _b_never_reads) = pair_sessions().await;
    // Fill the control stream's flow-control window so the next write cannot leave. Each
    // write is abandoned at its timeout, mid-frame, like the one `run` is about to drop.
    let big = Control::Clipboard {
        text: "x".repeat(1024 * 1024 - 64),
    };
    for _ in 0..8 {
        let _ = tokio::time::timeout(Duration::from_millis(200), a.tx.send_control(&big)).await;
    }
    let fake = Recording::default();
    let (local, capture) = tokio::sync::mpsc::unbounded_channel();
    let driving = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = driving.clone();
    let task = tokio::spawn(run(a, capture, fake.clone(), move |m| {
        seen.store(m == Mode::Driving, std::sync::atomic::Ordering::SeqCst)
    }));
    // Cross the right edge: the `Focus` message cannot leave, so the send stalls.
    local
        .send(Captured::Moved {
            dx: 5,
            dy: 0,
            x: 1439,
            y: 450,
        })
        .unwrap();
    // Once the crossing is taken in, the stalled send is what the session waits on.
    wait_for("the crossing", || driving.load(std::sync::atomic::Ordering::SeqCst)).await;
    assert!(!task.is_finished(), "the stalled send is still pending");
    let start = std::time::Instant::now();
    local.send(Captured::Escape).unwrap();
    // Far below the five second send ceiling.
    let ended = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("the session ends at once")
        .unwrap();
    assert_eq!(ended, overdeskd::Ended::Lost);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!*fake.swallowing.lock().unwrap(), "input is handed back");
}

#[tokio::test]
async fn plain_moves_are_filtered_only_while_the_engine_is_local() {
    let (a, _b) = pair_sessions().await;
    let fake = Recording::default();
    let (local, capture) = tokio::sync::mpsc::unbounded_channel();
    let _task = tokio::spawn(run(a, capture, fake.clone(), |_| {}));
    let filter = fake.move_filter.clone();
    wait_for("the filter at the start", || filter.lock().unwrap().is_some()).await;
    // Across the edge: driving the peer, every move must be sent.
    local
        .send(Captured::Moved {
            dx: 5,
            dy: 0,
            x: 1439,
            y: 450,
        })
        .unwrap();
    wait_for("the filter withdrawn while driving", || {
        filter.lock().unwrap().is_none()
    })
    .await;
    local.send(Captured::Escape).unwrap();
    wait_for("the filter back in Local", || filter.lock().unwrap().is_some()).await;
}

/// A platform whose screen width can change under a running session.
#[derive(Clone)]
struct Resizing(Arc<std::sync::atomic::AtomicU32>);

impl Clipboard for Resizing {}

impl Platform for Resizing {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: Inject) {}
    fn display_size(&self) -> Option<(u32, u32)> {
        Some((self.0.load(std::sync::atomic::Ordering::SeqCst), 900))
    }
}

#[tokio::test]
async fn a_display_change_ends_the_session_as_its_own_ending_not_a_loss() {
    let (a, _b) = pair_sessions().await;
    let width = Arc::new(std::sync::atomic::AtomicU32::new(1440));
    let (_local, capture) = tokio::sync::mpsc::unbounded_channel();
    let platform = Resizing(width.clone());
    // The starting layout is read here, before the width changes, not whenever the task first runs.
    let layout = Layout::read_now(&platform);
    let task = tokio::spawn(run_with(a, capture, platform, layout, |_| {}, |_| {}));
    width.store(1000, std::sync::atomic::Ordering::SeqCst);
    // Two readings in a row, two seconds apart.
    let ended = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the session ends")
        .unwrap();
    assert_eq!(ended, overdeskd::Ended::Display);
}

#[tokio::test]
async fn buttons_and_scrolls_reach_the_driven_peer_but_gestures_never_do() {
    use overdesk_proto::{Button, Gesture, Phase, ScrollUnit};
    let (a, b) = pair_sessions().await;
    let (a_fake, b_fake) = (Recording::default(), Recording::default());
    let (a_local, a_capture) = tokio::sync::mpsc::unbounded_channel();
    let (_b_local, b_capture) = tokio::sync::mpsc::unbounded_channel();
    let _a = tokio::spawn(run(a, a_capture, a_fake, |_| {}));
    let _b = tokio::spawn(run(b, b_capture, b_fake.clone(), |_| {}));
    // Past the right edge, so this computer drives the other.
    a_local
        .send(Captured::Moved {
            dx: 5,
            dy: 0,
            x: 1439,
            y: 450,
        })
        .unwrap();
    let log = b_fake.log.clone();
    wait_for("B to be driven", || {
        log.lock().unwrap().iter().any(|i| matches!(i, Inject::Move { .. }))
    })
    .await;
    a_local
        .send(Captured::Gesture {
            gesture: Gesture::SmartZoom,
            phase: Phase::None,
        })
        .unwrap();
    a_local
        .send(Captured::Button {
            button: Button::Right,
            pressed: true,
        })
        .unwrap();
    a_local
        .send(Captured::Scroll {
            dx: 0,
            dy: -120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None,
        })
        .unwrap();
    wait_for("B to inject the scroll", || {
        log.lock().unwrap().iter().any(|i| matches!(i, Inject::Scroll { .. }))
    })
    .await;
    let log = log.lock().unwrap();
    assert!(log.contains(&Inject::Button {
        button: Button::Right,
        pressed: true
    }));
    assert!(log.contains(&Inject::Scroll {
        dx: 0,
        dy: -120,
        unit: ScrollUnit::Notch120,
        phase: Phase::None
    }));
    assert!(
        !log.iter().any(|i| matches!(i, Inject::Gesture { .. })),
        "Free drops gestures"
    );
}

#[test]
fn the_debug_trace_shows_what_the_engine_did_and_never_what_was_typed() {
    // The trace is on while OVERDESK_DEBUG is set for the process, so the session runs in a child of this test.
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "mac_drives_pc_and_pc_cleans_up_when_mac_vanishes",
            "--exact",
            "--nocapture",
        ])
        .env("OVERDESK_DEBUG", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    let trace = String::from_utf8_lossy(&out.stderr);
    assert!(trace.contains("[debug] Local <- "), "events are named: {trace}");
    assert!(
        trace.contains("  -> [") && trace.contains("InjectKey"),
        "so are the actions, keys hidden: {trace}"
    );
    assert!(
        !trace.contains("pressed") && !trace.contains("code:"),
        "a key shows neither its code nor whether it went down: {trace}"
    );
}
