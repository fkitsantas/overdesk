// SPDX-License-Identifier: AGPL-3.0-only
//! The full-window backdrop: the brand's near-black or near-white, lit by a few large,
//! soft glows. The glows are smooth, so they are computed once per size and theme into a small
//! bitmap that is stretched over the window: the CPU renderer then paints one image instead of
//! re-rasterising 144 translucent circles on every repaint.

use std::cell::Cell;
use std::sync::{Arc, Mutex, PoisonError};

use iced::advanced::image::{Handle, Image};
use iced::mouse::Cursor;
use iced::widget::canvas::{Cache, Geometry, Program};
use iced::{Color, Point, Rectangle, Renderer, Theme};

use crate::style::{INDIGO, INK, PAPER, TEAL, VIOLET, is_dark};

/// The bitmap is this many times smaller than the window in each direction; bilinear stretching
/// hides it, because the glows have no detail.
const DOWNSCALE: f32 = 8.0;

/// The bitmap is drawn in this many horizontal strips (fewer when it has fewer rows).
const STRIPS: u32 = 8;

/// The drawn strips: where each goes in the window, and its pixels.
pub type Strips = Arc<[(Rectangle, Handle)]>;

/// The strips of the backdrop drawn last (the window's), kept so a fade can lay the same pixels over the page.
static CURRENT: Mutex<Option<Strips>> = Mutex::new(None);

/// The backdrop as last drawn, if it has been drawn.
pub fn current() -> Option<Strips> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The backdrop widget; its drawing is cached in [`BackdropState`].
pub struct Backdrop;

/// What survives between frames: the drawn backdrop, redone only when the size or the theme's darkness changes.
#[derive(Default)]
pub struct BackdropState {
    /// The drawn backdrop.
    cache: Cache,
    /// Whether the cached drawing was made for a dark theme; `None` before the first draw.
    dark: Cell<Option<bool>>,
}

/// One radial glow: `peak` opacity at `center`, fading to nothing at `radius`, falling off with the
/// square of the distance (so the edge dissolves instead of ending).
struct Glow {
    /// Centre, in window pixels.
    center: Point,
    /// Radius, in window pixels.
    radius: f32,
    /// The glow's colour.
    color: Color,
    /// Opacity at the centre.
    peak: f32,
}

/// Rows `rows` of the backdrop's `w` by `h` RGBA8 pixels, for a window of `size`: the base colour with the glows over it.
fn render(w: u32, h: u32, size: iced::Size, dark: bool, rows: std::ops::Range<u32>) -> Vec<u8> {
    let big = size.width.max(size.height);
    // Dark mode carries about 18-28% glows; light mode about 10-14%.
    let (violet, indigo, teal) = if dark { (0.26, 0.22, 0.1) } else { (0.13, 0.11, 0.06) };
    let glows = [
        Glow {
            center: Point::new(size.width * 0.08, size.height * 0.02),
            radius: big * 0.8,
            color: VIOLET,
            peak: violet,
        },
        Glow {
            center: Point::new(size.width * 0.98, size.height * 0.95),
            radius: big * 0.75,
            color: INDIGO,
            peak: indigo,
        },
        Glow {
            center: Point::new(size.width * 0.88, size.height * 0.06),
            radius: big * 0.4,
            color: TEAL,
            peak: teal,
        },
    ];
    let base = if dark { INK } else { PAPER };
    let (sx, sy) = (size.width / w as f32, size.height / h as f32);
    let mut out = Vec::with_capacity(w as usize * rows.len() * 4);
    for y in rows {
        for x in 0..w {
            let (px, py) = ((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy);
            let mut c = [base.r, base.g, base.b];
            for g in &glows {
                let (dx, dy) = (px - g.center.x, py - g.center.y);
                let u2 = (dx * dx + dy * dy) / (g.radius * g.radius);
                if u2 < 1.0 {
                    // A stack of circles, each of the same opacity, whose count falls with u2: this is its limit.
                    let a = 1.0 - (1.0 - g.peak).powf(1.0 - u2);
                    c[0] += (g.color.r - c[0]) * a;
                    c[1] += (g.color.g - c[1]) * a;
                    c[2] += (g.color.b - c[2]) * a;
                }
            }
            out.extend(c.map(|v| (v * 255.0 + 0.5) as u8));
            out.push(255);
        }
    }
    out
}

/// The backdrop of a window of `size` as strips of a small bitmap.
fn strips(size: iced::Size, dark: bool) -> Strips {
    let (w, h) = (
        (size.width / DOWNSCALE).ceil().max(1.0) as u32,
        (size.height / DOWNSCALE).ceil().max(1.0) as u32,
    );
    // The CPU renderer stretches a whole image for every damage rectangle, however small: in
    // strips, only those the rectangle touches are drawn. Each strip is rendered on its own.
    let (rows, sy) = (h.div_ceil(STRIPS), size.height / h as f32);
    (0..h)
        .step_by(rows as usize)
        .map(|top| {
            let end = (top + rows).min(h);
            let bounds = Rectangle::new(
                Point::new(0.0, top as f32 * sy),
                iced::Size::new(size.width, (end - top) as f32 * sy),
            );
            (
                bounds,
                Handle::from_rgba(w, end - top, render(w, h, size, dark, top..end)),
            )
        })
        .collect()
}

impl<Message> Program<Message> for Backdrop {
    type State = BackdropState;

    fn draw(
        &self,
        state: &BackdropState,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let dark = is_dark(theme);
        if state.dark.replace(Some(dark)) != Some(dark) {
            state.cache.clear();
        }
        vec![state.cache.draw(renderer, bounds.size(), |frame| {
            let strips = strips(bounds.size(), dark);
            for (rect, handle) in strips.iter() {
                frame.draw_image(*rect, Image::new(handle.clone()));
            }
            *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(strips);
        })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glow_is_strongest_at_its_centre_and_gone_at_its_edge() {
        let size = iced::Size::new(800.0, 600.0);
        let (w, h) = (100, 75);
        let px = render(w, h, size, true, 0..h);
        let at = |x: u32, y: u32| &px[((y * w + x) * 4) as usize..][..4];
        assert_eq!(px.len(), (w * h * 4) as usize);
        // Near the violet centre the colour is far from Near-Black; mid-left, away from every glow, it is close.
        let base = [0x0B, 0x0B, 0x10];
        let near = |p: &[u8]| p[..3].iter().zip(base).map(|(a, b)| a.abs_diff(b) as u32).sum::<u32>();
        assert!(near(at(1, 0)) > 30, "{:?}", at(1, 0));
        assert!(near(at(w / 2, h - 1)) < near(at(1, 0)));
        assert_eq!(at(1, 0)[3], 255);
    }

    /// Timing of the bitmap work per resize step (run with `--ignored --nocapture`, release).
    #[test]
    #[ignore = "timing"]
    fn timing_render() {
        let size = iced::Size::new(1920.0, 1080.0);
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(render(240, 135, size, true, 0..135));
        }
        eprintln!("render 240x135: {:?} each", t.elapsed() / 20);
    }
}
