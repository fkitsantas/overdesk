// SPDX-License-Identifier: AGPL-3.0-only
//! The brand palette (assets/brand/reference/08_color_palette.png), and nothing else.
//! Every other shade is one of these five at reduced opacity.

use iced::gradient::Linear;
use iced::theme::{Mode, Palette};
use iced::widget::{button, container, scrollable, text_input};
use iced::{Background, Border, Color, Radians, Shadow, Theme};

/// Electric Indigo, from the palette board: buttons, focus and selection.
pub const INDIGO: Color = Color::from_rgb8(0x6A, 0x5C, 0xFF); // Electric Indigo: actions, focus
/// Violet Blue, from the palette board: the start of the brand ribbon.
pub const VIOLET: Color = Color::from_rgb8(0x7A, 0x3F, 0xF2); // Violet Blue: the brand ribbon
/// Teal, from the palette board: the screen that has the cursor, and "connected".
pub const TEAL: Color = Color::from_rgb8(0x14, 0xB8, 0xA6); // Teal: live, "the cursor is here"
/// Teal for small text on the light backdrop: the brand teal is only 2.3:1 on Near-White, so
/// text uses this darker shade of it (above 4.5:1); shapes keep [`TEAL`].
pub const TEAL_TEXT_LIGHT: Color = Color::from_rgb8(0x0A, 0x6B, 0x61);
/// Near-Black, from the palette board: text in light mode, the background in dark.
pub const INK: Color = Color::from_rgb8(0x0B, 0x0B, 0x10); // Near-Black
/// Near-White, from the palette board: the background in light mode, text in dark.
pub const PAPER: Color = Color::from_rgb8(0xF8, 0xF9, 0xFB); // Near-White

/// `c` at opacity `a`: how every shade beyond the five brand colours is made.
pub fn alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

/// `a` to `b` by `t`, channel by channel.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let f = |a: f32, b: f32| a + (b - a) * t;
    Color::from_rgba(f(a.r, b.r), f(a.g, b.g), f(a.b, b.b), f(a.a, b.a))
}

/// The iced theme for light or dark mode, built from the brand palette alone.
pub fn theme(mode: Mode) -> Theme {
    let dark = mode == Mode::Dark;
    Theme::custom(
        if dark { "Overdesk Dark" } else { "Overdesk Light" },
        Palette {
            background: if dark { INK } else { PAPER },
            text: if dark { PAPER } else { INK },
            primary: INDIGO,
            success: TEAL,
            // The palette has no amber or red, so warnings and errors use Violet Blue.
            warning: VIOLET,
            danger: VIOLET,
        },
    )
}

/// The text colour of the current theme (Near-Black or Near-White).
pub fn ink(theme: &Theme) -> Color {
    theme.palette().text
}

/// Teal for text and thin glyphs: the brand teal on dark, the darker [`TEAL_TEXT_LIGHT`] on light.
pub fn teal_text(theme: &Theme) -> Color {
    if is_dark(theme) { TEAL } else { TEAL_TEXT_LIGHT }
}

/// Secondary text: the theme's ink at reduced opacity.
pub fn muted(theme: &Theme) -> Color {
    alpha(ink(theme), 0.62)
}

/// Dividers and resting borders: the theme's ink, barely there.
pub fn hairline(theme: &Theme) -> Color {
    alpha(ink(theme), 0.1)
}

/// The website's accent, for small labels: Violet on light, Indigo lifted toward white on dark.
pub fn accent(theme: &Theme) -> Color {
    if is_dark(theme) {
        Color::from_rgb8(0xAA, 0xA3, 0xFD) // Indigo 55% with Near-White, as the site's dark theme
    } else {
        VIOLET
    }
}

/// The "PRO" badge beside the logo: a hairline pill, like the site's Pro tag.
pub fn badge(theme: &Theme) -> container::Style {
    container::Style {
        border: Border {
            color: alpha(ink(theme), 0.12),
            width: 1.0,
            radius: PILL.into(),
        },
        ..container::Style::default()
    }
}

/// The scrollbar thumb: the theme's ink at half opacity (3:1 against the page), stronger while hovered or dragged.
fn thumb(theme: &Theme, strong: bool) -> Color {
    alpha(ink(theme), if strong { 0.7 } else { 0.5 })
}

/// A text field's edge at rest: the ink at half opacity, 3:1 against the page.
fn field_edge(theme: &Theme) -> Color {
    alpha(ink(theme), 0.5)
}

/// Page scrollbars: no rail line, a rounded thumb in the muted ink, stronger while hovered or dragged.
pub fn scrollbar(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let strong = matches!(
        status,
        scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. }
    );
    let rail = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: Background::Color(thumb(theme, strong)),
            border: Border {
                radius: PILL.into(),
                ..Border::default()
            },
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::default(theme, status).auto_scroll,
    }
}

/// Whether the theme is the dark one.
pub fn is_dark(theme: &Theme) -> bool {
    theme.palette().background == INK
}

/// A radius that always rounds a button's ends fully, whatever its height.
pub const PILL: f32 = 999.0;
/// The corner radius of a panel.
pub const PANEL: f32 = 18.0;

/// A glass fill: `PAPER` over dark surfaces, `INK` over light ones, both nearly transparent.
fn glass(theme: &Theme, dark_alpha: f32, light_alpha: f32) -> Color {
    if is_dark(theme) {
        alpha(PAPER, dark_alpha)
    } else {
        alpha(INK, light_alpha)
    }
}

/// The ends of the primary button's gradient: Violet, and Indigo with a tenth of Near-Black so the
/// Near-White label has 4.5:1 on both.
fn primary_stops() -> (Color, Color) {
    (VIOLET, mix(INDIGO, INK, 0.1))
}

/// The filled gradient pill (Violet to Indigo) for the main action on a screen. Hover and press are
/// the button's own wash ([`kit::Motion`](crate::kit::Motion)), so only rest and disabled are styled.
pub fn primary(_theme: &Theme, status: button::Status) -> button::Style {
    let a = if status == button::Status::Disabled { 0.35 } else { 1.0 };
    let (from, to) = primary_stops();
    let gradient = Linear::new(Radians(std::f32::consts::FRAC_PI_2))
        .add_stop(0.0, alpha(from, a))
        .add_stop(1.0, alpha(to, a));
    button::Style {
        background: Some(Background::Gradient(gradient.into())),
        text_color: if status == button::Status::Disabled {
            alpha(PAPER, 0.7)
        } else {
            PAPER
        },
        border: Border {
            radius: PILL.into(),
            ..Border::default()
        },
        // No blurred shadow: on the CPU renderer it is per-pixel work for every repaint of the button.
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The translucent glass pill for every other action; hover and press are the wash's, as for [`primary`].
pub fn secondary(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(Background::Color(glass(theme, 0.06, 0.04))),
        text_color: if status == button::Status::Disabled {
            muted(theme)
        } else {
            ink(theme)
        },
        border: Border {
            color: alpha(ink(theme), 0.3),
            width: 1.0,
            radius: PILL.into(),
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// One pill of the Left / Right choice; the selected one is Indigo glass with an Indigo rim.
pub fn segment(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut s = secondary(theme, status);
        if selected {
            s.background = Some(Background::Color(alpha(INDIGO, 0.2)));
            s.border.color = INDIGO;
        }
        s
    }
}

/// The text input: a glass fill, and an Indigo border while focused.
pub fn field(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: Background::Color(glass(theme, 0.06, 0.04)),
        border: Border {
            color: if focused { INDIGO } else { field_edge(theme) },
            width: if focused { 2.0 } else { 1.0 },
            radius: 12.0.into(),
        },
        icon: muted(theme),
        placeholder: muted(theme),
        value: ink(theme),
        selection: alpha(INDIGO, 0.3),
    }
}

/// The glass surface the Desk map, cards and forms sit on: translucent and hairline-edged.
pub fn panel(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(glass(theme, 0.055, 0.035))),
        border: Border {
            color: hairline(theme),
            width: 1.0,
            radius: PANEL.into(),
        },
        // No blurred shadow (per-pixel work on the CPU renderer, under the animated Desk map); the hairline lifts it.
        ..container::Style::default()
    }
}

/// The small circle holding a device's initial: Indigo at 20%.
pub fn glyph(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(alpha(INDIGO, 0.2))),
        border: Border {
            color: alpha(INDIGO, 0.45),
            width: 1.0,
            radius: PILL.into(),
        },
        ..container::Style::default()
    }
}

/// Whether a label colour is light (white-ish), judged by its perceived brightness.
pub(crate) fn is_light(c: Color) -> bool {
    0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 0.5
}

#[cfg(test)]
mod tests {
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
    fn contrast(fg: Color, bg: Color) -> f32 {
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
}
