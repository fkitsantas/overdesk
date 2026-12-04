use super::*;
use overdesk_proto::DeskScreen;

const MINE: PeerId = PeerId([1; 16]);
const THEIRS: PeerId = PeerId([2; 16]);

fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

fn screen(peer: PeerId, r: Rect) -> DeskScreen {
    DeskScreen {
        peer,
        name: peer.to_hex(),
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

/// This computer: one 1440x900 monitor.
fn ours() -> Block {
    Block::new(vec![r(0, 0, 1440, 900)]).unwrap()
}

/// The other computer: two monitors side by side, 3200 wide.
fn theirs() -> Block {
    Block::new(vec![r(0, 0, 1920, 1080), r(1920, 0, 1280, 720)]).unwrap()
}

/// A Desk by `author` of this computer at `mine` and the other's monitors moved by `at`, with `edit` applied to the screens.
fn desk(author: PeerId, at: (i32, i32), edit: impl FnOnce(&mut Vec<DeskScreen>)) -> Desk {
    let moved = |m: &Rect| screen(THEIRS, r(m.x + at.0, m.y + at.1, m.w, m.h));
    let mut screens = vec![screen(MINE, r(0, 0, 1440, 900))];
    screens.extend(theirs().monitors().iter().map(moved));
    edit(&mut screens);
    Desk {
        version: 1,
        author,
        screens,
    }
}

fn adopt(d: Desk) -> Result<Desk, DaemonError> {
    adopt_desk(d, (MINE, &ours()), (THEIRS, &theirs()))
}

#[test]
fn the_listener_adopts_a_per_monitor_desk_of_the_dialer_at_any_touching_spot() {
    for at in [
        (1440, 0),
        (1440, -500),
        (1440, 800),
        (0, 900),
        (-1000, -1080),
        (-3200, 0),
    ] {
        let sent = desk(THEIRS, at, |_| {});
        assert_eq!(adopt(sent.clone()).unwrap(), sent, "{at:?}");
    }
    // Only the second monitor of the other computer touches this one: that is enough.
    assert!(adopt(desk(THEIRS, (-3200, 0), |_| {})).is_ok());
}

#[test]
fn a_desk_not_written_by_the_peer_is_refused() {
    assert!(matches!(
        adopt(desk(MINE, (1440, 0), |_| {})),
        Err(DaemonError::DeskMismatch)
    ));
    assert!(matches!(
        adopt(desk(PeerId([9; 16]), (1440, 0), |_| {})),
        Err(DaemonError::DeskMismatch)
    ));
}

#[test]
fn a_third_computer_or_a_missing_one_is_refused() {
    let stranger = desk(THEIRS, (1440, 0), |s| s[2].peer = PeerId([9; 16]));
    assert!(matches!(
        adopt(stranger),
        Err(DaemonError::Layout(LayoutError::NotThisPair))
    ));
    let alone = desk(THEIRS, (1440, 0), |s| s.truncate(1));
    assert!(matches!(
        adopt(alone),
        Err(DaemonError::Layout(LayoutError::NotThisPair))
    ));
    let nobody = desk(THEIRS, (1440, 0), |s| s.clear());
    assert!(matches!(
        adopt(nobody),
        Err(DaemonError::Layout(LayoutError::NotThisPair))
    ));
}

#[test]
fn a_screen_out_of_bounds_is_refused_before_anything_else() {
    let far = desk(THEIRS, (i32::MAX - 2000, 0), |_| {});
    assert!(matches!(adopt(far), Err(DaemonError::Layout(LayoutError::OutOfRange))));
    let empty = desk(THEIRS, (1440, 0), |s| s[1].w = 0);
    assert!(matches!(adopt(empty), Err(DaemonError::Layout(LayoutError::ZeroSize))));
    let wide = desk(THEIRS, (1440, 0), |s| s[1].w = u32::MAX);
    assert!(matches!(adopt(wide), Err(DaemonError::Layout(LayoutError::OutOfRange))));
}

#[test]
fn each_computers_monitors_must_be_exactly_as_it_announced_them() {
    let mismatch = |d| assert!(matches!(adopt(d), Err(DaemonError::DeskMismatch)));
    // The other computer reshaped: a monitor resized, moved apart, dropped, reordered, added.
    mismatch(desk(THEIRS, (1440, 0), |s| s[1].w = 1000));
    mismatch(desk(THEIRS, (1440, 0), |s| s[2].x += 10));
    mismatch(desk(THEIRS, (1440, 0), |s| s[2].y += 10));
    mismatch(desk(THEIRS, (1440, 0), |s| {
        s.pop();
    }));
    mismatch(desk(THEIRS, (1440, 0), |s| s.swap(1, 2)));
    mismatch(desk(THEIRS, (1440, 0), |s| {
        s.push(screen(THEIRS, r(1440, 2000, 10, 10)))
    }));
    // This computer's own screen restated in other terms.
    mismatch(desk(THEIRS, (1440, 0), |s| s[0].h = 901));
    mismatch(desk(THEIRS, (1440, 0), |s| s[0].w = 1439));
}

#[test]
fn the_two_computers_may_not_overlap() {
    for at in [(1000, 0), (1439, 0), (0, 0), (1000, 800)] {
        let r = adopt(desk(THEIRS, at, |_| {}));
        assert!(
            matches!(r, Err(DaemonError::Layout(LayoutError::Overlap))),
            "{at:?}: {r:?}"
        );
    }
}

#[test]
fn the_two_computers_must_touch_along_an_edge() {
    for at in [
        (1441, 0),
        (1440, 900),
        (1440, -1080),
        (-3200, 900),
        (0, 901),
        (5000, 5000),
    ] {
        let r = adopt(desk(THEIRS, at, |_| {}));
        assert!(matches!(r, Err(DaemonError::DeskApart)), "{at:?}: {r:?}");
    }
}

#[test]
fn the_engine_takes_this_computers_monitors_from_the_adopted_desk() {
    let ours = Block::new(vec![r(0, 0, 100, 100), r(100, 50, 100, 100)]).unwrap();
    let theirs = Block::new(vec![r(0, 0, 50, 50)]).unwrap();
    let placement = Placement::from_side(Side::Right, &ours, &theirs);
    let desk = desk_for(MINE, THEIRS, &ours, &theirs, placement, None).unwrap();
    let engine = Engine::new((MINE, Os::MacOs), (THEIRS, Os::Windows), &desk).unwrap();
    assert_eq!(engine.monitors(), ours.monitors());
}

#[test]
fn every_side_gives_the_dialer_a_desk_the_listener_adopts() {
    for side in Side::ALL {
        let (ours, theirs) = (ours(), theirs());
        let placement = Placement::from_side(side, &theirs, &ours);
        let sent = desk_for(THEIRS, MINE, &theirs, &ours, placement, None).unwrap();
        let got = adopt_desk(sent.clone(), (MINE, &ours), (THEIRS, &theirs)).unwrap();
        assert_eq!(got, sent, "{side:?}");
    }
}
