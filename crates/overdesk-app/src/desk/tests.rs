use super::*;

fn screen(x: i32, y: i32, w: u32, h: u32) -> ScreenView {
    ScreenView {
        name: String::new(),
        x,
        y,
        w,
        h,
    }
}

/// Two screens, this device's first.
fn pair(me: ScreenView, peer: ScreenView) -> DeskPair {
    DeskPair { me, peer }
}

#[test]
fn touching_needs_side_by_side_screens_with_a_shared_edge_segment() {
    let a = screen(0, 0, 100, 100);
    assert!(touch(&a, &screen(100, 20, 50, 50)), "right-hand neighbour");
    assert!(touch(&a, &screen(-50, 90, 50, 50)), "left, overlapping by 10");
    assert!(!touch(&a, &screen(10, 100, 50, 50)), "below is not side by side");
    assert!(!touch(&a, &screen(100, 100, 50, 50)), "corner only");
    assert!(!touch(&a, &screen(150, 0, 50, 50)), "a gap apart");
}

#[test]
fn inset_keeps_neighbours_a_gap_apart_inside_the_padding() {
    let desk = pair(screen(0, 0, 200, 100), screen(200, 0, 200, 100));
    let r = layout(&desk, 400.0, 300.0).unwrap();
    assert!((r[1].x - (r[0].x + r[0].width) - GAP).abs() < 0.01);
    assert!(r[0].x >= PAD - 0.01 && r[1].x + r[1].width <= 400.0 - PAD + 0.01);
    assert!(layout(&pair(screen(0, 0, 0, 10), screen(0, 0, 0, 10)), 400.0, 300.0).is_none());
}

#[test]
fn the_ribbon_joins_neighbours_whichever_side_the_peer_is_on() {
    let right = pair(screen(0, 0, 200, 100), screen(200, 0, 200, 100));
    let left = pair(screen(200, 0, 200, 100), screen(0, 0, 200, 100));
    for desk in [&right, &left] {
        let rects = layout(desk, 400.0, 300.0).unwrap();
        let r = ribbon(rects, desk).expect("neighbours are joined");
        assert!(r.start.x < r.end.x, "from the left-hand screen to the right-hand one");
    }
    let apart = pair(screen(0, 0, 100, 100), screen(300, 0, 100, 100));
    assert!(ribbon(layout(&apart, 400.0, 300.0).unwrap(), &apart).is_none());
}

#[test]
fn labels_are_shortened_to_fit() {
    let font = iced::Font::with_name("Inter");
    assert_eq!(fit("fedora", 200.0, 14.0, font), "fedora");
    let name = "DESKTOP-7Q2K4LM-WITH-A-VERY-LONG-HOSTNAME";
    let short = fit(name, 90.0, 14.0, font);
    assert!(short.ends_with('…') && short.len() < name.len(), "{short}");
    assert!(measure(&short, 14.0, font) <= 90.0, "{short}");
    // One more character would no longer fit: the cut is the longest.
    let n = short.chars().count();
    let longer = format!("{}…", name.chars().take(n).collect::<String>());
    assert!(measure(&longer, 14.0, font) > 90.0, "{short}");
    assert_eq!(fit("anything", 5.0, 14.0, font), "");
}

#[test]
fn a_label_just_too_wide_keeps_all_but_its_end() {
    let font = iced::Font::default();
    let name = "A computer name chosen by the peer";
    let full = measure(name, 14.0, font);
    // Every shorter prefix fits: the bisection must still never index past the text.
    let out = fit(name, full - 0.01, 14.0, font);
    assert!(out.ends_with('…') && out.chars().count() <= name.chars().count());
    assert_eq!(fit("", -1.0, 14.0, font), "");
}

use crate::motion::tests::{Rig, brand_dark, brand_light};
use iced::{Length, Theme};
use overdeskd::Mode;
use std::time::Duration;

const SIZE: Size = Size::new(400.0, 200.0);
const BLACK: [u8; 3] = [0, 0, 0];

/// Two 1000 by 500 screens side by side: this device's on the left.
fn neighbours() -> DeskPair {
    pair(screen(0, 0, 1000, 500), screen(1000, 0, 1000, 500))
}

fn map(desk: Option<&DeskPair>, mode: Mode, phase: f32) -> Rig<'static, Message> {
    Rig::new(
        iced::widget::canvas(DeskMap {
            desk: desk.cloned(),
            mode,
            phase,
        })
        .width(Length::Fill)
        .height(Length::Fill),
        SIZE,
    )
}

fn centre(r: Rectangle) -> (u32, u32) {
    (r.center_x() as u32, r.center_y() as u32)
}

/// How many pixels of the window within `x` columns are brighter than `floor` in every channel.
fn bright(p: &crate::motion::tests::Pixels2, x: std::ops::Range<u32>, floor: u8) -> usize {
    (0..SIZE.height as u32)
        .flat_map(|y| x.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| p.at(x, y).iter().all(|&c| c > floor))
        .count()
}

#[test]
fn the_glow_glides_and_frames_are_asked_for_only_while_it_does() {
    let desk = neighbours();
    let t0 = Instant::now();
    let redraw = |m: Mode, state: &mut DeskState, at: Instant| {
        let map = DeskMap {
            desk: Some(desk.clone()),
            mode: m,
            phase: 0.0,
        };
        map.update(
            state,
            &Event::Window(iced::window::Event::RedrawRequested(at)),
            Rectangle::with_size(SIZE),
            Cursor::Unavailable,
        )
        .map(|a| a.into_inner().1)
    };
    let mut state = DeskState::default();
    assert_eq!(
        redraw(Mode::Local, &mut state, t0),
        None,
        "the first screen is taken as it is"
    );
    assert_eq!(
        redraw(Mode::Driving, &mut state, t0),
        Some(iced::window::RedrawRequest::NextFrame),
        "the cursor left: glide"
    );
    assert_eq!(
        redraw(Mode::Driving, &mut state, t0 + Duration::from_secs(1)),
        None,
        "settled: no more frames"
    );
    assert_eq!(
        redraw(Mode::Driven, &mut state, t0 + Duration::from_secs(2)),
        Some(iced::window::RedrawRequest::NextFrame),
        "and back"
    );
    let other = DeskMap {
        desk: None,
        mode: Mode::Local,
        phase: 0.0,
    };
    let key = Event::Mouse(iced::mouse::Event::CursorLeft);
    assert!(
        other
            .update(&mut state, &key, Rectangle::with_size(SIZE), Cursor::Unavailable)
            .is_none(),
        "other events are not ours"
    );
}

#[test]
fn the_screen_with_the_cursor_glows_teal_and_the_other_stays_grey() {
    let desk = neighbours();
    let rects = layout(&desk, SIZE.width, SIZE.height).unwrap();
    let (me, peer) = (centre(rects[0]), centre(rects[1]));
    let local = map(Some(&desk), Mode::Local, 0.0).pixels(&brand_dark());
    let (a, b) = (local.at(me.0, me.1), local.at(peer.0, peer.1));
    assert!(
        a[1] > a[0] + 15 && a[2] > a[0] + 15,
        "this device's screen is teal: {a:?}"
    );
    assert!(
        a[1].abs_diff(b[1]) > 10 && b[0].abs_diff(b[1]) < 4 && b[1].abs_diff(b[2]) < 4,
        "the peer's is grey: {b:?}"
    );
    let driving = map(Some(&desk), Mode::Driving, 0.0).pixels(&brand_dark());
    let (a, b) = (driving.at(me.0, me.1), driving.at(peer.0, peer.1));
    assert!(b[1] > b[0] + 15, "the cursor is on the peer's screen: {b:?}");
    assert!(a[0].abs_diff(a[1]) < 4, "and not on ours: {a:?}");
    assert_eq!(local.at(2, 2), BLACK, "nothing outside the screens");
}

#[test]
fn the_ribbon_runs_between_touching_screens_only() {
    let desk = neighbours();
    let rects = layout(&desk, SIZE.width, SIZE.height).unwrap();
    let ribbon = ribbon(rects, &desk).unwrap();
    let gap = (rects[0].x + rects[0].width + rects[1].x) / 2.0;
    // The curve's middle point: a cubic with both controls at the gap's middle.
    let (x, y) = (
        0.125 * ribbon.start.x + 0.75 * gap + 0.125 * ribbon.end.x,
        (ribbon.start.y + ribbon.end.y) / 2.0,
    );
    let joined = map(Some(&desk), Mode::Local, 0.0)
        .pixels(&brand_dark())
        .at(x as u32, y as u32);
    assert_ne!(joined, BLACK, "the ribbon is drawn across the gap");
    let apart = pair(screen(0, 0, 1000, 500), screen(1500, 0, 1000, 500));
    let rects = layout(&apart, SIZE.width, SIZE.height).unwrap();
    let gap = (rects[0].x + rects[0].width + rects[1].x) / 2.0;
    let none = map(Some(&apart), Mode::Local, 0.0)
        .pixels(&brand_dark())
        .at(gap as u32, y as u32);
    assert_eq!(none, BLACK, "screens that do not touch are not joined");
}

#[test]
fn light_flows_toward_the_cursor_and_only_while_it_is_away() {
    let desk = neighbours();
    let rects = layout(&desk, SIZE.width, SIZE.height).unwrap();
    let gap = (rects[0].x + rects[0].width) as u32 + 2..rects[1].x as u32 - 1;
    let lit = |mode, phase| map(Some(&desk), mode, phase).pixels(&brand_dark());
    let (local, driving) = (lit(Mode::Local, 0.0), lit(Mode::Driving, 0.0));
    assert_eq!(bright(&local, gap.clone(), 200), 0, "no light while the cursor is here");
    assert!(
        bright(&driving, gap.clone(), 200) > 5,
        "light on the ribbon while it is away"
    );
    let later = lit(Mode::Driving, 0.25);
    let lit_at = |p: &crate::motion::tests::Pixels2| p.rgba.clone();
    assert_ne!(lit_at(&driving), lit_at(&later), "the light moves with the phase");
    // Toward the peer is toward the cursor when driving; toward us when driven: mirror images in time.
    let driven = lit(Mode::Driven, 0.75);
    assert_eq!(bright(&driven, gap.clone(), 200), bright(&later, gap.clone(), 200));
    assert_ne!(
        lit_at(&lit(Mode::Driven, 0.25)),
        lit_at(&later),
        "the other way round it runs the other way"
    );
    // Peer on the left: the same ribbon, the light runs the other way.
    let flipped = pair(screen(1000, 0, 1000, 500), screen(0, 0, 1000, 500));
    let on_left = map(Some(&flipped), Mode::Driving, 0.25).pixels(&brand_dark());
    assert_ne!(lit_at(&on_left), lit_at(&later));
}

#[test]
fn drawing_again_is_the_same_picture_and_a_desk_with_no_area_draws_nothing() {
    let desk = neighbours();
    let mut named = desk.clone();
    named.me.name = "Studio".into();
    let mut rig = map(Some(&named), Mode::Local, 0.0);
    let first = rig.pixels(&brand_dark()).rgba;
    assert_eq!(rig.pixels(&brand_dark()).rgba, first, "from the memo");
    let lt = rig.pixels(&brand_light()).rgba;
    assert!(lt != first, "a new theme is a new picture");
    let flat = pair(screen(0, 0, 0, 0), screen(0, 0, 0, 0));
    let mut rig = map(Some(&flat), Mode::Local, 0.0);
    assert!(
        rig.pixels(&brand_dark()).rgba.chunks(4).all(|p| p[..3] == BLACK),
        "a degenerate Desk is blank"
    );
    assert!(
        rig.pixels(&brand_dark()).rgba.chunks(4).all(|p| p[..3] == BLACK),
        "and stays so"
    );
    assert!(
        map(None, Mode::Local, 0.0)
            .pixels(&brand_dark())
            .rgba
            .chunks(4)
            .all(|p| p[..3] == BLACK),
        "no Desk"
    );
}

/// A canvas that draws one screen's labels.
struct Labels {
    /// The screen.
    at: Rectangle,
    /// What `extra` was handed.
    extra: std::rc::Rc<std::cell::Cell<Option<(f32, f32)>>>,
}

impl Program<()> for Labels {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, theme: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        draw_labels(
            &mut frame,
            theme,
            self.at,
            ("Name", "Detail"),
            Color::WHITE,
            |_, pad, room| {
                self.extra.set(Some((pad, room)));
            },
        );
        vec![frame.into_geometry()]
    }
}

/// How many pixels in rows `y` of a labelled window are not black.
fn inked(at: Rectangle, y: std::ops::Range<u32>) -> (usize, Option<(f32, f32)>) {
    let extra = std::rc::Rc::new(std::cell::Cell::new(None));
    let labels = Labels {
        at,
        extra: extra.clone(),
    };
    let size = Size::new(300.0, 120.0);
    let mut rig = Rig::<()>::new(
        iced::widget::canvas(labels).width(Length::Fill).height(Length::Fill),
        size,
    );
    let p = rig.pixels(&brand_dark());
    let n = y
        .flat_map(|y| (0..300).map(move |x| (x, y)))
        .filter(|&(x, y)| p.at(x, y) != BLACK)
        .count();
    (n, extra.get())
}

#[test]
fn labels_show_what_fits_and_hand_the_rest_of_the_corner_on() {
    let at = |w: f32, h: f32| Rectangle::new(iced::Point::new(10.0, 10.0), Size::new(w, h));
    let (name, extra) = inked(at(200.0, 100.0), 10..45);
    assert!(name > 20, "the name is written: {name}");
    assert_eq!(extra, Some((14.0, 172.0)), "padding and the room across");
    assert!(inked(at(200.0, 100.0), 45..70).0 > 20, "and the detail line below it");
    let (detail, _) = inked(at(200.0, 50.0), 45..70);
    assert_eq!(detail, 0, "a screen under 58 high has no detail line");
    assert!(inked(at(200.0, 50.0), 10..45).0 > 20, "but keeps its name");
    let (small, extra) = inked(at(50.0, 20.0), 0..120);
    assert_eq!(small, 0, "too short for even a name: nothing is drawn");
    assert_eq!(extra, Some((6.0, 38.0)), "the corner hook still runs, at least 6 px in");
}

/// A canvas that draws one screen's chrome.
struct Chrome(f32);

impl Program<()> for Chrome {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, theme: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        screen_chrome(
            &mut frame,
            theme,
            Rectangle::new(iced::Point::new(30.0, 30.0), Size::new(100.0, 60.0)),
            self.0,
        );
        vec![frame.into_geometry()]
    }
}

#[test]
fn a_screens_face_warms_from_grey_to_teal_with_its_glow_and_the_halo_only_with_glow() {
    let face = |glow: f32, theme: &Theme| {
        let mut rig = Rig::<()>::new(
            iced::widget::canvas(Chrome(glow))
                .width(Length::Fill)
                .height(Length::Fill),
            Size::new(160.0, 120.0),
        );
        let p = rig.pixels(theme);
        (p.at(80, 60), p.at(30 - 11, 60))
    };
    let dark = brand_dark();
    let (rest, halo_rest) = face(0.0, &dark);
    let (half, _) = face(0.5, &dark);
    let (lit, halo_lit) = face(1.0, &dark);
    assert!(rest[1] < half[1] && half[1] < lit[1], "{rest:?} {half:?} {lit:?}");
    assert!(rest[0].abs_diff(rest[1]) < 4, "unlit is grey: {rest:?}");
    assert_eq!(halo_rest, BLACK, "no halo without the cursor");
    assert!(
        halo_lit[1] > halo_lit[0],
        "a teal halo around the lit screen: {halo_lit:?}"
    );
    let (light_rest, _) = face(0.0, &brand_light());
    assert_ne!(light_rest, rest, "the light theme draws its own depth");
}

#[test]
fn fitting_remembers_and_forgets_without_changing_the_answer() {
    let font = iced::Font::with_name("Inter");
    let first = fit("fedora-laptop-with-a-long-name", 80.0, 14.0, font);
    for i in 0..70 {
        fit(&format!("label {i}"), 60.0 + i as f32, 12.0, font);
    }
    assert_eq!(
        fit("fedora-laptop-with-a-long-name", 80.0, 14.0, font),
        first,
        "the same after the memory was cleared"
    );
    assert!(FITTED.with_borrow(|m| m.len() <= 64));
}

/// A canvas that strokes a ribbon between two stacked screens, or side by side.
struct Joined(bool);

impl Program<()> for Joined {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        draw_ribbon(&mut frame, &stacked(self.0));
        vec![frame.into_geometry()]
    }
}

/// The ribbon between a screen and the one below it (`false`) or beside it (`true`).
fn stacked(horizontal: bool) -> Ribbon {
    let size = Size::new(100.0, 80.0);
    let a = Rectangle::new(iced::Point::new(10.0, 10.0), size);
    let b = if horizontal {
        Rectangle::new(iced::Point::new(150.0, 10.0), size)
    } else {
        Rectangle::new(iced::Point::new(10.0, 130.0), size)
    };
    ribbon_between(a, b, horizontal)
}

#[test]
fn a_stacked_pair_is_joined_down_the_left_and_across_to_the_right() {
    let down = stacked(false);
    assert!(
        down.start.x < down.end.x,
        "left of the first screen to right of the second"
    );
    assert!(
        (down.start.x - 30.0).abs() < 1e-3 && (down.end.x - 90.0).abs() < 1e-3,
        "{:?} {:?}",
        down.start,
        down.end
    );
    assert!(
        down.end.y > down.start.y + 60.0,
        "from the upper screen to the lower one"
    );
    let beside = stacked(true);
    assert!((beside.start.x - 60.0).abs() < 1e-3, "side by side starts mid-width");
    // The curve's middle: both controls are halfway down the gap, so it passes there.
    let (x, y) = (
        (down.start.x + down.end.x) / 2.0,
        0.125 * (down.start.y + down.end.y) + 0.75 * 110.0,
    );
    let mut rig = Rig::<()>::new(
        iced::widget::canvas(Joined(false))
            .width(Length::Fill)
            .height(Length::Fill),
        Size::new(200.0, 240.0),
    );
    let drawn = rig.pixels(&brand_dark());
    assert_ne!(
        drawn.at(x as u32, y as u32),
        BLACK,
        "the ribbon crosses the gap at ({x}, {y})"
    );
    assert_eq!(drawn.at(150, 120), BLACK, "and not on the other side of the page");
}

#[test]
fn the_map_draws_each_computer_as_the_box_around_its_monitors() {
    use overdeskd::controller::{BlockView, DeskView};
    let block = |name: &str, monitors: Vec<Rect>| BlockView {
        id: overdesk_proto::PeerId([1; 16]),
        name: name.into(),
        os: None,
        monitors,
        online: true,
        placement: None,
    };
    let r = |x, y, w, h| Rect { x, y, w, h };
    let me = block("me", vec![r(0, 0, 100, 50)]);
    let mut desk = DeskView {
        me: me.clone(),
        other: None,
    };
    assert_eq!(DeskPair::of(&desk), None, "alone on the desk: nothing to join");
    desk.other = Some(block("peer", vec![r(100, -20, 60, 40), r(160, 0, 40, 90)]));
    let got = DeskPair::of(&desk).unwrap();
    assert_eq!((got.peer.x, got.peer.y, got.peer.w, got.peer.h), (100, -20, 100, 110));
    assert_eq!((got.me.x, got.me.y, got.me.w, got.me.h), (0, 0, 100, 50));
}
