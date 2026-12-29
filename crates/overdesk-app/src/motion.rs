// SPDX-License-Identifier: AGPL-3.0-only
//! The app's motion, in one place: short ease-out changes (iced's [`Animation`]) that cost nothing at
//! rest. Nothing here owns a timer or a subscription: a widget asks the shell for another frame only
//! while its own change is under way ([`Fx`], [`Shift`]), so a still window is never redrawn.
//! With the OS's "reduce motion" on ([`set_reduced`]) every change is instant. Private: screens of
//! another build reach [`Fade`] and [`Fx`] through the kit.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::operation::Focusable;
use iced::advanced::widget::{Id, Operation, Tree, tree};
use iced::advanced::{Clipboard, Shell, Widget, image, overlay};
use iced::animation::{Animation, Easing};
use iced::time::Instant;
use iced::{
    Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, keyboard, mouse, touch, window,
};

use crate::a11y::{Flag, Probe, Typed};
use crate::backdrop;
use crate::style::{accent, ink};

/// How long a screen or a list row takes to fade or glide.
const CHANGE: Duration = Duration::from_millis(200);
/// How long a button or row takes to warm to the cursor.
const HOVER: Duration = Duration::from_millis(150);
/// Opacity of the hover wash over a button or row; a press doubles it.
const WASH: f32 = 0.10;
/// The focus ring's thickness, and the gap between it and the control.
const RING: f32 = 2.0;

/// Whether the OS asked for less motion: set at start and when the window is focused.
static REDUCED: AtomicBool = AtomicBool::new(false);

/// Records the OS's "reduce motion" setting.
pub fn set_reduced(on: bool) {
    REDUCED.store(on, Ordering::Relaxed);
}

/// Whether every change is instant.
pub fn reduced() -> bool {
    REDUCED.load(Ordering::Relaxed)
}

/// An ease-out animation lasting `d`, resting at `at`.
fn ease<T: iced::animation::Float + Copy + PartialEq>(at: T, d: Duration) -> Animation<T> {
    Animation::new(at).duration(d).easing(Easing::EaseOut)
}

/// How far a change that began at `since` has come at `now`: 0.0 to 1.0, eased, and 1.0 when `reduced` (the OS's
/// reduce-motion setting, see [`reduced`]).
pub(crate) fn progress(reduced: bool, since: Instant, now: Instant) -> f32 {
    if reduced {
        return 1.0;
    }
    ease(false, CHANGE).go(true, since).interpolate(0.0, 1.0, now)
}

/// Whether a change that began at `since` still needs frames at `now`: the one question every
/// animation in the app asks before it requests a redraw. Never when `reduced`.
pub fn busy(reduced: bool, since: Instant, now: Instant) -> bool {
    !reduced && ease(false, CHANGE).go(true, since).is_animating(now)
}

/// Sends `warmth` toward `target` from `now`: gliding, or at once when `reduced`.
fn retarget(warmth: &mut Animation<f32>, target: f32, reduced: bool, now: Instant) {
    if reduced {
        *warmth = ease(target, HOVER);
    } else {
        warmth.go_mut(target, now);
    }
}

/// A value that glides from its old place to a new one: which of several things is "it" (the
/// screen with the cursor). Each thing's [`weight`](Self::weight) eases between 0.0 and 1.0.
#[derive(Debug, Clone, Copy)]
pub struct Shift<K> {
    /// Where it was.
    from: Option<K>,
    /// Where it is going; `None` before the first [`follow`](Self::follow).
    to: Option<K>,
    /// When it set off.
    since: Instant,
}

impl<K: Copy + PartialEq> Shift<K> {
    /// A shift that has not seen its first target yet.
    pub fn new(now: Instant) -> Self {
        Self {
            from: None,
            to: None,
            since: now,
        }
    }

    /// Notes the current target: the first one is taken as it is, a later one starts a glide.
    pub fn follow(&mut self, target: K, now: Instant) {
        match self.to {
            None => {
                // Already there: the glide that never was counts as long done.
                let done = now.checked_sub(CHANGE * 2).unwrap_or(now);
                (self.from, self.to, self.since) = (Some(target), Some(target), done);
            }
            Some(t) if t != target => (self.from, self.to, self.since) = (self.to, Some(target), now),
            Some(_) => {}
        }
    }

    /// How much `k` is "it" at `now`: 1.0 when it is the target and settled, 0.0 when it is neither
    /// target nor origin. Before the first [`follow`](Self::follow), `current` is taken as the target.
    pub fn weight(&self, k: K, current: K, now: Instant) -> f32 {
        let Some(to) = self.to else {
            return f32::from(u8::from(k == current));
        };
        let p = progress(reduced(), self.since, now);
        f32::from(u8::from(Some(k) == self.to)) * p + f32::from(u8::from(Some(k) == self.from && k != to)) * (1.0 - p)
    }

    /// Whether the glide still needs frames at `now`.
    pub fn busy(&self, now: Instant) -> bool {
        busy(reduced(), self.since, now)
    }
}

/// Fading in or out, from `since`, with a slide of up to `slide` pixels while coming in.
#[derive(Debug, Clone, Copy)]
pub struct Fade {
    /// When the change began.
    pub since: Instant,
    /// Going away (opacity 1 to 0) rather than coming in.
    pub out: bool,
    /// How many pixels below its place the content starts when coming in.
    pub slide: f32,
    /// How far the scrollable around the content is scrolled (0.0 for none): the backdrop it fades
    /// toward is laid out in window coordinates.
    pub scroll: f32,
}

/// What a button or row remembers between frames: how warm it is, and whether the mouse is down on it.
struct State {
    /// 0 at rest, 1 under the cursor, 2 pressed; the animation eases between them.
    warmth: Animation<f32>,
    /// Whether the left button went down over it and has not come up.
    down: bool,
    /// Whether the keyboard has it: Enter and Space press it, and it wears the focus ring.
    focused: bool,
    /// Whether a screen reader pressed it: the next event sends what Enter would.
    pressed: bool,
    /// What a screen reader put in the field: the next event sends what typing it would.
    typed: Option<Typed>,
}

impl Focusable for State {
    fn is_focused(&self) -> bool {
        self.focused
    }

    fn focus(&mut self) {
        self.focused = true;
    }

    fn unfocus(&mut self) {
        self.focused = false;
    }
}

/// Whether a label is light in a theme.
type LightLabel<'a> = Box<dyn Fn(&Theme) -> bool + 'a>;

/// Wraps content to give it motion: a hover and press wash that eases in and out, and a fade over the
/// page's backdrop. The content is drawn as if the cursor were away (the wash replaces its own hover
/// look), but still receives every event.
pub struct Fx<'a, M> {
    /// What is wrapped.
    content: Element<'a, M, Theme, Renderer>,
    /// The wash's corner radius and whether the content can be pressed; `None` for no wash.
    wash: Option<(f32, bool)>,
    /// Whether pressing deepens the wash (a button, not a row).
    press: bool,
    /// The fade in progress, if any.
    fade: Option<Fade>,
    /// What Enter or Space sends: set, the content can be reached with Tab and shows a focus ring.
    activate: Option<Box<dyn Fn() -> M + 'a>>,
    /// Whether the content's label is light in a theme: then the wash darkens, so hover and press only
    /// ever raise the label's contrast (a light wash under white text would lower it).
    light_label: Option<LightLabel<'a>>,
    /// The id a focus operation finds it by (see `Host::focus`).
    id: Option<Id>,
    /// For a screen reader: set when this is a button, and then whether it is the chosen one of a row of choices.
    button: Option<Option<crate::a11y::State>>,
    /// For a screen reader: what the content means in words, when it only shows it (an icon).
    says: Option<String>,
    /// For a screen reader: what the button is called, when its visible text is not the whole of it.
    named: Option<String>,
    /// For a screen reader: what the content is, when it is not plain text (one kind per layer; nest two for more).
    flag: Option<Flag>,
    /// For a screen reader: what the field sends when its text is set.
    on_input: Option<Box<dyn Fn(String) -> M + 'a>>,
    /// Drawn, and the pointer's, only while the keyboard has it: a control for the keyboard and screen readers alone.
    focus_only: bool,
}

impl<'a, M> Fx<'a, M> {
    /// `content`, with no motion yet.
    pub fn new(content: impl Into<Element<'a, M, Theme, Renderer>>) -> Self {
        Self {
            content: content.into(),
            wash: None,
            press: true,
            fade: None,
            activate: None,
            light_label: None,
            id: None,
            button: None,
            says: None,
            named: None,
            flag: None,
            on_input: None,
            focus_only: false,
        }
    }

    /// Hides the content until Tab reaches it (the way a web page's skip link shows): a screen reader still
    /// finds and presses it, and the pointer passes through it while it is hidden. Its space is kept.
    pub fn focus_only(mut self, on: bool) -> Self {
        self.focus_only = on;
        self
    }

    /// Whether it is hidden now: [`Fx::focus_only`] and the keyboard is elsewhere.
    fn unseen(&self, tree: &Tree) -> bool {
        self.focus_only && !tree.state.downcast_ref::<State>().focused
    }

    /// Tells a screen reader to skip the content: it only decorates (a letter in a circle).
    pub fn decorative(mut self) -> Self {
        self.flag = Some(Flag::Skip);
        self
    }

    /// Tells a screen reader the content is a status line (a notice, an error, a hint): it is said when it changes.
    pub fn live(mut self) -> Self {
        self.flag = Some(Flag::Live);
        self
    }

    /// Tells a screen reader the content is a heading of this level (1 a screen's title, 2 a section's): a title it can jump to.
    pub fn heading(mut self, level: u8) -> Self {
        self.flag = Some(Flag::Heading(level));
        self
    }

    /// Tells a screen reader the content is a text field: one with nothing typed (`blank`) reads as
    /// empty (iced reports the placeholder as the text of an empty field), and one that masks what
    /// is typed (`secret`) is a password field. `on_input` is what the field sends when the reader sets its text.
    pub fn field(mut self, blank: bool, secret: bool, on_input: impl Fn(String) -> M + 'a) -> Self {
        self.flag = Some(Flag::Field { blank, secret });
        self.on_input = Some(Box::new(on_input));
        self
    }

    /// Tells a screen reader what the button is called, whatever its text shows.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.named = Some(name.into());
        self
    }

    /// Tells a screen reader this is a button, named by the text inside it; `selected` says what its state means.
    pub fn button(mut self, selected: Option<crate::a11y::State>) -> Self {
        self.button = Some(selected);
        self
    }

    /// Tells a screen reader what the content means, for content that only shows it.
    pub fn says(mut self, words: impl Into<String>) -> Self {
        self.says = Some(words.into());
        self
    }

    /// Names the control, so the keyboard focus can be sent to it (see `Host::focus`).
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Makes the content reachable with Tab, and pressed by Enter and Space while it is: `message` is what that sends.
    pub fn activate(mut self, message: impl Fn() -> M + 'a) -> Self {
        self.activate = Some(Box::new(message));
        self
    }

    /// Warms to the cursor with corners of `radius`; `live` is whether pressing it does anything.
    pub fn hover(mut self, radius: f32, live: bool) -> Self {
        self.wash = Some((radius, live));
        self
    }

    /// Tells the wash whether the label is light in a theme (see [`Fx::light_label`]'s field).
    pub fn light_label(mut self, light: impl Fn(&Theme) -> bool + 'a) -> Self {
        self.light_label = Some(Box::new(light));
        self
    }

    /// Warms to the cursor but does not deepen when pressed (for a row that is not itself a button).
    pub fn hover_only(mut self) -> Self {
        self.press = false;
        self
    }

    /// Fades as `fade` says; `None` is fully shown.
    pub fn fade(mut self, fade: Option<Fade>) -> Self {
        self.fade = fade;
        self
    }
}

impl<M> Widget<M, Theme, Renderer> for Fx<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            warmth: ease(0.0, HOVER),
            down: false,
            focused: false,
            pressed: false,
            typed: None,
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, op: &mut dyn Operation) {
        // Tells the screen-reader walk (and no other operation) what the content inside is.
        if let Some(flag) = self.flag {
            op.custom(None, layout.bounds(), &mut (flag, true));
            self.content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, op);
            op.custom(None, layout.bounds(), &mut (flag, false));
            if self.on_input.is_some() {
                op.custom(None, layout.bounds(), &mut tree.state.downcast_mut::<State>().typed);
            }
            return;
        }
        if self.activate.is_some() {
            op.focusable(self.id.as_ref(), layout.bounds(), tree.state.downcast_mut::<State>());
        }
        if let Some(words) = &self.says {
            op.text(None, layout.bounds(), words);
        }
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, op);
        // After the content, so the walk has met the text that names the button.
        if let Some(selected) = self.button {
            let st = tree.state.downcast_mut::<State>();
            let mut probe = Probe {
                selected,
                enabled: self.activate.is_some(),
                focused: st.focused,
                press: false,
                key: self.id.as_ref().map(crate::a11y::key_of),
                name: self.named.clone(),
            };
            op.custom(self.id.as_ref(), layout.bounds(), &mut probe);
            st.focused = probe.focused && self.activate.is_some();
            st.pressed |= probe.press;
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        // A field would type the key of a zoom shortcut: it is kept from it, so the app gets it.
        if self.on_input.is_some() && crate::zoom_key(event).is_some() {
            return;
        }
        if self.unseen(tree) && matches!(event, Event::Mouse(_) | Event::Touch(_)) {
            return;
        }
        // A field reads and writes the clipboard inside its update, on a command shortcut: hold the lock the
        // daemon also takes around its own reads and writes. Only those presses, so typing never waits.
        // `on_input` also keeps a wrapper around a field from locking twice.
        let _one = matches!(event, Event::Keyboard(keyboard::Event::KeyPressed { modifiers, .. }) if modifiers.command() && self.on_input.is_some())
            .then(overdesk_platform::clipboard_lock);
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let redraw = match event {
            Event::Window(window::Event::RedrawRequested(now)) => Some(*now),
            _ => None,
        };
        if let (Some(fade), Some(now)) = (self.fade, redraw)
            && busy(reduced(), fade.since, now)
        {
            shell.request_redraw();
        }
        let st = tree.state.downcast_mut::<State>();
        // A control that went dead keeps no ring and no key: Tab skips it, so nothing else would clear them.
        if self.activate.is_none() {
            st.focused = false;
        }
        if std::mem::take(&mut st.pressed)
            && let Some(message) = &self.activate
        {
            shell.publish(message());
        }
        if let (Some(Typed(text)), Some(on_input)) = (st.typed.take(), &self.on_input) {
            shell.publish(on_input(text));
        }
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Enter | keyboard::key::Named::Space),
                repeat,
                modifiers,
                ..
            }) if st.focused && !modifiers.control() && !modifiers.alt() && !modifiers.logo() => {
                // A control without an action lost its focus above, so a focused one has one.
                let message = self.activate.as_ref().expect("a focused control has an action");
                // A held key repeats: it is taken too (or Space would scroll the page), but presses once.
                if !repeat {
                    shell.publish(message());
                }
                shell.capture_event();
            }
            // The primary button takes over (a scroll-wheel or side-button press does not): the ring goes, so it never marks a control the user is not using.
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if st.focused => {
                st.focused = false;
                shell.request_redraw();
            }
            _ => {}
        }
        let Some((_, live)) = self.wash else { return };
        let over = cursor.is_over(layout.bounds());
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => st.down = over,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => st.down = false,
            _ => {}
        }
        let target = match (live && over, st.down && self.press) {
            (false, _) => 0.0,
            (true, false) => 1.0,
            (true, true) => 2.0,
        };
        if st.warmth.value() != target {
            retarget(&mut st.warmth, target, reduced(), Instant::now());
            shell.request_redraw();
        }
        if let Some(now) = redraw
            && st.warmth.is_animating(now)
        {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.unseen(tree) {
            return mouse::Interaction::None;
        }
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        use iced::advanced::image::Renderer as _;
        if self.unseen(tree) {
            return;
        }
        let bounds = layout.bounds();
        let now = Instant::now();
        let cover = self.fade.map(|f| {
            let p = progress(reduced(), f.since, now);
            (1.0 - if f.out { 1.0 - p } else { p }, f)
        });
        // A slide moves what is drawn, not what is hit: a few pixels for a fifth of a second.
        let dy = cover.map_or(0.0, |(c, f)| if f.out { 0.0 } else { f.slide * c });
        // The wash stands in for the content's own hover look, so the content is drawn as at rest.
        let seen = if self.wash.is_some() {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        let draw = |r: &mut Renderer| {
            self.content
                .as_widget()
                .draw(&tree.children[0], r, theme, style, layout, seen, viewport);
        };
        if dy == 0.0 {
            draw(renderer);
        } else {
            renderer.with_translation(Vector::new(0.0, dy), draw);
        }
        if let Some((radius, _)) = self.wash {
            let st = tree.state.downcast_ref::<State>();
            let warmth = st.warmth.interpolate_with(|v| v, now);
            if warmth > 0.0 {
                let ink = if self.light_label.as_ref().is_some_and(|light| light(theme)) {
                    Color::BLACK
                } else {
                    ink(theme)
                };
                renderer.fill_quad(
                    Quad {
                        bounds,
                        border: Border {
                            radius: radius.into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Color {
                        a: WASH * warmth,
                        ..ink
                    },
                );
            }
            // Outside the control, with a gap, so it shows against a control of its own colour too.
            if st.focused {
                renderer.fill_quad(
                    Quad {
                        bounds: bounds.expand(2.0 * RING),
                        border: Border {
                            color: accent(theme),
                            width: RING,
                            radius: (radius + 2.0 * RING).into(),
                        },
                        ..Quad::default()
                    },
                    Color::TRANSPARENT,
                );
            }
        }
        // Fading is the page's own backdrop laid back over the content, at the opacity the content lacks.
        if let Some((c, f)) = cover.filter(|(c, _)| *c > 0.0)
            && let Some(strips) = backdrop::current()
        {
            // The strips are in window coordinates and a scrollable shifts its content up by `scroll`.
            let clip = Rectangle {
                y: bounds.y - f.scroll,
                ..bounds
            };
            renderer.with_translation(Vector::new(0.0, f.scroll), |renderer| {
                for (rect, handle) in strips.iter() {
                    renderer.draw_image(image::Image::new(handle.clone()).opacity(c), *rect, clip);
                }
            });
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a, M: 'a> From<Fx<'a, M>> for Element<'a, M, Theme, Renderer> {
    fn from(fx: Fx<'a, M>) -> Self {
        Element::new(fx)
    }
}

#[cfg(test)]
pub(crate) mod tests;
