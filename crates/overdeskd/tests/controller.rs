// SPDX-License-Identifier: AGPL-3.0-only
//! Two controllers (what the app runs) over real loopback QUIC, on fake platforms.

use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use overdesk_core::arrange::{Placement, Side as Edge};
use overdesk_core::engine::{Inject, Mode};
use overdesk_net::discovery::{Browser, Mdns};
use overdesk_net::pairing::Fingerprint;
use overdesk_net::pairing::peer_id;
use overdesk_net::session::Me;
use overdesk_net::store::Store;
use overdesk_net::transport::{CloseReason, Link};
use overdesk_net::transport::{Identity, Node};
use overdesk_platform::input::Captured;
use overdesk_proto::Rect;
use overdesk_proto::{Os, PeerId};
use overdeskd::controller::{AppState, Command, Config, DeskView, PeerView, Phase, StartError, spawn};
use overdeskd::testing::{Display, Silent, remove_when_test_ends, wait_for};
use overdeskd::{Admit, AdmitFuture, Clipboard, DaemonError, PeerHello, Platform, Side};
use tokio::sync::watch;

/// A fresh, empty store folder for one controller. Tests run in parallel and share one process, so a
/// name taken twice would let one test wipe the folder under the other; that panics instead.
fn store(name: &str) -> PathBuf {
    static USED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        !used.iter().any(|n| n == name),
        "store name {name:?} is used by two tests"
    );
    used.push(name.to_owned());
    let d = id_dir(name);
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// A loopback controller configuration for a device with the given name, OS and screen.
fn config(name: &str, os: Os, w: u32, h: u32) -> Config {
    Config {
        store_dir: store(name),
        listen: "127.0.0.1:0".parse().unwrap(),
        discovery: false,
        admit: None,
        me: Me::new(name, os, w, h),
    }
}

/// Waits up to ten seconds for the controller's phase to satisfy `ok`, then returns
/// that state; panics with `what` on timeout or if the controller stops.
async fn wait(rx: &mut watch::Receiver<AppState>, what: &str, ok: impl Fn(&Phase) -> bool) -> AppState {
    let got = tokio::time::timeout(Duration::from_secs(10), async {
        rx.wait_for(|s| ok(&s.phase)).await.map(|s| s.clone())
    })
    .await;
    match got {
        Ok(Ok(state)) => state,
        Ok(Err(_)) => panic!("controller stopped while waiting for {what}"),
        Err(_) => panic!("timed out waiting for {what}; last: {:?}", rx.borrow().phase),
    }
}

/// The left edge of a computer's first monitor on the desk.
fn x_of(b: &overdeskd::controller::BlockView) -> i32 {
    b.monitors[0].x
}

#[tokio::test]
async fn pair_connect_and_lose_a_peer() {
    let (a_cmd, mut a) = spawn(config("mac", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("pc", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    let sa = wait(&mut a, "A connected", |p| matches!(p, Phase::Connected { .. })).await;
    let sb = wait(&mut b, "B connected", |p| matches!(p, Phase::Connected { .. })).await;
    assert_eq!(
        sa.phase,
        Phase::Connected {
            peer: PeerView {
                id: id_of("pc").await,
                name: "pc".into(),
                os: Os::Windows,
                features: overdeskd::native::input_features() | overdesk_proto::FEATURE_ARRANGE, // both announce what this host has
            },
            mode: Mode::Local
        }
    );
    assert!(matches!(sb.phase, Phase::Connected { ref peer, .. } if peer.name == "mac"));
    let desk = sa.desk.as_ref().unwrap();
    let other = desk.other.as_ref().unwrap();
    assert_eq!(
        [
            (desk.me.name.as_str(), desk.me.monitors[0].x),
            (other.name.as_str(), other.monitors[0].x)
        ],
        [("mac", 0), ("pc", 1440)],
        "Desk uses device names, PC on the right"
    );

    // The dialer remembers where the peer's screen sits, for automatic reconnects.
    // (`store()` would wipe the folder, so rebuild its path by hand.)
    // The file is written on the blocking pool, after Connected is published.
    let peers = id_dir("mac").join("peers.txt");
    let mut saved = String::new();
    for _ in 0..200 {
        saved = std::fs::read_to_string(&peers).unwrap_or_default();
        if saved.contains("\t\t0:right:0:0\t0,0,1920,1080\t") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saved.contains("\t\t0:right:0:0\t0,0,1920,1080\t1"),
        "saved placement, monitors and rank: {saved:?}"
    );

    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    let idle = wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    assert_eq!(
        idle.notice.as_deref(),
        Some("mac disconnected."),
        "a deliberate goodbye is not a loss"
    );
}

#[tokio::test]
async fn android_tv_needs_pro() {
    let (a_cmd, mut a) = spawn(config("mac3", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("tv3", Os::Android, 1920, 1080), Silent).await.unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    let s = wait(&mut a, "A refused", |p| matches!(p, Phase::Error(_))).await;
    assert_eq!(s.phase, Phase::Error(DaemonError::NeedsPro.to_string()));
}

#[tokio::test]
async fn declined_pairing_returns_to_idle_with_a_reason() {
    let (a_cmd, mut a) = spawn(config("mac2", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("pc2", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: false }).unwrap();
    wait(&mut a, "A error", |p| matches!(p, Phase::Error(_))).await;
    wait(&mut b, "B back to idle", |p| matches!(p, Phase::Idle | Phase::Error(_))).await;
}

#[tokio::test]
async fn cancelling_a_pairing_here_returns_to_idle_without_an_error() {
    let (a_cmd, mut a) = spawn(config("cancel-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("cancel-b", Os::Windows, 1920, 1080), Silent)
        .await
        .unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: false }).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle or error", |p| {
        matches!(p, Phase::Idle | Phase::Error(_))
    })
    .await;
}

#[tokio::test]
async fn unknown_device_cannot_prompt_unless_pairing_is_open() {
    let (a_cmd, mut a) = spawn(config("mac5", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (_b_cmd, b) = spawn(config("pc3", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let b_addr = b.borrow().address.unwrap();
    assert!(!b.borrow().pairing_open, "closed by default");
    a_cmd
        .send(Command::Connect {
            address: b_addr,
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    wait(&mut a, "A refused", |p| matches!(p, Phase::Error(_))).await;
    assert_eq!(b.borrow().phase, Phase::Idle, "B never showed a code");
}

#[tokio::test]
async fn declined_pairings_never_lock_the_open_window() {
    let (a_cmd, mut a) = spawn(config("mac4", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("pc4", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let b_addr = b.borrow().address.unwrap();
    let dial = || Command::Connect {
        address: b_addr,
        side: Some(Side::Right),
        expect: None,
    };
    for _ in 0..3 {
        let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
        a_cmd.send(Command::Answer { code, matches: true }).unwrap();
        b_cmd.send(Command::Answer { code, matches: false }).unwrap();
        wait(&mut a, "A error", |p| matches!(p, Phase::Error(_))).await;
        wait(&mut b, "B declined", |p| matches!(p, Phase::Idle | Phase::Error(_))).await;
    }
    // Saying no is not an attack (the backoff for a broken protocol is a unit test): the real device may try again.
    assert!(b.borrow().pairing_open);
    a_cmd.send(dial()).unwrap();
    wait(&mut b, "B code again", |p| matches!(p, Phase::Pairing { .. })).await;
}

/// A platform whose first `swallow(false)` blocks its thread, standing in for a session
/// that is mid-cleanup (and so cannot be aborted) when the user disconnects.
#[derive(Clone)]
struct Slow {
    /// Set once the blocking call has been taken by whichever thread got there first.
    taken: Arc<AtomicBool>,
    /// Set when that call began.
    stalled: Arc<AtomicBool>,
    /// Set by the test to let that call return.
    go: Arc<AtomicBool>,
    /// Set once the cleanup that was blocked has finished.
    released: Arc<AtomicBool>,
}

impl Clipboard for Slow {}

impl Platform for Slow {
    fn swallow(&self, on: bool) {
        if !on && !self.taken.swap(true, Ordering::SeqCst) {
            self.stalled.store(true, Ordering::SeqCst);
            let began = std::time::Instant::now();
            while !self.go.load(Ordering::SeqCst) && began.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    fn inject(&self, action: Inject) {
        // The cleanup's last step: the session is about to report how it ended.
        if action == Inject::ReleaseAll && self.stalled.load(Ordering::SeqCst) {
            self.released.store(true, Ordering::SeqCst);
        }
    }
}

/// Opens pairing on `b`, has `a` dial it and waits until both show the pairing code; returns the code
/// (the same on both screens).
async fn start_pairing(
    a_cmd: &tokio::sync::mpsc::UnboundedSender<Command>,
    a: &mut watch::Receiver<AppState>,
    b_cmd: &tokio::sync::mpsc::UnboundedSender<Command>,
    b: &mut watch::Receiver<AppState>,
) -> u32 {
    let b_addr = b.borrow().address.expect("B is listening");
    b_cmd.send(Command::AllowPairing(true)).unwrap();
    a_cmd
        .send(Command::Connect {
            address: b_addr,
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    let (pa, pb) = (
        wait(a, "A pairing", |p| matches!(p, Phase::Pairing { .. })).await.phase,
        wait(b, "B pairing", |p| matches!(p, Phase::Pairing { .. })).await.phase,
    );
    let (Phase::Pairing { code: ca, .. }, Phase::Pairing { code: cb, .. }) = (pa, pb) else {
        unreachable!()
    };
    assert_eq!(ca, cb, "both screens show the same code");
    ca
}

/// Pairs `a` (dialing) with `b` (listening) and waits until both are connected.
async fn connect_pair(
    a_cmd: &tokio::sync::mpsc::UnboundedSender<Command>,
    a: &mut watch::Receiver<AppState>,
    b_cmd: &tokio::sync::mpsc::UnboundedSender<Command>,
    b: &mut watch::Receiver<AppState>,
) {
    let code = start_pairing(a_cmd, a, b_cmd, b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    wait(a, "A connected", |p| matches!(p, Phase::Connected { .. })).await;
    wait(b, "B connected", |p| matches!(p, Phase::Connected { .. })).await;
}

/// The store folder of the device `name` (see [`config`]), without wiping it. It is removed when
/// the test ends.
fn id_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("overdesk-ctl-{name}-{}", std::process::id()));
    remove_when_test_ends(&dir);
    dir
}

/// The id a device announces and is pinned under, read from its store folder. On the blocking pool:
/// opening a store can take seconds (the keychain), and these tests run both controllers on one thread, so
/// holding it past the link's idle timeout would drop the very links being tested.
async fn id_of(name: &str) -> PeerId {
    let dir = id_dir(name);
    tokio::task::spawn_blocking(move || peer_id(&Store::open(&dir).unwrap().identity().unwrap().fingerprint()))
        .await
        .unwrap()
}

#[tokio::test]
async fn expecting_a_device_that_is_not_pinned_errors_and_never_pairs() {
    let (a_cmd, mut a) = spawn(config("exp-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, b) = spawn(config("exp-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let b_addr = b.borrow().address.unwrap();
    // Pairing is open on B, so the old behavior would have fallen back to a code prompt.
    b_cmd.send(Command::AllowPairing(true)).unwrap();
    a_cmd
        .send(Command::Connect {
            address: b_addr,
            side: Some(Side::Right),
            expect: Some(PeerId([7; 16])),
        })
        .unwrap();
    let got = wait(&mut a, "A error", |p| matches!(p, Phase::Error(_))).await;
    let unpaired = "This computer isn't paired with that one. Pair them first.";
    assert_eq!(got.phase, Phase::Error(unpaired.into()));
    // A round-trip on B (its command loop has handled everything sent so far) instead of a wait.
    b_cmd.send(Command::AllowPairing(false)).unwrap();
    b.clone().wait_for(|s| !s.pairing_open).await.unwrap();
    assert!(!matches!(b.borrow().phase, Phase::Pairing { .. }), "B never prompts");
    let (a_dir, b_dir) = (id_dir("exp-a"), id_dir("exp-b"));
    assert!(Store::open(&a_dir).unwrap().pins().unwrap().is_empty(), "A never pairs");
    assert!(Store::open(&b_dir).unwrap().pins().unwrap().is_empty(), "B never pairs");
}

#[tokio::test]
async fn expecting_the_pinned_device_reconnects() {
    let (a_cmd, mut a) = spawn(config("rec-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("rec-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: Some(Side::Right),
            expect: Some(id_of("rec-b").await),
        })
        .unwrap();
    wait(&mut a, "A reconnected", |p| matches!(p, Phase::Connected { .. })).await;
}

#[tokio::test]
async fn a_typed_address_reaches_a_paired_device_with_pairing_closed() {
    let (a_cmd, mut a) = spawn(config("typ-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("typ-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    b_cmd.send(Command::AllowPairing(false)).unwrap();
    // No device in mind: the dial must find the pairing's key itself, as B shows strangers a stand-in.
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    wait(&mut a, "A reconnected", |p| matches!(p, Phase::Connected { .. })).await;
}

#[tokio::test]
async fn forgetting_a_computer_ends_the_session_and_removes_its_pin() {
    let (a_cmd, mut a) = spawn(config("fg-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("fg-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let dir = id_dir("fg-a");
    // Off the runtime thread: blocking it here (opening a store can touch the keychain) stalls both live links.
    let d = dir.clone();
    let pins = tokio::task::spawn_blocking(move || Store::open(&d).unwrap().pins().unwrap().len())
        .await
        .unwrap();
    assert_eq!(pins, 1);
    // A stranger is a stale click: the session carries on and the pin stays.
    a_cmd.send(Command::Forget(PeerId([9; 16]))).unwrap();
    a_cmd.send(Command::Forget(id_of("fg-b").await)).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    // B is told it was forgotten: it unpins A and says so, instead of showing a lost link.
    let sb = wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    assert_eq!(
        sb.notice.as_deref(),
        Some("fg-a forgot this computer. Pair again to reconnect.")
    );
    assert!(sb.paired.is_empty(), "B no longer lists A as paired");
    let b_dir = id_dir("fg-b");
    assert!(Store::open(&b_dir).unwrap().pins().unwrap().is_empty());
    // The files follow the command without holding the controller, which lists A as unpaired last.
    a.wait_for(|s| s.paired.is_empty()).await.unwrap();
    assert!(Store::open(&dir).unwrap().pins().unwrap().is_empty());
    let nearby_paired = a.borrow().nearby.iter().any(|d| d.paired);
    assert!(!nearby_paired);
}

#[tokio::test]
async fn forgetting_a_computer_mid_dial_aborts_the_attempt() {
    let (a_cmd, mut a) = spawn(config("fd-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("fd-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    let addr = b.borrow().address.unwrap();
    a_cmd
        .send(Command::Connect {
            address: addr,
            side: Some(Side::Right),
            expect: Some(id_of("fd-b").await),
        })
        .unwrap();
    a_cmd.send(Command::Forget(id_of("fd-b").await)).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    // A round-trip: the controller has handled both commands before `pairing_open` flips.
    a_cmd.send(Command::AllowPairing(true)).unwrap();
    a.wait_for(|s| s.pairing_open).await.unwrap();
    assert_eq!(
        a.borrow().phase,
        Phase::Idle,
        "a forgotten device never connects or errors"
    );
    a.wait_for(|s| s.paired.is_empty()).await.unwrap();
    // The state can show the change a moment before the controller's blocking pool has written the file.
    wait_for("the pin gone on disk", || {
        Store::open(id_dir("fd-a")).unwrap().pins().unwrap().is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_forgotten_computer_dialing_in_is_refused() {
    let (a_cmd, mut a) = spawn(config("fi-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("fi-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    b_cmd.send(Command::Forget(id_of("fi-a").await)).unwrap();
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    let addr = b.borrow().address.unwrap();
    a_cmd
        .send(Command::Connect {
            address: addr,
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    // The refusal is definite: A's dial ends in an error instead of a code prompt or a session.
    wait(&mut a, "A refused", |p| matches!(p, Phase::Error(_))).await;
    assert!(!matches!(
        b.borrow().phase,
        Phase::Connected { .. } | Phase::Pairing { .. }
    ));
}

#[tokio::test]
async fn a_typed_address_that_turns_this_computer_away_says_what_to_do() {
    let (a_cmd, mut a) = spawn(config("date-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("date-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    b_cmd.send(Command::AllowPairing(false)).unwrap();
    // To A, a B that forgot it while they were apart looks as one whose clock is wrong: it answers as a stranger.
    b_cmd.send(Command::Forget(id_of("date-a").await)).unwrap();
    b.wait_for(|s| s.paired.is_empty()).await.unwrap();
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: None,
            expect: None,
        })
        .unwrap();
    let refused = wait(&mut a, "A refused", |p| matches!(p, Phase::Error(_))).await;
    let front = "Bring Overdesk's window to the front on the other computer, then try again.";
    assert_eq!(
        refused.phase,
        Phase::Error(format!(
            "{front} If the two computers are already paired, check that the date is right on both."
        ))
    );
    // With no pairing there is no date to check: the plain advice for a new computer.
    let (c_cmd, mut c) = spawn(config("date-c", Os::MacOs, 1440, 900), Silent).await.unwrap();
    c_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: None,
            expect: None,
        })
        .unwrap();
    let refused = wait(&mut c, "C refused", |p| matches!(p, Phase::Error(_))).await;
    assert_eq!(refused.phase, Phase::Error(front.into()));
}

#[tokio::test]
async fn probes_and_half_open_dials_leave_the_target_idle() {
    let (_cmd, t) = spawn(config("probe-target", Os::Linux, 1280, 720), Silent)
        .await
        .unwrap();
    let addr: SocketAddrV4 = t.borrow().address.unwrap();
    // Raw garbage on the listening port.
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.send_to(&[0xC0; 1200], addr).unwrap();
    // Dials that are cut off at every stage of setup.
    let stranger = Arc::new(Node::bind(&Identity::generate().unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap());
    for ms in 0..25u64 {
        let (n, h) = (
            stranger.clone(),
            tokio::spawn({
                let n = stranger.clone();
                async move {
                    let _ = n.connect(addr).await;
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(ms)).await;
        h.abort();
        drop(n);
    }
    // A real stranger dials after the junk and is refused (pairing is closed): once that refusal
    // reached it, the junk before it has been dealt with too.
    let (d_cmd, mut d) = spawn(config("probe-dialer", Os::Windows, 1920, 1080), Silent)
        .await
        .unwrap();
    d_cmd
        .send(Command::Connect {
            address: addr,
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    wait(&mut d, "the marker dial refused", |p| matches!(p, Phase::Error(_))).await;
    assert_eq!(t.borrow().phase, Phase::Idle, "inbound setup failures stay silent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dying_session_cannot_overwrite_a_newer_attempt() {
    let slow = Slow {
        taken: Arc::new(AtomicBool::new(false)),
        stalled: Arc::new(AtomicBool::new(false)),
        go: Arc::new(AtomicBool::new(false)),
        released: Arc::new(AtomicBool::new(false)),
    };
    let (a_cmd, mut a) = spawn(config("gen-a", Os::MacOs, 1440, 900), slow.clone())
        .await
        .unwrap();
    let (b_cmd, mut b) = spawn(config("gen-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;

    // B leaves; A's session starts its (blocking) cleanup and can no longer be aborted.
    b_cmd.send(Command::Disconnect).unwrap();
    let began = tokio::time::Instant::now();
    while !slow.stalled.load(Ordering::SeqCst) {
        assert!(began.elapsed() < Duration::from_secs(10), "A's session never ended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    // A newer attempt, while the old session is still stuck in its cleanup.
    let (c_cmd, mut c) = spawn(config("gen-c", Os::Linux, 1280, 720), Silent).await.unwrap();
    start_pairing(&a_cmd, &mut a, &c_cmd, &mut c).await;
    // The cleanup returns, the old session reports its end, and a command sent after that is
    // answered: the end has been handled by then.
    slow.go.store(true, Ordering::SeqCst);
    while !slow.released.load(Ordering::SeqCst) {
        assert!(began.elapsed() < Duration::from_secs(10), "the cleanup never returned");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    a_cmd.send(Command::AllowPairing(true)).unwrap();
    a.wait_for(|s| s.pairing_open).await.unwrap();
    let phase = a.borrow().phase.clone();
    assert!(
        matches!(phase, Phase::Pairing { .. }),
        "the old session's end is ignored: {phase:?}"
    );
}

#[tokio::test]
async fn dialing_out_keeps_the_users_pairing_window_open() {
    let (a_cmd, mut a) = spawn(config("win-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("win-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    a_cmd.send(Command::AllowPairing(true)).unwrap();
    a.wait_for(|s| s.pairing_open).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    assert!(a.borrow().pairing_open, "A dialed, so its own window stays open");
    assert!(!b.borrow().pairing_open, "B paired inbound, so its window closes");
}

#[tokio::test]
async fn connect_while_connected_leaves_the_session_alone() {
    let (a_cmd, mut a) = spawn(config("busy-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("busy-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let addr = b.borrow().address.unwrap();
    a_cmd
        .send(Command::Connect {
            address: addr,
            side: Some(Side::Left),
            expect: None,
        })
        .unwrap();
    // The live session's screen must survive a stray Connect. Commands are handled in order, so
    // once the one sent after it has taken effect, the Connect has been dealt with.
    a_cmd.send(Command::AllowPairing(true)).unwrap();
    a.wait_for(|s| s.pairing_open).await.unwrap();
    assert!(
        matches!(a.borrow().phase, Phase::Connected { .. }),
        "{:?}",
        a.borrow().phase
    );
}

/// A platform whose session panics as soon as it starts, and which records the cleanup.
#[derive(Clone, Default)]
struct Panicky {
    released: Arc<AtomicBool>,
}

impl Clipboard for Panicky {}

impl Platform for Panicky {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, action: Inject) {
        if action == Inject::ReleaseAll {
            self.released.store(true, Ordering::SeqCst);
        }
    }
    fn set_move_filter(&self, monitors: Option<&[overdesk_core::Rect]>) {
        // Only the session's start sets a filter; the cleanup withdraws it and must not panic.
        assert!(monitors.is_none(), "simulated bug in the session");
    }
}

#[tokio::test]
async fn a_panicking_session_shows_an_error_and_hands_input_back() {
    let p = Panicky::default();
    let (a_cmd, mut a) = spawn(config("pan-a", Os::MacOs, 1440, 900), p.clone()).await.unwrap();
    let (b_cmd, mut b) = spawn(config("pan-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    wait(&mut a, "A error", |p| matches!(p, Phase::Error(_))).await;
    assert!(p.released.load(Ordering::SeqCst), "held input was released");
}

#[tokio::test]
async fn an_answer_to_an_old_code_is_ignored() {
    let (a_cmd, mut a) = spawn(config("stale-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("stale-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    let b_addr = b.borrow().address.unwrap();
    b_cmd.send(Command::AllowPairing(true)).unwrap();
    a_cmd
        .send(Command::Connect {
            address: b_addr,
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    let Phase::Pairing { code, .. } = wait(&mut a, "A code", |p| matches!(p, Phase::Pairing { .. }))
        .await
        .phase
    else {
        unreachable!()
    };
    wait(&mut b, "B code", |p| matches!(p, Phase::Pairing { .. })).await;
    // A click that belonged to another prompt does nothing.
    a_cmd
        .send(Command::Answer {
            code: (code + 1) % 1_000_000,
            matches: false,
        })
        .unwrap();
    // Were it taken for the answer, the pairing would end here and the real answers below fail.
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    wait(&mut a, "A connected", |p| matches!(p, Phase::Connected { .. })).await;
}

#[tokio::test]
async fn dismissing_an_error_does_not_switch_off_reconnecting() {
    // Dialing a port nobody listens on ends on an error screen; Disconnect dismisses it.
    let (a_cmd, mut a) = spawn(config("dis-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    a_cmd
        .send(Command::Connect {
            address: "127.0.0.1:9".parse().unwrap(),
            side: Some(Side::Right),
            expect: None,
        })
        .unwrap();
    wait(&mut a, "A error", |p| matches!(p, Phase::Error(_))).await;
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
}

#[tokio::test]
async fn a_paired_device_that_is_not_nearby_is_listed_and_can_be_forgotten() {
    let cfg = config("pl-a", Os::MacOs, 1440, 900);
    // Paired in an earlier run; nothing is on the network (discovery is off).
    let fp = [7u8; 32];
    Store::open(&cfg.store_dir).unwrap().pin(fp).unwrap();
    let id = peer_id(&fp);
    let (cmd, a) = spawn(cfg, Silent).await.unwrap();
    let listed = a.borrow().paired.clone();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, listed[0].online), (id, false));
    assert_eq!(listed[0].name, "A paired computer", "unnamed until heard");
    drop(cmd);
    // A saved name (control characters stripped on the way in) names it at the next start.
    let dir = id_dir("pl-a");
    std::fs::write(
        dir.join("peers.txt"),
        format!("{}\tOffice\u{7} PC\t\t\nnot a line\n", id.to_hex()),
    )
    .unwrap();
    let (cmd, mut a) = spawn(again("pl-a"), Silent).await.unwrap();
    assert_eq!(a.borrow().paired[0].name, "Office PC");
    cmd.send(Command::Forget(id)).unwrap();
    tokio::time::timeout(Duration::from_secs(10), a.wait_for(|s| s.paired.is_empty()))
        .await
        .expect("forgotten in time")
        .unwrap();
    let saved = std::fs::read_to_string(dir.join("peers.txt")).unwrap_or_default();
    assert!(!saved.contains("Office"), "its name is deleted with it: {saved:?}");
}

/// A configuration for a device whose store folder already exists (a restart).
fn again(name: &str) -> Config {
    Config {
        store_dir: id_dir(name),
        listen: "127.0.0.1:0".parse().unwrap(),
        discovery: false,
        admit: None,
        me: Me::new(name, Os::MacOs, 1440, 900),
    }
}

#[tokio::test]
async fn a_paired_computers_name_is_saved_and_survives_a_restart() {
    let (a_cmd, mut a) = spawn(config("nm-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("nm-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a.wait_for(|s| s.paired.iter().any(|p| p.name == "nm-b")).await.unwrap(); // saved before shown
    drop(a_cmd);
    let (_cmd, a) = spawn(again("nm-a"), Silent).await.unwrap();
    let listed = a.borrow().paired.clone();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, listed[0].name.as_str()), (id_of("nm-b").await, "nm-b"));
}

#[tokio::test]
async fn a_display_change_reaches_the_peer_at_the_next_session() {
    // The display's size changes between sessions.
    let display = Display::new(1440, 900);
    let width = display.width.clone();
    let (a_cmd, mut a) = spawn(config("rs-a", Os::MacOs, 1, 1), display).await.unwrap();
    let (b_cmd, mut b) = spawn(config("rs-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let mine = |s: &AppState| s.desk.as_ref().map(|d| d.me.monitors[0].w);
    assert_eq!(mine(&a.borrow()), Some(1440), "not the 1 pixel it started with");
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    width.store(1000, Ordering::SeqCst);
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: Some(Side::Right),
            expect: Some(id_of("rs-b").await),
        })
        .unwrap();
    wait(&mut a, "A reconnected", |p| matches!(p, Phase::Connected { .. })).await;
    assert_eq!(mine(&a.borrow()), Some(1000));
    let wb = wait(&mut b, "B reconnected", |p| matches!(p, Phase::Connected { .. })).await;
    assert_eq!(
        wb.desk.as_ref().and_then(|d| d.other.as_ref()).map(|o| o.monitors[0].w),
        Some(1000),
        "B sees the new size"
    );
}

#[tokio::test]
async fn a_session_at_a_typed_address_comes_back_by_itself_with_no_announcements() {
    let (da, db) = (Display::new(1440, 900), Display::new(1920, 1080));
    let (wa, wb) = (da.width.clone(), db.width.clone());
    let (a_cmd, mut a) = spawn(config("addr-a", Os::MacOs, 1, 1), da).await.unwrap();
    let (b_cmd, mut b) = spawn(config("addr-b", Os::Windows, 1, 1), db).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let sees = |w| {
        move |s: &AppState| {
            let other = s.desk.as_ref().and_then(|d| d.other.as_ref());
            matches!(s.phase, Phase::Connected { .. }) && other.is_some_and(|o| o.monitors[0].w == w)
        }
    };
    let back = async |rx: &mut watch::Receiver<AppState>, w, what: &str| {
        let waited = tokio::time::timeout(Duration::from_secs(30), rx.wait_for(sees(w))).await;
        waited.expect(what).unwrap();
    };
    // The dialer ends the session itself, to announce its new display.
    wa.store(1000, Ordering::SeqCst);
    back(&mut b, 1000, "back after the dialer's display changed").await;
    // The other side ends it, which the dialer sees as a lost link; only the dialer has an address.
    wb.store(1200, Ordering::SeqCst);
    back(&mut a, 1200, "back after the link was lost").await;
}

#[tokio::test]
async fn a_command_that_changes_nothing_publishes_nothing() {
    let (cmd, mut rx) = spawn(config("quiet", Os::Linux, 800, 600), Silent).await.unwrap();
    rx.mark_unchanged();
    // No notice to dismiss and pairing already closed: neither may wake the UI.
    cmd.send(Command::DismissNotice).unwrap();
    cmd.send(Command::AllowPairing(false)).unwrap();
    // Dropping the command sender ends the controller after it has handled both commands, in order:
    // `changed` then fails only if nothing was published before the state itself went away.
    drop(cmd);
    let ended = tokio::time::timeout(Duration::from_secs(10), rx.changed()).await;
    assert!(
        matches!(ended, Ok(Err(_))),
        "nothing changed, nothing published: {ended:?}"
    );
}

/// An admit hook that turns every peer away with `0`.
struct Refuse(CloseReason);

impl Admit for Refuse {
    fn admit<'a>(&'a self, _: &'a mut Link, _: &'a PeerHello, _: &'a Fingerprint) -> AdmitFuture<'a> {
        Box::pin(async move { Err(self.0) })
    }
}

#[tokio::test]
async fn a_peer_the_admit_hook_refuses_gets_an_error_and_this_side_a_notice() {
    let mut cfg = config("adm-b", Os::Windows, 1920, 1080);
    cfg.admit = Some(Arc::new(Refuse(CloseReason::NeedsPro)));
    let (a_cmd, mut a) = spawn(config("adm-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(cfg, Silent).await.unwrap();
    let code = start_pairing(&a_cmd, &mut a, &b_cmd, &mut b).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    // A either hears the refusal during setup (an error) or finishes setup first and loses the link.
    let sa = wait(&mut a, "A refused", |p| {
        matches!(p, Phase::Error(_) | Phase::Lost { .. })
    })
    .await;
    assert!(
        match &sa.phase {
            Phase::Error(e) => e == "Connecting to that device needs Overdesk Pro.",
            other => matches!(other, Phase::Lost { .. }),
        },
        "{:?}",
        sa.phase
    );
    let sb = b.wait_for(|s| s.notice.is_some()).await.map(|s| s.clone()).unwrap();
    assert_eq!(
        sb.notice.as_deref(),
        Some("A computer without Overdesk Pro tried to connect to this computer.")
    );
    assert_eq!(sb.phase, Phase::Idle);
}

/// A platform whose captured input the test feeds, and which remembers what was injected.
#[derive(Clone, Default)]
struct Fed {
    /// The sender for the capture stream of the current session.
    feed: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<Captured>>>>,
    /// Everything injected.
    log: Arc<std::sync::Mutex<Vec<Inject>>>,
}

impl Clipboard for Fed {}

impl Platform for Fed {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, action: Inject) {
        self.log.lock().unwrap().push(action);
    }
    fn capture(&self) -> tokio::sync::mpsc::UnboundedReceiver<Captured> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *self.feed.lock().unwrap() = Some(tx);
        rx
    }
}

#[tokio::test]
async fn pushing_past_the_edge_shows_the_mode_on_both_screens() {
    let (a_plat, b_plat) = (Fed::default(), Fed::default());
    let (a_cmd, mut a) = spawn(config("mode-a", Os::MacOs, 1440, 900), a_plat.clone())
        .await
        .unwrap();
    let (b_cmd, mut b) = spawn(config("mode-b", Os::Windows, 1920, 1080), b_plat.clone())
        .await
        .unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let mode = |p: &Phase, m| matches!(p, Phase::Connected { mode, .. } if *mode == m);
    let feed = a_plat.feed.lock().unwrap().clone().expect("the session captures input");
    feed.send(Captured::Moved {
        dx: 5,
        dy: 0,
        x: 1439,
        y: 450,
    })
    .unwrap();
    wait(&mut a, "A driving", |p| mode(p, Mode::Driving)).await;
    wait(&mut b, "B driven", |p| mode(p, Mode::Driven)).await;
    assert!(
        b_plat.log.lock().unwrap().contains(&Inject::Move { x: 4, y: 450 }),
        "B got the entry point"
    );
}

#[tokio::test]
async fn a_peer_with_a_blank_name_is_shown_as_the_other_computer() {
    let mut blank = config("blank-b", Os::Windows, 1920, 1080);
    blank.me.name = "  ".into();
    let (a_cmd, mut a) = spawn(config("blank-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(blank, Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let desk = a.borrow().desk.clone().unwrap();
    assert!(
        matches!(&a.borrow().phase, Phase::Connected { peer, .. } if peer.name == "the other computer"),
        "{:?}",
        a.borrow().phase
    );
    assert_eq!(desk.other.unwrap().name, "the other computer");
}

#[tokio::test]
async fn connecting_to_a_paired_device_without_a_side_keeps_the_side_it_was_saved_with() {
    let (a_cmd, mut a) = spawn(config("side-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("side-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let b_id = id_of("side-b").await;
    let redial = |side| Command::Connect {
        address: b.borrow().address.unwrap(),
        side,
        expect: Some(b_id),
    };
    // Reconnect once with the peer's screen on the left, which is then what is saved.
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    a_cmd.send(redial(Some(Side::Left))).unwrap();
    let left = wait(&mut a, "A on the left", |p| matches!(p, Phase::Connected { .. })).await;
    let desk = left.desk.unwrap();
    assert!(
        x_of(&desk.other.unwrap()) < x_of(&desk.me),
        "the peer's screen is on the left"
    );
    let peers = id_dir("side-a").join("peers.txt");
    for _ in 0..200 {
        if std::fs::read_to_string(&peers).is_ok_and(|t| t.contains(":left:")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let typed = Command::Connect {
        address: b.borrow().address.unwrap(),
        side: None,
        expect: None,
    };
    for (how, connect) in [("picked from the list", redial(None)), ("by a typed address", typed)] {
        a_cmd.send(Command::Disconnect).unwrap();
        wait(&mut a, "A idle again", |p| *p == Phase::Idle).await;
        a_cmd.send(connect).unwrap();
        let again = wait(&mut a, "A reconnected", |p| matches!(p, Phase::Connected { .. })).await;
        let desk = again.desk.unwrap();
        assert!(
            x_of(&desk.other.unwrap()) < x_of(&desk.me),
            "{how}, no side picked: the saved place, not the default right"
        );
    }
}

#[tokio::test]
async fn a_dial_with_no_side_and_no_device_in_mind_puts_the_peer_on_the_right() {
    let (a_cmd, mut a) = spawn(config("none-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("none-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    b_cmd.send(Command::AllowPairing(true)).unwrap();
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: None,
            expect: None,
        })
        .unwrap();
    let code = match wait(&mut a, "A pairing", |p| matches!(p, Phase::Pairing { .. }))
        .await
        .phase
    {
        Phase::Pairing { code, .. } => code,
        other => panic!("{other:?}"),
    };
    wait(&mut b, "B pairing", |p| matches!(p, Phase::Pairing { .. })).await;
    a_cmd.send(Command::Answer { code, matches: true }).unwrap();
    b_cmd.send(Command::Answer { code, matches: true }).unwrap();
    let desk = wait(&mut a, "A connected", |p| matches!(p, Phase::Connected { .. }))
        .await
        .desk
        .unwrap();
    assert!(
        x_of(&desk.other.unwrap()) > x_of(&desk.me),
        "the default side is the right"
    );
}

#[tokio::test]
async fn a_controller_that_cannot_open_its_folder_or_bind_its_port_says_so_instead_of_starting() {
    // A file where the settings folder should be.
    let blocked = config("blocked-store", Os::Linux, 1, 1);
    std::fs::write(&blocked.store_dir, b"not a folder").unwrap();
    let started = spawn(blocked, Silent).await;
    assert!(matches!(started, Err(StartError::Store(_))), "{:?}", started.err());
    // A port somebody else holds.
    let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let taken = Config {
        listen: held.local_addr().unwrap().to_string().parse().unwrap(),
        ..config("taken-port", Os::Linux, 1, 1)
    };
    let started = spawn(taken, Silent).await;
    assert!(matches!(started, Err(StartError::Bind(_))), "{:?}", started.err());
}

/// A loopback configuration with discovery on.
fn discovering(name: &str) -> Config {
    Config {
        discovery: true,
        ..config(name, Os::Linux, 1, 1)
    }
}

#[tokio::test]
#[ignore = "announces on the real LAN"]
async fn without_discovery_the_user_is_told_and_with_it_the_browser_is_freed_at_the_end() {
    // Someone else holds the process's one browser, so this controller cannot browse.
    let mdns = Mdns::start().expect("mDNS engine");
    let held = Browser::start(&mdns).expect("the first browser");
    let (commands, state) = spawn(discovering("no-browse"), Silent).await.unwrap();
    assert_eq!(
        state.borrow().notice.as_deref(),
        Some("Couldn't look for other computers on your network. You can still type an address.")
    );
    assert!(state.borrow().nearby.is_empty());
    drop((commands, state));
    drop(held);
    // With the browser free, a controller browses, and gives it back when its UI is gone.
    let (commands, state) = spawn(discovering("browse"), Silent).await.unwrap();
    assert_eq!(state.borrow().notice, None, "discovery started");
    assert!(Browser::start(&mdns).is_err(), "the controller holds the browser");
    drop((commands, state));
    let mut freed = None;
    for _ in 0..200 {
        if let Ok(browser) = Browser::start(&mdns) {
            freed = Some(browser);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(freed.is_some(), "the browser is free again once the controller ended");
    drop(freed);
}

/// Waits until the published desk satisfies `ok`, and returns it.
async fn wait_desk(rx: &mut watch::Receiver<AppState>, what: &str, ok: impl Fn(&DeskView) -> bool) -> DeskView {
    let got = tokio::time::timeout(Duration::from_secs(10), async {
        rx.wait_for(|s| s.desk.as_ref().is_some_and(&ok))
            .await
            .map(|s| s.desk.clone())
    })
    .await;
    match got {
        Ok(Ok(Some(desk))) => desk,
        _ => panic!("timed out waiting for {what}; last: {:?}", rx.borrow().desk),
    }
}

/// Waits for `peers.txt` of the device `name` to contain `text`.
async fn saved_has(name: &str, text: &str) {
    let peers = id_dir(name).join("peers.txt");
    for _ in 0..200 {
        if std::fs::read_to_string(&peers).is_ok_and(|t| t.contains(text)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{name}: {text:?} never saved in {:?}", std::fs::read_to_string(&peers));
}

/// Where the other computer's first monitor is on the desk.
fn other_at(d: &DeskView) -> Option<Rect> {
    d.other.as_ref().map(|o| o.monitors[0])
}

#[tokio::test]
async fn either_computer_may_rearrange_and_both_show_and_save_it_and_a_reconnect_keeps_it() {
    let (a_cmd, mut a) = spawn(config("arr-a", Os::MacOs, 1440, 900), Silent).await.unwrap();
    let (b_cmd, mut b) = spawn(config("arr-b", Os::Windows, 1920, 1080), Silent).await.unwrap();
    connect_pair(&a_cmd, &mut a, &b_cmd, &mut b).await;
    let (a_id, b_id) = (id_of("arr-a").await, id_of("arr-b").await);
    let rect = |x, y, w, h| Rect { x, y, w, h };
    assert_eq!(
        other_at(&a.borrow().desk.clone().unwrap()),
        Some(rect(1440, 0, 1920, 1080))
    );

    // A puts B below its screen, 100 along. Both show it, each in its own frame, and both save it.
    let below = Placement {
        mine: 0,
        side: Edge::Below,
        theirs: 0,
        offset: 100,
    };
    a_cmd
        .send(Command::Arrange {
            peer: b_id,
            placement: below,
        })
        .unwrap();
    let on_a = wait_desk(&mut a, "A shows B below", |d| {
        other_at(d) == Some(rect(100, 900, 1920, 1080))
    })
    .await;
    let on_b = wait_desk(&mut b, "B shows A above", |d| {
        other_at(d) == Some(rect(-100, -900, 1440, 900))
    })
    .await;
    assert!(on_a.other.unwrap().online && on_b.other.unwrap().online);
    saved_has("arr-a", "0:below:0:100").await;
    saved_has("arr-b", "0:above:0:-100").await;

    // Then B moves A, and the later edit wins on both.
    let left = Placement {
        mine: 0,
        side: Edge::Left,
        theirs: 0,
        offset: 50,
    };
    b_cmd
        .send(Command::Arrange {
            peer: a_id,
            placement: left,
        })
        .unwrap();
    wait_desk(&mut a, "A shows B moved by B", |d| {
        other_at(d) == Some(rect(1440, -50, 1920, 1080))
    })
    .await;
    wait_desk(&mut b, "B shows A on its left", |d| {
        other_at(d) == Some(rect(-1440, 50, 1440, 900))
    })
    .await;
    saved_has("arr-a", "0:right:0:-50").await;

    // Nothing was handed back and forth: both settle on exactly that and stay there.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        other_at(&a.borrow().desk.clone().unwrap()),
        Some(rect(1440, -50, 1920, 1080))
    );
    assert_eq!(
        other_at(&b.borrow().desk.clone().unwrap()),
        Some(rect(-1440, 50, 1440, 900))
    );

    // Idle, the desk shows the computer last connected, dimmed, at the place it was left.
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle", |p| *p == Phase::Idle).await;
    let idle = wait_desk(&mut a, "A idle desk", |d| d.other.as_ref().is_some_and(|o| !o.online)).await;
    assert_eq!(other_at(&idle), Some(rect(1440, -50, 1920, 1080)));
    assert_eq!(
        idle.other.unwrap().placement,
        Some(Placement {
            mine: 0,
            side: Edge::Right,
            theirs: 0,
            offset: -50
        })
    );

    // Redialing with no side authors the saved place, not the default right.
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: None,
            expect: Some(b_id),
        })
        .unwrap();
    wait(&mut a, "A reconnected", |p| matches!(p, Phase::Connected { .. })).await;
    wait_desk(&mut a, "the saved place", |d| {
        other_at(d) == Some(rect(1440, -50, 1920, 1080))
    })
    .await;
    wait_desk(&mut b, "the saved place on B", |d| {
        other_at(d) == Some(rect(-1440, 50, 1440, 900))
    })
    .await;

    // B (which will be the listener) moves A while they are apart; A dials with its own saved place,
    // which B's first Desk would undo, and B's move is offered after it so it is what both end on.
    a_cmd.send(Command::Disconnect).unwrap();
    wait(&mut a, "A idle again", |p| *p == Phase::Idle).await;
    wait(&mut b, "B idle", |p| *p == Phase::Idle).await;
    let above = Placement {
        mine: 0,
        side: Edge::Above,
        theirs: 0,
        offset: 20,
    };
    b_cmd
        .send(Command::Arrange {
            peer: a_id,
            placement: above,
        })
        .unwrap();
    wait_desk(&mut b, "B draws A dimmed above", |d| {
        other_at(d) == Some(rect(20, -900, 1440, 900))
    })
    .await;
    assert!(!b.borrow().desk.as_ref().unwrap().other.as_ref().unwrap().online);
    a_cmd
        .send(Command::Connect {
            address: b.borrow().address.unwrap(),
            side: None,
            expect: Some(b_id),
        })
        .unwrap();
    wait_desk(&mut b, "B's offline move", |d| {
        d.other.as_ref().is_some_and(|o| o.online) && other_at(d) == Some(rect(20, -900, 1440, 900))
    })
    .await;
    wait_desk(&mut a, "A takes B's offline move", |d| {
        other_at(d) == Some(rect(-20, 900, 1920, 1080))
    })
    .await;
    saved_has("arr-a", "0:below:0:-20").await;
}
