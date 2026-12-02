use super::*;

const MINE: PeerId = PeerId([1; 16]);
const THEIRS: PeerId = PeerId([2; 16]);

fn me() -> Me {
    Me {
        name: "me".into(),
        os: Os::MacOs,
        width: 1440,
        height: 900,
        features: 0,
    }
}

fn peer() -> Introduced {
    Introduced {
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
    let x_of = |side| author_desk(MINE, &me(), &peer(), side).unwrap().screens[1].x;
    assert_eq!(x_of(Side::Right), 1440);
    assert_eq!(x_of(Side::Left), -1920);
    let desk = author_desk(MINE, &me(), &peer(), Side::Right).unwrap();
    assert_eq!((desk.version, desk.author, desk.screens[0].x), (1, MINE, 0));
    assert_eq!(desk.screens[1].name, THEIRS.to_hex(), "screens are named by id");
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
        screens: vec![screen(THEIRS, 0, 1920, 1080), screen(MINE, 1920, 1440, 900)],
    };
    assert_eq!(adopt_incoming(sent.clone(), MINE, &me(), &peer()).unwrap(), sent);
}

#[test]
fn the_listener_refuses_a_desk_that_misstates_a_size_or_is_not_the_senders() {
    let desk = |author, w| Desk {
        version: 1,
        author,
        screens: vec![screen(THEIRS, 0, w, 1080), screen(MINE, 1920, 1440, 900)],
    };
    let adopt = |d| adopt_incoming(d, MINE, &me(), &peer());
    assert!(adopt(desk(THEIRS, 1920)).is_ok());
    assert!(matches!(adopt(desk(THEIRS, 1000)), Err(DaemonError::DeskMismatch)));
    assert!(matches!(adopt(desk(MINE, 1920)), Err(DaemonError::DeskMismatch)));
    let stranger = Desk {
        screens: vec![screen(PeerId([9; 16]), 0, 1920, 1080), screen(MINE, 1920, 1440, 900)],
        ..desk(THEIRS, 1920)
    };
    assert!(matches!(
        adopt(stranger),
        Err(DaemonError::Layout(LayoutError::NotThisPair))
    ));
}
