use super::*;
use iced::advanced::Renderer as _;
use iced::advanced::clipboard;
use iced::advanced::renderer::Headless;
use iced::advanced::widget::operation::{Outcome, focusable};
use iced::widget::{container, space};
use iced::window::RedrawRequest;
use iced::{Font, Padding, Pixels};

/// A widget tree on a headless renderer: events in, redraw requests, messages and pixels out.
pub(crate) struct Rig<'a, M> {
    /// The root.
    pub el: Element<'a, M, Theme, Renderer>,
    /// Its state.
    pub tree: Tree,
    /// Its layout.
    pub node: layout::Node,
    /// What draws and measures.
    pub r: Renderer,
    /// What the widgets published.
    pub msgs: Vec<M>,
    /// Where the mouse is.
    pub cursor: mouse::Cursor,
    /// The window's size.
    pub size: Size,
}

impl<'a, M> Rig<'a, M> {
    pub(crate) fn new(el: impl Into<Element<'a, M, Theme, Renderer>>, size: Size) -> Self {
        let mut r = iced::futures::executor::block_on(<Renderer as Headless>::new(Font::DEFAULT, Pixels(16.0), None))
            .expect("a headless renderer");
        let mut el = el.into();
        let mut tree = Tree::new(&el);
        let node = el
            .as_widget_mut()
            .layout(&mut tree, &r, &layout::Limits::new(Size::ZERO, size));
        r.reset(Rectangle::with_size(size));
        Self {
            el,
            tree,
            node,
            r,
            msgs: Vec::new(),
            cursor: mouse::Cursor::Unavailable,
            size,
        }
    }

    /// Delivers `event`: the redraw the widgets asked for, and whether one captured it.
    pub(crate) fn send(&mut self, event: Event) -> (RedrawRequest, bool) {
        let mut shell = Shell::new(&mut self.msgs);
        self.el.as_widget_mut().update(
            &mut self.tree,
            &event,
            Layout::new(&self.node),
            self.cursor,
            &self.r,
            &mut clipboard::Null,
            &mut shell,
            &Rectangle::with_size(self.size),
        );
        (shell.redraw_request(), shell.is_event_captured())
    }

    /// Puts the mouse at `(x, y)` and tells the widgets.
    pub(crate) fn move_to(&mut self, x: f32, y: f32) -> (RedrawRequest, bool) {
        let at = iced::Point::new(x, y);
        self.cursor = mouse::Cursor::Available(at);
        self.send(Event::Mouse(mouse::Event::CursorMoved { position: at }))
    }

    /// A frame at `now`.
    pub(crate) fn frame(&mut self, now: Instant) -> RedrawRequest {
        self.send(Event::Window(window::Event::RedrawRequested(now))).0
    }

    /// Runs an operation to its end, following what it chains into (as the runtime does).
    pub(crate) fn run(&mut self, op: impl Operation + 'static) {
        let mut op: Box<dyn Operation> = Box::new(op);
        loop {
            self.el
                .as_widget_mut()
                .operate(&mut self.tree, Layout::new(&self.node), &self.r, op.as_mut());
            match op.finish() {
                Outcome::Chain(next) => op = next,
                _ => break,
            }
        }
    }

    /// What the widgets show now, as RGBA at one pixel per point.
    pub(crate) fn pixels(&mut self, theme: &Theme) -> Pixels2 {
        self.r.reset(Rectangle::with_size(self.size));
        let style = renderer::Style { text_color: ink(theme) };
        self.el.as_widget().draw(
            &self.tree,
            &mut self.r,
            theme,
            &style,
            Layout::new(&self.node),
            self.cursor,
            &Rectangle::with_size(self.size),
        );
        let w = self.size.width as u32;
        let rgba = self
            .r
            .screenshot(Size::new(w, self.size.height as u32), 1.0, Color::BLACK);
        Pixels2 { w, rgba }
    }
}

/// A drawn window.
pub(crate) struct Pixels2 {
    /// Width in pixels.
    pub w: u32,
    /// RGBA, row by row.
    pub rgba: Vec<u8>,
}

impl Pixels2 {
    /// The colour at `(x, y)` as `[r, g, b]`.
    pub(crate) fn at(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.w + x) * 4) as usize;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2]]
    }
}

/// Whether two colours are within `tol` in every channel.
pub(crate) fn near(a: [u8; 3], b: [u8; 3], tol: u8) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= tol)
}

/// `c` as `[r, g, b]` bytes.
pub(crate) fn rgb(c: Color) -> [u8; 3] {
    let [r, g, b, _] = c.into_rgba8();
    [r, g, b]
}

/// The app's dark theme.
pub(crate) fn brand_dark() -> Theme {
    crate::style::theme(iced::theme::Mode::Dark)
}

/// The app's light theme.
pub(crate) fn brand_light() -> Theme {
    crate::style::theme(iced::theme::Mode::Light)
}

/// Serialises the tests that draw or read the shared backdrop.
pub(crate) static BACKDROP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn key(named: keyboard::key::Named, repeat: bool) -> Event {
    let key = keyboard::Key::Named(named);
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::default(),
        text: None,
        repeat,
    })
}

fn click(down: bool) -> Event {
    let b = mouse::Button::Left;
    Event::Mouse(if down {
        mouse::Event::ButtonPressed(b)
    } else {
        mouse::Event::ButtonReleased(b)
    })
}

/// The control: 100 by 40, 20 in from every edge of a 140 by 80 window; Enter sends `7`.
fn control<'a>(style: impl FnOnce(Fx<'a, u8>) -> Fx<'a, u8>) -> Rig<'a, u8> {
    let face = container(space().width(100).height(40)).style(|_| container::background(Color::from_rgb8(200, 30, 30)));
    let fx = style(Fx::new(face));
    Rig::new(container(fx).padding(Padding::new(20.0)), Size::new(140.0, 80.0))
}

const IN: (f32, f32) = (70.0, 40.0);
const OUT: (f32, f32) = (5.0, 5.0);
const BG: [u8; 3] = [0, 0, 0];

#[test]
fn a_change_needs_frames_only_until_it_is_done_and_never_when_reduced() {
    let t0 = Instant::now();
    assert!(busy(false, t0, t0 + CHANGE / 2));
    assert!(
        !busy(false, t0, t0 + CHANGE + Duration::from_millis(1)),
        "settled: no frames"
    );
    assert!(!busy(true, t0, t0), "reduced motion: never");
}

#[test]
fn progress_eases_out_from_0_to_1_and_reduced_is_already_there() {
    let t0 = Instant::now();
    let (a, mid, end) = (
        progress(false, t0, t0),
        progress(false, t0, t0 + CHANGE / 2),
        progress(false, t0, t0 + CHANGE * 2),
    );
    assert!(a < 0.01 && end > 0.99);
    assert!(mid > 0.5, "ease-out is past halfway at half the time: {mid}");
    assert_eq!(progress(true, t0, t0), 1.0);
}

#[test]
fn a_shift_takes_its_first_target_as_is_then_glides() {
    let t0 = Instant::now();
    let mut s = Shift::new(t0);
    assert_eq!(
        s.weight(true, true, t0),
        1.0,
        "before any target the current one counts"
    );
    s.follow(true, t0);
    assert!(!s.busy(t0), "the first target does not glide");
    s.follow(false, t0);
    let late = t0 + CHANGE * 2;
    assert!(s.busy(t0 + CHANGE / 4));
    assert!(s.weight(true, false, t0) > 0.99, "the old one starts lit");
    assert!(s.weight(false, false, late) > 0.99 && s.weight(true, false, late) < 0.01);
}

#[test]
fn reduced_motion_sends_the_warmth_at_once_and_otherwise_glides() {
    let now = Instant::now();
    let mut w = ease(0.0, HOVER);
    retarget(&mut w, 1.0, false, now);
    assert_eq!(w.value(), 1.0);
    assert!(w.is_animating(now), "gliding");
    let mut w = ease(0.0, HOVER);
    retarget(&mut w, 2.0, true, now);
    assert_eq!(w.value(), 2.0);
    assert!(!w.is_animating(now), "instant");
}

#[test]
fn the_wash_asks_for_frames_only_while_it_moves() {
    let mut rig = control(|fx| fx.hover(8.0, true));
    let later = Instant::now() + Duration::from_secs(1);
    assert_eq!(rig.frame(later), RedrawRequest::Wait, "at rest nothing is redrawn");
    assert_eq!(
        rig.move_to(OUT.0, OUT.1).0,
        RedrawRequest::Wait,
        "away from it: still at rest"
    );
    assert_eq!(rig.move_to(IN.0, IN.1).0, RedrawRequest::NextFrame, "warming up");
    assert_eq!(rig.frame(Instant::now()), RedrawRequest::NextFrame, "still warming");
    assert_eq!(rig.frame(later), RedrawRequest::Wait, "warm: no more frames");
    assert_eq!(rig.move_to(OUT.0, OUT.1).0, RedrawRequest::NextFrame, "cooling down");
    assert_eq!(rig.frame(later), RedrawRequest::Wait);
}

#[test]
fn pressing_deepens_a_button_but_not_a_row_and_releasing_lets_go() {
    let later = Instant::now() + Duration::from_secs(1);
    let mut button = control(|fx| fx.hover(8.0, true));
    button.move_to(IN.0, IN.1);
    button.frame(later);
    assert_eq!(button.send(click(true)).0, RedrawRequest::NextFrame, "deeper");
    button.frame(later);
    assert_eq!(button.send(click(false)).0, RedrawRequest::NextFrame, "back to hover");
    button.frame(later);

    let mut row = control(|fx| fx.hover(8.0, true).hover_only());
    row.move_to(IN.0, IN.1);
    row.frame(later);
    assert_eq!(row.send(click(true)).0, RedrawRequest::Wait, "a row does not deepen");

    let mut off = control(|fx| fx.hover(8.0, true));
    off.move_to(OUT.0, OUT.1);
    assert_eq!(
        off.send(click(true)).0,
        RedrawRequest::Wait,
        "a press elsewhere does nothing"
    );
    off.move_to(IN.0, IN.1);
    off.frame(later);
    assert_eq!(
        off.send(click(false)).0,
        RedrawRequest::Wait,
        "and cannot be released into"
    );
    let touch = Event::Touch(touch::Event::FingerLost {
        id: touch::Finger(1),
        position: iced::Point::ORIGIN,
    });
    let mut finger = control(|fx| fx.hover(8.0, true));
    finger.move_to(IN.0, IN.1);
    finger.frame(later);
    finger.send(click(true));
    finger.frame(later);
    assert_eq!(finger.send(touch).0, RedrawRequest::NextFrame, "a lost finger lets go");
}

#[test]
fn a_control_that_does_nothing_does_not_warm() {
    let mut rig = control(|fx| fx.hover(8.0, false));
    assert_eq!(rig.move_to(IN.0, IN.1).0, RedrawRequest::Wait);
    let mut plain = control(|fx| fx);
    assert_eq!(plain.move_to(IN.0, IN.1).0, RedrawRequest::Wait, "no wash at all");
}

#[test]
fn the_wash_darkens_or_lightens_by_the_label_and_deepens_when_pressed() {
    let dark = brand_dark();
    let mut rig = control(|fx| fx.hover(0.0, true));
    let rest = rig.pixels(&dark).at(70, 40);
    rig.move_to(IN.0, IN.1);
    std::thread::sleep(HOVER + Duration::from_millis(50));
    let warm = rig.pixels(&dark).at(70, 40);
    rig.send(click(true));
    std::thread::sleep(HOVER + Duration::from_millis(50));
    let pressed = rig.pixels(&dark).at(70, 40);
    // A dark theme's text is light, so the wash is light: red gains green and blue.
    assert!(
        warm[1] > rest[1] && pressed[1] > warm[1],
        "{rest:?} {warm:?} {pressed:?}"
    );

    let mut rig = control(|fx| fx.hover(0.0, true).light_label(|_| true));
    let rest = rig.pixels(&dark).at(70, 40);
    rig.move_to(IN.0, IN.1);
    std::thread::sleep(HOVER + Duration::from_millis(50));
    let warm = rig.pixels(&dark).at(70, 40);
    assert!(warm[0] < rest[0], "a light label darkens the wash: {rest:?} {warm:?}");
    assert_eq!(rig.pixels(&dark).at(5, 5), BG, "nothing is washed outside the control");
}

#[test]
fn the_content_is_drawn_as_at_rest_but_without_a_wash_it_sees_the_cursor() {
    // A plain `Fx` hands the cursor on, and one with a wash hides it: a button's own hover look is the wash's.
    let seen = std::rc::Rc::new(std::cell::Cell::new(None));
    struct Probe(std::rc::Rc<std::cell::Cell<Option<bool>>>);
    impl Widget<u8, Theme, Renderer> for Probe {
        fn size(&self) -> Size<Length> {
            Size::new(Length::Fixed(100.0), Length::Fixed(40.0))
        }
        fn layout(&mut self, _: &mut Tree, _: &Renderer, _: &layout::Limits) -> layout::Node {
            layout::Node::new(Size::new(100.0, 40.0))
        }
        fn draw(
            &self,
            _: &Tree,
            _: &mut Renderer,
            _: &Theme,
            _: &renderer::Style,
            _: Layout<'_>,
            cursor: mouse::Cursor,
            _: &Rectangle,
        ) {
            self.0.set(Some(cursor.position().is_some()));
        }
    }
    for (wash, expect) in [(false, true), (true, false)] {
        let mut fx = Fx::new(Element::new(Probe(seen.clone())));
        if wash {
            fx = fx.hover(4.0, true);
        }
        assert_eq!(
            fx.size().width,
            Length::Fixed(100.0),
            "an Fx is as big as what it wraps"
        );
        let mut rig = Rig::new(fx, Size::new(100.0, 40.0));
        rig.move_to(50.0, 20.0);
        rig.pixels(&brand_dark());
        assert_eq!(seen.get(), Some(expect), "wash: {wash}");
    }
}

#[test]
fn enter_and_space_press_a_focused_control_and_only_then() {
    for named in [keyboard::key::Named::Enter, keyboard::key::Named::Space] {
        let mut rig = control(|fx| fx.activate(|| 7));
        let (_, captured) = rig.send(key(named, false));
        assert!(rig.msgs.is_empty() && !captured, "not focused: {named:?}");
        rig.run(focusable::focus_next());
        let (_, captured) = rig.send(key(named, false));
        assert_eq!(rig.msgs, [7], "{named:?}");
        assert!(captured, "the press is taken");
        let (_, captured) = rig.send(key(named, true));
        assert_eq!(rig.msgs, [7], "a held key does not repeat the press");
        assert!(captured, "but its repeats are taken, or Space would scroll the page");
        rig.send(key(keyboard::key::Named::Escape, false));
        assert_eq!(rig.msgs, [7], "other keys do nothing");
    }
}

#[test]
fn a_shortcut_and_a_side_button_do_not_press_or_unfocus() {
    let mut rig = control(|fx| fx.activate(|| 7));
    rig.run(focusable::focus_next());
    for modifiers in [
        keyboard::Modifiers::CTRL,
        keyboard::Modifiers::ALT,
        keyboard::Modifiers::LOGO,
    ] {
        let Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location,
            ..
        }) = key(keyboard::key::Named::Enter, false)
        else {
            unreachable!()
        };
        let chord = Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location,
            modifiers,
            text: None,
            repeat: false,
        });
        let (_, captured) = rig.send(chord);
        assert!(
            rig.msgs.is_empty() && !captured,
            "{modifiers:?} + Enter is someone else's shortcut"
        );
    }
    rig.send(Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)));
    rig.send(key(keyboard::key::Named::Enter, false));
    assert_eq!(rig.msgs, [7], "a middle press keeps the ring and the key");
}

#[test]
fn a_control_without_an_action_cannot_be_reached_by_tab() {
    let mut rig = control(|fx| fx.hover(4.0, true));
    rig.run(focusable::focus_next());
    rig.send(key(keyboard::key::Named::Enter, false));
    assert!(rig.msgs.is_empty());
}

#[test]
fn a_focused_control_that_goes_dead_loses_its_ring_and_does_not_wake_with_it() {
    let dark = brand_dark();
    let mut rig = control(|fx| fx.hover(8.0, true).activate(|| 7));
    rig.run(focusable::focus_next());
    let ring = rig.pixels(&dark).at(17, 40);
    assert!(near(ring, rgb(accent(&dark)), 2), "the ring shows");
    // The same widget, rebuilt disabled, is diffed onto the old state (as iced does between views).
    let face = container(space().width(100).height(40));
    let dead = container(Fx::new(face).hover(8.0, true)).padding(Padding::new(20.0));
    rig.el = dead.into();
    rig.tree.diff(&rig.el);
    let (redraw, captured) = rig.send(key(keyboard::key::Named::Escape, false));
    assert_eq!(redraw, RedrawRequest::Wait, "dropping the ring asks for no frame");
    assert!(!captured && rig.msgs.is_empty(), "and takes no key");
    assert_eq!(rig.pixels(&dark).at(17, 40), BG, "no ring on a dead control");
}

#[test]
fn the_mouse_takes_the_focus_ring_away() {
    let mut rig = control(|fx| fx.activate(|| 7));
    rig.run(focusable::focus_next());
    assert_eq!(
        rig.send(click(true)).0,
        RedrawRequest::NextFrame,
        "the ring is redrawn away"
    );
    rig.send(key(keyboard::key::Named::Enter, false));
    assert!(rig.msgs.is_empty(), "no longer focused");
}

#[test]
fn focus_goes_to_a_control_by_id_and_tab_walks_in_order() {
    let a = Fx::new(container(space().width(40).height(20))).activate(|| 1).id("a");
    let b = Fx::new(container(space().width(40).height(20))).activate(|| 2).id("b");
    let mut rig = Rig::new(iced::widget::column![a, b], Size::new(100.0, 100.0));
    rig.run(focusable::focus(Id::new("a")));
    rig.send(key(keyboard::key::Named::Enter, false));
    rig.run(focusable::focus_next());
    rig.send(key(keyboard::key::Named::Enter, false));
    assert_eq!(rig.msgs, [1, 2], "focus by id, then Tab to the next");
    rig.run(focusable::focus_next());
    rig.send(key(keyboard::key::Named::Enter, false));
    assert_eq!(rig.msgs, [1, 2], "past the last, nothing has the focus");
    rig.run(focusable::focus_previous());
    rig.send(key(keyboard::key::Named::Enter, false));
    assert_eq!(rig.msgs, [1, 2, 2], "Shift+Tab from nowhere takes the last");
}

#[test]
fn the_focus_ring_is_drawn_outside_the_focused_control_only() {
    let dark = brand_dark();
    let mut rig = control(|fx| fx.hover(8.0, true).activate(|| 7));
    // The ring: two pixels wide, a gap of two outside the control (which starts at x = 20).
    let ring = |rig: &mut Rig<'_, u8>| rig.pixels(&dark).at(17, 40);
    assert_eq!(ring(&mut rig), BG, "no ring at rest");
    rig.run(focusable::focus_next());
    assert!(
        near(ring(&mut rig), rgb(accent(&dark)), 2),
        "the ring is the accent colour"
    );
    assert_eq!(rig.pixels(&dark).at(19, 40), BG, "with a gap before the control");
    let mut rig = control(|fx| fx.hover(8.0, true));
    rig.run(focusable::focus_next());
    assert_eq!(ring(&mut rig), BG, "a control with no action never focuses");
}

#[test]
fn a_fade_asks_for_frames_until_it_is_done_and_covers_with_the_backdrop() {
    use crate::backdrop::{Backdrop, current};
    let _lock = BACKDROP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dark = brand_dark();
    let size = Size::new(140.0, 80.0);
    let mut page = Rig::<u8>::new(
        iced::widget::canvas(Backdrop).width(Length::Fill).height(Length::Fill),
        size,
    );
    let wall = page.pixels(&dark).at(70, 40);
    assert!(current().is_some(), "drawing the page keeps its backdrop for the fades");
    let fade = |since: Instant, out: bool| Fade {
        since,
        out,
        slide: 0.0,
        scroll: 0.0,
    };
    let red = [200, 30, 30];
    let dist = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(a, b)| u32::from(a.abs_diff(b))).sum::<u32>();
    // A start just ahead of the drawing keeps the fade at its first instant however slow the machine.
    let now = Instant::now();
    let start = now + Duration::from_secs(60);

    let mut coming = control(|fx| fx.fade(Some(fade(start, false))));
    assert_eq!(coming.frame(now), RedrawRequest::NextFrame, "fading in: frames");
    assert!(
        dist(coming.pixels(&dark).at(70, 40), wall) < dist(wall, red) / 4,
        "at its start the backdrop shows"
    );
    let mut done = control(|fx| fx.fade(Some(fade(now - Duration::from_secs(1), false))));
    assert_eq!(done.frame(now), RedrawRequest::Wait, "faded in: no frames");
    assert!(near(done.pixels(&dark).at(70, 40), red, 2), "the content shows whole");

    let mut going = control(|fx| fx.fade(Some(fade(start, true))));
    assert_eq!(going.frame(now), RedrawRequest::NextFrame);
    assert!(
        dist(going.pixels(&dark).at(70, 40), red) < dist(wall, red) / 4,
        "fading out begins shown"
    );
    let mut gone = control(|fx| fx.fade(Some(fade(now - Duration::from_secs(1), true))));
    let end = gone.pixels(&dark).at(70, 40);
    assert!(near(end, wall, 2), "and ends as the backdrop: {end:?} {wall:?}");

    // The slide moves what is drawn down by up to its length (the backdrop strips are put out of
    // reach by a long scroll, so only the slide shows).
    let slide = Fade {
        slide: 10.0,
        scroll: 1000.0,
        ..fade(start, false)
    };
    let mut sliding = control(|fx| fx.fade(Some(slide)));
    let drawn = sliding.pixels(&dark);
    assert!(
        !near(drawn.at(70, 22), red, 30),
        "the top is empty: {:?}",
        drawn.at(70, 22)
    );
    assert!(
        near(drawn.at(70, 65), red, 2),
        "the content has moved down: {:?}",
        drawn.at(70, 65)
    );
}

#[test]
fn a_wrapped_widget_keeps_its_size_and_its_own_cursor_and_state() {
    let fx = Fx::<u8>::new(container(space().width(30).height(10)));
    assert_eq!(fx.size(), Size::new(Length::Shrink, Length::Shrink));
    let mut rig = Rig::<u8>::new(fx, Size::new(100.0, 100.0));
    let tag = rig.el.as_widget().tag();
    assert_eq!(tag, tree::Tag::of::<State>());
    assert_eq!(rig.tree.children.len(), 1);
    rig.tree.diff(&rig.el);
    assert_eq!(rig.tree.children.len(), 1, "diffing keeps the content's state");
    let hit = rig.el.as_widget().mouse_interaction(
        &rig.tree,
        Layout::new(&rig.node),
        mouse::Cursor::Unavailable,
        &Rectangle::with_size(rig.size),
        &rig.r,
    );
    assert_eq!(hit, mouse::Interaction::None);
    assert!(
        rig.el
            .as_widget_mut()
            .overlay(
                &mut rig.tree,
                Layout::new(&rig.node),
                &rig.r,
                &Rectangle::with_size(rig.size),
                Vector::ZERO
            )
            .is_none()
    );
}

/// The ids of the focusable controls of `el`, in order, `None` for one without an id.
pub(crate) fn focus_ids<'a, M>(
    el: impl Into<Element<'a, M, Theme, Renderer>>,
) -> Vec<Option<iced::advanced::widget::Id>> {
    use iced::advanced::widget::{Id, Operation, operation::Focusable};
    struct Ids(Vec<Option<Id>>);
    impl Operation for Ids {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }
        fn focusable(&mut self, id: Option<&Id>, _: Rectangle, _: &mut dyn Focusable) {
            self.0.push(id.cloned());
        }
    }
    let mut rig = Rig::new(el, Size::new(900.0, 3000.0));
    let mut ids = Ids(Vec::new());
    rig.el
        .as_widget_mut()
        .operate(&mut rig.tree, Layout::new(&rig.node), &rig.r, &mut ids);
    ids.0
}

#[test]
fn a_focus_only_control_shows_and_is_pressed_only_while_the_keyboard_has_it() {
    let dark = brand_dark();
    let mut rig = control(|fx| fx.hover(8.0, true).activate(|| 7).focus_only(true));
    assert_eq!(rig.pixels(&dark).at(IN.0 as u32, IN.1 as u32), BG, "hidden at rest");
    rig.move_to(IN.0, IN.1);
    assert_eq!(
        rig.pixels(&dark).at(IN.0 as u32, IN.1 as u32),
        BG,
        "the pointer over it shows nothing"
    );
    rig.run(focusable::focus_next());
    assert_ne!(rig.pixels(&dark).at(IN.0 as u32, IN.1 as u32), BG, "Tab shows it");
    rig.send(key(keyboard::key::Named::Enter, false));
    assert_eq!(rig.msgs, [7], "and Enter presses it");
}

#[test]
fn a_field_holds_the_clipboard_lock_for_a_command_shortcut_and_not_for_typing() {
    // The pasteboard itself is not touched: the content only asks whether another thread could take the lock.
    struct Probe(std::rc::Rc<std::cell::Cell<Option<bool>>>);
    impl Widget<u8, Theme, Renderer> for Probe {
        fn size(&self) -> Size<Length> {
            Size::new(Length::Fixed(100.0), Length::Fixed(40.0))
        }
        fn layout(&mut self, _: &mut Tree, _: &Renderer, _: &layout::Limits) -> layout::Node {
            layout::Node::new(Size::new(100.0, 40.0))
        }
        fn draw(
            &self,
            _: &Tree,
            _: &mut Renderer,
            _: &Theme,
            _: &renderer::Style,
            _: Layout<'_>,
            _: mouse::Cursor,
            _: &Rectangle,
        ) {
        }
        fn update(
            &mut self,
            _: &mut Tree,
            _: &Event,
            _: Layout<'_>,
            _: mouse::Cursor,
            _: &Renderer,
            _: &mut dyn Clipboard,
            _: &mut Shell<'_, u8>,
            _: &Rectangle,
        ) {
            let (took, taken) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                drop(overdesk_platform::clipboard_lock());
                let _ = took.send(());
            });
            self.0.set(Some(taken.recv_timeout(Duration::from_secs(1)).is_err()));
        }
    }
    let held = std::rc::Rc::new(std::cell::Cell::new(None));
    let fx = Fx::new(Element::new(Probe(held.clone()))).field(true, false, |_| 0);
    let mut rig = Rig::new(fx, Size::new(100.0, 40.0));
    for (modifiers, expect) in [
        (keyboard::Modifiers::COMMAND, true),
        (keyboard::Modifiers::empty(), false),
    ] {
        let mut event = key(keyboard::key::Named::Paste, false);
        if let Event::Keyboard(keyboard::Event::KeyPressed { modifiers: pressed, .. }) = &mut event {
            *pressed = modifiers;
        }
        rig.send(event);
        assert_eq!(held.get(), Some(expect), "{modifiers:?}");
    }
}
