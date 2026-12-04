use super::*;
use overdesk_core::LayoutError;
use overdesk_core::arrange::Side;
use overdesk_proto::{DeskScreen, Rect};

const LO: PeerId = PeerId([1; 16]);
const HI: PeerId = PeerId([2; 16]);

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// A's one monitor, and B's.
fn blocks() -> (Block, Block) {
    (
        Block::new(vec![rect(0, 0, 1000, 600)]).unwrap(),
        Block::new(vec![rect(0, 0, 800, 600)]).unwrap(),
    )
}

/// The first Desk, authored by `a`: `b` to its right.
fn first(a: PeerId, b: PeerId) -> Desk {
    let (ma, mb) = blocks();
    desk_for(a, b, &ma, &mb, Placement::from_side(Side::Right, &ma, &mb), None).unwrap()
}

/// Both computers' sync, from one agreed Desk: (`a`'s, `b`'s).
fn pair(a: PeerId, b: PeerId) -> (DeskSync, DeskSync) {
    let d = first(a, b);
    (DeskSync::new(&d, a, b).unwrap(), DeskSync::new(&d, b, a).unwrap())
}

/// `b` below `a`'s monitor, `offset` along.
fn below(offset: i32) -> Placement {
    Placement {
        mine: 0,
        side: Side::Below,
        theirs: 0,
        offset,
    }
}

fn screens(d: &Desk, who: PeerId) -> Vec<Rect> {
    d.screens
        .iter()
        .filter(|s| s.peer == who)
        .map(|s| rect(s.x, s.y, s.w, s.h))
        .collect()
}

/// Where `b`'s monitor sits relative to `a`'s in `d`, which says what the Desk means whoever authored it.
fn gap(d: &Desk, a: PeerId, b: PeerId) -> (i32, i32) {
    let (ra, rb) = (screens(d, a)[0], screens(d, b)[0]);
    (rb.x - ra.x, rb.y - ra.y)
}

#[test]
fn an_edit_is_one_version_up_by_us_and_the_peer_takes_it() {
    for (a, b) in [(LO, HI), (HI, LO)] {
        let (mut ours, mut theirs) = pair(a, b);
        let edit = ours.local(below(100)).unwrap().expect("a change");
        assert_eq!((edit.version, edit.author), (2, a));
        assert_eq!(gap(&edit, a, b), (100, 600));
        assert_eq!(theirs.incoming(edit.clone(), 0).unwrap(), Heard::Adopted(edit));
    }
}

/// The placement of the peer in `sync`'s Desk, from `sync`'s side.
fn current(sync: &DeskSync) -> Placement {
    Seen::of(&sync.desk, sync.me.0, sync.peer.0)
        .unwrap()
        .placement()
        .unwrap()
}

#[test]
fn an_edit_that_changes_nothing_is_not_sent() {
    let (mut ours, mut theirs) = pair(LO, HI);
    assert_eq!(ours.local(current(&ours)), Ok(None));
    // After taking the peer's Desk, which names the screens the other way round: still the same place.
    let moved = theirs.local(below(50)).unwrap().unwrap();
    ours.incoming(moved, 0).unwrap();
    assert_eq!(ours.local(current(&ours)), Ok(None));
    assert_eq!(ours.desk.version, 2, "no version was spent");
}

#[test]
fn a_placement_that_does_not_fit_is_an_error_and_changes_nothing() {
    let (mut ours, _) = pair(LO, HI);
    let bad = Placement { mine: 3, ..below(0) };
    assert_eq!(ours.local(bad), Err(PlaceError::BadIndex));
    assert_eq!(ours.local(below(5000)), Err(PlaceError::NoSharedEdge));
    assert_eq!(ours.desk.version, 1);
}

#[test]
fn simultaneous_edits_converge_on_the_higher_author_in_either_order() {
    for (a, b) in [(LO, HI), (HI, LO)] {
        let (mut sa, mut sb) = pair(a, b);
        let (da, db) = (
            sa.local(below(10)).unwrap().unwrap(),
            sb.local(below(200)).unwrap().unwrap(),
        );
        assert_eq!((da.version, db.version), (2, 2), "the same version: the author decides");
        let (got_a, got_b) = (sa.incoming(db.clone(), 0).unwrap(), sb.incoming(da.clone(), 0).unwrap());
        let winner = if a > b { &da } else { &db };
        let loser_side_sees = if a > b {
            (Heard::Stale, Heard::Adopted(da.clone()))
        } else {
            (Heard::Adopted(db.clone()), Heard::Stale)
        };
        assert_eq!((got_a, got_b), loser_side_sees);
        assert_eq!((&sa.desk, &sb.desk), (winner, winner), "both hold the one Desk");
    }
}

#[test]
fn an_older_or_equal_desk_is_dropped_silently() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let one = theirs.local(below(10)).unwrap().unwrap();
    assert_eq!(ours.incoming(one.clone(), 0).unwrap(), Heard::Adopted(one.clone()));
    assert_eq!(ours.incoming(one, 1_000).unwrap(), Heard::Stale, "the same Desk again");
    let old = Desk {
        version: 1,
        ..ours.desk.clone()
    };
    assert_eq!(ours.incoming(old, 2_000).unwrap(), Heard::Stale, "version 1 again");
}

#[test]
fn a_desk_the_peer_adopted_is_never_ours_to_send() {
    // Adopting gives nothing back to send; only `local` returns a Desk, and asking for the place the
    // peer chose changes nothing, so two computers cannot keep handing a Desk to each other.
    let (mut ours, mut theirs) = pair(LO, HI);
    let sent = theirs.local(below(10)).unwrap().unwrap();
    assert!(matches!(ours.incoming(sent, 0), Ok(Heard::Adopted(_))));
    assert_eq!(ours.local(current(&ours)), Ok(None));
    assert_eq!(ours.take_due(10_000).unwrap(), None);
    assert_eq!(ours.due(), None);
}

#[test]
fn every_rejection_has_its_error() {
    let (mut ours, _) = pair(LO, HI);
    let good = {
        let (_, mut theirs) = pair(LO, HI);
        theirs.local(below(10)).unwrap().unwrap()
    };
    let with = |f: &dyn Fn(&mut Desk)| {
        let mut d = good.clone();
        f(&mut d);
        d
    };
    let mut check = |d: Desk| ours.incoming(d, 0).unwrap_err();
    // Not written by the peer.
    assert!(matches!(check(with(&|d| d.author = LO)), DaemonError::DeskMismatch));
    // A third computer's screen.
    assert!(matches!(
        check(with(&|d| d.screens.push(DeskScreen {
            peer: PeerId([9; 16]),
            name: "x".into(),
            x: 5000,
            y: 0,
            w: 10,
            h: 10
        }))),
        DaemonError::Layout(LayoutError::NotThisPair)
    ));
    // Out of bounds, and no size.
    assert!(matches!(
        check(with(&|d| d.screens[1].w = overdesk_proto::MAX_SCREEN_SIDE + 1)),
        DaemonError::Layout(LayoutError::OutOfRange)
    ));
    assert!(matches!(
        check(with(&|d| d.screens[1].h = 0)),
        DaemonError::Layout(LayoutError::ZeroSize)
    ));
    // The peer reshaping one of our monitors, or its own.
    assert!(matches!(
        check(with(&|d| d.screens[0].w += 1)),
        DaemonError::DeskMismatch
    ));
    assert!(matches!(
        check(with(&|d| d.screens[1].w += 1)),
        DaemonError::DeskMismatch
    ));
    // Overlapping, and apart.
    assert!(matches!(
        check(with(&|d| d.screens[1].y = 0)),
        DaemonError::Layout(LayoutError::Overlap)
    ));
    assert!(matches!(check(with(&|d| d.screens[1].y += 50)), DaemonError::DeskApart));
}

#[test]
fn an_edit_that_could_not_outrank_is_not_made() {
    let (mut ours, _) = pair(LO, HI);
    ours.desk.version = u64::MAX;
    ours.desk.author = HI;
    assert_eq!(ours.local(below(30)), Ok(None));
    assert_eq!(ours.desk.version, u64::MAX);
}

#[test]
fn a_version_may_jump_so_far_and_no_further() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let mut far = theirs.local(below(10)).unwrap().unwrap();
    far.version = 1 + MAX_VERSION_JUMP + 1;
    assert!(matches!(ours.incoming(far.clone(), 0), Err(DaemonError::DeskJump)));
    far.version = 1 + MAX_VERSION_JUMP;
    assert!(matches!(ours.incoming(far, 0), Ok(Heard::Adopted(_))));
    // And our own next edit still outranks it.
    assert_eq!(ours.local(below(30)).unwrap().unwrap().version, 2 + MAX_VERSION_JUMP);
}

#[test]
fn a_flood_is_held_to_one_adoption_per_gap_and_the_newest_wins() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let edits: Vec<Desk> = (1..=5).map(|i| theirs.local(below(i * 10)).unwrap().unwrap()).collect();
    assert_eq!(
        ours.incoming(edits[0].clone(), 1_000).unwrap(),
        Heard::Adopted(edits[0].clone())
    );
    assert_eq!(ours.due(), None);
    // Four more inside the gap: all held, the newest kept, however they arrive.
    for e in [&edits[2], &edits[1], &edits[4], &edits[3]] {
        assert_eq!(ours.incoming(e.clone(), 1_010).unwrap(), Heard::Held);
    }
    assert_eq!(ours.due(), Some(1_000 + DESK_GAP_MS));
    assert_eq!(
        ours.take_due(1_000 + DESK_GAP_MS - 1).unwrap(),
        None,
        "not before the gap ends"
    );
    assert_eq!(ours.take_due(1_000 + DESK_GAP_MS).unwrap(), Some(edits[4].clone()));
    assert_eq!((ours.due(), ours.desk.clone()), (None, edits[4].clone()));
    // One that arrives after the gap is taken at once.
    let next = theirs.local(below(60)).unwrap().unwrap();
    assert_eq!(
        ours.incoming(next.clone(), 1_000 + 2 * DESK_GAP_MS).unwrap(),
        Heard::Adopted(next)
    );
}

#[test]
fn a_stale_desk_is_dropped_before_it_is_checked_and_a_held_one_is_checked_when_taken() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let first = theirs.local(below(10)).unwrap().unwrap();
    let second = theirs.local(below(20)).unwrap().unwrap();
    ours.incoming(first.clone(), 0).unwrap();
    // Old, and not even a valid Desk: dropped without a word, since it could not be adopted anyway.
    let mut junk = first;
    junk.screens.clear();
    assert_eq!(ours.incoming(junk, 1_000).unwrap(), Heard::Stale);
    // Newer and invalid, inside the gap: held unchecked, and refused when its time comes.
    let mut bad = second;
    bad.screens[1].w += 1;
    assert_eq!(ours.incoming(bad, 1).unwrap(), Heard::Held);
    assert!(matches!(ours.take_due(DESK_GAP_MS), Err(DaemonError::DeskMismatch)));
    assert_eq!(ours.due(), None, "and it is not held again");
}

#[test]
fn a_held_desk_that_a_local_edit_passed_is_dropped() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let first = theirs.local(below(10)).unwrap().unwrap();
    let second = theirs.local(below(20)).unwrap().unwrap();
    ours.incoming(first, 0).unwrap();
    assert_eq!(ours.incoming(second, 1).unwrap(), Heard::Held);
    // We edit at once: version 3, which the held version 3 from HI beats only by author, and ours is LO.
    let mine = ours.local(below(30)).unwrap().unwrap();
    assert_eq!(mine.version, 3);
    // HI's held Desk is version 3 by HI: it outranks ours (LO), so it is taken ...
    assert_eq!(ours.take_due(DESK_GAP_MS).unwrap().map(|d| d.author), Some(HI));
    // ... while had ours been the higher author, it would have been dropped.
    let (mut high, mut low) = pair(HI, LO);
    let f = low.local(below(10)).unwrap().unwrap();
    let s = low.local(below(20)).unwrap().unwrap();
    high.incoming(f, 0).unwrap();
    assert_eq!(high.incoming(s, 1).unwrap(), Heard::Held);
    high.local(below(30)).unwrap();
    assert_eq!(high.take_due(DESK_GAP_MS).unwrap(), None);
    assert_eq!(high.due(), None);
}

#[test]
fn a_desk_that_is_not_ours_to_start_from_is_refused() {
    let d = first(LO, HI);
    assert!(DeskSync::new(&d, LO, PeerId([7; 16])).is_none());
}
