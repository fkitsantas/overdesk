use super::*;
use overdesk_proto::DeskScreen;

const MINE: PeerId = PeerId([1; 16]);
const THEIRS: PeerId = PeerId([2; 16]);

fn me() -> Me {
    Me::new("me", Os::MacOs, 1440, 900)
}

fn screen(peer: PeerId, (x, y): (i32, i32), w: u32, h: u32) -> DeskScreen {
    DeskScreen {
        peer,
        name: peer.to_hex(),
        x,
        y,
        w,
        h,
    }
}

fn peer() -> PeerHello {
    PeerHello {
        id: THEIRS,
        name: "them".into(),
        os: Os::Windows,
        width: 1920,
        height: 1080,
        features: 0,
    }
}

#[test]
fn the_dialer_places_the_peer_on_the_chosen_side() {
    let at = |side| {
        let s = &author_desk(MINE, &me(), &peer(), side).unwrap().screens[1];
        (s.x, s.y)
    };
    assert_eq!(at(Side::Right), (1440, 0));
    assert_eq!(at(Side::Left), (-1920, 0));
    assert_eq!(at(Side::Above), (0, -1080), "the peer's own height above ours");
    assert_eq!(at(Side::Below), (0, 900), "our height below");
    let desk = author_desk(MINE, &me(), &peer(), Side::Right).unwrap();
    assert_eq!((desk.version, desk.author, desk.screens[0].x), (1, MINE, 0));
    assert_eq!(desk.screens[1].name, THEIRS.to_hex(), "screens are named by id");
}

/// Every side gives a Desk the engine takes, and the side saved for reconnects reads back as the one chosen.
#[test]
fn every_side_makes_a_usable_desk_that_reads_back_as_that_side() {
    for side in [Side::Left, Side::Right, Side::Above, Side::Below] {
        let desk = author_desk(MINE, &me(), &peer(), side).unwrap();
        Engine::new((MINE, Os::MacOs), (THEIRS, Os::Windows), &desk, vec![]).unwrap();
        let [m, t] = [&desk.screens[0], &desk.screens[1]];
        assert_eq!(Side::between((m.x, m.y), (t.x, t.y)), side);
    }
}

#[test]
fn a_tall_screen_above_out_of_range_is_a_layout_error() {
    let mut huge = peer();
    huge.height = u32::MAX;
    let err = author_desk(MINE, &me(), &huge, Side::Above).unwrap_err();
    assert!(matches!(err, DaemonError::Layout(LayoutError::OutOfRange)), "{err}");
}

#[test]
fn a_screen_too_wide_for_the_desk_is_a_layout_error() {
    let mut huge = me();
    huge.width = u32::MAX;
    let err = author_desk(MINE, &huge, &peer(), Side::Right).unwrap_err();
    assert!(matches!(err, DaemonError::Layout(LayoutError::OutOfRange)), "{err}");
}

#[test]
fn the_listener_adopts_the_desk_the_dialer_authored() {
    // The dialer is the peer: its screen at 0, this device's beside it, each as announced.
    let sent = Desk {
        version: 1,
        author: THEIRS,
        screens: vec![screen(THEIRS, (0, 0), 1920, 1080), screen(MINE, (1920, 0), 1440, 900)],
    };
    assert_eq!(adopt_incoming(sent.clone(), MINE, &me(), &peer()).unwrap(), sent);
}

#[test]
fn the_listener_refuses_a_desk_that_misstates_a_size_or_is_not_the_senders() {
    let desk = |author, w| Desk {
        version: 1,
        author,
        screens: vec![screen(THEIRS, (0, 0), w, 1080), screen(MINE, (1920, 0), 1440, 900)],
    };
    let adopt = |d| adopt_incoming(d, MINE, &me(), &peer());
    assert!(adopt(desk(THEIRS, 1920)).is_ok());
    assert!(matches!(adopt(desk(THEIRS, 1000)), Err(DaemonError::DeskMismatch)));
    assert!(matches!(adopt(desk(MINE, 1920)), Err(DaemonError::DeskMismatch)));
    let stranger = Desk {
        screens: vec![
            screen(PeerId([9; 16]), (0, 0), 1920, 1080),
            screen(MINE, (1920, 0), 1440, 900),
        ],
        ..desk(THEIRS, 1920)
    };
    assert!(matches!(
        adopt(stranger),
        Err(DaemonError::Layout(LayoutError::NotThisPair))
    ));
}
