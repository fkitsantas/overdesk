use super::*;
use crate::{Platform, Side};
use overdesk_proto::Os;

#[tokio::test]
async fn a_hung_reading_gives_the_fallback_and_is_never_joined_by_another() {
    let busy = Arc::new(tokio::sync::Mutex::new(()));
    let limit = Duration::from_millis(50);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    blocking_within(
        &busy,
        limit,
        move || {
            let _ = gate.recv();
        },
        (),
    )
    .await;
    // The first call still holds the pool thread: a second one falls back without running at all.
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = ran.clone();
    blocking_within(&busy, limit, move || flag.store(true, Ordering::SeqCst), ()).await;
    assert!(!ran.load(Ordering::SeqCst), "a second reading ran beside a hung one");
    release.send(()).unwrap();
    // Once the hung one returns, readings give real results again.
    let got = blocking_within(&busy, Duration::from_secs(5), || 1, 7).await;
    assert_eq!(got, 1);
}

#[test]
fn the_automatic_dial_alternates_and_the_error_text_is_shared() {
    assert!(super::super::good_turn(0) && !super::super::good_turn(1) && super::super::good_turn(2));
    let timed_out = DaemonError::Session(SessionError::TimedOut);
    assert_eq!(
        daemon_error_text(&timed_out),
        "The other computer didn't answer in time."
    );
    assert_eq!(
        daemon_error_text(&DaemonError::DeskJump),
        setup_text(&DaemonError::DeskJump)
    );
}

#[test]
fn this_sessions_display_size_replaces_the_starting_one() {
    let base = Me {
        name: "m".into(),
        os: Os::MacOs,
        width: 1,
        height: 2,
        features: 1 << 40,
    };
    let me = session_me(&base, Some((1440, 900)), Some("renamed".into()));
    assert_eq!((me.width, me.height, me.features & 1 << 40), (1440, 900, 1 << 40));
    assert_eq!((session_me(&base, None, None).width, base.width), (1, 1));
    assert_eq!(
        (
            me.name.as_str(),
            session_me(&base, None, Some(" ".into())).name.as_str()
        ),
        ("renamed", "m")
    );
}

#[test]
fn transport_errors_become_plain_advice() {
    let refused = |r| friendly(&NetError::Refused(r));
    assert!(refused(CloseReason::NotPaired).contains("to the front"));
    assert!(refused(CloseReason::Busy).contains("busy"));
    assert!(refused(CloseReason::NeedsPro).contains("Overdesk Pro"));
    assert_eq!(
        refused(CloseReason::PairingPaused),
        "The other computer isn't accepting pairing right now. Try again in a few minutes."
    );
    let lost = friendly(&NetError::Closed("timed out".into()));
    assert!(lost.contains("Couldn't reach") && !lost.contains("timed out"));
    assert_eq!(
        friendly(&NetError::Refused(CloseReason::Other)),
        lost,
        "an unknown reason is a generic failure"
    );
}

#[test]
fn every_refusal_has_its_own_sentence_and_none_echoes_the_peer() {
    let refused = |r| friendly(&NetError::Refused(r));
    assert_eq!(
        refused(CloseReason::HelloTimedOut),
        "The other computer didn't answer in time."
    );
    assert_eq!(refused(CloseReason::PairingFailed), "Pairing didn't work. Try again.");
    assert_eq!(
        friendly(&NetError::Untrusted),
        "This computer isn't paired with that one. Pair them first."
    );
    assert_eq!(
        friendly(&NetError::NotThePairedDevice),
        "That computer didn't recognise this connection. Check that the date is right on both computers. If you reach it through a port forward or a virtual machine, connect to its own address instead, or pair them again."
    );
}

#[test]
fn a_turned_away_peer_is_named_only_when_the_reason_is_known() {
    assert!(turned_away(CloseReason::NeedsPro, false).contains("without Overdesk Pro"));
    assert_eq!(turned_away(CloseReason::Busy, true), "A device was turned away.");
}

#[test]
fn an_old_or_new_or_unable_peer_is_named_with_the_computer_to_update() {
    let version = |ours, theirs| {
        DaemonError::Session(SessionError::VersionMismatch {
            ours,
            theirs,
            name: "Studio".into(),
        })
    };
    assert_eq!(setup_text(&version(2, 1)), "Update Overdesk on Studio, then try again.");
    assert_eq!(
        setup_text(&version(2, 3)),
        "Studio has a newer Overdesk. Update Overdesk on this computer, then try again."
    );
    let unable = DaemonError::NeedsUpdate { name: "Den".into() };
    assert_eq!(setup_text(&unable), "Update Overdesk on Den, then try again.");
    assert!(setup_text(&DaemonError::NeedsPro).starts_with("Couldn't connect"));
    assert!(setup_text(&DaemonError::DeskMismatch).starts_with("Couldn't connect"));
}

use crate::testing::{Display, Silent};
use overdesk_core::Rect;
use overdesk_net::pairing::peer_id;
use overdesk_net::store::Store;
use overdesk_net::transport::{Identity, Node};
use overdesk_proto::{Control, PROTOCOL_VERSION};
use tokio::sync::watch;

use super::super::model::AppState;

/// Two linked ends over loopback QUIC: `(dialer, listener)`.
async fn linked() -> (Link, Link) {
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a_node = Node::bind(&a, "127.0.0.1:0".parse().unwrap()).unwrap();
    a_node.set_gate(|_, _| true);
    let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
    b_node.set_gate(|_, _| true);
    let addr = b_node.local_addr().unwrap();
    let (a_link, b_link) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    (a_link.unwrap(), b_link.unwrap())
}

/// A [`Shared`] on a fresh folder, and a receiver of what it publishes.
fn shared(name: &str, platform: impl Platform) -> (Arc<Shared>, watch::Receiver<AppState>, std::path::PathBuf) {
    let dir = crate::testing::scratch(&format!("dial-{name}"));
    let store = Store::open(&dir).unwrap();
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me::new("me", Os::Linux, 1000, 800);
    let book = super::super::trust::PinBook::new(dir.clone(), Arc::new(store));
    let mut shared = Shared::new(
        dir.clone(),
        state,
        book,
        Ok(Default::default()),
        (me, PeerId([0xee; 16])),
        None,
        Arc::new(platform),
    );
    shared.vpn = || false;
    (Arc::new(shared), rx, dir)
}

/// [`shared`] before it is wrapped, for a test that sets a field first.
fn shared_raw(name: &str) -> (Shared, watch::Receiver<AppState>, std::path::PathBuf) {
    let (shared, rx, dir) = shared(name, Silent);
    (Arc::into_inner(shared).expect("nobody else holds it yet"), rx, dir)
}

/// What the other end of a dialed link does.
enum Peer {
    /// Nothing at all.
    Silent,
    /// Sends one message, then waits.
    Says(Control),
    /// Hangs up with this reason.
    HangsUp(CloseReason),
    /// Sends a `Hello` as a device of this OS and no more.
    Hello(Os),
    /// Sets up a session as an honest device of this OS.
    Establishes(Os),
}

/// Runs the far end of `link` as `peer` says; the `Hello` it heard, if it listened for one, and the link.
async fn far_end(mut far: Link, peer: Peer) -> (Option<Control>, Link) {
    let me = |os| Me::new("far", os, 100, 100);
    match peer {
        Peer::Silent => {}
        Peer::Says(c) => {
            far.trust(|_| true).unwrap();
            far.send_control(&c).await.unwrap();
        }
        Peer::HangsUp(why) => far.close(why),
        Peer::Hello(os) => {
            far.trust(|_| true).unwrap();
            let hello = Control::Hello {
                version: PROTOCOL_VERSION,
                peer: peer_id(&far.local_fingerprint()),
                name: "far".into(),
                os,
                width: 100,
                height: 100,
                features: overdesk_proto::FEATURE_ARRANGE,
            };
            far.send_control(&hello).await.unwrap();
            let list = vec![overdesk_proto::Rect::whole(100, 100)];
            far.send_control(&Control::Monitors { list }).await.unwrap();
            // What this side announced about itself, then the end of the link.
            let heard = far.recv_control().await.ok();
            far.close(CloseReason::Other);
            return (heard, far);
        }
        Peer::Establishes(os) => {
            let fp = far.peer_fingerprint();
            let session = establish(far, move |f| *f == fp, &me(os), Side::Left, None, vec![]).await;
            // The session owns the link; a failure (our side gave up) leaves nothing to keep.
            drop(session); // set up or not: the near end decides how it ends
            return (None, dummy_link().await);
        }
    }
    (None, far)
}

/// A link nobody uses, to give back where the real one moved into a session.
async fn dummy_link() -> Link {
    linked().await.0
}

/// [`attempt_on`] with a platform that does nothing.
async fn attempt(name: &str, direction: Direction, auto: Option<Auto>, peer: Peer) -> (AppState, Arc<Shared>) {
    let (state, shared, _) = attempt_on(name, Silent, direction, auto, peer).await;
    (state, shared)
}

/// Runs one attempt on `platform` over a link whose far end is pinned and does as `peer` says;
/// returns the state it ended with, the shared state and the `Hello` the far end heard, if it was asked to.
async fn attempt_on(
    name: &str,
    platform: impl Platform,
    direction: Direction,
    auto: Option<Auto>,
    peer: Peer,
) -> (AppState, Arc<Shared>, Option<Control>) {
    attempt_within(READ_TIMEOUT, name, platform, direction, auto, peer).await
}

/// How long a test lets a platform read take before the dial gives up on it, and how long the hung read lasts.
const SHORT_READ: Duration = Duration::from_millis(300);
const HUNG_READ: Duration = Duration::from_millis(800);

/// [`attempt_on`] with the dial waiting `read_timeout` for the platform's readings.
async fn attempt_within(
    read_timeout: Duration,
    name: &str,
    platform: impl Platform,
    direction: Direction,
    auto: Option<Auto>,
    peer: Peer,
) -> (AppState, Arc<Shared>, Option<Control>) {
    let (shared, rx, dir) = shared(name, platform);
    let (link, far) = linked().await;
    let their_fp = link.peer_fingerprint();
    shared.book.pin_blocking(their_fp, None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let expect = auto.as_ref().map(|_| peer_id(&their_fp));
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), auto).reading_within(read_timeout);
    let (_, (heard, _kept)) = tokio::join!(dial.run(Ok(link), Side::Right, direction, expect), far_end(far, peer));
    let state = rx.borrow().clone();
    let _ = std::fs::remove_dir_all(dir);
    (state, shared, heard)
}

fn auto(restore: Phase) -> Option<Auto> {
    Some(Auto {
        peer: PeerId([5; 16]),
        restore,
        stale: false,
        cycling: false,
    })
}

#[tokio::test]
async fn a_peer_that_never_says_hello_ends_each_kind_of_attempt_its_own_way() {
    let lost = Phase::Lost { peer: "x".into() };
    let (manual, quiet, silent) = tokio::join!(
        attempt("hello-manual", Direction::Outbound, None, Peer::Silent),
        attempt("hello-quiet", Direction::Inbound, None, Peer::Silent),
        attempt("hello-auto", Direction::Outbound, auto(lost.clone()), Peer::Silent),
    );
    assert_eq!(
        manual.0.phase,
        Phase::Error("The other computer didn't answer in time.".into())
    );
    // A paired computer that dialed in and stalled did nothing the user should read about.
    assert_eq!((quiet.0.phase, quiet.0.notice), (Phase::Idle, None));
    // An automatic dial goes back to where it was and leaves that computer alone for a while.
    assert_eq!(silent.0.phase, lost);
    assert_eq!(silent.1.strikes.relock().get(&PeerId([5; 16])), Some(&1));
    assert!(silent.1.retry_after.relock().contains_key(&PeerId([5; 16])));
}

#[tokio::test]
async fn a_peer_on_another_protocol_version_is_told_to_update() {
    let hello = |link: &Link| Control::Hello {
        version: PROTOCOL_VERSION + 1,
        peer: peer_id(&link.local_fingerprint()),
        name: "far".into(),
        os: Os::Linux,
        width: 100,
        height: 100,
        features: 0,
    };
    // The far end's own fingerprint is only known once linked, so build the message there.
    let (shared, rx, dir) = shared("version", Silent);
    let (link, mut far) = linked().await;
    let their_fp = link.peer_fingerprint();
    shared.book.pin_blocking(their_fp, None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    let message = hello(&far);
    tokio::join!(dial.run(Ok(link), Side::Right, Direction::Outbound, None), async {
        far.trust(|_| true).unwrap();
        far.send_control(&message).await.unwrap();
    });
    assert_eq!(
        rx.borrow().phase,
        Phase::Error("far has a newer Overdesk. Update Overdesk on this computer, then try again.".into())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_peer_whose_first_message_is_not_hello_fails_setup_quietly_or_loudly() {
    let not_hello = || Peer::Says(Control::Lease(vec![1]));
    let (manual, auto_dial, quiet) = tokio::join!(
        attempt("nohello-manual", Direction::Outbound, None, not_hello()),
        attempt("nohello-auto", Direction::Outbound, auto(Phase::Idle), not_hello()),
        attempt("nohello-quiet", Direction::Inbound, None, not_hello()),
    );
    assert_eq!(
        manual.0.phase,
        Phase::Error("Couldn't connect to the other computer. Try again.".into())
    );
    assert_eq!(auto_dial.0.phase, Phase::Idle);
    assert_eq!(auto_dial.1.strikes.relock().get(&PeerId([5; 16])), Some(&1));
    assert_eq!((quiet.0.phase, quiet.0.notice), (Phase::Idle, None));
}

#[tokio::test]
async fn a_peer_that_hangs_up_during_setup_is_heard_out() {
    let (state, _) = attempt("hangup", Direction::Outbound, None, Peer::HangsUp(CloseReason::Busy)).await;
    assert_eq!(
        state.phase,
        Phase::Error("The other computer is busy with another connection.".into())
    );
}

#[tokio::test]
async fn an_automatic_dial_that_meets_a_tv_stops_and_says_why_once() {
    let (state, shared) = attempt("tv", Direction::Outbound, auto(Phase::Idle), Peer::Hello(Os::Android)).await;
    assert_eq!(state.phase, Phase::Idle, "no error screen for an automatic dial");
    assert_eq!(
        state.notice.as_deref(),
        Some("That device needs Overdesk Pro, so Overdesk won't try again on its own.")
    );
    assert!(
        shared.left.relock().contains(&PeerId([5; 16])),
        "not redialed until the user asks"
    );
}

#[tokio::test]
async fn a_forget_during_setup_stops_the_connection_before_it_starts() {
    let (shared, rx, dir) = shared("forget-setup", Silent);
    let (link, far) = linked().await;
    let their_fp = link.peer_fingerprint();
    shared.book.pin_blocking(their_fp, None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    shared.book.revoke(peer_id(&their_fp)); // the user forgets the peer while the link is being set up
    tokio::join!(
        dial.run(Ok(link), Side::Right, Direction::Outbound, None),
        far_end(far, Peer::Establishes(Os::Windows))
    );
    // The Forget hides the peer from every reading at once, so setup meets a stranger (the real
    // Forget also aborts the attempt, which is why the user sees no failure): never a session.
    let state = rx.borrow().clone();
    assert!(!matches!(state.phase, Phase::Connected { .. }), "{:?}", state.phase);
    assert!(
        state.desk.is_some_and(|d| d.other.is_none()),
        "only this computer on the idle desk"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_display_that_cannot_be_read_in_time_announces_the_starting_size() {
    // A display that cannot be read in time.
    let hung = Display {
        delay: HUNG_READ,
        ..Display::new(1, 1)
    };
    let (_, _, heard) = attempt_within(
        SHORT_READ,
        "hung",
        hung,
        Direction::Outbound,
        None,
        Peer::Hello(Os::Windows),
    )
    .await;
    // Not the 1x1 the hung platform would say.
    assert!(
        matches!(
            heard,
            Some(Control::Hello {
                width: 1000,
                height: 800,
                ..
            })
        ),
        "{heard:?}"
    );
}

#[tokio::test]
async fn monitors_that_could_not_be_read_in_time_are_announced_once_they_can_be() {
    // The first reading is too late; the session's own readings find another size than was announced.
    let rig = Rig::default();
    rig.width.store(2000, Ordering::SeqCst);
    rig.slow_read.store(true, Ordering::SeqCst);
    let heard = Arc::default();
    let (_, rx, ended, _release) =
        held_session_hearing("late-display", rig, "far", SHORT_READ, Arc::clone(&heard)).await;
    tokio::select! {
        () = ended => panic!("the session ended instead of announcing the monitors"),
        () = announced(&heard, 2000) => {}
    }
    assert!(
        matches!(rx.borrow().phase, Phase::Connected { .. }),
        "the link stays up"
    );
}

/// Waits until the far end has heard of monitors that are `width` wide.
async fn announced(heard: &std::sync::Mutex<Vec<Control>>, width: u32) {
    let said = || {
        heard
            .lock()
            .unwrap()
            .iter()
            .any(|m| matches!(m, Control::Monitors { list } if list.first().is_some_and(|r| r.w == width)))
    };
    tokio::time::timeout(Duration::from_secs(20), crate::testing::wait_for("the monitors", said))
        .await
        .expect("announced");
}

#[tokio::test]
async fn a_device_name_that_comes_too_late_does_not_cost_the_display_that_was_read() {
    let rig = Rig::default();
    rig.width.store(2000, Ordering::SeqCst);
    *rig.on_name.lock().unwrap() = Some(Box::new(|| {
        std::thread::sleep(HUNG_READ);
    }));
    let (_, _, heard) = attempt_within(
        SHORT_READ,
        "late-name",
        rig,
        Direction::Outbound,
        None,
        Peer::Hello(Os::Windows),
    )
    .await;
    assert!(
        matches!(&heard, Some(Control::Hello { name, width: 2000, .. }) if name == "me"),
        "{heard:?}"
    );
}

/// What a test has run at a moment of its choosing.
type Hook = Box<dyn Fn() + Send>;

/// A platform a test steers: what it reads, what its input does and when its name is asked for.
#[derive(Clone, Default)]
struct Rig {
    /// Local input for the next session.
    capture: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<overdesk_platform::input::Captured>>>>,
    /// The clipboard's text.
    text: Arc<std::sync::Mutex<Option<String>>>,
    /// How many times the clipboard's text was read.
    reads: Arc<std::sync::atomic::AtomicUsize>,
    /// The clipboard's change counter.
    count: Arc<std::sync::atomic::AtomicI64>,
    /// How many times the move filter was withdrawn.
    withdrawn: Arc<std::sync::atomic::AtomicUsize>,
    /// Run when the device name is asked for, which is while a session is being set up.
    on_name: Arc<std::sync::Mutex<Option<Hook>>>,
    /// The name the device reports, if any.
    renamed: Option<String>,
    /// The display's width; 0 reads as the platform default.
    width: Arc<std::sync::atomic::AtomicU32>,
    /// Whether the next reading of the display comes too late for a session's setup.
    slow_read: Arc<std::sync::atomic::AtomicBool>,
    /// Whether asking for the device name panics.
    name_panics: bool,
}

impl Rig {
    /// Waits until the clipboard was read more than `before` times.
    async fn read_after(&self, before: usize) {
        for _ in 0..1000 {
            if self.reads.load(Ordering::SeqCst) > before {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the clipboard was not read again");
    }
    /// Copies `text`.
    fn copy(&self, text: &str) {
        *self.text.lock().unwrap() = Some(text.into());
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

impl crate::Clipboard for Rig {
    fn try_clipboard_text(&self) -> Option<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Some(self.text.lock().unwrap().clone())
    }
    fn clipboard_change_count(&self) -> Option<i64> {
        Some(self.count.load(Ordering::SeqCst))
    }
}

impl Platform for Rig {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: overdesk_core::engine::Inject) {}
    fn set_move_filter(&self, monitors: Option<&[overdesk_core::Rect]>) {
        if monitors.is_none() {
            self.withdrawn.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn capture(&self) -> tokio::sync::mpsc::UnboundedReceiver<overdesk_platform::input::Captured> {
        self.capture
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1)
    }
    fn display_size(&self) -> Option<(u32, u32)> {
        if self.slow_read.swap(false, Ordering::SeqCst) {
            std::thread::sleep(HUNG_READ);
        }
        Some((self.width.load(Ordering::SeqCst), 800)).filter(|(w, _)| *w > 0)
    }
    fn device_name(&self) -> Option<String> {
        assert!(!self.name_panics, "the OS call blew up");
        if let Some(hook) = &*self.on_name.lock().unwrap() {
            hook();
        }
        self.renamed.clone()
    }
}

/// The far end of a session named `name` that sets it up and keeps it until `release` is sent
/// (for good if it is only dropped).
/// Every control message it receives meanwhile is added to `heard`.
async fn hold(
    far: Link,
    name: &str,
    release: tokio::sync::oneshot::Receiver<()>,
    heard: Arc<std::sync::Mutex<Vec<Control>>>,
) {
    let fp = far.peer_fingerprint();
    let me = Me::new(name, Os::Windows, 100, 100);
    let mut session = establish(far, move |f| *f == fp, &me, Side::Left, None, vec![])
        .await
        .ok();
    let mut release = std::pin::pin!(release);
    loop {
        let next = async {
            match &mut session {
                Some(s) => s.rx.recv_control().await.ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = &mut release => {
                if r.is_err() {
                    std::future::pending::<()>().await;
                }
                return;
            }
            msg = next => match msg {
                Some(msg) => heard.lock().unwrap().push(msg),
                None => session = None,
            },
        }
    }
}

/// An attempt on `rig` against a far end that keeps its session: the shared state, what it
/// publishes, and a future that finishes when the attempt does.
async fn held_session(name: &str, rig: Rig) -> (Arc<Shared>, watch::Receiver<AppState>, impl Future<Output = ()>) {
    let (shared, rx, ended, _release) = held_session_as(name, rig, "far", READ_TIMEOUT).await;
    (shared, rx, ended)
}

/// [`held_session`] with the far end named `far_name`, and a sender that makes it let the session go.
async fn held_session_as(
    name: &str,
    rig: Rig,
    far_name: &str,
    read_timeout: Duration,
) -> (
    Arc<Shared>,
    watch::Receiver<AppState>,
    impl Future<Output = ()>,
    tokio::sync::oneshot::Sender<()>,
) {
    held_session_hearing(name, rig, far_name, read_timeout, Arc::default()).await
}

/// [`held_session_as`] with what the far end receives collected in `heard`.
async fn held_session_hearing(
    name: &str,
    rig: Rig,
    far_name: &str,
    read_timeout: Duration,
    heard: Arc<std::sync::Mutex<Vec<Control>>>,
) -> (
    Arc<Shared>,
    watch::Receiver<AppState>,
    impl Future<Output = ()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (shared, rx, _dir) = shared(name, rig);
    let (release, released) = tokio::sync::oneshot::channel();
    let far_name = far_name.to_owned();
    let (link, far) = linked().await;
    shared.book.pin_blocking(link.peer_fingerprint(), None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None).reading_within(read_timeout);
    let ended = async move {
        let mut run = std::pin::pin!(dial.run(Ok(link), Side::Right, Direction::Outbound, None));
        tokio::select! {
            () = &mut run => {}
            // The far end let the session go; the attempt still has to see it end.
            () = hold(far, &far_name, released, heard) => run.await,
        }
    };
    (shared, rx, ended, release)
}

/// Waits up to ten seconds for `ok` of the published state.
async fn until(rx: &mut watch::Receiver<AppState>, what: &str, ok: impl FnMut(&AppState) -> bool) {
    tokio::time::timeout(Duration::from_secs(10), rx.wait_for(ok))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap();
}

#[tokio::test]
async fn a_device_name_that_cannot_be_read_announces_the_starting_name() {
    let rig = Rig {
        name_panics: true,
        ..Rig::default()
    };
    rig.width.store(2000, Ordering::SeqCst);
    let (_, _, heard) = attempt_on("name-panics", rig, Direction::Outbound, None, Peer::Hello(Os::Windows)).await;
    assert!(
        matches!(&heard, Some(Control::Hello { name, width: 2000, .. }) if name == "me"),
        "{heard:?}"
    );
}

#[tokio::test]
async fn a_session_that_the_user_has_left_before_it_starts_publishes_nothing() {
    let rig = Rig::default();
    let (shared, rx, ended) = held_session("left-early", rig.clone()).await;
    // While the session is being set up the user disconnects: the attempt is stale.
    let again = shared.clone();
    *rig.on_name.lock().unwrap() = Some(Box::new(move || {
        let _ = again.begin(Phase::Idle);
    }));
    tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("the attempt ends");
    // `hold` never ends, so the attempt ended by itself: with no screen and no closer left behind.
    let state = rx.borrow().clone();
    assert_eq!((state.phase, state.notice), (Phase::Idle, None));
    assert!(
        state.desk.is_some_and(|d| d.other.is_none()),
        "only this computer on the idle desk"
    );
    assert!(shared.closer.relock().is_none());
    assert!(shared.good.relock().is_empty(), "no address to redial either");
}

#[tokio::test]
async fn a_display_that_changes_is_announced_to_the_peer_and_the_session_stays_up() {
    let rig = Rig::default();
    rig.width.store(1000, Ordering::SeqCst);
    let heard = Arc::default();
    let (_, mut rx, ended, _release) =
        held_session_hearing("display", rig.clone(), "far", READ_TIMEOUT, Arc::clone(&heard)).await;
    let driver = async {
        until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })).await;
        rig.width.store(2000, Ordering::SeqCst);
        announced(&heard, 2000).await;
    };
    tokio::select! {
        () = ended => panic!("the session ended"),
        () = driver => {}
    }
    let state = rx.borrow().clone();
    assert!(matches!(state.phase, Phase::Connected { .. }) && state.notice.is_none());
}

#[tokio::test]
async fn monitors_that_change_during_a_session_are_kept_for_the_idle_desk() {
    let rig = Rig::default();
    rig.width.store(1000, Ordering::SeqCst);
    let (shared, _rx, _dir) = shared("monitors-kept", rig.clone());
    let (link, far) = linked().await;
    shared.book.pin_blocking(link.peer_fingerprint(), None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    let fp = far.peer_fingerprint();
    let rect = |x, w, h| Rect { x, y: 0, w, h };
    let theirs = vec![rect(0, 100, 100), rect(100, 100, 100)];
    let driver = async {
        let me = Me::new("far", Os::Windows, 100, 100);
        let mut s = establish(far, move |f| *f == fp, &me, Side::Left, None, vec![])
            .await
            .unwrap();
        let id = s.me;
        rig.width.store(2000, Ordering::SeqCst);
        // Once it has told of its new display, this computer writes the Desk around the far end's new ones.
        while !matches!(s.rx.recv_control().await.unwrap(), Control::Monitors { .. }) {}
        let list = theirs.clone();
        s.tx.send_control(&Control::Monitors { list }).await.unwrap();
        crate::testing::wait_for("both lists", || {
            *shared.mine.relock() == [rect(0, 2000, 800)]
                && shared
                    .peers
                    .relock()
                    .get(&id)
                    .is_some_and(|k| k.name == "far" && k.monitors == theirs)
        })
        .await;
    };
    tokio::select! {
        () = dial.run(Ok(link), Side::Right, Direction::Outbound, None) => panic!("the session ended before both lists were kept"),
        r = tokio::time::timeout(Duration::from_secs(20), driver) => r.expect("both lists are kept"),
    }
}

#[tokio::test]
async fn a_session_tells_of_a_copy_too_big_to_share_but_not_after_the_user_has_left() {
    let rig = Rig::default();
    rig.copy("small");
    let (shared, mut rx, ended) = held_session("notice", rig.clone()).await;
    let big = |c: char| c.to_string().repeat(overdesk_proto::MAX_FRAME_LEN);
    let driver = async {
        until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })).await;
        // Let the baseline reading go by before the copies.
        rig.read_after(0).await;
        rig.copy(&big('a'));
        until(&mut rx, "the notice", |s| s.notice.is_some()).await;
        assert_eq!(
            rx.borrow().notice.as_deref(),
            Some("That copy is too big to share (over 1 MB), so it stayed on this computer.")
        );
        // The user disconnects; a later copy is nobody's news.
        shared.begin(Phase::Idle);
        shared.state.send_modify(|s| s.notice = None);
        // A later copy is read after the first one was handled, so two more reads mean "b" was handled.
        let reads = rig.reads.load(Ordering::SeqCst);
        rig.copy(&big('b'));
        rig.read_after(reads).await;
        rig.copy("c");
        rig.read_after(reads + 1).await;
        assert_eq!(rx.borrow().notice, None);
    };
    tokio::select! {
        () = ended => unreachable!("the session was still up"),
        () = driver => {}
    }
}

#[tokio::test]
async fn a_mode_change_after_the_user_has_left_does_not_touch_the_screen() {
    let rig = Rig::default();
    rig.width.store(1000, Ordering::SeqCst);
    let (local, capture) = tokio::sync::mpsc::unbounded_channel();
    *rig.capture.lock().unwrap() = Some(capture);
    let (shared, mut rx, ended) = held_session("mode", rig.clone()).await;
    let driver = async {
        until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })).await;
        shared.begin(Phase::Idle);
        // Push past the right edge: the engine starts driving the peer.
        local
            .send(overdesk_platform::input::Captured::Moved {
                dx: 5,
                dy: 0,
                x: 999,
                y: 40,
            })
            .unwrap();
        let before = rig.withdrawn.load(Ordering::SeqCst);
        for _ in 0..200 {
            if rig.withdrawn.load(Ordering::SeqCst) > before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            rig.withdrawn.load(Ordering::SeqCst) > before,
            "the engine did change mode"
        );
        assert_eq!(rx.borrow().phase, Phase::Idle, "and the screen did not hear of it");
    };
    tokio::select! {
        () = ended => unreachable!("the session was still up"),
        () = driver => {}
    }
}

/// Two dials over one link, the way a controller starts them: A dials, B was dialed. Both pair after
/// their users agree on the code and reach `Connected`.
struct Connected {
    a: Arc<Shared>,
    a_task: tokio::task::JoinHandle<()>,
    b: Arc<Shared>,
    b_rx: watch::Receiver<AppState>,
}

async fn connected_dials(name: &str) -> Connected {
    let (a, mut a_rx, _) = shared(&format!("{name}-a"), Silent);
    let (b, mut b_rx, _) = shared(&format!("{name}-b"), Silent);
    b.set_pairing(Some(Instant::now() + super::super::model::PAIRING_WINDOW));
    let (a_link, b_link) = linked().await;
    let start = |s: &Arc<Shared>| {
        let generation = s.begin(Phase::Connecting {
            host: "x".into(),
            inbound: false,
        });
        Dial::new(s.clone(), generation, s.book.generation(), None)
    };
    let a_task = tokio::spawn(start(&a).run(Ok(a_link), Side::Right, Direction::Outbound, None));
    drop(tokio::spawn(start(&b).run(
        Ok(b_link),
        Side::Right,
        Direction::Inbound,
        None,
    )));
    let pairing = |s: &AppState| matches!(s.phase, Phase::Pairing { .. });
    until(&mut a_rx, "A pairing", pairing).await;
    until(&mut b_rx, "B pairing", pairing).await;
    let code = match a_rx.borrow().phase {
        Phase::Pairing { code, .. } => code,
        _ => unreachable!(),
    };
    assert!(
        matches!(b_rx.borrow().phase, Phase::Pairing { code: c, .. } if c == code),
        "the same code"
    );
    assert!(a.window.answer_by_user(code, true) && b.window.answer_by_user(code, true));
    let connected = |s: &AppState| matches!(s.phase, Phase::Connected { .. });
    until(&mut a_rx, "A connected", connected).await;
    until(&mut b_rx, "B connected", connected).await;
    Connected { a, a_task, b, b_rx }
}

#[tokio::test]
async fn a_peer_that_leaves_on_purpose_is_not_redialed_and_says_goodbye_in_words() {
    use overdesk_net::discovery::{Change, Nearby};
    for lost_before in [false, true] {
        let mut s = connected_dials(if lost_before { "leave-lost" } else { "leave" }).await;
        let closer = s.a.closer.relock().take().expect("the session holds its closer");
        let a = match &s.b_rx.borrow().phase {
            Phase::Connected { peer, .. } => peer.id,
            other => panic!("{other:?}"),
        };
        let found = || {
            Change::Found(Nearby {
                id: a,
                name: String::new(),
                os: Os::Linux,
                address: "127.0.0.1:9".parse().unwrap(),
                addresses: Vec::new(),
                seen: 0,
            })
        };
        s.b.hear(found());
        s.b.good.relock().insert(a, "127.0.0.1:9".parse().unwrap());
        if lost_before {
            s.b.hear(Change::Lost(a)); // its goodbye on the network: no other will follow
        }
        assert_eq!(s.b_rx.borrow().nearby.len(), 1, "connected: plainly there");
        closer.leave();
        until(&mut s.b_rx, "B idle", |s| s.phase == Phase::Idle).await;
        assert_eq!(s.b_rx.borrow().notice.as_deref(), Some("me disconnected."));
        assert!(s.b.good.relock().is_empty(), "nor at the address that worked");
        assert_eq!(
            s.b_rx.borrow().nearby.is_empty(),
            lost_before,
            "off the network: not listed as online"
        );
        // Announced (again): only one that was gone in between has reappeared.
        s.b.hear(found());
        let dialed = {
            let (nearby, left) = (s.b_rx.borrow().nearby.clone(), s.b.left.relock());
            let now = tokio::time::Instant::now();
            crate::controller::pick(PeerId([0; 16]), &nearby, &Default::default(), &left, now, true).is_some()
        };
        assert_eq!(dialed, lost_before);
    }
}

#[tokio::test]
async fn a_peer_that_forgot_us_is_forgotten_in_turn() {
    let mut s = connected_dials("forgot").await;
    let closer = s.a.closer.relock().take().unwrap();
    closer.forget();
    until(&mut s.b_rx, "B idle", |s| s.phase == Phase::Idle).await;
    assert_eq!(
        s.b_rx.borrow().notice.as_deref(),
        Some("me forgot this computer. Pair again to reconnect.")
    );
    assert!(s.b.pins().is_empty(), "B no longer trusts A");
}

#[tokio::test]
async fn a_link_that_drops_without_a_goodbye_shows_the_peer_as_lost() {
    let mut s = connected_dials("lost").await;
    s.a_task.abort(); // the session ends under its closer: the link closes with no reason
    until(&mut s.b_rx, "B lost", |s| matches!(s.phase, Phase::Lost { .. })).await;
    assert!(s.b.left.relock().is_empty(), "a loss is worth redialing");
}

#[tokio::test]
async fn a_peer_that_gave_no_name_is_shown_as_the_other_computer() {
    let (_, mut rx, ended, _release) = held_session_as("blank", Rig::default(), "  ", READ_TIMEOUT).await;
    let shown = async {
        until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })).await;
        match &rx.borrow().phase {
            Phase::Connected { peer, .. } => peer.name.clone(),
            other => panic!("{other:?}"),
        }
    };
    tokio::select! {
        () = ended => unreachable!("the session is held"),
        name = shown => assert_eq!(name, "the other computer"),
    }
}

#[tokio::test]
async fn pushing_past_the_edge_shows_the_new_mode_and_a_session_that_ends_after_the_user_left_changes_nothing() {
    let rig = Rig::default();
    rig.width.store(1000, Ordering::SeqCst);
    let (local, capture) = tokio::sync::mpsc::unbounded_channel();
    *rig.capture.lock().unwrap() = Some(capture);
    let (shared, mut rx, ended, release) = held_session_as("driving", rig, "far", READ_TIMEOUT).await;
    let mut ended = std::pin::pin!(ended);
    let driver = async {
        until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })).await;
        local
            .send(overdesk_platform::input::Captured::Moved {
                dx: 5,
                dy: 0,
                x: 999,
                y: 40,
            })
            .unwrap();
        until(&mut rx, "Driving", |s| {
            matches!(
                s.phase,
                Phase::Connected {
                    mode: overdesk_core::engine::Mode::Driving,
                    ..
                }
            )
        })
        .await;
        // The user leaves, then the peer's side lets the session go: nothing more is written.
        shared.begin(Phase::Idle);
        let _ = release.send(());
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = &mut ended => {}
        () = driver => unreachable!(),
    }
    assert_eq!(rx.borrow().phase, Phase::Idle);
    assert!(
        shared.closer.relock().is_some(),
        "a session that is no longer current leaves what the current one holds alone"
    );
}

#[tokio::test]
async fn pairing_turned_down_here_is_idle_and_turned_down_by_the_peer_is_an_error() {
    let (a, mut a_rx, _) = shared("decline-a", Silent);
    let (b, mut b_rx, _) = shared("decline-b", Silent);
    b.set_pairing(Some(Instant::now() + super::super::model::PAIRING_WINDOW));
    let (a_link, b_link) = linked().await;
    let start = |s: &Arc<Shared>| {
        let generation = s.begin(Phase::Connecting {
            host: "x".into(),
            inbound: false,
        });
        Dial::new(s.clone(), generation, s.book.generation(), None)
    };
    drop(tokio::spawn(start(&a).run(
        Ok(a_link),
        Side::Right,
        Direction::Outbound,
        None,
    )));
    drop(tokio::spawn(start(&b).run(
        Ok(b_link),
        Side::Right,
        Direction::Inbound,
        None,
    )));
    let pairing = |s: &AppState| matches!(s.phase, Phase::Pairing { .. });
    until(&mut a_rx, "A pairing", pairing).await;
    until(&mut b_rx, "B pairing", pairing).await;
    let Phase::Pairing { code, .. } = a_rx.borrow().phase.clone() else {
        unreachable!()
    };
    a.window.answer_by_user(code, false);
    until(&mut a_rx, "A idle", |s| s.phase == Phase::Idle).await;
    until(&mut b_rx, "B error", |s| matches!(s.phase, Phase::Error(_))).await;
    assert_eq!(
        b_rx.borrow().phase,
        Phase::Error("Pairing was cancelled on one of the devices.".into())
    );
}

#[tokio::test]
async fn a_manual_dial_that_reaches_a_device_it_did_not_expect_says_so() {
    let (shared, rx, _) = shared("unexpected", Silent);
    let (link, _far) = linked().await;
    shared.book.pin_blocking(link.peer_fingerprint(), None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    dial.run(Ok(link), Side::Right, Direction::Outbound, Some(PeerId([9; 16])))
        .await;
    assert!(matches!(&rx.borrow().phase, Phase::Error(_)));
}

#[tokio::test]
async fn a_manual_dial_to_a_tv_is_an_error_and_a_peer_the_admit_hook_refuses_is_turned_away_with_a_notice() {
    let (state, _) = attempt("tv-manual", Direction::Outbound, None, Peer::Hello(Os::Android)).await;
    assert_eq!(state.phase, Phase::Error(DaemonError::NeedsPro.to_string()));
    // The hook of an embedder says no: nothing on screen but why.
    let (mut shared, rx, _) = shared_raw("refused");
    shared.admit = Some(Arc::new(Refuse));
    let shared = Arc::new(shared);
    let (link, far) = linked().await;
    shared.book.pin_blocking(link.peer_fingerprint(), None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    tokio::join!(
        dial.run(Ok(link), Side::Right, Direction::Outbound, None),
        far_end(far, Peer::Hello(Os::Windows))
    );
    let state = rx.borrow().clone();
    assert_eq!(state.phase, Phase::Idle);
    assert_eq!(
        state.notice.as_deref(),
        Some("A computer without Overdesk Pro tried to connect to this computer.")
    );
}

/// An embedder's hook that turns every peer away for want of Pro.
struct Refuse;

impl crate::Admit for Refuse {
    fn admit<'a>(&'a self, _: &'a mut Link, _: &'a crate::PeerHello, _: &'a Fingerprint) -> crate::AdmitFuture<'a> {
        Box::pin(async { Err(CloseReason::NeedsPro) })
    }
}

#[tokio::test]
async fn an_automatic_dial_the_admit_hook_refuses_backs_off_and_says_this_side_dialed() {
    let (mut shared, rx, _) = shared_raw("refused-auto");
    shared.admit = Some(Arc::new(Refuse));
    let shared = Arc::new(shared);
    let (link, far) = linked().await;
    let their_fp = link.peer_fingerprint();
    shared.book.pin_blocking(their_fp, None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let lost = Phase::Lost { peer: "x".into() };
    // A turn through the announced addresses, where a failure to reach one retries at once.
    let cycling = auto(lost.clone()).map(|a| Auto { cycling: true, ..a });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), cycling);
    let began = Instant::now();
    tokio::join!(
        dial.run(Ok(link), Side::Right, Direction::Outbound, Some(peer_id(&their_fp))),
        far_end(far, Peer::Hello(Os::Windows))
    );
    let state = rx.borrow().clone();
    assert_eq!(state.phase, lost, "the screen it had before the automatic dial");
    assert_eq!(
        state.notice.as_deref(),
        Some("That device needs Overdesk Pro to connect to this one.")
    );
    let until = shared.retry_after.relock().get(&PeerId([5; 16])).copied();
    assert!(
        until.is_some_and(|until| until >= began + RETRY_AFTER_UNEXPECTED),
        "held off for a while, though the turn was cycling"
    );
    assert!(
        !shared.left.relock().contains(&PeerId([5; 16])),
        "a lease renewed later lets it connect again"
    );
}

#[test]
fn a_display_size_of_zero_keeps_the_starting_size() {
    let base = Me::new("m", Os::MacOs, 7, 8);
    let me = session_me(&base, Some((0, 0)), None);
    assert_eq!((me.width, me.height), (7, 8));
}

#[tokio::test]
async fn a_paired_tv_that_dials_in_needing_pro_leaves_no_error_screen() {
    let (state, _) = attempt("tv-inbound", Direction::Inbound, None, Peer::Hello(Os::Android)).await;
    assert_eq!(state.phase, Phase::Idle);
}

#[tokio::test]
async fn the_connected_screen_names_this_computer_as_announced_this_session() {
    let rig = Rig {
        renamed: Some("renamed".into()),
        ..Rig::default()
    };
    let (_, mut rx, ended) = held_session("renamed-view", rig).await;
    tokio::select! {
        () = ended => unreachable!("the far end holds the session"),
        () = until(&mut rx, "Connected", |s| matches!(s.phase, Phase::Connected { .. })) => {}
    }
    let desk = rx.borrow().desk.clone().expect("a desk");
    assert_eq!(desk.me.name, "renamed");
}

/// An embedder's hook that lets the peer in, while the user forgets it in the same moment.
struct ForgetsMidway(std::sync::OnceLock<std::sync::Weak<Shared>>);

impl crate::Admit for ForgetsMidway {
    fn admit<'a>(&'a self, _: &'a mut Link, _: &'a crate::PeerHello, fp: &'a Fingerprint) -> crate::AdmitFuture<'a> {
        if let Some(shared) = self.0.get().and_then(std::sync::Weak::upgrade) {
            shared.book.revoke(peer_id(fp));
        }
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_forget_after_the_peer_was_trusted_but_before_the_session_starts_drops_it() {
    let (mut shared, rx, dir) = shared_raw("forget-midway");
    let hook = Arc::new(ForgetsMidway(std::sync::OnceLock::new()));
    shared.admit = Some(hook.clone());
    let shared = Arc::new(shared);
    hook.0.set(Arc::downgrade(&shared)).unwrap();
    let (link, far) = linked().await;
    shared.book.pin_blocking(link.peer_fingerprint(), None).await.unwrap();
    let generation = shared.begin(Phase::Connecting {
        host: "x".into(),
        inbound: false,
    });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    tokio::join!(
        dial.run(Ok(link), Side::Right, Direction::Outbound, None),
        far_end(far, Peer::Establishes(Os::Windows))
    );
    let state = rx.borrow().clone();
    assert_eq!(
        (state.phase, state.notice),
        (Phase::Idle, None),
        "never connected, nothing to read"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
