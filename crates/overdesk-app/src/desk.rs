// SPDX-License-Identifier: AGPL-3.0-only
//! The Desk map: real screens to scale, joined by the brand ribbon. The screen with the
//! cursor glows teal; while crossing, light flows along the ribbon toward it.

use iced::mouse::Cursor;
use iced::time::Instant;
use iced::widget::canvas::{self, Frame, Geometry, Path, Program, Stroke, Text, gradient::Linear};
use iced::{Color, Event};
use iced::{Point, Rectangle, Renderer, Size, Theme, alignment};
use overdesk_proto::Rect;
use overdeskd::Mode;
use overdeskd::controller::{BlockView, DeskView};

use crate::Message;
use crate::motion::Shift;

use crate::style::{INDIGO, TEAL, VIOLET, alpha, hairline, ink, is_dark, mix, muted};

/// One computer as the map draws it for now: the box around its monitors, named for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenView {
    /// The device name shown on the screen.
    pub name: String,
    /// The box's left edge in Desk coordinates.
    pub x: i32,
    /// The box's top edge in Desk coordinates.
    pub y: i32,
    /// The box's width in pixels.
    pub w: u32,
    /// The box's height in pixels.
    pub h: u32,
}

/// The two computers of a session, this device's and the peer's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskPair {
    /// This device's computer.
    pub me: ScreenView,
    /// The peer's computer.
    pub peer: ScreenView,
}

impl DeskPair {
    /// The two boxes of `desk`; `None` unless the other computer is on it.
    pub fn of(desk: &DeskView) -> Option<Self> {
        let screen = |b: &BlockView| {
            let (x, y) = b
                .monitors
                .iter()
                .fold((i32::MAX, i32::MAX), |o, r| (o.0.min(r.x), o.1.min(r.y)));
            let far = |edge: fn(&Rect) -> i64, at: i32| {
                u32::try_from(b.monitors.iter().map(edge).max()? - i64::from(at)).ok()
            };
            Some(ScreenView {
                name: b.name.clone(),
                x,
                y,
                w: far(Rect::right, x)?,
                h: far(Rect::bottom, y)?,
            })
        };
        Some(Self {
            me: screen(&desk.me)?,
            peer: screen(desk.other.as_ref()?)?,
        })
    }
}

/// The Desk map widget: draws the two screens of a session, scaled to fit, on a canvas.
pub struct DeskMap {
    /// The screens to draw, in Desk coordinates; nothing when `None`.
    pub desk: Option<DeskPair>,
    /// Where the cursor is, which decides the teal screen and the ribbon's flow.
    pub mode: Mode,
    /// 0.0..1.0, advanced by animation frames while the cursor is away.
    pub phase: f32,
}

/// What the map keeps between frames: the drawn screens and ribbon with the inputs they were drawn from.
#[derive(Default)]
pub struct DeskState {
    /// Which screen has the cursor, gliding from one to the other.
    shift: Option<Shift<bool>>,
    /// The drawn screens and ribbon; redrawn when [`DeskState::key`] changes or the size does.
    cache: canvas::Cache,
    /// What the cache was drawn from, with the layout worked out from it.
    key: std::cell::RefCell<Option<Drawn>>,
}

/// What a drawing was made from (the screens, whether this device has the cursor, darkness and size)
/// and what was worked out from it, so the layout and the ribbon are computed again only when an input changes.
struct Drawn {
    /// The screens drawn.
    desk: DeskPair,
    /// How much this device's screen glowed (the peer's is the rest).
    glow: f32,
    /// Whether the theme was dark.
    dark: bool,
    /// The canvas size.
    size: Size,
    /// This device's rectangle on the canvas, then the peer's.
    rects: [Rectangle; 2],
    /// The ribbon joining them, if they touch side by side.
    ribbon: Option<Ribbon>,
}

/// The space between neighbouring screens, in pixels.
const GAP: f32 = 24.0;
/// The margin around the drawn Desk, in pixels.
const PAD: f32 = 20.0;

impl Program<Message> for DeskMap {
    type State = DeskState;

    fn update(&self, state: &mut DeskState, event: &Event, _: Rectangle, _: Cursor) -> Option<canvas::Action<Message>> {
        let Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        let shift = state.shift.get_or_insert_with(|| Shift::new(*now));
        shift.follow(self.on_me(), *now);
        // Frames are asked for only while the glow is gliding.
        shift.busy(*now).then(canvas::Action::request_redraw)
    }

    fn draw(
        &self,
        state: &DeskState,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let Some(desk) = self.desk.as_ref() else {
            return Vec::new();
        };
        let dark = is_dark(theme);
        let on_me = self.on_me();
        let glow = state
            .shift
            .map_or_else(|| f32::from(u8::from(on_me)), |s| s.weight(true, on_me, Instant::now()));
        // The screens and ribbon change only with the Desk, the cursor, the theme or the size: neither
        // they nor their layout are redone on every animation frame for the light that flows along them.
        let mut memo = state.key.borrow_mut();
        let size = bounds.size();
        if !memo
            .as_ref()
            .is_some_and(|m| m.desk == *desk && m.glow == glow && m.dark == dark && m.size == size)
        {
            // A degenerate Desk has nothing to scale: nothing is drawn rather than dividing by zero.
            *memo = layout(desk, bounds.width, bounds.height).map(|rects| Drawn {
                desk: desk.clone(),
                glow,
                dark,
                size,
                rects,
                ribbon: ribbon(rects, desk),
            });
            state.cache.clear();
        }
        let Some(Drawn { rects, ribbon, .. }) = memo.as_ref() else {
            return Vec::new();
        };
        let fixed = state.cache.draw(renderer, bounds.size(), |frame| {
            draw_screen(frame, theme, rects[0], &desk.me, glow, true);
            draw_screen(frame, theme, rects[1], &desk.peer, 1.0 - glow, false);
            if let Some(ribbon) = ribbon {
                draw_ribbon(frame, ribbon);
            }
        });
        let mut frame = Frame::new(renderer, bounds.size());
        // Light flows toward whichever screen has the cursor.
        if self.mode != Mode::Local
            && let Some(ribbon) = ribbon
        {
            // The ribbon runs from the left-hand screen to the right-hand one.
            let toward_right = (rects[1].x > rects[0].x) == !on_me;
            let dir = if toward_right { 1.0 } else { -1.0 };
            draw_light(&mut frame, ribbon, dir, self.phase);
        }
        vec![fixed, frame.into_geometry()]
    }
}

impl DeskMap {
    /// Whether this device's screen has the cursor.
    fn on_me(&self) -> bool {
        !matches!(self.mode, Mode::Driving)
    }
}

/// One screen: its chrome, then its labels; `mine` is this device's.
fn draw_screen(frame: &mut Frame, theme: &Theme, r: Rectangle, s: &ScreenView, glow: f32, mine: bool) {
    screen_chrome(frame, theme, r, glow);
    let detail = if mine {
        "This device".to_owned()
    } else {
        format!("{} × {}", s.w, s.h)
    };
    draw_labels(frame, theme, r, (&s.name, &detail), ink(theme), |_, _, _| {});
}

/// A screen's depth, bezel, glow when it has the cursor, face and outline, without labels: public so
/// the Pro Desk map draws its screens the same way. `glow` is how much the screen has the cursor, 0.0 to
/// 1.0: between the two a screen is part way lit, as the glow glides from one screen to the other.
#[doc(hidden)]
pub fn screen_chrome(frame: &mut Frame, theme: &Theme, r: Rectangle, glow: f32) {
    let face = Path::rounded_rectangle(r.position(), r.size(), 12.0.into());
    // Depth: the bezel behind the face (a stack of fake shadows cost four fills per screen on every repaint).
    let bezel = Path::rounded_rectangle(
        Point::new(r.x - 4.0, r.y - 4.0),
        Size::new(r.width + 8.0, r.height + 8.0),
        16.0.into(),
    );
    frame.fill(&bezel, alpha(ink(theme), if is_dark(theme) { 0.1 } else { 0.05 }));
    frame.stroke(&bezel, Stroke::default().with_color(hairline(theme)).with_width(1.0));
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
        frame.stroke(&bezel, Stroke::default().with_color(alpha(TEAL, glow)).with_width(2.0));
    }
}

/// A screen's labels: its `name` in `colour` and its `detail` line below. They shrink, shorten or
/// drop so they always stay inside the screen. `extra` draws anything else in the screen's corner,
/// given the padding and the room left across; public so the Pro Desk map labels its screens the same way.
#[doc(hidden)]
pub fn draw_labels(
    frame: &mut Frame,
    theme: &Theme,
    r: Rectangle,
    (name, detail): (&str, &str),
    colour: iced::Color,
    extra: impl FnOnce(&mut Frame, f32, f32),
) {
    let pad = (r.width * 0.08).clamp(6.0, 14.0);
    let room = r.width - 2.0 * pad;
    let name_size = if r.height >= 44.0 { 14.0 } else { 11.0 };
    let name_font = iced::Font {
        weight: iced::font::Weight::Semibold,
        ..iced::Font::with_name("Inter")
    };
    if r.height >= name_size + 2.0 * 6.0 {
        frame.fill_text(Text {
            content: fit(name, room, name_size, name_font),
            position: Point::new(r.x + pad, r.y + pad.min(14.0)),
            color: colour,
            size: name_size.into(),
            font: name_font,
            align_y: alignment::Vertical::Top,
            ..Text::default()
        });
    }
    extra(frame, pad, room);
    if r.height >= 58.0 {
        frame.fill_text(Text {
            content: fit(detail, room, 12.0, iced::Font::with_name("Inter")),
            position: Point::new(r.x + pad, r.y + pad.min(14.0) + 20.0),
            color: muted(theme),
            size: 12.0.into(),
            align_y: alignment::Vertical::Top,
            ..Text::default()
        });
    }
}

/// A ribbon across an edge two screens share.
#[doc(hidden)]
pub struct Ribbon {
    /// The curve from the first screen to the second.
    pub path: Path,
    /// Where it starts.
    pub start: Point,
    /// Where it ends.
    pub end: Point,
}

/// The ribbon from screen `a` to its neighbour `b` (the right-hand or lower one), at their
/// rectangles on the canvas; `horizontal` when they sit side by side. A stacked pair keeps to
/// the left and right, away from any side-by-side ribbon.
#[doc(hidden)]
pub fn ribbon_between(a: Rectangle, b: Rectangle, horizontal: bool) -> Ribbon {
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
#[doc(hidden)]
pub fn draw_ribbon(frame: &mut Frame, ribbon: &Ribbon) {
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
#[doc(hidden)]
pub fn draw_light(frame: &mut Frame, ribbon: &Ribbon, dir: f32, phase: f32) {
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

/// The ribbon between the screens at `rects` (this device's first), if they sit side by side and touch.
fn ribbon(rects: [Rectangle; 2], desk: &DeskPair) -> Option<Ribbon> {
    if !touch(&desk.me, &desk.peer) {
        return None;
    }
    // Ordered left to right.
    let [a, b] = if rects[1].x < rects[0].x {
        [rects[1], rects[0]]
    } else {
        rects
    };
    Some(ribbon_between(a, b, true))
}

/// Whether two screens sit side by side and share an edge segment in Desk coordinates.
fn touch(a: &ScreenView, b: &ScreenView) -> bool {
    let rect = |s: &ScreenView| Rect {
        x: s.x,
        y: s.y,
        w: s.w,
        h: s.h,
    };
    let (a, b) = (rect(a), rect(b));
    a.adjacent(&b, 1, 0) || a.adjacent(&b, -1, 0)
}

/// Each screen's rectangle on a canvas of the given size, this device's first: the Desk scaled
/// to fit inside the padding, every screen inset by half the gap so neighbours stay `GAP`
/// apart. `None` when the Desk has no area.
fn layout(desk: &DeskPair, width: f32, height: f32) -> Option<[Rectangle; 2]> {
    let boxes = [&desk.me, &desk.peer].map(|s| (s.x, s.y, s.w, s.h));
    fit_rects(&boxes, width, height)?.try_into().ok()
}

/// [`layout`] for any number of `(x, y, w, h)` screens, in the order given: public so the Pro Desk
/// map lays out its screens the same way. `None` when together they have no area.
#[doc(hidden)]
pub fn fit_rects(boxes: &[(i32, i32, u32, u32)], width: f32, height: f32) -> Option<Vec<Rectangle>> {
    let min_x = boxes.iter().map(|b| b.0 as f32).fold(f32::INFINITY, f32::min);
    let min_y = boxes.iter().map(|b| b.1 as f32).fold(f32::INFINITY, f32::min);
    let max_x = boxes
        .iter()
        .map(|b| b.0 as f32 + b.2 as f32)
        .fold(f32::NEG_INFINITY, f32::max);
    let max_y = boxes
        .iter()
        .map(|b| b.1 as f32 + b.3 as f32)
        .fold(f32::NEG_INFINITY, f32::max);
    let (dx, dy) = (max_x - min_x, max_y - min_y);
    if !(dx > 0.0 && dy > 0.0) {
        return None;
    }
    // The insets eat half a gap on every outer edge, so the Desk may overshoot the padding by one gap.
    // A canvas too small for the padding clamps to zero instead of going negative.
    let scale = ((width - 2.0 * PAD + GAP) / dx)
        .min((height - 2.0 * PAD + GAP) / dy)
        .max(0.0);
    let (ox, oy) = ((width - dx * scale) / 2.0, (height - dy * scale) / 2.0);
    let half = GAP / 2.0;
    Some(
        boxes
            .iter()
            .map(|&(x, y, w, h)| {
                Rectangle::new(
                    Point::new(
                        ox + (x as f32 - min_x) * scale + half,
                        oy + (y as f32 - min_y) * scale + half,
                    ),
                    Size::new((w as f32 * scale - GAP).max(0.0), (h as f32 * scale - GAP).max(0.0)),
                )
            })
            .collect(),
    )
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
pub fn fit(text: &str, width: f32, size: f32, font: iced::Font) -> String {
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
