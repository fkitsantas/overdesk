// SPDX-License-Identifier: AGPL-3.0-only
//! The Arranger: the Desk as one canvas. Every monitor is drawn to scale and numbered the way the OS
//! numbers them, each computer is one block, and the screen with the cursor glows teal while light flows
//! along the ribbon where two blocks touch. This computer's block (the first) never moves; any other can
//! be dragged by pointer to any outer edge of any monitor, snapping live to a valid [`Placement`], and
//! the drop is published; a click without a drag picks it up for the step buttons, for a pointer that cannot drag. The keyboard and screen reader path is real buttons beside the canvas (see
//! `App::moves`), because a canvas has no accessibility tree. The widget holds no tier logic: it draws
//! the blocks it is given and snaps a dragged one the way the caller's [`Snap`] says (by default against the first).

use std::borrow::Cow;
use std::cell::RefCell;

use iced::mouse::{self, Cursor};
use iced::time::Instant;
use iced::widget::canvas::{self, Frame, Geometry, LineDash, Path, Program, Stroke, Text};
use iced::{Event, Point, Rectangle, Renderer, Size, Theme, alignment};
use overdesk_proto::{PeerId, Rect};
use overdeskd::controller::BlockView;
use overdeskd::{Block, Placement, Side};

use crate::desk::{Fit, Ribbon, draw_light, draw_ribbon, fit, ribbon_between, screen_chrome};
use crate::motion::{self, Shift};
use crate::style::{INDIGO, TEAL, alpha, ink, is_dark, muted, teal_text};

/// The space kept between neighbouring monitors on the canvas, in pixels.
const GAP: f32 = 12.0;
/// How far the pointer must move after pressing before a drag starts, in pixels.
const DRAG_SLOP: f32 = 4.0;

/// Where a dragged computer lands: its monitors there, and the message that drops it there.
pub struct Spot<M> {
    /// Every monitor of the dragged computer at the place, in Desk pixels.
    pub monitors: Vec<Rect>,
    /// What a drop there sends.
    pub message: M,
}

/// A caller's snap policy: the computer dragged and how far the pointer has moved in Desk pixels, to where it lands; `None` when nowhere fits.
pub type Snap<'a, M> = Box<dyn Fn(PeerId, (i32, i32)) -> Option<Spot<M>> + 'a>;

/// The Desk widget: draws the blocks it is given and lets the pointer move any but the first.
pub struct Arranger<'a, M> {
    /// The computers, this one first. It is never moved; any other can be.
    pub blocks: Cow<'a, [BlockView]>,
    /// Which computer has the cursor: its block glows teal.
    pub focus: Option<PeerId>,
    /// Whether light flows along the ribbon toward the computer with the cursor (the cursor is away).
    pub flowing: bool,
    /// 0.0..1.0, advanced by animation frames while the light flows.
    pub phase: f32,
    /// The computer picked up from the keyboard, drawn outlined.
    pub grabbed: Option<PeerId>,
    /// What a drop by pointer sends: the computer and where it now sits.
    pub on_arrange: Box<dyn Fn(PeerId, Placement) -> M + 'a>,
    /// Where a dragged computer lands, when the caller has its own policy; `None` snaps against the first block and sends `on_arrange`.
    pub snap: Option<Snap<'a, M>>,
    /// What a click on a movable computer without a drag sends: it picks it up (and puts it down) as Move does.
    pub on_tap: Option<Box<dyn Fn(PeerId) -> M + 'a>>,
}

impl<'a, M> Arranger<'a, M> {
    /// An arranger of `blocks` (this computer first) with the cursor here, no light and nothing picked up.
    pub fn new(blocks: impl Into<Cow<'a, [BlockView]>>, on_arrange: impl Fn(PeerId, Placement) -> M + 'a) -> Self {
        let blocks = blocks.into();
        Self {
            focus: blocks.first().map(|b| b.id),
            blocks,
            flowing: false,
            phase: 0.0,
            grabbed: None,
            on_arrange: Box::new(on_arrange),
            snap: None,
            on_tap: None,
        }
    }
}

/// A pointer drag of one computer.
struct Drag {
    /// The computer being dragged.
    peer: PeerId,
    /// Where the pointer went down, on the canvas.
    press: Point,
    /// Canvas pixels per Desk pixel when it went down: fixed for the drag, so the map never rescales under the pointer.
    scale: f32,
    /// Whether the pointer has moved past the slop.
    active: bool,
    /// How far the pointer has moved from the press, in Desk pixels.
    delta: (i32, i32),
    /// The computer's monitors where it would land if dropped now.
    ghost: Option<Vec<Rect>>,
}

/// What the Arranger keeps between frames.
#[derive(Default)]
pub struct ArrangerState {
    /// Which computer has the cursor, gliding from one to another.
    shift: Option<Shift<Option<PeerId>>>,
    /// The drawn blocks and ribbons; redrawn when [`ArrangerState::drawn`] changes.
    cache: canvas::Cache,
    /// What the cache was drawn from, with the layout worked out from it.
    drawn: RefCell<Option<Drawn>>,
    /// Where the monitors were when the last move began, and when.
    glide: Option<(Vec<Rectangle>, Instant)>,
    /// The drag in progress.
    drag: Option<Drag>,
}

/// What a drawing was made from and what was worked out from it, so the layout and the ribbons are
/// computed again only when an input changes.
struct Drawn {
    /// The computers drawn.
    blocks: Vec<BlockView>,
    /// How much each glowed.
    glows: Vec<f32>,
    /// Whether the theme was dark.
    dark: bool,
    /// The canvas size.
    size: Size,
    /// The computer picked up from the keyboard.
    grabbed: Option<PeerId>,
    /// The computer being dragged and where it would land.
    ghost: Option<(PeerId, Vec<Rect>)>,
    /// How far a move had come: 1.0 at rest.
    p: f32,
    /// Canvas pixels per Desk pixel.
    scale: f32,
    /// Every monitor's rectangle as drawn, in block order.
    rects: Vec<Rectangle>,
    /// The dragged computer's monitors where it would land.
    ghost_rects: Vec<Rectangle>,
    /// A ribbon for each pair of blocks that touch, with the computers it runs from and to.
    ribbons: Vec<(Ribbon, [PeerId; 2])>,
}

/// A computer's monitors as a [`Block`] at the origin, and where its box was before that.
pub(crate) fn boxed(b: &BlockView) -> Option<(Block, (i32, i32))> {
    Block::boxed(b.monitors.clone()).ok()
}

/// Where `other` sits if dragged by `delta` Desk pixels from where it is: the valid placement nearest.
pub(crate) fn snap_drag(me: &BlockView, other: &BlockView, delta: (f32, f32)) -> Option<Placement> {
    let ((mine, mo), (theirs, to)) = (boxed(me)?, boxed(other)?);
    let want = (
        to.0.saturating_sub(mo.0).saturating_add(delta.0.round() as i32),
        to.1.saturating_sub(mo.1).saturating_add(delta.1.round() as i32),
    );
    Placement::snap(&mine, &theirs, want)
}

/// `other` as it would sit at `p` against `me`; `None` if `p` does not fit them.
pub(crate) fn placed_at(me: &BlockView, other: &BlockView, p: Placement) -> Option<BlockView> {
    let ((mine, mo), (theirs, _)) = (boxed(me)?, boxed(other)?);
    let (x, y) = p.origin(&mine, &theirs).ok()?;
    let by = (x.saturating_add(mo.0), y.saturating_add(mo.1));
    Some(BlockView {
        monitors: theirs
            .monitors()
            .iter()
            .map(|r| Rect {
                x: r.x.saturating_add(by.0),
                y: r.y.saturating_add(by.1),
                ..*r
            })
            .collect(),
        placement: Some(p),
        ..other.clone()
    })
}

/// Where `p` puts a computer, in words: "above your monitor 2", "left of your screen".
pub(crate) fn place_words(p: Placement, mine: usize) -> String {
    let side = match p.side {
        Side::Above => "above",
        Side::Below => "below",
        Side::Left => "left of",
        Side::Right => "right of",
    };
    if mine == 1 {
        format!("{side} your screen")
    } else {
        format!("{side} your monitor {}", u32::from(p.mine) + 1)
    }
}

/// How far `p` is slid along the edge, in words: "120 pixels down"; `None` when it is not.
pub(crate) fn offset_words(p: Placement) -> Option<String> {
    let way = match (p.side, p.offset.is_negative()) {
        (Side::Left | Side::Right, false) => "down",
        (Side::Left | Side::Right, true) => "up",
        (_, false) => "right",
        (_, true) => "left",
    };
    (p.offset != 0).then(|| format!("{} pixels {way}", p.offset.unsigned_abs()))
}

/// The map in words, for a screen reader: each monitor's number and size, and where the other computer sits.
pub(crate) fn reading(blocks: &[BlockView]) -> String {
    let size = |r: &Rect| format!("{} by {} pixels", r.w, r.h);
    let mut said = String::from("Desk. ");
    if let Some(me) = blocks.first() {
        match me.monitors.as_slice() {
            [one] => said.push_str(&format!("Your screen is {}.", size(one))),
            many => {
                let each: Vec<_> = many
                    .iter()
                    .enumerate()
                    .map(|(i, r)| format!("{} is {}", i + 1, size(r)))
                    .collect();
                said.push_str(&format!("Your monitors: {}.", each.join(", ")));
            }
        }
        for other in &blocks[1..] {
            said.push(' ');
            said.push_str(&sits(other, me.monitors.len()));
            said.push('.');
        }
    }
    said
}

/// "Studio, above your monitor 2" for `b` against a computer with `mine` monitors; "Studio, offline, ..." when it is away.
pub(crate) fn sits(b: &BlockView, mine: usize) -> String {
    let offline = if b.online { "" } else { ", offline" };
    match b.placement {
        Some(p) => format!("{}{offline}, {}", b.name, place_words(p, mine)),
        None => format!("{}{offline}", b.name),
    }
}

/// The region of the Desk the canvas shows: every monitor, and half the other computer's size around the first, so a block can be dragged to any side of it
/// (the ghost may reach past the edge of the map). `None` with nothing to show.
fn region(blocks: &[BlockView]) -> Option<[f32; 4]> {
    let bounds = |b: &BlockView| {
        b.monitors.iter().fold(None, |o: Option<[i64; 4]>, r| {
            let [l, t, rt, bm] = o.unwrap_or([i64::MAX, i64::MAX, i64::MIN, i64::MIN]);
            Some([
                l.min(i64::from(r.x)),
                t.min(i64::from(r.y)),
                rt.max(r.right()),
                bm.max(r.bottom()),
            ])
        })
    };
    let me = bounds(blocks.first()?)?;
    let room = blocks[1..]
        .iter()
        .filter_map(bounds)
        .fold((0, 0), |o, b| (o.0.max((b[2] - b[0]) / 2), o.1.max((b[3] - b[1]) / 2)));
    let all = blocks.iter().filter_map(bounds).fold(me, |o, b| {
        [o[0].min(b[0]), o[1].min(b[1]), o[2].max(b[2]), o[3].max(b[3])]
    });
    Some([
        all[0].min(me[0] - room.0) as f32,
        all[1].min(me[1] - room.1) as f32,
        all[2].max(me[2] + room.0) as f32,
        all[3].max(me[3] + room.1) as f32,
    ])
}

/// The fit of `blocks` to a canvas of `size`, and every monitor's rectangle on it in block order.
pub(crate) fn lay_out(blocks: &[BlockView], size: Size) -> Option<(Fit, Vec<Rectangle>)> {
    let fit = Fit::new(region(blocks)?, size.width, size.height, GAP)?;
    let rects = blocks
        .iter()
        .flat_map(|b| &b.monitors)
        .map(|r| fit.rect((r.x, r.y, r.w, r.h)))
        .collect();
    Some((fit, rects))
}

/// `rects` (every monitor, in block order) cut up by computer.
fn by_block<'r>(
    blocks: &'r [BlockView],
    rects: &'r [Rectangle],
) -> impl Iterator<Item = (&'r BlockView, &'r [Rectangle])> {
    let mut rest = rects;
    blocks.iter().map(move |b| {
        let (mine, after) = rest.split_at(b.monitors.len().min(rest.len()));
        rest = after;
        (b, mine)
    })
}

/// Whether the computers are the same and every monitor is where it was.
fn same_places(a: &[BlockView], b: &[BlockView]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.id == b.id && a.monitors == b.monitors)
}

/// `to`, or part of the way there from `from` at `p` (0.0 to 1.0); `to` at once when they do not pair up.
fn glided(from: &[Rectangle], to: &[Rectangle], p: f32) -> Vec<Rectangle> {
    if p >= 1.0 || from.len() != to.len() {
        return to.to_vec();
    }
    let mix = |a: f32, b: f32| a + (b - a) * p;
    from.iter()
        .zip(to)
        .map(|(a, b)| Rectangle {
            x: mix(a.x, b.x),
            y: mix(a.y, b.y),
            width: mix(a.width, b.width),
            height: mix(a.height, b.height),
        })
        .collect()
}

/// The ribbon between each pair of blocks that touch, from the left-hand or upper monitor to the other.
fn ribbons(blocks: &[BlockView], rects: &[Rectangle]) -> Vec<(Ribbon, [PeerId; 2])> {
    let parts: Vec<_> = by_block(blocks, rects).collect();
    let mut out = Vec::new();
    for (i, (a, ra)) in parts.iter().enumerate() {
        for (b, rb) in &parts[i + 1..] {
            let found = a.monitors.iter().zip(*ra).find_map(|(ma, &ca)| {
                b.monitors.iter().zip(*rb).find_map(|(mb, &cb)| {
                    [(1, 0), (0, 1)].into_iter().find_map(|(dx, dy)| {
                        if ma.adjacent(mb, dx, dy) {
                            Some((ca, cb, dx == 1, [a.id, b.id]))
                        } else if ma.adjacent(mb, -dx, -dy) {
                            Some((cb, ca, dx == 1, [b.id, a.id]))
                        } else {
                            None
                        }
                    })
                })
            });
            if let Some((first, second, horizontal, ends)) = found {
                let ribbon = ribbon_between(first, second, horizontal);
                // Never through a third computer: it is drawn only if no other block lies on its line.
                let crosses = by_block(blocks, rects)
                    .filter(|(c, _)| ![a.id, b.id].contains(&c.id))
                    .any(|(_, rc)| {
                        (0..=8).any(|k| {
                            let t = k as f32 / 8.0;
                            let at = Point::new(
                                ribbon.start.x + (ribbon.end.x - ribbon.start.x) * t,
                                ribbon.start.y + (ribbon.end.y - ribbon.start.y) * t,
                            );
                            rc.iter().any(|r| r.contains(at))
                        })
                    });
                if !crosses {
                    out.push((ribbon, ends));
                }
            }
        }
    }
    out
}

impl<M> Arranger<'_, M> {
    /// The computer, other than the first, that has a monitor under `at`, if it can be moved.
    fn hit(&self, drawn: &Drawn, at: Point) -> Option<PeerId> {
        by_block(&self.blocks, &drawn.rects)
            .skip(1)
            .find(|(b, rs)| rs.iter().any(|r| r.contains(at)) && boxed(b).is_some())
            .map(|(b, _)| b.id)
    }

    /// Where `peer` lands when dragged by `delta` Desk pixels: the caller's [`Snap`], else against the first block, sending `on_arrange`.
    fn spot(&self, peer: PeerId, delta: (i32, i32)) -> Option<Spot<M>> {
        if let Some(snap) = &self.snap {
            return snap(peer, delta);
        }
        let (me, other) = (self.blocks.first()?, self.blocks.iter().find(|b| b.id == peer)?);
        let p = snap_drag(me, other, (delta.0 as f32, delta.1 as f32))?;
        Some(Spot {
            monitors: placed_at(me, other, p)?.monitors,
            message: (self.on_arrange)(peer, p),
        })
    }

    /// A redraw frame: follows the cursor's computer, starts a glide when a monitor moved, and asks for
    /// more frames only while either is under way (never when `reduced`).
    fn on_frame(&self, state: &mut ArrangerState, now: Instant, reduced: bool) -> Option<canvas::Action<M>> {
        let shift = state.shift.get_or_insert_with(|| Shift::new(now));
        shift.follow(self.focus, now);
        let shifting = shift.busy(now);
        if let Some(d) = state.drawn.get_mut().as_ref()
            && !same_places(&d.blocks, &self.blocks)
        {
            state.glide = Some((d.rects.clone(), now));
            // The computer under the pointer moved by itself (the other computer moved it): the drag is void.
            state.drag = None;
        }
        let gliding = state.glide.as_ref().is_some_and(|g| motion::busy(reduced, g.1, now));
        (shifting && !reduced || gliding).then(canvas::Action::request_redraw)
    }

    /// The pointer went down: on a movable computer it starts a drag.
    fn press(&self, state: &mut ArrangerState, bounds: Rectangle, cursor: Cursor) -> Option<canvas::Action<M>> {
        let at = cursor.position_in(bounds)?;
        let drawn = state.drawn.get_mut().as_ref()?;
        let peer = self.hit(drawn, at)?;
        state.drag = Some(Drag {
            peer,
            press: at,
            scale: drawn.scale,
            active: false,
            delta: (0, 0),
            ghost: None,
        });
        Some(canvas::Action::request_redraw().and_capture())
    }

    /// The pointer moved: past the slop the computer follows it, snapped to the nearest valid place.
    fn drag_to(&self, state: &mut ArrangerState, bounds: Rectangle, cursor: Cursor) -> Option<canvas::Action<M>> {
        let drag = state.drag.as_mut()?;
        let at = cursor.position().map(|p| Point::new(p.x - bounds.x, p.y - bounds.y))?;
        let moved = (at.x - drag.press.x).hypot(at.y - drag.press.y);
        if (!drag.active && moved < DRAG_SLOP) || drag.scale <= 0.0 {
            return None;
        }
        drag.active = true;
        drag.delta = (
            ((at.x - drag.press.x) / drag.scale).round() as i32,
            ((at.y - drag.press.y) / drag.scale).round() as i32,
        );
        let ghost = self.spot(drag.peer, drag.delta).map(|s| s.monitors);
        if ghost == drag.ghost {
            return None;
        }
        drag.ghost = ghost;
        Some(canvas::Action::request_redraw().and_capture())
    }

    /// The pointer came up: over the canvas a drag that went somewhere is published; anywhere else it is undone.
    /// A press that never became a drag is a click: [`Arranger::on_tap`].
    fn drop_at(&self, state: &mut ArrangerState, bounds: Rectangle, cursor: Cursor) -> Option<canvas::Action<M>> {
        let drag = state.drag.take()?;
        if !drag.active {
            let tap = self.on_tap.as_ref().filter(|_| cursor.is_over(bounds))?;
            return Some(canvas::Action::publish(tap(drag.peer)).and_capture());
        }
        let moved = |s: &Spot<M>| {
            self.blocks
                .iter()
                .find(|b| b.id == drag.peer)
                .is_some_and(|o| o.monitors != s.monitors)
        };
        Some(match self.spot(drag.peer, drag.delta) {
            Some(s) if drag.ghost.is_some() && cursor.is_over(bounds) && moved(&s) => {
                canvas::Action::publish(s.message).and_capture()
            }
            _ => canvas::Action::request_redraw().and_capture(),
        })
    }
}

impl<M> Program<M> for Arranger<'_, M> {
    type State = ArrangerState;

    fn update(
        &self,
        state: &mut ArrangerState,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<canvas::Action<M>> {
        use iced::keyboard::{self, key::Named};
        match event {
            Event::Window(iced::window::Event::RedrawRequested(now)) => self.on_frame(state, *now, motion::reduced()),
            // The window lost the focus, Escape was pressed, or the pointer left the window (where a release may
            // never arrive: iced's events carry no button state to check): whatever was being dragged goes back.
            Event::Window(iced::window::Event::Unfocused)
            | Event::Mouse(mouse::Event::CursorLeft)
            | Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(Named::Escape),
                ..
            }) => state.drag.take().map(|_| canvas::Action::request_redraw()),
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => self.press(state, bounds, cursor),
            Event::Mouse(mouse::Event::CursorMoved { .. }) => self.drag_to(state, bounds, cursor),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => self.drop_at(state, bounds, cursor),
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &ArrangerState,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let dark = is_dark(theme);
        let now = Instant::now();
        let glows: Vec<f32> = self
            .blocks
            .iter()
            .map(|b| {
                state.shift.map_or_else(
                    || f32::from(u8::from(self.focus == Some(b.id))),
                    |s| s.weight(Some(b.id), self.focus, now),
                )
            })
            .collect();
        let ghost = state.drag.as_ref().and_then(|d| Some((d.peer, d.ghost.clone()?)));
        let p = state
            .glide
            .as_ref()
            .map_or(1.0, |g| motion::progress(motion::reduced(), g.1, now));
        let size = bounds.size();
        // The blocks and ribbons change only with the Desk, the cursor, the theme, the size, a drag or a move: neither
        // they nor their layout are redone on every animation frame for the light that flows along them.
        let mut memo = state.drawn.borrow_mut();
        let fresh = memo.as_ref().is_some_and(|m| {
            m.blocks == *self.blocks
                && m.glows == glows
                && m.dark == dark
                && m.size == size
                && m.grabbed == self.grabbed
                && m.ghost == ghost
                && m.p == p
        });
        if !fresh {
            // A Desk with nothing to scale draws nothing rather than dividing by zero.
            *memo = lay_out(&self.blocks, size).map(|(fit, target)| {
                let rects = match &state.glide {
                    Some((from, _)) => glided(from, &target, p),
                    None => target,
                };
                let ghost_rects = ghost
                    .as_ref()
                    .map(|(_, ms)| ms.iter().map(|r| fit.rect((r.x, r.y, r.w, r.h))).collect())
                    .unwrap_or_default();
                Drawn {
                    blocks: self.blocks.to_vec(),
                    glows,
                    dark,
                    size,
                    grabbed: self.grabbed,
                    ghost: ghost.clone(),
                    p,
                    scale: fit.scale,
                    ribbons: ribbons(&self.blocks, &rects),
                    rects,
                    ghost_rects,
                }
            });
            state.cache.clear();
        }
        let Some(d) = memo.as_ref() else {
            return Vec::new();
        };
        let fixed = state.cache.draw(renderer, size, |frame| {
            for ((b, rs), glow) in by_block(&self.blocks, &d.rects).zip(&d.glows) {
                let away = !b.online || d.ghost.as_ref().is_some_and(|g| g.0 == b.id);
                // The name goes inside the largest monitor, so it can never lie on another block.
                let largest = (0..rs.len())
                    .max_by(|&a, &b| (rs[a].width * rs[a].height).total_cmp(&(rs[b].width * rs[b].height)));
                // An offline computer says so in words, as well as by its dashed outline.
                let name = if b.online {
                    b.name.clone()
                } else {
                    format!("{} (offline)", b.name)
                };
                for (i, r) in rs.iter().enumerate() {
                    draw_monitor(
                        frame,
                        theme,
                        *r,
                        // A computer with one monitor has no number to tell apart: it may give it up for its name.
                        (rs.len() > 1).then_some(i + 1),
                        (largest == Some(i)).then_some(name.as_str()),
                        *glow,
                        away,
                    );
                    if self.grabbed == Some(b.id) {
                        outline(frame, *r, INDIGO, 3.0);
                    }
                }
            }
            for (ribbon, _) in &d.ribbons {
                draw_ribbon(frame, ribbon);
            }
            for r in &d.ghost_rects {
                let face = Path::rounded_rectangle(r.position(), r.size(), 12.0.into());
                frame.fill(&face, alpha(TEAL, 0.2));
                // The outline is the only drop mark while dragging: brand teal is under 3:1 on the light panel.
                outline(frame, *r, teal_text(theme), 2.0);
            }
        });
        let mut frame = Frame::new(renderer, size);
        // Light flows toward whichever computer has the cursor.
        if self.flowing {
            for (ribbon, [first, second]) in &d.ribbons {
                match self.focus {
                    Some(f) if f == *second => draw_light(&mut frame, ribbon, 1.0, self.phase),
                    Some(f) if f == *first => draw_light(&mut frame, ribbon, -1.0, self.phase),
                    _ => {}
                }
            }
        }
        vec![fixed, frame.into_geometry()]
    }

    fn mouse_interaction(&self, state: &ArrangerState, bounds: Rectangle, cursor: Cursor) -> mouse::Interaction {
        if state.drag.as_ref().is_some_and(|d| d.active) {
            return mouse::Interaction::Grabbing;
        }
        let over = |drawn: &Drawn| {
            cursor
                .position_in(bounds)
                .is_some_and(|at| self.hit(drawn, at).is_some())
        };
        if state.drawn.borrow().as_ref().is_some_and(over) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }
}

/// One monitor: its chrome and its number. `away` dims it with a dashed outline: a computer that is
/// offline, or the one being dragged away from where it was.
fn draw_monitor(
    frame: &mut Frame,
    theme: &Theme,
    r: Rectangle,
    number: Option<usize>,
    name: Option<&str>,
    glow: f32,
    away: bool,
) {
    screen_chrome(frame, theme, r, if away { 0.0 } else { glow });
    let colour = if away { muted(theme) } else { ink(theme) };
    // Room for the name along the inside bottom edge, shortened with an ellipsis; none in a monitor too small to hold it.
    // A monitor without a number (the only one of its computer) shows its name alone, centred, down to a smaller size.
    let named = match number {
        Some(_) => name.filter(|_| r.height >= 40.0 && r.width >= 48.0),
        None => name.filter(|_| r.height >= 18.0 && r.width >= 40.0),
    };
    let top = Rectangle {
        height: if named.is_some() { r.height - 18.0 } else { r.height },
        ..r
    };
    let name_y = match number {
        Some(n) => {
            draw_number(frame, top, n, colour);
            r.y + r.height - 20.0
        }
        None if named.is_none() => {
            draw_number(frame, top, 1, colour);
            0.0
        }
        None => r.center_y() - 7.0,
    };
    if let Some(name) = named {
        let font = crate::kit::bold();
        frame.fill_text(Text {
            content: fit(name, r.width - 12.0, 11.0, font),
            position: Point::new(r.center_x(), name_y),
            color: ink(theme),
            size: 11.0.into(),
            font,
            align_x: iced::advanced::text::Alignment::Center,
            align_y: alignment::Vertical::Top,
            ..Text::default()
        });
    }
    if away {
        let path = Path::rounded_rectangle(r.position(), r.size(), 12.0.into());
        frame.stroke(
            &path,
            Stroke {
                style: canvas::Style::Solid(colour),
                width: 1.5,
                line_dash: LineDash {
                    segments: &[5.0, 4.0],
                    offset: 0,
                },
                ..Stroke::default()
            },
        );
    }
}

/// `n`, big and centred in the monitor `r`, as the OS shows it; nothing when the monitor is too small to hold it.
pub(crate) fn draw_number(frame: &mut Frame, r: Rectangle, n: usize, colour: iced::Color) {
    let size = (r.width.min(r.height) * 0.45).clamp(11.0, 28.0);
    if r.width < size + 4.0 || r.height < size + 4.0 {
        return;
    }
    frame.fill_text(Text {
        content: n.to_string(),
        position: Point::new(r.center_x(), r.center_y()),
        color: colour,
        size: size.into(),
        font: crate::kit::bold(),
        align_x: iced::advanced::text::Alignment::Center,
        align_y: alignment::Vertical::Center,
        ..Text::default()
    });
}

/// A rounded outline around `r` in `colour`, `width` thick.
fn outline(frame: &mut Frame, r: Rectangle, colour: iced::Color, width: f32) {
    let path = Path::rounded_rectangle(r.position(), r.size(), 12.0.into());
    frame.stroke(&path, Stroke::default().with_color(colour).with_width(width));
}

#[cfg(test)]
mod tests;
