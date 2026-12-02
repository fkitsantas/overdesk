use super::*;

const ALL: [Icon; 4] = [Icon::Apple, Icon::Windows, Icon::Linux, Icon::Android];

fn close(a: P, b: P) -> bool {
    (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
}

/// The end point of the last drawing command.
fn last(segs: &[Seg]) -> P {
    segs.iter()
        .rev()
        .find_map(|s| match s {
            Seg::Move(p) | Seg::Line(p) | Seg::Cubic(_, _, p) => Some(*p),
            Seg::Close => None,
        })
        .expect("a drawing command")
}

#[test]
fn number_formats() {
    let s = parse_path("M.5-.5L1.5.5 1e-3,-2E+1 +3.-4.").unwrap();
    assert_eq!(s[0], Seg::Move((0.5, -0.5)));
    assert_eq!(s[1], Seg::Line((1.5, 0.5)));
    assert_eq!(s[2], Seg::Line((0.001, -20.0)));
    assert_eq!(s[3], Seg::Line((3.0, -4.0)));
}

#[test]
fn glued_dots_split_into_numbers() {
    // "1.5.5" is 1.5 then .5
    assert_eq!(parse_path("M1.5.5").unwrap(), vec![Seg::Move((1.5, 0.5))]);
    // an `e` with no digits after it is not an exponent
    assert!(parse_path("M1e").is_err());
}

#[test]
fn implicit_repeats_and_relative_moves() {
    let s = parse_path("m1 1 2 0 0 2z").unwrap();
    assert_eq!(s[0], Seg::Move((1.0, 1.0)));
    assert_eq!(s[1], Seg::Line((3.0, 1.0)));
    assert_eq!(s[2], Seg::Line((3.0, 3.0)));
    assert_eq!(s[3], Seg::Close);
    let s = parse_path("M1 1L2 2 3 3").unwrap();
    assert_eq!(s.len(), 3);
}

#[test]
fn line_commands() {
    let s = parse_path("M1 1H4V5h-1v-1l1 1Z").unwrap();
    assert_eq!(
        s,
        vec![
            Seg::Move((1.0, 1.0)),
            Seg::Line((4.0, 1.0)),
            Seg::Line((4.0, 5.0)),
            Seg::Line((3.0, 5.0)),
            Seg::Line((3.0, 4.0)),
            Seg::Line((4.0, 5.0)),
            Seg::Close
        ]
    );
}

#[test]
fn curve_commands() {
    let s = parse_path("M0 0C1 0 2 1 2 2c1 0 2 1 2 2").unwrap();
    assert_eq!(s[1], Seg::Cubic((1.0, 0.0), (2.0, 1.0), (2.0, 2.0)));
    assert_eq!(s[2], Seg::Cubic((3.0, 2.0), (4.0, 3.0), (4.0, 4.0)));
}

#[test]
fn arcs_become_cubics_ending_on_target() {
    // Half circle of radius 1: two quarter cubics, midpoint on the circle.
    let s = parse_path("M0 0a1 1 0 0 1 2 0").unwrap();
    assert_eq!(s.len(), 3);
    let Seg::Cubic(_, _, mid) = s[1] else { panic!() };
    assert!(close(mid, (1.0, -1.0)), "{mid:?}");
    assert!(close(last(&s), (2.0, 0.0)));
    // Glued flags, as Simple Icons writes them: "a1 1 0 01-2 0".
    let s = parse_path("M2 0a1 1 0 01-2 0").unwrap();
    let Seg::Cubic(_, _, mid) = s[1] else { panic!() };
    assert!(close(mid, (1.0, 1.0)), "{mid:?}");
    // Radii too small are scaled up; zero radius is a line.
    assert!(parse_path("M0 0A.1 .1 0 0 1 2 0").unwrap().len() >= 2);
    assert_eq!(parse_path("M0 0A0 1 0 0 1 2 0").unwrap()[1], Seg::Line((2.0, 0.0)));
}

#[test]
fn arcs_turn_the_short_way_or_the_long_way_as_the_flags_say() {
    // Unit circle through (0,0) and (2,0): sweep picks the side, large the longer arc.
    let mid = |d: &str| {
        let s = parse_path(d).unwrap();
        last(&s[..=s.len() / 2])
    };
    assert!(
        close(mid("M0 0A1 1 0 0 0 2 0"), (1.0, 1.0)),
        "counter-clockwise below the line"
    );
    assert!(close(mid("M0 0A1 1 0 0 1 2 0"), (1.0, -1.0)), "clockwise above it");
    let big = parse_path("M0 0A1.5 1.5 0 1 1 2 0").unwrap();
    assert!(big.len() > 3, "more than a half turn takes more cubics: {}", big.len());
    // The long way round on either side: mirror images of each other.
    let (cw, ccw) = (mid("M0 0A1.5 1.5 0 1 1 2 0"), mid("M0 0A1.5 1.5 0 1 0 2 0"));
    assert!(cw.1 * ccw.1 < 0.0 && (cw.0 - ccw.0).abs() < 1e-3, "{cw:?} {ccw:?}");
    assert_eq!(
        parse_path("M1 1A1 1 0 0 1 1 1").unwrap().len(),
        1,
        "an arc to where it starts draws nothing"
    );
}

#[test]
fn a_path_must_be_finite_numbers_after_a_command() {
    assert!(
        parse_path("M1 1 2 2").unwrap().contains(&Seg::Line((2.0, 2.0))),
        "a moveto repeats as lineto"
    );
    assert!(parse_path("1 1").is_err(), "no command at the start");
    assert!(parse_path("M1 1e999").is_err(), "infinite");
    assert!(parse_path("M0 0L-1e999 1").is_err());
}

#[test]
fn each_mark_is_drawn_once_in_the_text_colour_and_redrawn_when_the_theme_flips() {
    use crate::motion::tests::{Rig, brand_dark, brand_light, near, rgb};
    let size = iced::Size::new(48.0, 48.0);
    let logo = |icon| {
        iced::widget::canvas(Logo(icon))
            .width(iced::Length::Fill)
            .height(iced::Length::Fill)
    };
    // The Windows flag: four panes with a cross-shaped gap through the middle.
    let mut rig = Rig::<()>::new(logo(Icon::Windows), size);
    let dark = rig.pixels(&brand_dark());
    assert!(
        near(dark.at(10, 10), rgb(ink(&brand_dark())), 2),
        "a pane in the text colour: {:?}",
        dark.at(10, 10)
    );
    assert!(near(dark.at(38, 38), rgb(ink(&brand_dark())), 2));
    assert_eq!(dark.at(24, 24), [0, 0, 0], "the gap between the panes is empty");
    assert_eq!(dark.at(24, 10), [0, 0, 0]);
    assert!(
        rig.pixels(&brand_dark()).rgba == dark.rgba,
        "the same theme is drawn the same"
    );
    let light = rig.pixels(&brand_light());
    assert!(
        near(light.at(10, 10), rgb(ink(&brand_light())), 2),
        "the mark follows the theme: {:?}",
        light.at(10, 10)
    );
    // Every mark lights a good part of its box, and the parsed path is kept.
    for icon in ALL {
        let lit = Rig::<()>::new(logo(icon), size)
            .pixels(&brand_dark())
            .rgba
            .chunks(4)
            .filter(|p| p[0] > 100)
            .count();
        assert!(lit > 300, "{icon:?} lit only {lit} pixels");
        assert!(std::ptr::eq(icon.segments(), icon.segments()));
    }
}

#[test]
fn drawing_after_close_restarts_the_subpath() {
    let s = parse_path("M1 1h2zl1 1").unwrap();
    assert_eq!(s[3], Seg::Move((1.0, 1.0)));
    assert_eq!(s[4], Seg::Line((2.0, 2.0)));
}

#[test]
fn bad_paths_are_errors() {
    for bad in ["L1 1", "M1", "M1 1 x", "M1 1z 2 2", "M1 1A1 1 0 2 0 1 1", "M1 1#"] {
        assert!(parse_path(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_path("").unwrap(), vec![]);
}

#[test]
fn embedded_paths_parse_and_fit_the_box() {
    for icon in ALL {
        let d = match icon {
            Icon::Apple => APPLE,
            Icon::Windows => WINDOWS,
            Icon::Linux => LINUX,
            Icon::Android => ANDROID,
        };
        let segs = parse_path(d).unwrap_or_else(|e| panic!("{icon:?}: {e:?}"));
        assert!(!segs.is_empty());
        let mut cur = (0.0, 0.0);
        let mut pts = Vec::new();
        for seg in &segs {
            match *seg {
                Seg::Move(p) | Seg::Line(p) => {
                    pts.push(p);
                    cur = p;
                }
                Seg::Cubic(c1, c2, p) => {
                    for i in 1..=16 {
                        let t = i as f32 / 16.0;
                        let u = 1.0 - t;
                        let w = |a: f32, b: f32, c: f32, d: f32| {
                            u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
                        };
                        pts.push((w(cur.0, c1.0, c2.0, p.0), w(cur.1, c1.1, c2.1, p.1)));
                    }
                    cur = p;
                }
                Seg::Close => {}
            }
        }
        for (x, y) in pts {
            assert!(
                (-0.01..=24.01).contains(&x) && (-0.01..=24.01).contains(&y),
                "{icon:?} ({x},{y})"
            );
        }
    }
}

#[test]
fn icon_for_device() {
    assert_eq!(Icon::of(Some(Os::MacOs)), Some(Icon::Apple));
    assert_eq!(Icon::of(Some(Os::Windows)), Some(Icon::Windows));
    assert_eq!(Icon::of(Some(Os::Linux)), Some(Icon::Linux));
    assert_eq!(Icon::of(Some(Os::Android)), Some(Icon::Android));
    assert_eq!(Icon::of(None), None);
}
