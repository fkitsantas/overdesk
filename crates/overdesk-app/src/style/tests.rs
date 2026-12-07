use super::*;

/// WCAG relative luminance of an opaque colour.
fn luminance(c: Color) -> f32 {
    let lin = |v: f32| {
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio of `fg` over `bg`.
pub(crate) fn contrast(fg: Color, bg: Color) -> f32 {
    let (a, b) = (luminance(fg), luminance(bg));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `c` laid over the opaque `bg`.
fn over(c: Color, bg: Color) -> Color {
    let mix = |f: f32, b: f32| f * c.a + b * (1.0 - c.a);
    Color::from_rgb(mix(c.r, bg.r), mix(c.g, bg.g), mix(c.b, bg.b))
}

#[test]
fn small_text_meets_wcag_aa_on_both_backdrops() {
    for mode in [Mode::Light, Mode::Dark] {
        let t = theme(mode);
        let bg = t.palette().background;
        assert!(contrast(teal_text(&t), bg) >= 4.5, "teal text, {mode:?}");
        assert_eq!(
            badge(&t).background,
            Some(Background::Color(bg)),
            "the badge is opaque, {mode:?}"
        );
        assert!(contrast(accent(&t), bg) >= 4.5, "the PRO badge, {mode:?}");
        assert!(
            contrast(over(muted(&t), bg), bg) >= 4.5,
            "muted text and placeholder, {mode:?}"
        );
    }
}

#[test]
fn the_primary_label_meets_aa_at_both_ends_of_its_gradient_on_both_backdrops() {
    let (from, to) = primary_stops();
    for mode in [Mode::Light, Mode::Dark] {
        let bg = theme(mode).palette().background;
        for end in [from, to] {
            // The button is opaque, so the backdrop shows through nowhere; `over` keeps the test honest if that changes.
            assert!(contrast(PAPER, over(alpha(end, 1.0), bg)) >= 4.5, "{end:?}, {mode:?}");
        }
    }
}

#[test]
fn controls_and_the_focus_ring_stand_out_from_the_page_by_3_to_1() {
    for mode in [Mode::Light, Mode::Dark] {
        let t = theme(mode);
        let bg = t.palette().background;
        let edge = field(&t, text_input::Status::Active).border.color;
        assert!(contrast(over(edge, bg), bg) >= 3.0, "field edge, {mode:?}");
        assert!(
            contrast(over(thumb(&t, false), bg), bg) >= 3.0,
            "scrollbar thumb, {mode:?}"
        );
        assert!(contrast(accent(&t), bg) >= 3.0, "focus ring, {mode:?}");
        let rim = secondary(&t, button::Status::Active).border.color;
        assert!(contrast(over(rim, bg), bg) >= 1.8, "secondary rim, {mode:?}");
    }
}

#[test]
fn the_theme_follows_the_mode_with_the_brand_colours() {
    let (light, dark) = (theme(Mode::Light), theme(Mode::Dark));
    assert_eq!((light.palette().background, light.palette().text), (PAPER, INK));
    assert_eq!((dark.palette().background, dark.palette().text), (INK, PAPER));
    assert!(!is_dark(&light) && is_dark(&dark));
    assert_eq!(dark.palette().primary, INDIGO);
    assert_eq!(ink(&dark), PAPER);
}

#[test]
fn colour_helpers_set_opacity_and_blend_channels() {
    assert_eq!(alpha(INDIGO, 0.25), Color { a: 0.25, ..INDIGO });
    let mid = mix(Color::BLACK, Color::WHITE, 0.5);
    assert_eq!((mid.r, mid.g, mid.b, mid.a), (0.5, 0.5, 0.5, 1.0));
    assert_eq!(mix(INDIGO, INK, 0.0), INDIGO);
    assert!((mix(INDIGO, INK, 1.0).b - INK.b).abs() < 1e-6);
}

#[test]
fn accents_and_teal_swap_between_the_backdrops() {
    let (light, dark) = (theme(Mode::Light), theme(Mode::Dark));
    assert_eq!(teal_text(&light), TEAL_TEXT_LIGHT);
    assert_eq!(teal_text(&dark), TEAL);
    assert_eq!(accent(&light), VIOLET);
    assert_ne!(accent(&dark), VIOLET);
    assert_eq!(hairline(&light).a, 0.1);
    assert_eq!(badge(&light).border.width, 1.0);
    assert_eq!(badge(&light).border.color, alpha(INK, 0.12));
}

#[test]
fn the_scrollbar_thumb_is_stronger_while_hovered_or_dragged() {
    let t = theme(Mode::Light);
    let thumb_alpha = |status| match scrollbar(&t, status).vertical_rail.scroller.background {
        Background::Color(c) => c.a,
        other => panic!("not a plain colour: {other:?}"),
    };
    assert_eq!(
        thumb_alpha(scrollable::Status::Active {
            is_horizontal_scrollbar_disabled: false,
            is_vertical_scrollbar_disabled: false
        }),
        0.5
    );
    let hovered = scrollable::Status::Hovered {
        is_horizontal_scrollbar_hovered: false,
        is_vertical_scrollbar_hovered: true,
        is_horizontal_scrollbar_disabled: false,
        is_vertical_scrollbar_disabled: false,
    };
    let dragged = scrollable::Status::Dragged {
        is_horizontal_scrollbar_dragged: false,
        is_vertical_scrollbar_dragged: true,
        is_horizontal_scrollbar_disabled: false,
        is_vertical_scrollbar_disabled: false,
    };
    assert_eq!(thumb_alpha(hovered), 0.7);
    assert_eq!(thumb_alpha(dragged), 0.7);
}

#[test]
fn the_primary_button_fades_and_dims_its_label_when_disabled() {
    let t = theme(Mode::Light);
    let stop_alpha = |s: button::Style| match s.background {
        Some(Background::Gradient(iced::Gradient::Linear(l))) => {
            l.stops.iter().flatten().map(|s| s.color.a).collect::<Vec<_>>()
        }
        other => panic!("not a gradient: {other:?}"),
    };
    let live = primary(&t, button::Status::Active);
    assert_eq!(stop_alpha(live), [1.0, 1.0]);
    assert_eq!(live.text_color, PAPER);
    let off = primary(&t, button::Status::Disabled);
    assert_eq!(stop_alpha(off), [0.35, 0.35]);
    assert_eq!(off.text_color, alpha(PAPER, 0.7));
}

#[test]
fn the_secondary_label_is_muted_when_disabled_and_a_selected_segment_is_indigo() {
    let t = theme(Mode::Light);
    assert_eq!(secondary(&t, button::Status::Active).text_color, ink(&t));
    assert_eq!(secondary(&t, button::Status::Disabled).text_color, muted(&t));
    let picked = segment(true)(&t, button::Status::Active);
    assert_eq!(picked.border.color, INDIGO);
    assert_eq!(picked.background, Some(Background::Color(alpha(INDIGO, 0.2))));
    let plain = segment(false)(&t, button::Status::Active);
    assert_eq!(plain.border.color, secondary(&t, button::Status::Active).border.color);
}

#[test]
fn a_focused_field_gets_a_thick_indigo_edge() {
    let t = theme(Mode::Dark);
    let rest = field(&t, text_input::Status::Active);
    let focus = field(&t, text_input::Status::Focused { is_hovered: false });
    assert_eq!((focus.border.color, focus.border.width), (INDIGO, 2.0));
    assert_eq!((rest.border.color, rest.border.width), (alpha(PAPER, 0.5), 1.0));
}

#[test]
fn panels_and_glyphs_are_glass_with_a_rim() {
    let (light, dark) = (theme(Mode::Light), theme(Mode::Dark));
    assert_eq!(panel(&light).background, Some(Background::Color(alpha(INK, 0.035))));
    assert_eq!(panel(&dark).background, Some(Background::Color(alpha(PAPER, 0.055))));
    assert_eq!(panel(&dark).border.color, hairline(&dark));
    assert_eq!(glyph(&light).background, Some(Background::Color(alpha(INDIGO, 0.2))));
}

#[test]
fn a_label_is_light_by_its_perceived_brightness() {
    assert!(is_light(PAPER) && is_light(Color::WHITE));
    assert!(!is_light(INK) && !is_light(INDIGO));
}
