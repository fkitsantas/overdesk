use super::*;
use overdesk_proto::Rect;

const OTHER: PeerId = PeerId([2; 16]);

fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

fn me() -> BlockView {
    BlockView {
        id: PeerId([1; 16]),
        name: "Mac".into(),
        os: None,
        monitors: vec![r(0, 0, 1600, 900), r(1600, 0, 2560, 1440)],
        online: true,
        placement: None,
    }
}

/// The other computer's one monitor, at `at` on the desk, with the placement that explains it.
fn other_at(at: (i32, i32), online: bool) -> BlockView {
    let mut other = BlockView {
        id: OTHER,
        name: "Studio".into(),
        os: None,
        monitors: vec![r(at.0, at.1, 1280, 720)],
        online,
        placement: None,
    };
    let (m, mo) = boxed(&me()).unwrap();
    let (t, to) = boxed(&other).unwrap();
    other.placement = Placement::of(&m, &t, (to.0 - mo.0, to.1 - mo.1));
    other
}

fn desk(other: Option<BlockView>) -> DeskView {
    DeskView { me: me(), other }
}

/// Studio on the right of monitor 2.
fn right() -> DeskView {
    desk(Some(other_at((4160, 0), true)))
}

fn arrow(m: &mut Moves, d: &DeskView, dir: Side) {
    m.nudge(d, dir, false);
}

#[test]
fn the_move_button_picks_a_computer_up_and_says_how_to_put_it_down() {
    let d = right();
    let mut m = Moves::default();
    assert_eq!(m.held(), None);
    assert_eq!(m.press(&d, OTHER), None, "picking up sends nothing");
    assert_eq!(m.held(), Some(OTHER));
    assert_eq!(
        m.line(&d),
        "Studio picked up. Arrow keys move it, Enter drops it, Escape cancels."
    );
    assert_eq!(
        m.press(&d, PeerId([9; 16])),
        None,
        "there is no such computer on the desk"
    );
}

#[test]
fn arrows_step_through_places_that_fit_and_each_step_is_said() {
    let d = right();
    let mut m = Moves::default();
    m.press(&d, OTHER);
    arrow(&mut m, &d, Side::Below);
    let moved = m.line(&d);
    assert!(moved.starts_with("Studio, right of your monitor 2, "), "{moved}");
    assert!(moved.ends_with("pixels down"), "slid along the edge: {moved}");
    assert!(m.blocks(&d)[1].monitors[0].y > 0, "and drawn there");
    arrow(&mut m, &d, Side::Right);
    assert_eq!(m.line(&d), "Nothing further right.", "nothing lies that way");
    arrow(&mut m, &d, Side::Right);
    assert_eq!(
        m.line(&d),
        "Still nothing further right.",
        "a repeat reads differently, so a reader says it again"
    );
    arrow(&mut m, &d, Side::Right);
    assert_eq!(m.line(&d), "Nothing further right.");
    // Whatever keys are pressed, the place always fits: no step can leave the rules.
    let (mine, _) = boxed(&d.me).unwrap();
    for (i, dir) in Side::ALL.into_iter().cycle().take(80).enumerate() {
        m.nudge(&d, dir, i % 3 == 0);
        let at = m.held.unwrap().at;
        let (theirs, _) = boxed(d.other.as_ref().unwrap()).unwrap();
        assert!(at.origin(&mine, &theirs).is_ok(), "step {i} {dir:?}: {at:?}");
    }
}

#[test]
fn a_fine_step_is_smaller_than_a_whole_one() {
    let d = right();
    let along = |fine| {
        let mut m = Moves::default();
        m.press(&d, OTHER);
        m.nudge(&d, Side::Below, fine);
        m.held.unwrap().at.offset
    };
    assert_eq!(along(true), 10);
    assert!(along(false) > 10);
}

#[test]
fn dropping_sends_the_new_place_and_says_it_and_dropping_where_it_was_sends_nothing() {
    let d = right();
    let mut m = Moves::default();
    m.press(&d, OTHER);
    assert_eq!(m.press(&d, OTHER), None, "put straight down again");
    assert_eq!(m.line(&d), "Studio stays right of your monitor 2.");
    assert_eq!(m.held(), None);
    m.press(&d, OTHER);
    arrow(&mut m, &d, Side::Below);
    let at = m.held.unwrap().at;
    assert_eq!(
        m.press(&d, OTHER),
        Some(Command::Arrange {
            peer: OTHER,
            placement: at
        })
    );
    assert_eq!(m.held(), None);
    assert_eq!(m.line(&d), "Studio is now right of your monitor 2.");
}

#[test]
fn escape_puts_the_computer_back_and_says_so() {
    let d = right();
    let mut m = Moves::default();
    m.cancel();
    assert_eq!(
        m.line(&d),
        "Studio, right of your monitor 2",
        "nothing was held: nothing is said"
    );
    m.press(&d, OTHER);
    arrow(&mut m, &d, Side::Below);
    m.cancel();
    assert_eq!(m.held(), None);
    assert_eq!(m.line(&d), "Move cancelled.");
    assert_eq!(m.blocks(&d)[1], d.other.clone().unwrap(), "it is where it was");
    m.nudge(&d, Side::Below, false);
    assert_eq!(m.line(&d), "Move cancelled.", "arrows do nothing when nothing is held");
}

#[test]
fn an_offline_computer_is_moved_too_and_one_with_no_place_says_it_cannot() {
    let away = desk(Some(other_at((4160, 0), false)));
    let mut m = Moves::default();
    assert_eq!(m.line(&away), "Studio, offline, right of your monitor 2");
    m.press(&away, OTHER);
    assert_eq!(m.held(), Some(OTHER));
    // A computer whose monitors overlap this one's has no place to start from.
    let lost = desk(Some(BlockView {
        placement: None,
        ..other_at((100, 100), true)
    }));
    let mut m = Moves::default();
    assert_eq!(m.press(&lost, OTHER), None);
    assert_eq!(m.held(), None);
    assert_eq!(m.line(&lost), "Studio can't be moved yet.");
}

#[test]
fn the_pointer_drop_is_sent_and_said() {
    let d = right();
    let p = Placement {
        mine: 0,
        side: Side::Above,
        theirs: 0,
        offset: 40,
    };
    let mut m = Moves::default();
    m.press(&d, OTHER);
    assert_eq!(
        m.arranged(&d, OTHER, p),
        Command::Arrange {
            peer: OTHER,
            placement: p
        }
    );
    assert_eq!(m.held(), None, "a pointer drop ends a pick-up");
    assert_eq!(m.line(&d), "Studio is now above your monitor 1.");
}

#[test]
fn a_move_made_on_the_other_computer_is_said_and_one_made_here_is_not() {
    let (before, after) = (right(), desk(Some(other_at((4160, 200), true))));
    let mut m = Moves::default();
    m.settle(Some(&before), Some(&after));
    assert_eq!(
        m.line(&after),
        "Studio was moved on the other computer. It is now right of your monitor 2."
    );
    // Our own move, once the controller shows it, is not announced as someone else's.
    let mut m = Moves::default();
    m.press(&before, OTHER);
    m.nudge(&before, Side::Below, true);
    let at = m.held.unwrap().at;
    m.press(&before, OTHER);
    let done = desk(placed_at(&before.me, before.other.as_ref().unwrap(), at));
    m.settle(Some(&before), Some(&done));
    assert_eq!(m.line(&done), "Studio is now right of your monitor 2.");
    // Held while the other computer moves it: the pick-up ends.
    let mut m = Moves::default();
    m.press(&before, OTHER);
    m.settle(Some(&before), Some(&after));
    assert_eq!(m.held(), None);
    assert!(
        m.line(&after).starts_with("Move cancelled. Studio was moved"),
        "{}",
        m.line(&after)
    );
    // Nothing moved: nothing said.
    let mut m = Moves::default();
    m.settle(Some(&before), Some(&right()));
    assert_eq!(m.line(&before), "Studio, right of your monitor 2");
}

#[test]
fn our_own_monitors_changing_is_not_said_as_a_move() {
    let before = right();
    // This computer's second monitor grew: Studio's rectangles shift, its placement does not.
    let mut after = right();
    after.me.monitors[1].w += 320;
    after.other.as_mut().unwrap().monitors[0].x += 320;
    let mut m = Moves::default();
    m.press(&before, OTHER);
    m.settle(Some(&before), Some(&after));
    assert_eq!(m.held(), Some(OTHER), "the pick-up goes on");
    assert!(!m.line(&after).contains("was moved"), "{}", m.line(&after));
    // No placement from the controller on either side: the one worked out from the monitors is
    // compared, so the same change is still no move...
    let unplaced = |mut d: DeskView| {
        d.other.as_mut().unwrap().placement = None;
        d
    };
    let (before, after) = (unplaced(before), unplaced(after));
    m.settle(Some(&before), Some(&after));
    assert_eq!(m.held(), Some(OTHER), "the pick-up goes on");
    assert!(!m.line(&after).contains("was moved"), "{}", m.line(&after));
    // ...while Studio really moving is.
    m.settle(Some(&before), Some(&unplaced(desk(Some(other_at((4160, 200), true))))));
    assert_eq!(m.held(), None);
}

#[test]
fn another_computer_or_none_on_the_desk_clears_what_was_held_and_said() {
    let d = right();
    let mut m = Moves::default();
    m.press(&d, OTHER);
    let mut elsewhere = other_at((4160, 0), true);
    elsewhere.id = PeerId([7; 16]);
    m.settle(Some(&d), Some(&desk(Some(elsewhere))));
    assert_eq!(
        (m.held(), m.line(&d).as_str()),
        (None, "Studio, right of your monitor 2")
    );
    m.press(&d, OTHER);
    m.settle(Some(&d), Some(&desk(None)));
    assert_eq!(m.held(), None);
    m.press(&d, OTHER);
    m.settle(Some(&d), None);
    assert_eq!(m.held(), None);
    assert_eq!(Moves::default().line(&desk(None)), "");
    assert_eq!(
        Moves::default().blocks(&desk(None)).len(),
        1,
        "alone: only this computer"
    );
}

/// A desk of this computer and two others, where `Studio`'s placement is against the first of them: the caller's own rule.
struct Three(DeskView);

impl Seats for Three {
    fn mine(&self) -> &BlockView {
        self.0.mine()
    }
    fn others(&self) -> &[BlockView] {
        self.0.others()
    }
    fn placement(&self, _: PeerId) -> Option<Placement> {
        Some(Placement {
            mine: 7,
            side: Side::Left,
            theirs: 0,
            offset: 0,
        })
    }
    fn step(&self, _: PeerId, at: Placement, _: Side, _: bool) -> Option<Placement> {
        Some(Placement {
            offset: at.offset + 999,
            ..at
        })
    }
    fn place(&self, _: PeerId, at: Placement) -> Option<BlockView> {
        let mut b = self.0.other.clone()?;
        b.monitors[0].x = i32::from(at.mine);
        Some(b)
    }
    fn words(&self, _: PeerId, at: Placement) -> String {
        format!("left of Den's monitor {}", at.mine)
    }
    fn sits(&self, other: &BlockView) -> String {
        format!("{} sits somewhere", other.name)
    }
}

#[test]
fn a_desk_that_places_against_any_computer_says_and_draws_what_it_decides() {
    let d = Three(right());
    let mut m = Moves::default();
    assert_eq!(m.line(&d), "Studio sits somewhere");
    m.press(&d, OTHER);
    m.nudge(&d, Side::Below, false);
    assert_eq!(m.line(&d), "Studio, left of Den's monitor 7, 999 pixels down");
    assert_eq!(m.blocks(&d)[1].monitors[0].x, 7, "the ghost is where the caller put it");
    let sent = m.press(&d, OTHER);
    assert!(matches!(sent, Some(Command::Arrange { placement, .. }) if placement.offset == 999));
    assert_eq!(m.line(&d), "Studio is now left of Den's monitor 7.");
}

#[test]
fn any_other_computer_that_moved_by_itself_is_said_and_ends_the_pick_up() {
    let before = Three(right());
    let after = Three(desk(Some(other_at((4160, 40), true))));
    let mut m = Moves::default();
    m.press(&before, OTHER);
    m.settle(Some(&before), Some(&after));
    assert_eq!(m.held(), None);
    assert_eq!(
        m.line(&after),
        "Move cancelled. Studio was moved on the other computer. It is now left of Den's monitor 7."
    );
}

#[test]
fn origins_too_far_apart_to_subtract_give_no_placement_and_no_panic() {
    let mut d = desk(Some(other_at((4160, 0), true)));
    d.me.monitors = vec![r(2_000_000_000, 0, 1600, 900)];
    d.me.placement = None;
    let other = d.other.as_mut().unwrap();
    other.monitors = vec![r(-2_100_000_000, 0, 1280, 720)];
    other.placement = None;
    assert_eq!(d.placement(OTHER), None);
}

/// The real desk whose `step` never moves: `None` (no way to go) or the same place (blocked).
struct Stuck(DeskView, bool);

impl Seats for Stuck {
    fn mine(&self) -> &BlockView {
        self.0.mine()
    }
    fn others(&self) -> &[BlockView] {
        self.0.others()
    }
    fn placement(&self, peer: PeerId) -> Option<Placement> {
        self.0.placement(peer)
    }
    fn step(&self, _: PeerId, at: Placement, _: Side, _: bool) -> Option<Placement> {
        self.1.then_some(at)
    }
    fn place(&self, peer: PeerId, at: Placement) -> Option<BlockView> {
        self.0.place(peer, at)
    }
    fn words(&self, peer: PeerId, at: Placement) -> String {
        self.0.words(peer, at)
    }
    fn sits(&self, other: &BlockView) -> String {
        self.0.sits(other)
    }
}

#[test]
fn a_step_with_nowhere_to_go_says_nothing_and_a_blocked_one_names_the_way_and_then_still_blocked() {
    let mut m = Moves::default();
    m.press(&right(), OTHER);
    let said = m.line(&right());
    m.nudge(&Stuck(right(), false), Side::Left, false);
    assert_eq!(m.line(&right()), said, "no step: the line stays");
    for (dir, way) in [
        (Side::Left, "left"),
        (Side::Right, "right"),
        (Side::Above, "up"),
        (Side::Below, "down"),
    ] {
        let d = Stuck(right(), true);
        m.nudge(&d, dir, false);
        assert_eq!(m.line(&d), format!("Nothing further {way}."));
        m.nudge(&d, dir, false);
        assert_eq!(m.line(&d), format!("Still nothing further {way}."));
    }
}

#[test]
fn a_computer_that_left_the_desk_while_held_is_put_down_by_the_next_arrow() {
    let mut m = Moves::default();
    m.press(&right(), OTHER);
    m.nudge(&desk(None), Side::Left, false);
    assert_eq!(m.held(), None);
}
