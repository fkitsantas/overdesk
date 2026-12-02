use super::*;
use overdesk_proto::Os;

#[tokio::test]
async fn a_platform_read_that_hangs_gives_the_fallback_after_the_limit() {
    let limit = Duration::from_millis(20);
    let hung = tokio::time::timeout(limit, std::future::pending::<u8>());
    assert_eq!(hung.await.unwrap_or(7), 7);
    assert_eq!(tokio::time::timeout(limit, async { 1 }).await.unwrap_or(7), 1);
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
        "The other computer isn't accepting pairing right now. Try again in a minute."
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
}

#[test]
fn a_turned_away_peer_is_named_only_when_the_reason_is_known() {
    assert!(turned_away(CloseReason::NeedsPro).contains("without Overdesk Pro"));
    assert_eq!(turned_away(CloseReason::Busy), "A device was turned away.");
}

#[test]
fn only_a_version_mismatch_tells_the_user_to_update() {
    let mismatch = DaemonError::Session(SessionError::VersionMismatch { ours: 1, theirs: 2 });
    assert!(setup_text(&mismatch).contains("Update both"));
    assert!(setup_text(&DaemonError::NeedsPro).starts_with("Couldn't connect"));
}

use crate::testing::Silent;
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
    let b_node = Node::bind(&b, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = b_node.local_addr().unwrap();
    let (a_link, b_link) = tokio::join!(a_node.connect(addr), async { b_node.accept().await.unwrap().await });
    (a_link.unwrap(), b_link.unwrap())
}

/// A [`Shared`] on a fresh folder, and a receiver of what it publishes.
fn shared<P: Platform + Clone + Sync>(
    name: &str,
    platform: P,
) -> (Arc<Shared<P>>, watch::Receiver<AppState>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("overdesk-dial-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let (state, rx) = watch::channel(AppState::new("me".into(), Os::Linux));
    let me = Me {
        name: "me".into(),
        os: Os::Linux,
        width: 1000,
        height: 800,
        features: 0,
    };
    let book = super::super::trust::PinBook::new(dir.clone(), Arc::new(store));
    let mut shared = Shared::new(dir.clone(), state, book, Ok(Default::default()), me, None, platform);
    shared.vpn = || false;
    (Arc::new(shared), rx, dir)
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
    let me = |os| Me {
        name: "far".into(),
        os,
        width: 100,
        height: 100,
        features: 0,
    };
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
                features: 0,
            };
            far.send_control(&hello).await.unwrap();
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
async fn attempt(name: &str, direction: Direction, auto: Option<Auto>, peer: Peer) -> (AppState, Arc<Shared<Silent>>) {
    let (state, shared, _) = attempt_on(name, Silent, direction, auto, peer).await;
    (state, shared)
}

/// Runs one attempt on `platform` over a link whose far end is pinned and does as `peer` says;
/// returns the state it ended with, the shared state and the `Hello` the far end heard, if it was asked to.
async fn attempt_on<P: Platform + Clone + Sync>(
    name: &str,
    platform: P,
    direction: Direction,
    auto: Option<Auto>,
    peer: Peer,
) -> (AppState, Arc<Shared<P>>, Option<Control>) {
    let (shared, rx, dir) = shared(name, platform);
    let (link, far) = linked().await;
    let their_fp = link.peer_fingerprint();
    shared.book.pin_blocking(their_fp, None).await.unwrap();
    let generation = shared.begin(Phase::Connecting { host: "x".into() });
    let expect = auto.as_ref().map(|_| peer_id(&their_fp));
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), auto);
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
    let generation = shared.begin(Phase::Connecting { host: "x".into() });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    let message = hello(&far);
    tokio::join!(dial.run(Ok(link), Side::Right, Direction::Outbound, None), async {
        far.trust(|_| true).unwrap();
        far.send_control(&message).await.unwrap();
    });
    assert_eq!(
        rx.borrow().phase,
        Phase::Error("The other computer runs a different version of Overdesk. Update both.".into())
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
async fn an_automatic_dial_that_reaches_the_wrong_device_forgets_that_address_and_retries_soon() {
    let (shared, rx, dir) = shared("wrong-device", Silent);
    let (link, _far) = linked().await;
    let at: std::net::SocketAddrV4 = link.remote_address().to_string().parse().unwrap();
    let target = PeerId([5; 16]);
    shared.found.relock().insert(
        target,
        overdesk_net::discovery::Nearby {
            id: target,
            name: "pc".into(),
            os: Os::Windows,
            address: at,
            seen: 0,
        },
    );
    shared.refresh_nearby();
    let generation = shared.begin(Phase::Connecting { host: "x".into() });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), auto(Phase::Idle));
    dial.run(Ok(link), Side::Right, Direction::Outbound, Some(target)).await;
    assert_eq!(rx.borrow().phase, Phase::Idle, "no error screen for an automatic dial");
    assert!(
        rx.borrow().nearby.is_empty(),
        "the forged or stale announcement is dropped"
    );
    assert!(shared.found.relock().is_empty());
    let wait = shared.retry_after.relock()[&target].saturating_duration_since(Instant::now());
    assert!(
        wait <= RETRY_AFTER,
        "a short delay, not the minute of a manual dial: {wait:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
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
    let generation = shared.begin(Phase::Connecting { host: "x".into() });
    let dial = Dial::new(shared.clone(), generation, shared.book.generation(), None);
    shared.book.revoke(peer_id(&their_fp)); // the user forgets the peer while the link is being set up
    tokio::join!(
        dial.run(Ok(link), Side::Right, Direction::Outbound, None),
        far_end(far, Peer::Establishes(Os::Windows))
    );
    let state = rx.borrow().clone();
    assert_eq!((state.phase, state.notice, state.desk), (Phase::Idle, None, None));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A platform whose display cannot be read in time.
#[derive(Clone)]
struct Hung;
impl crate::Clipboard for Hung {}
impl Platform for Hung {
    fn swallow(&self, _on: bool) {}
    fn inject(&self, _action: overdesk_core::engine::Inject) {}
    fn display_size(&self) -> Option<(u32, u32)> {
        std::thread::sleep(SETUP_TIMEOUT + Duration::from_millis(500));
        Some((1, 1))
    }
}

#[tokio::test]
async fn a_display_that_cannot_be_read_in_time_announces_the_starting_size() {
    let (_, _, heard) = attempt_on("hung", Hung, Direction::Outbound, None, Peer::Hello(Os::Windows)).await;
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
