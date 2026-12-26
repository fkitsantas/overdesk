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

#[test]
fn new_monitors_of_ours_are_written_into_the_desk_by_the_peer_and_adopted_by_us() {
    for (a, b) in [(LO, HI), (HI, LO)] {
        let (mut ours, mut theirs) = pair(a, b);
        // A's second monitor was plugged in below the first.
        let wider = Block::new(vec![rect(0, 0, 1000, 600), rect(0, 600, 1000, 600)]).unwrap();
        assert!(ours.mine_changed(wider.clone(), 0));
        assert!(!ours.mine_changed(wider.clone(), 0), "the same monitors are no change");
        let desk = theirs.peer_changed(wider).unwrap().unwrap();
        assert_eq!((desk.version, desk.author), (2, b));
        assert_eq!(screens(&desk, a).len(), 2);
        // B keeps its place against A's first monitor, and A takes the Desk (its monitors match its own).
        assert_eq!(gap(&desk, a, b).0.abs(), 1000);
        assert!(matches!(ours.incoming(desk.clone(), 0), Ok(Heard::Adopted(d)) if d == desk));
    }
}

#[test]
fn a_desk_written_before_the_peer_heard_of_our_new_monitors_is_stale_not_fatal() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let stale = theirs.local(below(0)).unwrap().unwrap();
    let wider = Block::new(vec![rect(0, 0, 1200, 600)]).unwrap();
    assert!(ours.mine_changed(wider.clone(), 0));
    assert!(matches!(ours.incoming(stale, 0), Ok(Heard::Stale)));
    // The Desk written around the new monitors is still taken, and ends the wait.
    let desk = theirs.peer_changed(wider).unwrap().unwrap();
    assert!(matches!(ours.incoming(desk, 0), Ok(Heard::Adopted(_))));
    assert_eq!(ours.answer_due(), None);
}

#[test]
fn a_peer_that_never_answers_our_new_monitors_is_overdue_after_the_answer_time() {
    let (mut ours, _) = pair(LO, HI);
    assert!(!ours.unanswered(u64::MAX));
    assert!(ours.mine_changed(Block::new(vec![rect(0, 0, 1200, 600)]).unwrap(), 1000));
    assert!(!ours.unanswered(1000 + ANSWER_MS - 1));
    assert!(ours.unanswered(1000 + ANSWER_MS));
}

#[test]
fn both_computers_changing_monitors_at_once_leaves_neither_waiting() {
    for (a, b) in [(LO, HI), (HI, LO)] {
        let (mut sa, mut sb) = pair(a, b);
        let wide = |w| Block::new(vec![rect(0, 0, w, 600)]).unwrap();
        assert!(sa.mine_changed(wide(1200), 0));
        assert!(sb.mine_changed(wide(900), 0));
        // Each hears the other's monitors and writes a Desk before the other's Desk arrives.
        let da = sa.incoming_monitors(wide(900), 0).unwrap().unwrap();
        let db = sb.incoming_monitors(wide(1200), 0).unwrap().unwrap();
        sa.incoming(db, 0).unwrap();
        sb.incoming(da, 0).unwrap();
        assert_eq!((sa.answer_due(), sb.answer_due()), (None, None));
        assert_eq!(sa.desk, sb.desk);
    }
}

#[test]
fn a_held_answer_that_a_local_edit_passed_still_ends_the_wait() {
    let (mut high, mut low) = pair(HI, LO);
    let early = low.local(below(10)).unwrap().unwrap();
    high.incoming(early, 0).unwrap();
    let wider = Block::new(vec![rect(0, 0, 1200, 600)]).unwrap();
    assert!(high.mine_changed(wider.clone(), 1));
    let answer = low.peer_changed(wider).unwrap().unwrap();
    assert_eq!(high.incoming(answer, 2).unwrap(), Heard::Held);
    high.local(below(30)).unwrap().expect("a change");
    assert_eq!(high.take_due(DESK_GAP_MS).unwrap(), None);
    assert_eq!(high.answer_due(), None);
}

#[test]
fn a_held_answer_that_the_peers_new_monitors_replaced_still_ends_the_wait() {
    let (mut high, mut low) = pair(HI, LO);
    let early = low.local(below(10)).unwrap().unwrap();
    high.incoming(early, 0).unwrap();
    let wider = Block::new(vec![rect(0, 0, 1200, 600)]).unwrap();
    assert!(high.mine_changed(wider.clone(), 1));
    let answer = low.peer_changed(wider).unwrap().unwrap();
    assert_eq!(high.incoming(answer, 2).unwrap(), Heard::Held);
    let theirs = Block::new(vec![rect(0, 0, 900, 600)]).unwrap();
    high.peer_changed(theirs).unwrap().expect("new monitors");
    assert_eq!(high.answer_due(), None);
}

#[test]
fn a_losing_desk_around_our_old_monitors_does_not_end_the_wait() {
    let (mut high, mut low) = pair(HI, LO);
    let old = low.local(below(10)).unwrap().unwrap();
    high.local(below(30)).unwrap().expect("a change");
    assert!(high.mine_changed(Block::new(vec![rect(0, 0, 1200, 600)]).unwrap(), 0));
    assert_eq!(high.incoming(old, 0).unwrap(), Heard::Stale);
    assert_eq!(high.answer_due(), Some(ANSWER_MS));
}

#[test]
fn the_monitors_already_agreed_write_no_desk() {
    let (mut ours, _) = pair(LO, HI);
    let same = Block::new(vec![rect(0, 0, 800, 600)]).unwrap();
    assert!(matches!(ours.peer_changed(same), Ok(None)));
}

#[test]
fn the_peers_new_monitors_replace_its_old_ones_in_a_desk_one_version_on() {
    let (mut ours, _) = pair(LO, HI);
    let below_ours = ours.local(below(0)).unwrap().unwrap();
    // Its one monitor is now two in a column, and the saved placement still fits.
    let theirs = Block::new(vec![rect(0, 0, 800, 300), rect(0, 300, 800, 300)]).unwrap();
    let desk = ours.peer_changed(theirs).unwrap().unwrap();
    assert_eq!((desk.version, desk.author), (below_ours.version + 1, LO));
    assert_eq!(screens(&desk, HI).len(), 2);
    // The Desk passes the rules the other computer applies.
    let (me, other) = (
        Block::new(vec![rect(0, 0, 1000, 600)]).unwrap(),
        Block::new(screens(&desk, HI)).unwrap(),
    );
    assert!(adopt_desk(Desk { author: LO, ..desk }, (HI, &other), (LO, &me)).is_ok());
}

#[test]
fn a_flood_of_monitor_lists_is_held_to_one_per_gap_and_the_newest_wins() {
    let (mut ours, _) = pair(LO, HI);
    let wide = |w| Block::new(vec![rect(0, 0, w, 600)]).unwrap();
    assert!(ours.incoming_monitors(wide(900), 1_000).unwrap().is_some());
    assert_eq!(ours.monitors_due(), None);
    // Inside the gap: held, the last to arrive kept, even when it is the list already in force.
    for w in [1100, 1200, 900] {
        assert_eq!(ours.incoming_monitors(wide(w), 1_010), Ok(None));
    }
    assert_eq!(ours.peer.1, wide(900));
    assert_eq!(ours.monitors_due(), Some(1_000 + DESK_GAP_MS));
    assert_eq!(ours.take_due_monitors(1_000 + DESK_GAP_MS - 1), None);
    assert_eq!(ours.take_due_monitors(1_000 + DESK_GAP_MS), Some(wide(900)));
    assert_eq!(ours.monitors_due(), None);
}

#[test]
fn a_monitor_list_after_the_gap_drops_an_older_held_one() {
    let (mut ours, _) = pair(LO, HI);
    let wide = |w| Block::new(vec![rect(0, 0, w, 600)]).unwrap();
    ours.incoming_monitors(wide(900), 0).unwrap();
    assert_eq!(ours.incoming_monitors(wide(1100), 1), Ok(None));
    assert!(ours.incoming_monitors(wide(1200), DESK_GAP_MS).unwrap().is_some());
    assert_eq!((ours.monitors_due(), ours.peer.1.clone()), (None, wide(1200)));
}

#[test]
fn new_monitors_from_the_peer_build_on_a_held_desk() {
    let (mut ours, mut theirs) = pair(LO, HI);
    let first_edit = theirs.local(below(50)).unwrap().unwrap();
    ours.incoming(first_edit, 0).unwrap();
    let last_drag = theirs.local(below(100)).unwrap().unwrap();
    assert_eq!(ours.incoming(last_drag.clone(), 1).unwrap(), Heard::Held);
    let wide = Block::new(vec![rect(0, 0, 900, 600)]).unwrap();
    let desk = ours.peer_changed(wide).unwrap().expect("new monitors");
    assert_eq!((desk.version, desk.author), (last_drag.version + 1, LO));
    assert_eq!(gap(&desk, LO, HI), (-100, -600), "the peer's last drag is kept");
}
