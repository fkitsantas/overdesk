use super::*;
use crate::tests::r;

const ME: PeerId = PeerId([1; 16]);
const PEER: PeerId = PeerId([2; 16]);

/// A tiny deterministic generator, so the property tests need no dependency and fail the same way twice.
struct Rng(u64);

impl Rng {
    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> i64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        i64::try_from((self.0 >> 33) % n).unwrap()
    }

    /// A block of one to three monitors, retried until they do not overlap.
    fn block(&mut self, most: i64) -> Block {
        loop {
            let n = 1 + self.below(most as u64);
            let rects = (0..n)
                .map(|_| {
                    r(
                        self.below(500) as i32 - 100,
                        self.below(400) as i32 - 50,
                        20 + self.below(300) as u32,
                        20 + self.below(300) as u32,
                    )
                })
                .collect();
            if let Ok(b) = Block::new(rects) {
                return b;
            }
        }
    }

    /// Any placement shape for two blocks, valid or not.
    fn placement(&mut self, mine: &Block, theirs: &Block) -> Placement {
        Placement {
            mine: self.below(mine.0.len() as u64) as u8,
            side: Side::ALL[self.below(4) as usize],
            theirs: self.below(theirs.0.len() as u64) as u8,
            offset: self.below(800) as i32 - 400,
        }
    }
}

fn whole(w: u32, h: u32) -> Block {
    Block::new(vec![r(0, 0, w, h)]).unwrap()
}

#[test]
fn a_side_round_trips_through_its_word() {
    for side in Side::ALL {
        assert_eq!(side.as_str().parse(), Ok(side));
    }
    assert_eq!("up".parse::<Side>(), Err(UnknownSide));
}

#[test]
fn a_block_is_valid_and_starts_at_the_origin() {
    let new = |v| Block::new(v).err();
    assert_eq!(new(vec![]), Some(PlaceError::Monitors));
    assert_eq!(new(vec![r(0, 0, 1, 1); MAX_MONITORS + 1]), Some(PlaceError::Monitors));
    assert_eq!(new(vec![r(0, 0, 0, 1)]), Some(LayoutError::ZeroSize.into()));
    assert_eq!(
        new(vec![r(0, 0, 10, 10), r(5, 5, 10, 10)]),
        Some(LayoutError::Overlap.into())
    );
    assert_eq!(
        new(vec![r(0, 0, 10, 10), r(i32::MAX - 5, 0, 10, 10)]),
        Some(LayoutError::OutOfRange.into())
    );
    assert_eq!(new(vec![r(i32::MIN, 0, 10, 10)]), Some(LayoutError::OutOfRange.into()));
    let b = Block::new(vec![r(-1920, 100, 1920, 1080), r(0, 300, 800, 600)]).unwrap();
    assert_eq!(b.monitors(), [r(0, 0, 1920, 1080), r(1920, 200, 800, 600)]);
}

/// The Desk the dialer used to author, written out by hand: the old rectangles for each side.
#[test]
fn from_side_matches_the_old_author_desk_for_all_four_sides() {
    let mut rng = Rng(7);
    for _ in 0..50 {
        let (mw, mh, tw, th) = (
            1 + rng.below(4000) as u32,
            1 + rng.below(3000) as u32,
            1 + rng.below(4000) as u32,
            1 + rng.below(3000) as u32,
        );
        let (mine, theirs) = (whole(mw, mh), whole(tw, th));
        for (side, at) in [
            (Side::Right, (mw as i32, 0)),
            (Side::Left, (-(tw as i32), 0)),
            (Side::Below, (0, mh as i32)),
            (Side::Above, (0, -(th as i32))),
        ] {
            let p = Placement::from_side(side, &mine, &theirs);
            let desk = desk_for(ME, PEER, &mine, &theirs, p, None).unwrap();
            let names = [ME.to_hex(), PEER.to_hex()];
            let want = [
                (ME, names[0].clone(), 0, 0, mw, mh),
                (PEER, names[1].clone(), at.0, at.1, tw, th),
            ];
            let got: Vec<_> = desk
                .screens
                .iter()
                .map(|s| (s.peer, s.name.clone(), s.x, s.y, s.w, s.h))
                .collect();
            assert_eq!(got, want, "{side:?}");
            assert_eq!((desk.version, desk.author), (1, ME));
            assert_eq!(p.origin(&mine, &theirs), Ok(at));
        }
    }
}

#[test]
fn from_side_is_valid_for_any_blocks_and_faces_outwards() {
    let mut rng = Rng(11);
    for _ in 0..300 {
        let (mine, theirs) = (rng.block(3), rng.block(3));
        for side in Side::ALL {
            let p = Placement::from_side(side, &mine, &theirs);
            assert!(p.origin(&mine, &theirs).is_ok(), "{p:?} {mine:?} {theirs:?}");
            assert_eq!(p.side, side);
        }
    }
}

#[test]
fn a_placement_reads_back_from_its_origin() {
    let mut rng = Rng(3);
    let (mut checked, mut singles) = (0, 0);
    for round in 0..4000 {
        let most = if round % 2 == 0 { 1 } else { 3 };
        let (mine, theirs) = (rng.block(most), rng.block(most));
        let p = rng.placement(&mine, &theirs);
        let Ok(at) = p.origin(&mine, &theirs) else { continue };
        checked += 1;
        let q = Placement::of(&mine, &theirs, at).expect("a valid origin has a placement");
        assert_eq!(q.origin(&mine, &theirs), Ok(at), "same desk: {p:?} {q:?}");
        assert_eq!(
            Placement::of(&mine, &theirs, q.origin(&mine, &theirs).unwrap()),
            Some(q),
            "canonical"
        );
        if most == 1 {
            singles += 1;
            assert_eq!(q, p, "one monitor each: the placement is the only explanation");
        }
    }
    assert!(
        checked > 300 && singles > 100,
        "too few valid samples: {checked} {singles}"
    );
}

#[test]
fn a_corner_a_gap_an_overlap_and_a_bad_index_are_refused() {
    let (mine, theirs) = (whole(100, 100), whole(50, 50));
    let p = |side, offset| Placement {
        mine: 0,
        side,
        theirs: 0,
        offset,
    };
    let origin = |p: Placement| p.origin(&mine, &theirs);
    assert_eq!(origin(p(Side::Right, 0)), Ok((100, 0)));
    assert_eq!(
        origin(p(Side::Right, -49)),
        Ok((100, -49)),
        "one shared pixel is enough"
    );
    assert_eq!(
        origin(p(Side::Right, -50)),
        Err(PlaceError::NoSharedEdge),
        "corner only"
    );
    assert_eq!(origin(p(Side::Below, 100)), Err(PlaceError::NoSharedEdge));
    assert_eq!(
        origin(Placement {
            mine: 1,
            ..p(Side::Left, 0)
        }),
        Err(PlaceError::BadIndex)
    );
    assert_eq!(
        origin(Placement {
            theirs: 1,
            ..p(Side::Left, 0)
        }),
        Err(PlaceError::BadIndex)
    );
    assert_eq!(origin(p(Side::Left, i32::MAX)), Err(LayoutError::OutOfRange.into()));
    // An L-shape of ours: the block hung on the lower monitor's right overlaps the upper one's extent.
    let l = Block::new(vec![r(0, 0, 100, 100), r(0, 100, 300, 100)]).unwrap();
    let t = |offset| Placement {
        mine: 1,
        side: Side::Above,
        theirs: 0,
        offset,
    };
    assert_eq!(t(150).origin(&l, &theirs), Ok((150, 50)));
    assert_eq!(t(0).origin(&l, &theirs), Err(LayoutError::Overlap.into()));
}

#[test]
fn a_snap_is_valid_and_exact_for_a_valid_wish() {
    let mut rng = Rng(5);
    for _ in 0..500 {
        let (mine, theirs) = (rng.block(3), rng.block(3));
        let want = (rng.below(1200) as i32 - 400, rng.below(1000) as i32 - 400);
        let snapped = Placement::snap(&mine, &theirs, want).expect("blocks always have a spot");
        let at = snapped.origin(&mine, &theirs).expect("a snap is valid");
        let desk = desk_for(ME, PEER, &mine, &theirs, snapped, None).unwrap();
        let rects: Vec<Rect> = desk.screens.iter().map(Rect::from).collect();
        assert!(
            rects
                .iter()
                .enumerate()
                .all(|(i, a)| rects[i + 1..].iter().all(|b| !a.overlaps(b))),
            "no overlap"
        );
        // A wish that is itself a layout is granted exactly.
        let exact = Placement::snap(&mine, &theirs, at).unwrap();
        assert_eq!(exact.origin(&mine, &theirs), Ok(at));
    }
}

#[test]
fn a_snap_goes_to_the_nearest_edge() {
    let (mine, theirs) = (whole(100, 100), whole(40, 40));
    let near = |want| {
        Placement::snap(&mine, &theirs, want)
            .unwrap()
            .origin(&mine, &theirs)
            .unwrap()
    };
    assert_eq!(
        near((300, 20)),
        (100, 20),
        "far to the right: against the right edge, following y"
    );
    assert_eq!(near((-300, -20)), (-40, -20), "far left: against the left edge");
    assert_eq!(
        near((-300, -500)),
        (-39, -40),
        "up and left: the top edge, clamped to share a pixel"
    );
    assert_eq!(near((10, 130)), (10, 100), "below");
    assert_eq!(near((30, -90)), (30, -40), "above");
}

#[test]
fn a_snap_into_an_inner_corner_stays_in_it() {
    // A laptop beside a taller display, bottoms aligned: the notch above the laptop.
    let mine = Block::new(vec![r(0, 540, 1440, 900), r(1440, 0, 2560, 1440)]).unwrap();
    let theirs = whole(1280, 720);
    let snapped = Placement::snap(&mine, &theirs, (170, -170)).unwrap();
    assert_eq!(
        snapped.origin(&mine, &theirs),
        Ok((160, -180)),
        "flush with both, not above the display"
    );
}

#[test]
fn a_snap_towards_the_far_corner_of_the_plane_goes_that_way() {
    // Theirs is wider than ours is tall, so on our left its squared distance is past i64::MAX.
    let (mine, theirs) = (whole(100, 100), whole(400, 100));
    let snapped = Placement::snap(&mine, &theirs, (i32::MAX, i32::MAX - 10)).unwrap();
    assert_eq!(snapped.origin(&mine, &theirs), Ok((100, 99)));
}

#[test]
fn a_snap_against_some_monitors_stays_clear_of_the_others() {
    let mine = Block::new(vec![r(0, 0, 1920, 1080), r(1920, 1080, 1920, 1080)]).unwrap();
    let (theirs, want) = (whole(1920, 1080), (3800, 1100));
    assert_eq!(Placement::snap(&mine, &theirs, want).unwrap().mine, 1, "the nearest");
    let snapped = Placement::snap_against(&mine, 1, &theirs, want).unwrap();
    assert_eq!(
        (snapped.mine, snapped.origin(&mine, &theirs)),
        (0, Ok((1920, 0))),
        "right of the first, slid up from the second"
    );
    assert_eq!(Placement::snap_against(&mine, 0, &theirs, want), None);
}

#[test]
fn no_valid_corner_is_nearer_than_the_snap() {
    let small = |rng: &mut Rng| {
        let (w, h) = (3 + rng.below(4) as u32, 3 + rng.below(4) as u32);
        let (left, right) = (rng.below(6) as i32, rng.below(6) as i32);
        Block::new(vec![r(0, left, w, h), r(w as i32, right, h, w)]).unwrap()
    };
    let mut rng = Rng(11);
    for _ in 0..60 {
        let (mine, theirs) = (small(&mut rng), small(&mut rng));
        let want = (rng.below(30) as i32 - 15, rng.below(30) as i32 - 15);
        let far = |at: (i32, i32)| (at.0 - want.0).pow(2) + (at.1 - want.1).pow(2);
        let all = (-40..40).flat_map(|x| (-40..40).map(move |y| (x, y)));
        let nearest = all
            .filter(|&at| Placement::of(&mine, &theirs, at).is_some())
            .map(far)
            .min();
        let at = Placement::snap(&mine, &theirs, want)
            .unwrap()
            .origin(&mine, &theirs)
            .unwrap();
        assert_eq!(Some(far(at)), nearest, "{mine:?} {theirs:?} {want:?}");
    }
}

#[test]
fn every_step_is_a_valid_placement_whatever_the_arrows() {
    let mut rng = Rng(9);
    let mut moved = 0;
    for _ in 0..300 {
        let (mine, theirs) = (rng.block(3), rng.block(3));
        let mut p = Placement::from_side(Side::ALL[rng.below(4) as usize], &mine, &theirs);
        for _ in 0..60 {
            let next = p.step(&mine, &theirs, Side::ALL[rng.below(4) as usize], rng.below(2) == 0);
            assert!(next.origin(&mine, &theirs).is_ok(), "{p:?} -> {next:?}");
            moved += usize::from(next != p);
            p = next;
        }
    }
    assert!(moved > 1000, "the walk must actually move: {moved}");
}

#[test]
fn the_arrows_slide_round_the_corner_and_flip() {
    let (mine, theirs) = (whole(800, 800), whole(100, 100));
    let start = Placement::from_side(Side::Right, &mine, &theirs);
    let to = |p: Placement| p.origin(&mine, &theirs).unwrap();
    let down = start.step(&mine, &theirs, Side::Below, false);
    assert_eq!(to(down), (800, 100), "an eighth of 800");
    assert_eq!(
        to(start.step(&mine, &theirs, Side::Below, true)),
        (800, 10),
        "fine is 10 pixels"
    );
    let flipped = start.step(&mine, &theirs, Side::Left, false);
    assert_eq!((flipped.side, to(flipped)), (Side::Left, (-100, 0)));
    assert_eq!(
        start.step(&mine, &theirs, Side::Right, false),
        start,
        "nothing further right"
    );
    // Sliding up from the right edge's top end goes round onto the top, flush right.
    let mut p = start;
    for _ in 0..20 {
        p = p.step(&mine, &theirs, Side::Above, false);
    }
    assert_eq!((p.side, to(p)), (Side::Above, (700, -100)));
    // Every side is reachable from every other by pressing its arrow, with one monitor of ours or two.
    let pair = Block::new(vec![r(0, 0, 800, 800), r(800, 0, 800, 800)]).unwrap();
    for mine in [mine, pair] {
        for from in Side::ALL {
            for goal in Side::ALL {
                let mut p = Placement::from_side(from, &mine, &theirs);
                for _ in 0..40 {
                    p = p.step(&mine, &theirs, goal, false);
                }
                assert_eq!(p.side, goal, "{from:?} to {goal:?}");
            }
        }
    }
}

#[test]
fn a_flip_past_our_other_monitor_goes_to_the_far_side_of_both() {
    let mine = Block::new(vec![r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080)]).unwrap();
    let theirs = whole(1920, 1080);
    let p = Placement::from_side(Side::Right, &mine, &theirs);
    assert_eq!(p.mine, 1);
    let q = p.step(&mine, &theirs, Side::Left, false);
    assert_eq!((q.side, q.mine), (Side::Left, 0));
    assert!(q.origin(&mine, &theirs).unwrap().0 < 0);
    // Round the corner from above our right monitor, the left side is ours on the left too.
    let mut p = Placement::from_side(Side::Above, &mine, &theirs);
    p.mine = 1;
    for _ in 0..40 {
        p = p.step(&mine, &theirs, Side::Left, false);
    }
    assert_eq!((p.side, p.mine), (Side::Left, 0));
}

#[test]
fn a_step_across_moves_on_to_our_next_monitor() {
    let mine = Block::new(vec![r(0, 0, 100, 100), r(0, 100, 200, 100)]).unwrap();
    let theirs = whole(50, 50);
    let p = Placement {
        mine: 0,
        side: Side::Right,
        theirs: 0,
        offset: 10,
    };
    let q = p.step(&mine, &theirs, Side::Right, false);
    // The old spot is 90 pixels above the lower monitor: clamped to keep one pixel shared.
    assert_eq!(
        q,
        Placement {
            mine: 1,
            offset: -49,
            ..p
        }
    );
    assert_eq!(q.origin(&mine, &theirs), Ok((200, 51)));
    assert_eq!(q.step(&mine, &theirs, Side::Right, false), q, "nothing further right");
}

#[test]
fn a_step_across_past_a_covered_spot_goes_to_the_far_side_of_all_of_ours() {
    // Right of the middle monitor, the other computer would overlap the last one by a row.
    let mine = Block::new(vec![
        r(0, 0, 1440, 2560),
        r(1440, 0, 1920, 1080),
        r(3360, 0, 1920, 1080),
    ])
    .unwrap();
    let theirs = whole(1920, 1080);
    let p = Placement {
        mine: 0,
        side: Side::Right,
        theirs: 0,
        offset: 1300,
    };
    let q = p.step(&mine, &theirs, Side::Right, false);
    assert_eq!((q.side, q.mine), (Side::Right, 2));
    assert_eq!(q.origin(&mine, &theirs), Ok((5280, 0)));
    assert_eq!(q.step(&mine, &theirs, Side::Right, false), q, "nothing further right");
}

#[test]
fn a_step_blocked_by_our_other_monitor_stops_flush_with_it() {
    // An L: their monitor sits right of the lower one, just below the upper one's corner.
    let mine = Block::new(vec![r(0, 0, 100, 100), r(0, 100, 50, 100)]).unwrap();
    let theirs = whole(40, 40);
    let p = Placement {
        mine: 1,
        side: Side::Right,
        theirs: 0,
        offset: 5,
    };
    for fine in [false, true] {
        let q = p.step(&mine, &theirs, Side::Above, fine);
        assert_eq!(q, Placement { offset: 0, ..p }, "fine {fine}");
        assert_eq!(q.origin(&mine, &theirs), Ok((50, 100)));
    }
    // From a spot the upper monitor covers, the way clear is down: never that way on an arrow up.
    let covered = Placement { offset: -10, ..p };
    assert_eq!(covered.step(&mine, &theirs, Side::Above, true), covered);
}

#[test]
fn a_block_says_where_its_corner_was() {
    let (block, at) = Block::boxed(vec![r(50, -30, 10, 10), r(-20, 40, 10, 10)]).unwrap();
    assert_eq!(at, (-20, -30));
    assert_eq!(block.monitors(), [r(70, 0, 10, 10), r(0, 70, 10, 10)]);
}

#[test]
fn a_desk_names_every_monitor_and_outranks_the_one_before() {
    let mine = Block::new(vec![r(0, 0, 100, 100), r(100, 0, 100, 100)]).unwrap();
    let theirs = Block::new(vec![r(0, 0, 50, 50), r(50, 0, 50, 50)]).unwrap();
    let p = Placement::from_side(Side::Below, &mine, &theirs);
    let first = desk_for(ME, PEER, &mine, &theirs, p, None).unwrap();
    let names: Vec<_> = first.screens.iter().map(|s| s.name.clone()).collect();
    let hex = |id: PeerId| id.to_hex();
    assert_eq!(
        names,
        [hex(ME), format!("{}:1", hex(ME)), hex(PEER), format!("{}:1", hex(PEER))]
    );
    assert!(
        first
            .screens
            .iter()
            .all(|s| s.name.len() <= overdesk_proto::MAX_SCREEN_NAME_LEN)
    );
    let second = desk_for(ME, PEER, &mine, &theirs, p, Some(&first)).unwrap();
    assert_eq!(second.version, 2);
    assert!(second.outranks(&first));
    let capped = Desk {
        version: u64::MAX,
        ..first.clone()
    };
    assert_eq!(
        desk_for(ME, PEER, &mine, &theirs, p, Some(&capped)).unwrap().version,
        u64::MAX
    );
    assert_eq!(
        desk_for(ME, PEER, &mine, &theirs, Placement { mine: 9, ..p }, None),
        Err(PlaceError::BadIndex)
    );
}

#[test]
fn every_placement_error_has_a_sentence() {
    for e in [
        PlaceError::Monitors,
        PlaceError::BadIndex,
        PlaceError::NoSharedEdge,
        LayoutError::Overlap.into(),
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn an_origin_that_is_no_layout_has_no_placement_and_a_tie_goes_to_the_first_monitor() {
    let l = Block::new(vec![r(0, 0, 100, 100), r(0, 100, 300, 100)]).unwrap();
    let t = whole(50, 50);
    assert_eq!(
        Placement::of(&l, &t, (50, 50)),
        None,
        "touches the lower monitor but overlaps the upper"
    );
    assert_eq!(Placement::of(&l, &t, (1000, 1000)), None, "touches nothing");
    assert_eq!(Placement::of(&l, &t, (100, 100)), None, "corner only");
    let two = Block::new(vec![r(0, 0, 100, 100), r(100, 0, 100, 100)]).unwrap();
    let wide = whole(100, 50);
    let p = Placement::of(&two, &wide, (50, 100)).unwrap();
    assert_eq!(
        (p.mine, p.side, p.offset),
        (0, Side::Below, 50),
        "50 pixels shared with each: the first wins"
    );
}

#[test]
fn a_screen_is_named_by_id_and_then_by_id_with_its_index() {
    assert_eq!(screen_name(PEER, 0), PEER.to_hex());
    assert_eq!(screen_name(PEER, 2), format!("{}:2", PEER.to_hex()));
    let r = Rect {
        x: -3,
        y: 4,
        w: 5,
        h: 6,
    };
    let s = desk_screen(PEER, 2, &r);
    assert_eq!(
        (s.peer, s.name.clone(), Rect::from(&s)),
        (PEER, screen_name(PEER, 2), r)
    );
}

#[test]
fn a_step_from_a_place_that_names_no_monitor_stays_where_it_is() {
    let (mine, theirs) = (whole(100, 100), whole(80, 80));
    let nowhere = Placement {
        mine: 7,
        side: Side::Right,
        theirs: 0,
        offset: 0,
    };
    assert_eq!(nowhere.step(&mine, &theirs, Side::Below, false), nowhere);
    let no_theirs = Placement {
        mine: 0,
        theirs: 7,
        ..nowhere
    };
    assert_eq!(no_theirs.step(&mine, &theirs, Side::Below, false), no_theirs);
}

#[test]
fn a_snap_skips_a_side_whose_offset_would_not_fit_a_coordinate() {
    // Not a block `Block::new` would make: its sides pass the limit that keeps every offset in range.
    let mine = Block(vec![r(0, 0, 10, u32::MAX)]);
    let theirs = Block(vec![r(0, 100, 10, 10)]);
    let at = Placement::snap(&mine, &theirs, (0, i32::MAX));
    assert!(matches!(at, Some(p) if !p.side.horizontal()), "{at:?}");
}
