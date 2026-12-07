use super::*;

#[test]
fn inset_keeps_neighbours_a_gap_apart_inside_the_padding() {
    let r = fit_rects(&[(0, 0, 200, 100), (200, 0, 200, 100)], 400.0, 300.0).unwrap();
    assert!((r[1].x - (r[0].x + r[0].width) - GAP).abs() < 0.01);
    assert!(r[0].x >= PAD - 0.01 && r[1].x + r[1].width <= 400.0 - PAD + 0.01);
    assert!(fit_rects(&[(0, 0, 0, 10), (0, 0, 0, 10)], 400.0, 300.0).is_none());
}

#[test]
fn a_fit_maps_desk_pixels_to_the_canvas_by_one_scale_and_keeps_its_gap() {
    let fit = Fit::new([0.0, 0.0, 400.0, 200.0], 400.0, 200.0, 8.0).unwrap();
    let (a, b) = (fit.rect((0, 0, 200, 200)), fit.rect((200, 0, 200, 200)));
    assert!((b.x - (a.x + a.width) - 8.0).abs() < 1e-3, "{a:?} {b:?}");
    assert!(
        (a.width + 8.0 - 200.0 * fit.scale).abs() < 1e-3,
        "one scale for both axes"
    );
    assert!(
        (b.x - a.x - 200.0 * fit.scale).abs() < 1e-3,
        "positions scale the same way"
    );
    assert!(Fit::new([0.0, 0.0, 0.0, 5.0], 100.0, 100.0, 8.0).is_none(), "no area");
    assert_eq!(
        Fit::new([0.0, 0.0, 10.0, 10.0], 10.0, 10.0, 8.0).unwrap().scale,
        0.0,
        "too small for its padding"
    );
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
use iced::Renderer;
use iced::mouse::Cursor;
use iced::widget::canvas::{Geometry, Program};
use iced::{Length, Theme};

const BLACK: [u8; 3] = [0, 0, 0];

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
fn a_screens_edge_stands_out_from_the_page_lit_or_not() {
    use crate::style::tests::contrast;
    for theme in [brand_dark(), brand_light()] {
        for glow in [0.0, 1.0] {
            let mut rig = Rig::<()>::new(
                iced::widget::container(
                    iced::widget::canvas(Chrome(glow))
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .style(|t: &Theme| iced::widget::container::background(t.palette().background)),
                Size::new(160.0, 120.0),
            );
            let p = rig.pixels(&theme);
            let colour = |[r, g, b]: [u8; 3]| Color::from_rgb8(r, g, b);
            let bg = colour(p.at(2, 2));
            // The outline is drawn on a pixel boundary, 4 px outside the face: the pixels either side of it.
            let best = (23..29).map(|x| contrast(colour(p.at(x, 60)), bg)).fold(0.0, f32::max);
            assert!(best >= 3.0, "glow {glow}: {best}");
        }
    }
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
