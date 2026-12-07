// SPDX-License-Identifier: AGPL-3.0-only
//! What a screen reader is told about the window. After a message changes the screen, an iced
//! operation walks the laid-out widgets once ([`Walk`]): the kit's buttons say what they are
//! ([`Probe`], from `Fx`) and every `text` widget says what it reads. That list ([`Item`]) becomes an
//! `accesskit` tree ([`tree`]) and goes to the OS adapter (`os.rs`: VoiceOver on macOS, NVDA and
//! Narrator on Windows, Orca on Linux). Nothing runs until a screen reader asks for the tree
//! ([`active`]), and a window at rest never walks: the walk follows messages, not frames.
//!
//! A text field is named by the label just above it and reads its value (a password field's is
//! already masked by iced; wrapped in `kit::secret`, it is called a password field). Text inside a
//! status line (`kit::live`) is a polite live region, so a notice, an error or a hint is said when
//! it appears.
//!
//! A button's name is the text inside it (or the name the screen gives it: "Pair, Ada's PC"). Its node
//! id comes from the widget's own `Id` when it has one, so it outlives a rebuilt tree and a list that
//! grows above it, and the reader keeps its place; only a button with no `Id` falls back to its name
//! and how many earlier items share it. The reader's
//! actions come back as [`Ask`]s: Press sends the message a click sends (the button's own
//! `activate`), Focus puts the keyboard focus on it, Set sends what typing the text would (the field's own
//! `on_input`). iced does not tell where a field's caret is, so a reader reads a field whole and hears no caret moves.

use std::any::Any;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use accesskit::{Action, ActionData, ActionRequest, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate};
use iced::advanced::widget::operation::Outcome;
use iced::advanced::widget::{Id, Operation, operate};
use iced::{Point, Rectangle, Size, Task, Vector};

use crate::{Message, focus};

mod os;
pub use os::events;

/// Whether a screen reader has asked for the tree: set by the adapter, cleared when the reader goes (Orca can leave).
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Whether the window has the keyboard focus, for the adapter.
static FOCUSED: AtomicBool = AtomicBool::new(false);

/// How many times its normal size the window is drawn, as an `f32`'s bits: iced's scale factor is the display's alone.
static ZOOM: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// Records how many times its normal size the window is drawn.
pub fn set_zoom(by: f32) {
    ZOOM.store(by.to_bits(), Ordering::Relaxed);
}

/// Whether a screen reader is listening: until it is, nothing is walked or built.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Records whether the window has the focus.
pub fn set_focused(on: bool) {
    FOCUSED.store(on, Ordering::Relaxed);
}

/// The window's own node; items count from 1 (their ids are odd).
const ROOT: NodeId = NodeId(0);

/// What a node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Text to read.
    Text,
    /// A title that heads a screen or a section (its [`Item::level`] says which); inside a status line it is also said when it changes.
    Heading,
    /// Something to press.
    Button,
    /// A text field: its label is the text just above it, its value what it shows.
    Field,
    /// Text that tells what just happened (a notice, an error, a hint): a reader says it when it changes.
    Status,
}

/// One thing the reader can land on.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Text or button.
    pub kind: Kind,
    /// What it reads: the text itself, or the button's name.
    pub label: String,
    /// Where it is in the window, in points.
    pub bounds: Rectangle,
    /// What its state means, if it has one.
    pub selected: Option<State>,
    /// Whether pressing does anything.
    pub enabled: bool,
    /// Whether the keyboard focus (and so the reader's) is on it.
    pub focused: bool,
    /// The widget's own id, hashed (`key_of`): what keeps its node id as the list around it changes.
    pub key: Option<u64>,
    /// A field's text: what was typed (a password field's is masked), empty while nothing is typed.
    pub value: Option<String>,
    /// A field's hint, shown while it is empty.
    pub placeholder: Option<String>,
    /// Whether it is inside a status line, so a reader says it when it changes: what makes a title there a live heading.
    pub live: bool,
    /// A heading's level: 1 for a screen's title, 2 for a section's.
    pub level: u8,
    /// A field that masks what is typed: a reader calls it a password field.
    pub secret: bool,
}

impl Item {
    /// An enabled, unfocused item with nothing else set.
    fn new(kind: Kind, label: String, bounds: Rectangle) -> Self {
        Self {
            kind,
            label,
            bounds,
            selected: None,
            enabled: true,
            focused: false,
            key: None,
            value: None,
            placeholder: None,
            live: false,
            level: 1,
            secret: false,
        }
    }
}

/// Text a reader put in a field. It may be a password, so it is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Typed(pub String);

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Typed")
    }
}

/// What a reader asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Press the button with this node id, as a click would.
    Press(u64),
    /// Put the keyboard focus on the button with this node id.
    Focus(u64),
    /// Make this the text of the field with this node id.
    Set(u64, Typed),
    /// A reader just woke, or the window moved or was resized: send it the tree (and where the window is).
    Refresh,
}

/// The app's answer to a reader's action, if it is one the app has.
pub fn ask_of(request: &ActionRequest) -> Option<Ask> {
    if request.target_node == ROOT {
        return None;
    }
    match request.action {
        Action::Click => Some(Ask::Press(request.target_node.0)),
        Action::Focus => Some(Ask::Focus(request.target_node.0)),
        Action::SetValue => match &request.data {
            // As iced takes a paste: a field is one line.
            Some(ActionData::Value(text)) => {
                let text = text.chars().filter(|c| !c.is_control()).collect();
                Some(Ask::Set(request.target_node.0, Typed(text)))
            }
            _ => None,
        },
        _ => None,
    }
}

/// What a button's state means to a screen reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    /// One choice of several (a radio button), the chosen one when true.
    Chosen(bool),
    /// A setting that is on or off (a switch).
    On(bool),
    /// A button that shows or hides more of the page, showing it when true.
    Open(bool),
}

/// What a button tells the walk about itself, and what the walk tells it to do.
#[derive(Debug, Default)]
pub(crate) struct Probe {
    /// What its state means, if it has one.
    pub selected: Option<State>,
    /// Whether pressing does anything.
    pub enabled: bool,
    /// Whether it has the keyboard focus; the walk may move it.
    pub focused: bool,
    /// Set by the walk: press it once at the next event.
    pub press: bool,
    /// The widget's own id, hashed ([`key_of`]).
    pub key: Option<u64>,
    /// What it is called, when that is not the text inside it.
    pub name: Option<String>,
}

/// What a [`Flag`] sent through a walk (as `(Flag, bool)`, on before the content and off after it) says of the text inside.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Flag {
    /// Decorative content: its text is not listed.
    Skip,
    /// A status line: its text is [`Kind::Status`], or a live [`Kind::Heading`].
    Live,
    /// A title of this level: its text is [`Kind::Heading`].
    Heading(u8),
    /// A text field: `blank` when nothing is typed (what iced reports as its text is then the
    /// placeholder), `secret` when it masks what is typed (a password).
    Field {
        /// Nothing is typed.
        blank: bool,
        /// It masks what is typed.
        secret: bool,
    },
}

/// A widget id as a number, the same for the same id for as long as the app runs.
pub(crate) fn key_of(id: &Id) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

/// What a walk does besides listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Do {
    /// Focus the button with this id and no other.
    Focus(u64),
    /// Press the button with this id, and focus it.
    Press(u64),
    /// Make this the text of the field with this id; the focus stays where it is.
    Set(u64, Typed),
}

impl Do {
    /// The id of what it is done to.
    fn target(&self) -> u64 {
        match self {
            Self::Focus(id) | Self::Press(id) | Self::Set(id, _) => *id,
        }
    }
}

/// The operation that lists the screen. See the module docs.
struct Walk {
    /// What was met, in reading order.
    items: Vec<Item>,
    /// How far the page's scrollable is scrolled: everything after it is placed that much higher. (The
    /// page is one scrollable that spans the window, so this is never undone.)
    shift: f32,
    /// A change to make to the button it finds.
    act: Option<Do>,
    /// Inside decorative content: its text is not listed.
    skip: bool,
    /// Inside a status line: its text is [`Kind::Status`].
    live: bool,
    /// Inside a title: its text is [`Kind::Heading`], of this level (0 outside one).
    heading: u8,
    /// Inside a field with nothing typed: its reported text is its placeholder.
    blank: bool,
    /// Inside a field that masks what is typed: a reader is told it is a password.
    secret: bool,
}

impl Operation<Vec<Item>> for Walk {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Vec<Item>>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _id: Option<&Id>,
        _bounds: Rectangle,
        _content: Rectangle,
        translation: Vector,
        _state: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        self.shift = translation.y;
    }

    fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
        if !self.skip && !text.trim().is_empty() {
            let kind = match (self.heading, self.live) {
                (1.., _) => Kind::Heading,
                (_, true) => Kind::Status,
                _ => Kind::Text,
            };
            let mut item = Item::new(kind, text.trim().to_string(), self.placed(bounds));
            item.live = self.live;
            item.level = self.heading.max(1);
            self.items.push(item);
        }
    }

    // A field is named by the label just above or left of it, which it takes over so it is not read twice.
    fn text_input(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::TextInput,
    ) {
        let bounds = self.placed(bounds);
        let label = self
            .items
            .pop_if(|t| t.kind == Kind::Text && labels(t.bounds, bounds))
            .map(|t| t.label)
            .unwrap_or_default();
        let (value, placeholder) = if self.blank {
            (String::new(), Some(state.text().to_string()))
        } else {
            (state.text().to_string(), None)
        };
        self.items.push(Item {
            key: id.map(key_of),
            value: Some(value),
            placeholder,
            secret: self.secret,
            ..Item::new(Kind::Field, label, bounds)
        });
    }

    // A text input reports `focusable` right after `text_input`; a button's comes before its `custom`.
    fn focusable(
        &mut self,
        _id: Option<&Id>,
        bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        let placed = self.placed(bounds);
        let Some((last, before)) = self.items.split_last_mut() else {
            return;
        };
        if last.kind != Kind::Field || last.bounds != placed {
            return;
        }
        if let Some(Do::Focus(target) | Do::Press(target)) = &self.act {
            if node_id(before, last).0 == *target {
                state.focus();
            } else {
                state.unfocus();
            }
        }
        last.focused = state.is_focused();
    }

    // A button's content is walked before it reports, so the text just listed inside it is its name.
    fn custom(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Any) {
        if let Some(&(flag, on)) = state.downcast_ref::<(Flag, bool)>() {
            match flag {
                Flag::Skip => self.skip = on,
                Flag::Live => self.live = on,
                Flag::Heading(level) => self.heading = if on { level } else { 0 },
                Flag::Field { blank, secret } => (self.blank, self.secret) = (blank && on, secret && on),
            }
            return;
        }
        // A field's wrapper asks, right after the field, for the text a reader set.
        if let Some(slot) = state.downcast_mut::<Option<Typed>>() {
            if let (Some(Do::Set(target, text)), Some((field, before))) = (&self.act, self.items.split_last())
                && node_id(before, field).0 == *target
            {
                *slot = Some(text.clone());
            }
            return;
        }
        let Some(probe) = state.downcast_mut::<Probe>() else {
            return;
        };
        let bounds = self.placed(bounds);
        let mut words = Vec::new();
        while let Some(t) = self
            .items
            .pop_if(|t| t.kind == Kind::Text && bounds.contains(t.bounds.center()))
        {
            words.push(t.label);
        }
        words.reverse();
        // The chosen one of a row of choices wears a check mark for the eye; the reader says "selected".
        let label = words.join(" ");
        let label = probe
            .name
            .take()
            .unwrap_or_else(|| label.trim_start_matches('\u{2713}').trim_start().to_string());
        let mut item = Item {
            selected: probe.selected,
            enabled: probe.enabled,
            focused: probe.focused,
            key: probe.key,
            ..Item::new(Kind::Button, label, bounds)
        };
        if let Some(act @ (Do::Focus(target) | Do::Press(target))) = &self.act {
            let hit = node_id(&self.items, &item).0 == *target;
            probe.focused = hit && probe.enabled;
            probe.press = hit && probe.enabled && matches!(act, Do::Press(_));
            item.focused = probe.focused;
        }
        self.items.push(item);
    }

    fn finish(&self) -> Outcome<Vec<Item>> {
        Outcome::Some(self.items.clone())
    }
}

impl Walk {
    /// `bounds` where the page shows it.
    fn placed(&self, bounds: Rectangle) -> Rectangle {
        Rectangle {
            y: bounds.y - self.shift,
            ..bounds
        }
    }
}

/// Whether text at `text` can be the label of a field at `field`: it sits just above it or just to its left.
fn labels(text: Rectangle, field: Rectangle) -> bool {
    const GAP: f32 = 24.0;
    let across = text.x < field.x + field.width && field.x < text.x + text.width;
    let down = text.y < field.y + field.height && field.y < text.y + text.height;
    let above = across && (0.0..=GAP).contains(&(field.y - (text.y + text.height)));
    let left = down && (0.0..=GAP).contains(&(field.x - (text.x + text.width)));
    above || left
}

/// The node id of `item` after `before`: its widget's own id when it has one, else its name and how many earlier items share it.
fn node_id(before: &[Item], item: &Item) -> NodeId {
    let id = item.key.unwrap_or_else(|| {
        let nth = before
            .iter()
            .filter(|i| i.key.is_none() && i.label == item.label)
            .count() as u64;
        let name = item.label.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        name ^ nth.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    });
    // Odd, so never the window's 0.
    NodeId(id | 1)
}

/// What a walk should do for `act`, if there is a button to do it to: a reader asking for a button
/// that is gone, or does nothing, must not take the keyboard focus off the one that has it.
fn acting(items: &[Item], act: Do) -> Option<Do> {
    let target = act.target();
    items
        .iter()
        .enumerate()
        .any(|(i, it)| {
            matches!(it.kind, Kind::Button | Kind::Field) && it.enabled && node_id(&items[..i], it).0 == target
        })
        .then_some(act)
}

/// The tree a reader gets for `items`, at `scale` physical pixels to the point (the adapter wants pixels).
pub fn tree(items: &[Item], scale: f32) -> TreeUpdate {
    let scale = f64::from(scale);
    let mut ids = Vec::with_capacity(items.len());
    let mut nodes = Vec::with_capacity(items.len() + 1);
    let mut focus = ROOT;
    for (i, item) in items.iter().enumerate() {
        let id = node_id(&items[..i], item);
        let mut node = match item.kind {
            Kind::Text => Node::new(Role::Label),
            Kind::Heading => {
                let mut n = Node::new(Role::Heading);
                n.set_level(usize::from(item.level));
                if item.live {
                    n.set_live(accesskit::Live::Polite);
                }
                n
            }
            Kind::Status => {
                let mut n = Node::new(Role::Status);
                n.set_live(accesskit::Live::Polite);
                n
            }
            Kind::Field => {
                let mut n = Node::new(if item.secret {
                    Role::PasswordInput
                } else {
                    Role::TextInput
                });
                n.set_value(item.value.as_deref().unwrap_or_default());
                if let Some(hint) = item.placeholder.as_deref().filter(|h| !h.is_empty()) {
                    n.set_placeholder(hint);
                }
                n
            }
            Kind::Button => Node::new(match item.selected {
                Some(State::Chosen(_)) => Role::RadioButton,
                Some(State::On(_)) => Role::Switch,
                _ => Role::Button,
            }),
        };
        if item.kind == Kind::Text {
            // AccessKit reads a label's text from its value: Windows and Linux would find it nameless otherwise.
            node.set_value(item.label.as_str());
        } else {
            node.set_label(item.label.as_str());
        }
        let b = item.bounds;
        node.set_bounds(Rect {
            x0: f64::from(b.x) * scale,
            y0: f64::from(b.y) * scale,
            x1: f64::from(b.x + b.width) * scale,
            y1: f64::from(b.y + b.height) * scale,
        });
        match item.selected {
            Some(State::Chosen(on) | State::On(on)) => {
                node.set_toggled(if on { Toggled::True } else { Toggled::False })
            }
            Some(State::Open(open)) => node.set_expanded(open),
            None => {}
        }
        if item.kind == Kind::Field {
            node.add_action(Action::Focus);
            node.add_action(Action::SetValue);
        }
        if item.kind == Kind::Button {
            if item.enabled {
                node.add_action(Action::Click);
                node.add_action(Action::Focus);
            } else {
                node.set_disabled();
            }
        }
        if item.focused {
            focus = id;
        }
        ids.push(id);
        nodes.push((id, node));
    }
    let mut window = Node::new(Role::Window);
    window.set_label("Overdesk");
    window.set_children(ids);
    nodes.push((ROOT, window));
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus,
    }
}

/// What a screen reader is told about `page` laid out in `size`: for the tests of crates that build
/// screens on this one. Not in release builds.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn reading<'a, M>(page: impl Into<iced::Element<'a, M>>, size: iced::Size) -> Vec<Item> {
    use iced::advanced::renderer::Headless;
    use iced::advanced::widget::{Tree, operation::black_box};
    use iced::advanced::{Layout, layout};
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime");
    let renderer = rt
        .block_on(<iced::Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(16.0),
            None,
        ))
        .expect("a headless renderer");
    let mut page = page.into();
    let mut tree = Tree::new(&page);
    let node = page
        .as_widget_mut()
        .layout(&mut tree, &renderer, &layout::Limits::new(iced::Size::ZERO, size));
    let mut walk = Walk {
        items: Vec::new(),
        shift: 0.0,
        act: None,
        skip: false,
        live: false,
        heading: 0,
        blank: false,
        secret: false,
    };
    page.as_widget_mut()
        .operate(&mut tree, Layout::new(&node), &renderer, &mut black_box(&mut walk));
    walk.items
}

/// Lists the screen, and does `act` to the button it names.
fn walk(act: Option<Do>) -> Task<Vec<Item>> {
    operate(Walk {
        items: Vec::new(),
        shift: 0.0,
        act,
        skip: false,
        live: false,
        heading: 0,
        blank: false,
        secret: false,
    })
}

/// [`walk`] doing `act`, but only if the screen has a button for it (see [`acting`]).
fn walk_to(act: Do) -> Task<Vec<Item>> {
    walk(None).then(move |items| acting(&items, act.clone()).map_or_else(Task::none, |a| walk(Some(a))))
}

/// Tells the reader what the screen says now: nothing, unless a reader is listening.
pub fn snapshot() -> Task<Message> {
    listening(active())
}

/// [`snapshot`] when `on`, which is [`active`] in the app.
fn listening(on: bool) -> Task<Message> {
    if !on {
        return Task::none();
    }
    iced::window::oldest()
        .and_then(|id| {
            iced::window::scale_factor(id).then(move |scale| {
                iced::window::position(id).then(move |at| {
                    iced::window::size(id).then(move |size| {
                        let zoom = f32::from_bits(ZOOM.load(Ordering::Relaxed));
                        let bounds = window_bounds(at, size, scale, zoom);
                        let scale = scale * zoom;
                        walk(None)
                            .then(move |items| iced::window::run(id, move |w| os::publish(w, items, scale, bounds)))
                    })
                })
            })
        })
        .discard()
}

/// Where the window is on the screen, in physical pixels like the tree: AT-SPI adds it to every
/// extent a reader or magnifier asks for in screen coordinates. `None` where the system keeps the
/// position to itself (Wayland). `at` is the outer position and `size` the inner size, both logical: the position in
/// points of the display's `scale` alone, the size also in the window's `zoom`.
/// shortcut: iced gives only the outer position, so under a title bar the window manager draws, the
/// tree sits that bar's height too high; upgrade when iced gives the inner position.
fn window_bounds(at: Option<Point>, size: Size, scale: f32, zoom: f32) -> Option<Rect> {
    let (x, y) = at.map(|p| (f64::from(p.x * scale), f64::from(p.y * scale)))?;
    Some(Rect::new(
        x,
        y,
        x + f64::from(size.width * scale * zoom),
        y + f64::from(size.height * scale * zoom),
    ))
}

/// `task`, then a fresh snapshot of the screen it left: for the short focus tasks, whose result the snapshot must see.
pub fn after(task: Task<Message>) -> Task<Message> {
    task.chain(snapshot())
}

/// `task`, with a snapshot of the screen beside it when `on` (a reader listens, see [`active`]): what every message does.
pub(crate) fn beside(on: bool, task: Task<Message>) -> Task<Message> {
    if on { Task::batch([task, listening(on)]) } else { task }
}

/// Whether the adapter is attached to the window.
static ATTACHED: AtomicBool = AtomicBool::new(false);
/// Whether the one retry (at the first focus) has been used.
static RETRIED: AtomicBool = AtomicBool::new(false);

/// Attaches the screen-reader adapter to the window, each time it is opened. (AccessKit asks for this before the
/// view is first shown or observed; if the system got there first the attach is refused and logged, and the app runs without it.)
pub fn attach() -> Task<Message> {
    iced::window::oldest()
        .then(|id| match id {
            Some(id) => iced::window::run(id, |w| {
                if os::attach(w) {
                    ATTACHED.store(true, Ordering::Relaxed);
                }
            }),
            None => {
                overdesk_proto::log::warn("the screen reader could not be attached: no window yet");
                Task::none()
            }
        })
        .discard()
}

/// Detaches the adapter from window `id`, which is about to close: an adapter keeps its window (macOS: the view, and its frame buffers) alive. The next window may attach again.
pub fn detach(id: iced::window::Id) -> Task<Message> {
    ATTACHED.store(false, Ordering::Relaxed);
    iced::window::run(id, os::detach).discard()
}

/// Whether a retry of the attach is due: not attached, and not tried again yet (`tried` is set by asking).
fn retry_due(attached: bool, tried: &AtomicBool) -> bool {
    !attached && !tried.swap(true, Ordering::Relaxed)
}

/// The window's first focus: the one more try at [`attach`] for when the window was not there at start.
pub fn reattach() -> Task<Message> {
    if retry_due(ATTACHED.load(Ordering::Relaxed), &RETRIED) {
        attach()
    } else {
        Task::none()
    }
}

/// What the app does with a reader's action.
pub fn answer(ask: Ask) -> Task<Message> {
    match ask {
        // The next update sends the tree.
        Ask::Refresh => Task::none(),
        Ask::Focus(id) => after(walk_to(Do::Focus(id)).discard().chain(focus::reveal())),
        // The press waits in the button until an event reaches it; the message makes that event.
        Ask::Press(id) => walk_to(Do::Press(id)).map(|_| Message::A11y(Ask::Refresh)),
        // So does the text, in the field's wrapper.
        Ask::Set(id, text) => walk_to(Do::Set(id, text)).map(|_| Message::A11y(Ask::Refresh)),
    }
}

#[cfg(test)]
pub(crate) mod tests;
