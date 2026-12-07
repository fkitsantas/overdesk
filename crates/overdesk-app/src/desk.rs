// SPDX-License-Identifier: AGPL-3.0-only
//! What the Desk map, [`Arranger`](crate::arranger::Arranger), draws with: a screen's chrome, labels cut to
//! fit, the brand ribbon and the light that flows along it, and the fit of a region of the Desk to a canvas.

use iced::widget::canvas::{self, Frame, Path, Stroke, gradient::Linear};
use iced::{Color, Point, Rectangle, Size, Theme, alignment};

use crate::style::{INDIGO, TEAL, VIOLET, alpha, field_edge, hairline, ink, is_dark, mix, teal_text};

/// The margin around the drawn Desk, in pixels.
const PAD: f32 = 20.0;

/// A screen's depth, bezel, glow when it has the cursor, face and outline, without labels.
/// `glow` is how much the screen has the cursor, 0.0 to 1.0: between the two a screen is part way lit,
/// as the glow glides from one screen to the other.
pub(crate) fn screen_chrome(frame: &mut Frame, theme: &Theme, r: Rectangle, glow: f32) {
    let face = Path::rounded_rectangle(r.position(), r.size(), 12.0.into());
    // Depth: the bezel behind the face (a stack of fake shadows cost four fills per screen on every repaint).
    let bezel = Path::rounded_rectangle(
        Point::new(r.x - 4.0, r.y - 4.0),
        Size::new(r.width + 8.0, r.height + 8.0),
        16.0.into(),
    );
    frame.fill(&bezel, alpha(ink(theme), if is_dark(theme) { 0.1 } else { 0.05 }));
    // The edge the user drags and lines up, so it is not a hairline. Two wide, as a line of one between two pixels is drawn at half its strength.
    frame.stroke(&bezel, Stroke::default().with_color(field_edge(theme)).with_width(2.0));
    if glow > 0.0 {
        // The glow: strokes that grow outward while fading, around the teal outline.
        for i in 1..=6 {
            let grow = 4.0 + i as f32 * 2.5;
            let halo = Path::rounded_rectangle(
                Point::new(r.x - grow, r.y - grow),
                Size::new(r.width + 2.0 * grow, r.height + 2.0 * grow),
                (12.0 + grow).into(),
            );
            frame.stroke(
                &halo,
                Stroke::default()
                    .with_color(alpha(TEAL, 0.2 / i as f32 * glow))
                    .with_width(2.5),
            );
        }
    }
    let (off, on) = (alpha(ink(theme), 0.04), alpha(TEAL, 0.14));
    frame.fill(&face, mix(off, on, glow));
    // The outline: the face's hairline fades out as the bezel's teal fades in.
    if glow < 1.0 {
        frame.stroke(
            &face,
            Stroke::default()
                .with_color(Color {
                    a: hairline(theme).a * (1.0 - glow),
                    ..hairline(theme)
                })
                .with_width(1.0),
        );
    }
    if glow > 0.0 {
        frame.stroke(
            &bezel,
            Stroke::default()
                .with_color(alpha(teal_text(theme), glow))
                .with_width(2.0),
        );
    }
}

/// A ribbon across an edge two screens share.
pub(crate) struct Ribbon {
    /// The curve from the first screen to the second.
    pub(crate) path: Path,
    /// Where it starts.
    pub(crate) start: Point,
    /// Where it ends.
    pub(crate) end: Point,
}

/// The ribbon from screen `a` to its neighbour `b` (the right-hand or lower one), at their
/// rectangles on the canvas; `horizontal` when they sit side by side. A stacked pair keeps to
/// the left and right, away from any side-by-side ribbon.
pub(crate) fn ribbon_between(a: Rectangle, b: Rectangle, horizontal: bool) -> Ribbon {
    // Starts low in the first screen and ends low in the second, clear of the labels.
    let (sx, ex) = if horizontal { (0.5, 0.5) } else { (0.2, 0.8) };
    // Never above the name and size labels (they end 46 px down), never past the bottom edge.
    let low = |r: &Rectangle, frac: f32| (r.y + r.height * frac).max(r.y + 56.0).min(r.y + r.height - 8.0);
    let start = Point::new(a.x + a.width * sx, low(&a, 0.82));
    let end = Point::new(b.x + b.width * ex, low(&b, 0.72));
    let path = Path::new(|p| {
        p.move_to(start);
        if horizontal {
            let mid = (a.x + a.width + b.x) / 2.0;
            p.bezier_curve_to(Point::new(mid, start.y), Point::new(mid, end.y), end);
        } else {
            let mid = (a.y + a.height + b.y) / 2.0;
            p.bezier_curve_to(Point::new(start.x, mid), Point::new(end.x, mid), end);
        }
    });
    Ribbon { path, start, end }
}

/// Strokes `ribbon` in the brand gradient.
pub(crate) fn draw_ribbon(frame: &mut Frame, ribbon: &Ribbon) {
    frame.stroke(
        &ribbon.path,
        Stroke {
            style: canvas::Style::Gradient(
                Linear::new(ribbon.start, ribbon.end)
                    .add_stop(0.0, VIOLET)
                    .add_stop(1.0, INDIGO)
                    .into(),
            ),
            width: 6.0,
            line_cap: canvas::LineCap::Round,
            ..Stroke::default()
        },
    );
}

/// Strokes light flowing along `ribbon` toward its end (`dir` 1.0) or start (-1.0), `phase` in 0.0..1.0.
pub(crate) fn draw_light(frame: &mut Frame, ribbon: &Ribbon, dir: f32, phase: f32) {
    frame.stroke(
        &ribbon.path,
        Stroke {
            style: canvas::Style::Solid(alpha(iced::Color::WHITE, 0.9)),
            width: 2.5,
            line_cap: canvas::LineCap::Round,
            line_dash: canvas::LineDash {
                segments: &[6.0, 14.0],
                // Shifting the dash offset each frame makes the light travel; the sign sets its direction.
                offset: (-dir * phase * 20.0).rem_euclid(20.0) as usize,
            },
            ..Stroke::default()
        },
    );
}

/// A region of the Desk fitted to a canvas: the scale and offset that map Desk pixels to canvas pixels,
/// and back for a pointer. The region is centred and padded, and every screen is inset by half `gap`
/// so neighbours stay `gap` apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Fit {
    /// Canvas pixels per Desk pixel.
    pub(crate) scale: f32,
    /// The canvas position of the region's top-left corner.
    origin: (f32, f32),
    /// The region's top-left corner in Desk pixels.
    min: (f32, f32),
    /// The gap kept between neighbouring screens.
    gap: f32,
}

impl Fit {
    /// The fit of `region` (left, top, right, bottom in Desk pixels) to a `width` by `height` canvas;
    /// `None` when the region has no area.
    pub(crate) fn new(region: [f32; 4], width: f32, height: f32, gap: f32) -> Option<Self> {
        let [min_x, min_y, max_x, max_y] = region;
        let (dx, dy) = (max_x - min_x, max_y - min_y);
        if !(dx > 0.0 && dy > 0.0) {
            return None;
        }
        // The insets eat half a gap on every outer edge, so the Desk may overshoot the padding by one gap.
        // A canvas too small for the padding clamps to zero instead of going negative.
        let scale = ((width - 2.0 * PAD + gap) / dx)
            .min((height - 2.0 * PAD + gap) / dy)
            .max(0.0);
        Some(Self {
            scale,
            origin: ((width - dx * scale) / 2.0, (height - dy * scale) / 2.0),
            min: (min_x, min_y),
            gap,
        })
    }

    /// The canvas rectangle of the screen at `(x, y, w, h)` in Desk pixels.
    pub(crate) fn rect(&self, (x, y, w, h): (i32, i32, u32, u32)) -> Rectangle {
        let half = self.gap / 2.0;
        Rectangle::new(
            Point::new(
                self.origin.0 + (x as f32 - self.min.0) * self.scale + half,
                self.origin.1 + (y as f32 - self.min.1) * self.scale + half,
            ),
            Size::new(
                (w as f32 * self.scale - self.gap).max(0.0),
                (h as f32 * self.scale - self.gap).max(0.0),
            ),
        )
    }
}

/// Width in pixels of `text` on one line in `font` at `size`, as the renderer will lay it out.
fn measure(text: &str, size: f32, font: iced::Font) -> f32 {
    use iced::advanced::text::Paragraph as _;
    iced::advanced::graphics::text::Paragraph::with_text(iced::advanced::text::Text {
        content: text,
        bounds: Size::INFINITE,
        size: size.into(),
        line_height: Default::default(),
        font,
        align_x: iced::advanced::text::Alignment::Default,
        align_y: alignment::Vertical::Top,
        shaping: Default::default(),
        wrapping: iced::advanced::text::Wrapping::None,
    })
    .min_bounds()
    .width
}

thread_local! {
    /// Results of [`fit`] by text, width, size and font, so resizing the window or redrawing
    /// the same labels does not measure them again. Emptied when it grows past a few dozen.
    static FITTED: std::cell::RefCell<std::collections::HashMap<(String, u32, u32, iced::Font), String>> =
        std::cell::RefCell::default();
}

/// The label `text` shortened with an ellipsis to fit `width` pixels, remembered.
pub(crate) fn fit(text: &str, width: f32, size: f32, font: iced::Font) -> String {
    let key = (text.to_owned(), width.to_bits(), size.to_bits(), font);
    if let Some(done) = FITTED.with_borrow(|m| m.get(&key).cloned()) {
        return done;
    }
    let done = shorten(text, width, size, font);
    FITTED.with_borrow_mut(|m| {
        if m.len() >= 64 {
            m.clear();
        }
        m.insert(key, done.clone());
    });
    done
}

/// `text` shortened with an ellipsis to fit `width` pixels at font `size`: the longest
/// prefix that fits once measured, or empty if not even the ellipsis does.
fn shorten(text: &str, width: f32, size: f32, font: iced::Font) -> String {
    if measure(text, size, font) <= width {
        return text.to_string();
    }
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let cut = |n: usize| format!("{}…", &text[..ends[n]]);
    // Widths grow with the prefix, so the longest fitting one is found by bisection. The
    // whole text does not fit, so the longest candidate drops at least its last character
    // (and `ends[n]` stays in bounds).
    let (mut lo, mut hi) = (0, ends.len().saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&cut(mid), size, font) <= width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 && measure("…", size, font) > width {
        return String::new();
    }
    cut(lo)
}

#[cfg(test)]
mod tests;
