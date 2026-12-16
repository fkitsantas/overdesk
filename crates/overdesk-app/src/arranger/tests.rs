use super::*;
use crate::motion::tests::{Rig, brand_dark};
use iced::keyboard;
use iced::{Length, window};
use std::time::Duration;

const SIZE: Size = Size::new(600.0, 300.0);
const BLACK: [u8; 3] = [0, 0, 0];

fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

fn block(n: u8, name: &str, monitors: Vec<Rect>, online: bool) -> BlockView {
    BlockView {
        id: PeerId([n; 16]),
        name: name.into(),
        os: None,
        monitors,
        online,
        placement: None,
    }
}

/// This computer: two monitors side by side, the second the larger.
fn me() -> BlockView {
    block(1, "Studio", vec![r(0, 0, 1600, 900), r(1600, 0, 2560, 1440)], true)
}

/// A computer of one monitor, placed where `at` says against `me()`, with the placement it has there.
fn other_at(at: (i32, i32), online: bool) -> BlockView {
    let mut other = block(2, "Laptop", vec![r(at.0, at.1, 1280, 720)], online);
    let (m, mo) = boxed(&me()).unwrap();
    let (t, to) = boxed(&other).unwrap();
    other.placement = Placement::of(&m, &t, (to.0 - mo.0, to.1 - mo.1));
    other
}

/// The other computer to the right of both monitors, level with the first.
fn right_of_both() -> BlockView {
    other_at((4160, 0), true)
}

fn arranger(blocks: Vec<BlockView>) -> Arranger<'static, (PeerId, Placement)> {
    Arranger::new(blocks, |peer, p| (peer, p))
}

fn rig(arranger: Arranger<'static, (PeerId, Placement)>) -> Rig<'static, (PeerId, Placement)> {
    let mut rig = Rig::new(
        iced::widget::canvas(arranger).width(Length::Fill).height(Length::Fill),
        SIZE,
    );
    rig.pixels(&brand_dark()); // draws once: the layout the pointer is tested against
    rig
}

fn centre(r: Rectangle) -> Point {
    Point::new(r.center_x(), r.center_y())
}

fn press(rig: &mut Rig<'_, (PeerId, Placement)>) {
    rig.send(Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)));
}

fn release(rig: &mut Rig<'_, (PeerId, Placement)>) {
    rig.send(Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)));
}

/// Where each monitor is on the canvas and how many canvas pixels a desk pixel is.
fn laid(blocks: &[BlockView]) -> (f32, Vec<Rectangle>) {
    let (fit, rects) = lay_out(blocks, SIZE).unwrap();
    (fit.scale, rects)
}

// ---- words ----

#[test]
fn a_place_is_said_against_a_numbered_monitor_or_the_only_screen() {
    let p = |side, mine| Placement {
        mine,
        side,
        theirs: 0,
        offset: 0,
    };
    assert_eq!(place_words(p(Side::Above, 1), 2), "above your monitor 2");
    assert_eq!(place_words(p(Side::Left, 0), 2), "left of your monitor 1");
    assert_eq!(place_words(p(Side::Right, 0), 1), "right of your screen");
    assert_eq!(
        place_words(p(Side::Below, 0), 1),
        "below your screen",
        "a lone screen is not 'monitor 1'"
    );
}

#[test]
fn a_slide_along_the_edge_is_said_in_pixels_and_the_way_it_went() {
    let p = |side, offset| Placement {
        mine: 0,
        side,
        theirs: 0,
        offset,
    };
    assert_eq!(offset_words(p(Side::Right, 0)), None);
    assert_eq!(offset_words(p(Side::Right, 120)).as_deref(), Some("120 pixels down"));
    assert_eq!(offset_words(p(Side::Left, -5)).as_deref(), Some("5 pixels up"));
    assert_eq!(offset_words(p(Side::Above, 30)).as_deref(), Some("30 pixels right"));
    assert_eq!(offset_words(p(Side::Below, -30)).as_deref(), Some("30 pixels left"));
}

#[test]
fn the_map_is_read_out_with_every_monitor_numbered_and_where_the_other_computer_sits() {
    let said = reading(&[me(), right_of_both()]);
    assert_eq!(
        said,
        "Desk. Your monitors: 1 is 1600 by 900 pixels, 2 is 2560 by 1440 pixels. Laptop, right of your monitor 2."
    );
    let lone = reading(&[block(1, "Mac", vec![r(0, 0, 1440, 900)], true)]);
    assert_eq!(lone, "Desk. Your screen is 1440 by 900 pixels.");
    let away = reading(&[me(), other_at((4160, 0), false)]);
    assert!(away.ends_with("Laptop, offline, right of your monitor 2."), "{away}");
    assert_eq!(reading(&[]), "Desk. ");
}

// ---- snapping ----

#[test]
fn a_drag_snaps_to_the_nearest_valid_place_with_a_free_offset_along_the_edge() {
    let (me, other) = (me(), right_of_both());
    let place = |dx, dy| snap_drag(&me, &other, (dx, dy)).unwrap();
    // Slid down along the right edge: still on the right of monitor 2, 200 pixels lower.
    let p = place(0.0, 200.0);
    assert_eq!((p.side, p.mine, p.offset), (Side::Right, 1, 200));
    // Dragged over the top of the first monitor: above it, its left edge where the pointer put it.
    let p = place(-4000.0, -800.0);
    assert_eq!((p.side, p.mine, p.offset), (Side::Above, 0, 160));
    // Dragged under the second monitor.
    let p = place(-2000.0, 1700.0);
    assert_eq!((p.side, p.mine, p.offset), (Side::Below, 1, 560));
    // Every answer is a place that fits: no overlap, an edge in common.
    for (dx, dy) in [(0.0, 0.0), (-3000.0, 300.0), (-100.0, -100.0), (9000.0, 9000.0)] {
        let p = place(dx, dy);
        let (m, _) = boxed(&me).unwrap();
        let (t, _) = boxed(&other).unwrap();
        assert!(p.origin(&m, &t).is_ok(), "{p:?} for {dx},{dy}");
    }
    assert_eq!(
        snap_drag(&me, &block(2, "none", vec![], true), (0.0, 0.0)),
        None,
        "no monitors, no place"
    );
}

#[test]
fn a_computer_placed_at_a_place_has_its_monitors_there() {
    let (me, other) = (me(), right_of_both());
    let p = Placement {
        mine: 0,
        side: Side::Above,
        theirs: 0,
        offset: 100,
    };
    let at = placed_at(&me, &other, p).unwrap();
    assert_eq!(at.monitors, vec![r(100, -720, 1280, 720)]);
    assert_eq!((at.name.as_str(), at.placement), ("Laptop", Some(p)));
    let off = Placement { offset: 5000, ..p };
    assert!(placed_at(&me, &other, off).is_none(), "a place with no shared edge");
}

// ---- the pointer ----

#[test]
fn dragging_the_other_computer_over_this_one_and_letting_go_sends_where_it_snapped() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let mut rig = rig(arranger(blocks));
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    // Over the first monitor's top edge: 4000 desk pixels left, 800 up.
    let to = Point::new(start.x - 4000.0 * scale, start.y - 800.0 * scale);
    rig.move_to(to.x, to.y);
    assert!(rig.msgs.is_empty(), "nothing is sent while dragging, only on the drop");
    release(&mut rig);
    let [(peer, p)] = rig.msgs.as_slice() else {
        panic!("one Arrange, got {:?}", rig.msgs)
    };
    assert_eq!(*peer, PeerId([2; 16]));
    assert_eq!((p.side, p.mine), (Side::Above, 0));
    let expected = snap_drag(&me(), &right_of_both(), (-4000.0, -800.0)).unwrap();
    assert_eq!(
        (p.side, p.mine, p.theirs),
        (expected.side, expected.mine, expected.theirs)
    );
    assert!((p.offset - expected.offset).abs() <= 2, "{p:?} {expected:?}");
}

#[test]
fn a_click_without_a_drag_picks_the_other_computer_up_and_one_on_this_computer_does_nothing() {
    let blocks = vec![me(), right_of_both()];
    let (_, rects) = laid(&blocks);
    let tapped = Placement {
        mine: 9,
        side: Side::Left,
        theirs: 9,
        offset: 9,
    };
    let mut plain = rig(arranger(blocks.clone()));
    let mut map = arranger(blocks);
    map.on_tap = Some(Box::new(move |peer| (peer, tapped)));
    let mut rig = rig(map);
    let mine = centre(rects[1]);
    rig.move_to(mine.x, mine.y);
    press(&mut rig);
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "this computer is never picked up");
    let other = centre(rects[2]);
    rig.move_to(other.x, other.y);
    press(&mut rig);
    rig.move_to(other.x + 2.0, other.y); // inside the slop: still a click
    release(&mut rig);
    assert_eq!(rig.msgs, vec![(PeerId([2; 16]), tapped)]);
    plain.move_to(other.x, other.y);
    press(&mut plain);
    release(&mut plain);
    assert!(plain.msgs.is_empty(), "without on_tap a click does nothing");
}

#[test]
fn a_drag_shows_where_it_will_land_before_the_drop() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let mut rig = rig(arranger(blocks));
    let at = |rig: &mut Rig<'_, _>, p: Point| rig.pixels(&brand_dark()).at(p.x as u32, p.y as u32);
    // Above the first monitor there is nothing yet.
    let above = Point::new(rects[0].center_x(), rects[0].y - 30.0);
    assert_eq!(at(&mut rig, above), BLACK);
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x - 4000.0 * scale, start.y - 800.0 * scale);
    assert_ne!(at(&mut rig, above), BLACK, "the ghost is drawn above the first monitor");
    release(&mut rig);
    rig.msgs.clear();
}

#[test]
fn a_click_or_a_small_wobble_moves_nothing_and_neither_does_dropping_it_where_it_was() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let mut rig = rig(arranger(blocks));
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "a click");
    press(&mut rig);
    rig.move_to(start.x + DRAG_SLOP - 1.0, start.y);
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "inside the slop");
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x + DRAG_SLOP + 2.0, start.y);
    release(&mut rig);
    assert!(
        rig.msgs.is_empty(),
        "past the slop but dropped on the place it already has"
    );
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 60.0 * scale);
    release(&mut rig);
    assert_eq!(rig.msgs.len(), 1, "slid down the edge: that is a move");
}

#[test]
fn this_computer_cannot_be_dragged_and_letting_go_off_the_map_or_pressing_escape_undoes_a_drag() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let mut rig = rig(arranger(blocks));
    let mine = centre(rects[1]);
    rig.move_to(mine.x, mine.y);
    press(&mut rig);
    rig.move_to(mine.x + 80.0, mine.y + 60.0);
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "this computer's monitors stay as the OS has them");
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 150.0 * scale);
    rig.cursor = mouse::Cursor::Available(Point::new(-30.0, -30.0)); // off the map
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "dropped off the map: cancelled");
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 150.0 * scale);
    rig.send(Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Named(keyboard::key::Named::Escape),
        modified_key: keyboard::Key::Named(keyboard::key::Named::Escape),
        physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    }));
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "Escape");
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 150.0 * scale);
    rig.send(Event::Window(window::Event::Unfocused));
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "losing the window");
    // The pointer leaves the window: the release may never come, so a later move back must not carry the drag on.
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 150.0 * scale);
    rig.send(Event::Mouse(mouse::Event::CursorLeft));
    rig.move_to(start.x, start.y + 150.0 * scale);
    release(&mut rig);
    assert!(rig.msgs.is_empty(), "the pointer left: the drag is over");
}

#[test]
fn an_offline_computer_can_be_moved_and_one_with_no_monitors_cannot() {
    let blocks = vec![me(), other_at((4160, 0), false)];
    let (scale, rects) = laid(&blocks);
    let mut rig = rig(arranger(blocks));
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x, start.y + 200.0 * scale);
    release(&mut rig);
    assert_eq!(rig.msgs.len(), 1, "moving an offline computer only saves the place");
    let none = vec![me(), block(2, "Laptop", vec![], false)];
    let mut rig = self::rig(arranger(none));
    rig.move_to(300.0, 150.0);
    press(&mut rig);
    rig.move_to(320.0, 150.0);
    release(&mut rig);
    assert!(rig.msgs.is_empty());
}

#[test]
fn the_hand_shows_what_can_be_grabbed() {
    use iced::widget::canvas::Program as _;
    let blocks = vec![me(), right_of_both()];
    let (_, rects) = laid(&blocks);
    let a = arranger(blocks);
    let state = ArrangerState::default();
    let bounds = Rectangle::with_size(SIZE);
    let theme = brand_dark();
    let host = Rig::<()>::new(iced::widget::space(), SIZE);
    let over = |p: Point| mouse::Cursor::Available(p);
    assert_eq!(
        a.mouse_interaction(&state, bounds, over(centre(rects[2]))),
        mouse::Interaction::default(),
        "nothing is laid out yet"
    );
    a.draw(&state, &host.r, &theme, bounds, mouse::Cursor::Unavailable);
    assert_eq!(
        a.mouse_interaction(&state, bounds, over(centre(rects[2]))),
        mouse::Interaction::Grab
    );
    assert_eq!(
        a.mouse_interaction(&state, bounds, over(centre(rects[1]))),
        mouse::Interaction::default(),
        "this computer is fixed"
    );
}

// ---- frames, glow and moves ----

fn frame(a: &Arranger<'_, (PeerId, Placement)>, state: &mut ArrangerState, at: Instant, reduced: bool) -> bool {
    a.on_frame(state, at, reduced).is_some()
}

#[test]
fn a_move_glides_and_frames_are_asked_for_only_while_it_does() {
    let host = Rig::<()>::new(iced::widget::space(), SIZE);
    let theme = brand_dark();
    let bounds = Rectangle::with_size(SIZE);
    let (before, after) = (
        arranger(vec![me(), right_of_both()]),
        arranger(vec![me(), other_at((0, -720), true)]),
    );
    let mut state = ArrangerState::default();
    let t0 = Instant::now();
    assert!(!frame(&before, &mut state, t0, false), "nothing has moved");
    before.draw(&state, &host.r, &theme, bounds, mouse::Cursor::Unavailable);
    assert!(frame(&after, &mut state, t0, false), "the other computer moved: glide");
    after.draw(&state, &host.r, &theme, bounds, mouse::Cursor::Unavailable);
    assert!(
        !frame(&after, &mut state, t0 + Duration::from_secs(1), false),
        "settled: no more frames"
    );
}

#[test]
fn with_reduced_motion_a_move_is_instant_and_asks_for_no_frames() {
    let host = Rig::<()>::new(iced::widget::space(), SIZE);
    let theme = brand_dark();
    let bounds = Rectangle::with_size(SIZE);
    let (before, after) = (
        arranger(vec![me(), right_of_both()]),
        arranger(vec![me(), other_at((0, -720), true)]),
    );
    let mut state = ArrangerState::default();
    let t0 = Instant::now();
    frame(&before, &mut state, t0, true);
    before.draw(&state, &host.r, &theme, bounds, mouse::Cursor::Unavailable);
    assert!(!frame(&after, &mut state, t0, true), "no glide to wait for");
    // The cursor changing computer glides the glow, which reduced motion also leaves out.
    let mut moved_cursor = arranger(vec![me(), other_at((0, -720), true)]);
    moved_cursor.focus = Some(PeerId([2; 16]));
    assert!(
        !frame(&moved_cursor, &mut state, t0 + Duration::from_millis(1), true),
        "no glow glide either"
    );
    let (_, from) = laid(&before.blocks);
    let (_, to) = laid(&after.blocks);
    let now = motion::progress(true, t0, t0);
    assert_eq!(now, 1.0);
    assert_eq!(glided(&from, &to, now), to, "every monitor is where it goes at once");
    let half = glided(&from, &to, 0.5);
    assert!(
        half[2].x < from[2].x && half[2].x > to[2].x,
        "and otherwise part of the way"
    );
    assert_eq!(glided(&from[..2], &to, 0.5), to, "monitors that do not pair up jump");
}

/// The picture of the desk with the cursor at `focus`, light flowing or not, at `phase`.
fn picture(blocks: Vec<BlockView>, focus: u8, flowing: bool, phase: f32) -> crate::motion::tests::Pixels2 {
    let mut a = arranger(blocks);
    a.focus = Some(PeerId([focus; 16]));
    (a.flowing, a.phase) = (flowing, phase);
    rig(a).pixels(&brand_dark())
}

#[test]
fn the_computer_with_the_cursor_glows_teal_and_the_other_stays_grey() {
    let blocks = vec![me(), right_of_both()];
    let (_, rects) = laid(&blocks);
    let (a, b) = (centre(rects[1]), centre(rects[2]));
    // The number sits in the middle; look beside it.
    let px = |p: &crate::motion::tests::Pixels2, c: Point| p.at(c.x as u32 + 26, c.y as u32 + 12);
    let here = picture(blocks.clone(), 1, false, 0.0);
    let (mine, theirs) = (px(&here, a), px(&here, b));
    assert!(
        mine[1] > mine[0] + 15 && mine[2] > mine[0] + 15,
        "this computer is teal: {mine:?}"
    );
    assert!(theirs[0].abs_diff(theirs[1]) < 4, "the other is grey: {theirs:?}");
    let there = picture(blocks, 2, false, 0.0);
    let (mine, theirs) = (px(&there, a), px(&there, b));
    assert!(theirs[1] > theirs[0] + 15, "the cursor is on the other: {theirs:?}");
    assert!(mine[0].abs_diff(mine[1]) < 4, "and not here: {mine:?}");
    assert_eq!(here.at(2, 2), BLACK, "nothing outside the monitors");
}

#[test]
fn every_monitor_is_numbered_in_the_order_the_os_gave_it() {
    let blocks = vec![me(), right_of_both()];
    let (_, rects) = laid(&blocks);
    let drawn = picture(blocks.clone(), 1, false, 0.0);
    let inked = |r: Rectangle| {
        let c = centre(r);
        (-16..9)
            .flat_map(|dy| (-9..9).map(move |dx| (dx, dy)))
            .filter(|&(dx, dy)| {
                let p = drawn.at((c.x as i32 + dx) as u32, (c.y as i32 + dy) as u32);
                p.iter().all(|&c| c > 150)
            })
            .count()
    };
    for (i, r) in rects.iter().enumerate() {
        assert!(inked(*r) > 8, "monitor {i} has its number");
    }
    let mut digits = Rig::<()>::new(
        iced::widget::canvas(Number(1)).width(Length::Fill).height(Length::Fill),
        Size::new(100.0, 100.0),
    );
    let seen = |rig: &mut Rig<'_, ()>| {
        let p = rig.pixels(&brand_dark());
        (0..100)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .filter(|&(x, y)| p.at(x, y) != BLACK)
            .count()
    };
    assert!(seen(&mut digits) > 20, "a number fits a monitor of 80 by 80");
    let mut tiny = Rig::<()>::new(
        iced::widget::canvas(Number(0)).width(Length::Fill).height(Length::Fill),
        Size::new(100.0, 100.0),
    );
    assert_eq!(seen(&mut tiny), 0, "and is left out of one too small for it");
}

/// A canvas that draws one number: 1 in an 80 by 80 monitor, anything else in one of 10 by 10.
struct Number(usize);

impl Program<()> for Number {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let side = if self.0 == 1 { 80.0 } else { 10.0 };
        draw_number(
            &mut frame,
            Rectangle::new(Point::new(10.0, 10.0), Size::new(side, side)),
            1,
            iced::Color::WHITE,
        );
        vec![frame.into_geometry()]
    }
}

#[test]
fn an_offline_computer_is_drawn_dashed_and_without_the_glow() {
    let live = picture(vec![me(), right_of_both()], 2, false, 0.0);
    let away = picture(vec![me(), other_at((4160, 0), false)], 2, false, 0.0);
    assert_ne!(live.rgba, away.rgba, "offline looks different");
    let (_, rects) = laid(&[me(), right_of_both()]);
    let c = centre(rects[2]);
    let p = away.at(c.x as u32 + 26, c.y as u32 + 12);
    assert!(
        p[0].abs_diff(p[1]) < 4,
        "offline never glows, even with the cursor on it: {p:?}"
    );
}

#[test]
fn a_computer_picked_up_from_the_keyboard_is_outlined() {
    let plain = picture(vec![me(), right_of_both()], 1, false, 0.0);
    let mut a = arranger(vec![me(), right_of_both()]);
    a.grabbed = Some(PeerId([2; 16]));
    let held = rig(a).pixels(&brand_dark());
    assert_ne!(plain.rgba, held.rgba);
}

#[test]
fn the_ribbon_joins_touching_computers_on_any_side_and_light_flows_toward_the_cursor() {
    // Side by side: the gap between monitor 2 and the other computer.
    let side = vec![me(), right_of_both()];
    let (_, rects) = laid(&side);
    let _ = &rects;
    let bright =
        |p: &crate::motion::tests::Pixels2| p.rgba.chunks(4).filter(|p| p[..3].iter().all(|&c| c > 230)).count();
    let calm = picture(side.clone(), 1, false, 0.0);
    let lit = picture(side.clone(), 2, true, 0.0);
    assert!(
        bright(&lit) > bright(&calm) + 5,
        "light on the ribbon while it is away, none while it is here"
    );
    assert_ne!(
        lit.rgba,
        picture(side.clone(), 2, true, 0.25).rgba,
        "the light moves with the phase"
    );
    assert_ne!(
        picture(side.clone(), 1, true, 0.25).rgba,
        picture(side, 2, true, 0.25).rgba,
        "toward the cursor, whichever computer has it"
    );
    // Stacked: a ribbon too.
    let above = vec![me(), other_at((300, -720), true)];
    let (_, rects) = laid(&above);
    let ribbons = ribbons(&above, &rects);
    assert_eq!(ribbons.len(), 1);
    assert_eq!(
        ribbons[0].1,
        [PeerId([2; 16]), PeerId([1; 16])],
        "from the upper computer to the lower"
    );
    let apart = vec![me(), other_at((4160, 0), true)];
    let far = vec![me(), block(2, "Far", vec![r(9000, 0, 100, 100)], true)];
    assert_eq!(super::ribbons(&apart, &laid(&apart).1).len(), 1);
    assert!(
        super::ribbons(&far, &laid(&far).1).is_empty(),
        "computers that do not touch are not joined"
    );
}

#[test]
fn the_layout_leaves_room_to_drag_round_this_computer_and_a_desk_with_nothing_to_scale_draws_nothing() {
    let (_, alone) = laid(&[me()]);
    let (_, two) = laid(&[me(), right_of_both()]);
    assert!(
        alone[1].width > two[1].width,
        "alone it fills the canvas; with company the map makes room"
    );
    let c = laid(&[me(), right_of_both()]).1;
    assert!(c[0].y > 20.0 && c[1].y + c[1].height < SIZE.height - 20.0);
    assert!(lay_out(&[], SIZE).is_none());
    let flat = block(1, "x", vec![r(0, 0, 0, 0)], true);
    assert!(lay_out(std::slice::from_ref(&flat), SIZE).is_none());
    let mut rig = Rig::<(PeerId, Placement)>::new(
        iced::widget::canvas(arranger(vec![flat]))
            .width(Length::Fill)
            .height(Length::Fill),
        SIZE,
    );
    assert!(
        rig.pixels(&brand_dark()).rgba.chunks(4).all(|p| p[..3] == BLACK),
        "blank"
    );
    let mut rig = self::rig(arranger(vec![me(), right_of_both()]));
    let first = rig.pixels(&brand_dark()).rgba;
    assert_eq!(
        rig.pixels(&brand_dark()).rgba,
        first,
        "drawing again is the same picture"
    );
}

#[test]
fn a_drag_is_void_when_the_other_computer_moves_the_computer_being_dragged() {
    let host = Rig::<()>::new(iced::widget::space(), SIZE);
    let theme = brand_dark();
    let bounds = Rectangle::with_size(SIZE);
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let before = arranger(blocks);
    let mut state = ArrangerState::default();
    before.draw(&state, &host.r, &theme, bounds, mouse::Cursor::Unavailable);
    let start = centre(rects[2]);
    let at = |p: Point| mouse::Cursor::Available(p);
    let send = |a: &Arranger<'_, (PeerId, Placement)>, state: &mut ArrangerState, e: Event, p: Point| {
        a.update(state, &e, bounds, at(p)).map(|a| a.into_inner().0)
    };
    send(
        &before,
        &mut state,
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        start,
    );
    let far = Point::new(start.x, start.y + 150.0 * scale);
    let moved = Event::Mouse(mouse::Event::CursorMoved { position: far });
    send(&before, &mut state, moved, far);
    // The other computer moves it while it is held.
    let after = arranger(vec![me(), other_at((0, -720), true)]);
    after.on_frame(&mut state, Instant::now(), false);
    let up = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
    assert_eq!(
        send(&after, &mut state, up, far),
        None,
        "nothing is sent for a drag that no longer means anything"
    );
}

// ---- the caller's policy ----

#[test]
fn a_snap_policy_the_caller_gives_decides_where_the_drag_lands_and_what_the_drop_sends() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let sentinel = Placement {
        side: Side::Below,
        mine: 1,
        theirs: 0,
        offset: 777,
    };
    let mut a = arranger(blocks);
    a.snap = Some(Box::new(move |peer, _| {
        Some(Spot {
            monitors: vec![r(0, -720, 1280, 720)],
            message: (peer, sentinel),
        })
    }));
    let mut rig = rig(a);
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x - 100.0 * scale, start.y);
    release(&mut rig);
    assert_eq!(
        rig.msgs,
        vec![(PeerId([2; 16]), sentinel)],
        "the caller's message, not on_arrange's"
    );
}

#[test]
fn a_snap_policy_that_finds_nothing_sends_nothing() {
    let blocks = vec![me(), right_of_both()];
    let (scale, rects) = laid(&blocks);
    let mut a = arranger(blocks);
    a.snap = Some(Box::new(|_, _| None));
    let mut rig = rig(a);
    let start = centre(rects[2]);
    rig.move_to(start.x, start.y);
    press(&mut rig);
    rig.move_to(start.x - 100.0 * scale, start.y);
    release(&mut rig);
    assert!(rig.msgs.is_empty());
}

#[test]
fn ribbons_join_only_blocks_that_touch_never_the_ends_of_three_in_a_row() {
    let row = vec![
        block(1, "Left", vec![r(0, 0, 100, 100)], true),
        block(2, "Centre", vec![r(100, 0, 100, 100)], true),
        block(3, "Right", vec![r(200, 0, 100, 100)], true),
    ];
    let ends: Vec<_> = ribbons(&row, &laid(&row).1).into_iter().map(|r| r.1).collect();
    assert_eq!(
        ends,
        vec![[PeerId([1; 16]), PeerId([2; 16])], [PeerId([2; 16]), PeerId([3; 16])]]
    );
}

#[test]
fn a_ribbon_is_not_drawn_through_a_third_block() {
    // Left and centre touch, but the third block lies over the line between them.
    let row = vec![
        block(1, "Left", vec![r(0, 0, 100, 100)], true),
        block(2, "Centre", vec![r(100, 0, 100, 100)], true),
        block(3, "Over", vec![r(80, 0, 40, 100)], true),
    ];
    let pairs: Vec<_> = ribbons(&row, &laid(&row).1).into_iter().map(|r| r.1).collect();
    assert!(!pairs.contains(&[PeerId([1; 16]), PeerId([2; 16])]), "{pairs:?}");
}

#[test]
fn a_drag_between_origins_too_far_apart_to_subtract_does_not_panic() {
    let me = block(1, "Studio", vec![r(2_000_000_000, 0, 1600, 900)], true);
    let other = block(2, "Laptop", vec![r(-2_100_000_000, 0, 1280, 720)], true);
    let _ = snap_drag(&me, &other, (1.0, 1.0));
}

#[test]
fn a_computer_with_no_place_is_said_by_its_name_alone() {
    let mut laptop = other_at((4160, 0), false);
    laptop.placement = None;
    assert_eq!(sits(&laptop, 2), "Laptop, offline");
}

#[test]
fn a_redraw_asks_for_the_next_frame_only_and_other_events_change_nothing() {
    let mut rig = rig(arranger(vec![me(), right_of_both()]));
    let (_, captured) = rig.send(Event::Window(window::Event::RedrawRequested(Instant::now())));
    assert!(!captured && rig.msgs.is_empty(), "a frame is not a message");
    let (_, captured) = rig.send(Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    }));
    assert!(!captured && rig.msgs.is_empty(), "a wheel does nothing here");
}

#[test]
fn light_runs_on_a_ribbon_only_toward_a_computer_that_has_the_cursor() {
    let side = vec![me(), right_of_both()];
    assert_eq!(
        picture(side.clone(), 9, true, 0.25).rgba,
        picture(side.clone(), 9, false, 0.25).rgba,
        "the cursor is on neither: no light"
    );
    assert_ne!(
        picture(side.clone(), 2, true, 0.25).rgba,
        picture(side, 9, true, 0.25).rgba
    );
}

#[test]
fn a_monitor_too_small_for_a_name_shows_a_bare_number_one_and_no_name() {
    let tiny = |name| vec![me(), block(2, name, vec![r(4160, 0, 100, 50)], true)];
    assert_eq!(
        picture(tiny("Tiny"), 1, false, 0.0).rgba,
        picture(tiny("Other"), 1, false, 0.0).rgba,
        "no room for the name"
    );
}
