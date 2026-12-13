use super::*;
use crate::kit;
use crate::motion::Fx;
use crate::motion::tests::Rig;
use accesskit::Toggled;
use iced::advanced::layout::Layout;
use iced::advanced::widget::operation::black_box;
use iced::time::Instant;
use iced::widget::{column, container, scrollable, space, text};
use iced::{Element, Event, Length, Size, window};

/// A window with a title, two choices (the first chosen), a button that does something, one that does not, and an icon with a meaning.
fn screen<'a>() -> Rig<'a, u8> {
    Rig::new(page(), Size::new(300.0, 400.0))
}

/// The page [`screen`] shows.
fn page<'a>() -> Element<'a, u8> {
    column![
        kit::title("Pair a device"),
        kit::small("\u{2713} On the left").selected(true).on_press(1),
        kit::small("On the right").selected(false).on_press(2),
        kit::small("Pair").on_press(3),
        kit::small("Forget"),
        Fx::new(space().width(13).height(13)).says("macOS"),
    ]
    .into()
}

#[test]
fn the_reading_other_crates_test_with_is_the_walk_the_app_makes() {
    let theirs: Vec<_> = reading(page(), Size::new(300.0, 400.0))
        .into_iter()
        .map(|i| (i.kind, i.label, i.enabled))
        .collect();
    let ours: Vec<_> = walked(&mut screen(), None)
        .into_iter()
        .map(|i| (i.kind, i.label, i.enabled))
        .collect();
    assert!(!ours.is_empty());
    assert_eq!(theirs, ours);
}

/// What `act` finds on the screen `rig` shows.
pub(crate) fn walked<M>(rig: &mut Rig<'_, M>, act: Option<Do>) -> Vec<Item> {
    let mut walk = Walk {
        items: Vec::new(),
        shift: 0.0,
        act,
        skip: false,
        live: false,
        heading: 0,
        blank: false,
        secret: false,
    };
    rig.el
        .as_widget_mut()
        .operate(&mut rig.tree, Layout::new(&rig.node), &rig.r, &mut black_box(&mut walk));
    match walk.finish() {
        Outcome::Some(items) => items,
        _ => unreachable!("a walk always ends with the list"),
    }
}

/// The id the tree gives the item named `label`.
pub(crate) fn id_of(items: &[Item], label: &str) -> u64 {
    let i = items.iter().position(|i| i.label == label).unwrap();
    node_id(&items[..i], &items[i]).0
}

#[test]
fn the_screen_is_listed_in_reading_order_with_buttons_named_by_their_text() {
    let items = walked(&mut screen(), None);
    let seen: Vec<_> = items.iter().map(|i| (i.kind, i.label.as_str(), i.enabled)).collect();
    assert_eq!(
        seen,
        [
            (Kind::Heading, "Pair a device", true),
            (Kind::Button, "On the left", true),
            (Kind::Button, "On the right", true),
            (Kind::Button, "Pair", true),
            (Kind::Button, "Forget", false),
            (Kind::Text, "macOS", true),
        ],
        "the check mark is the eye's, and a button's text is not read twice"
    );
    assert_eq!(items[1].selected, Some(State::Chosen(true)));
    assert_eq!(items[2].selected, Some(State::Chosen(false)));
    assert_eq!(items[3].selected, None);
    assert!(items.iter().all(|i| i.bounds.width > 0.0 && i.bounds.height > 0.0));
    assert!(items[1].bounds.y < items[2].bounds.y, "listed top to bottom");
}

#[test]
fn a_walk_moves_nothing_on_its_own() {
    let mut rig = screen();
    assert!(walked(&mut rig, None).iter().all(|i| !i.focused));
    let (redraw, captured) = rig.send(Event::Window(window::Event::RedrawRequested(Instant::now())));
    assert!(!captured);
    assert_eq!(redraw, iced::window::RedrawRequest::Wait, "a walk wakes no frame");
    assert!(rig.msgs.is_empty());
}

#[test]
fn focusing_from_a_reader_puts_the_ring_on_that_one_button_only() {
    let mut rig = screen();
    let items = walked(&mut rig, None);
    let right = id_of(&items, "On the right");
    let items = walked(&mut rig, Some(Do::Focus(right)));
    let on: Vec<_> = items.iter().filter(|i| i.focused).map(|i| i.label.as_str()).collect();
    assert_eq!(on, ["On the right"]);
    // It stays: the keyboard focus is the reader's focus, and Tab goes on from there.
    assert!(walked(&mut rig, None).iter().filter(|i| i.focused).count() == 1);
    rig.run(iced::advanced::widget::operation::focusable::focus_next());
    let after_tab: Vec<_> = walked(&mut rig, None)
        .iter()
        .filter(|i| i.focused)
        .map(|i| i.label.clone())
        .collect();
    assert_eq!(after_tab, ["Pair"], "Tab went on from the reader's button");
}

#[test]
fn a_reader_asking_for_a_button_that_is_not_there_leaves_the_focus_alone() {
    let mut rig = screen();
    let items = walked(&mut rig, None);
    let right = id_of(&items, "On the right");
    walked(&mut rig, Some(Do::Focus(right)));
    let items = walked(&mut rig, None);
    assert_eq!(
        acting(&items, Do::Focus(7)),
        None,
        "no such button: no walk, so nothing is cleared"
    );
    assert_eq!(
        acting(&items, Do::Press(id_of(&items, "Forget"))),
        None,
        "a button that does nothing"
    );
    assert_eq!(acting(&items, Do::Press(right)), Some(Do::Press(right)));
    let on: Vec<_> = items.iter().filter(|i| i.focused).map(|i| i.label.as_str()).collect();
    assert_eq!(on, ["On the right"]);
}

#[test]
fn a_reader_cannot_focus_a_button_that_does_nothing() {
    let mut rig = screen();
    let id = id_of(&walked(&mut rig, None), "Forget");
    assert!(walked(&mut rig, Some(Do::Focus(id))).iter().all(|i| !i.focused));
}

#[test]
fn pressing_from_a_reader_sends_what_a_click_sends_once() {
    let mut rig = screen();
    let id = id_of(&walked(&mut rig, None), "Pair");
    let items = walked(&mut rig, Some(Do::Press(id)));
    assert!(items.iter().any(|i| i.label == "Pair" && i.focused));
    assert!(rig.msgs.is_empty(), "nothing is sent until an event reaches the button");
    rig.frame(Instant::now());
    assert_eq!(rig.msgs, [3]);
    rig.frame(Instant::now());
    assert_eq!(rig.msgs, [3], "once");
}

#[test]
fn a_reader_pressing_a_button_that_does_nothing_sends_nothing() {
    let mut rig = screen();
    let id = id_of(&walked(&mut rig, None), "Forget");
    walked(&mut rig, Some(Do::Press(id)));
    rig.frame(Instant::now());
    assert!(rig.msgs.is_empty());
}

#[test]
fn a_scrolled_page_reports_where_its_controls_are_seen() {
    let body: Element<'_, ()> = column![
        space().height(300),
        container(kit::small("Down").on_press(())).width(Length::Fill),
        space().height(600),
    ]
    .into();
    let mut rig = Rig::new(scrollable(body).id("p"), Size::new(200.0, 200.0));
    let y = walked(&mut rig, None)[0].bounds.y;
    rig.run(iced::advanced::widget::operation::scrollable::scroll_to(
        Id::new("p"),
        iced::widget::scrollable::AbsoluteOffset {
            x: None,
            y: Some(250.0),
        },
    ));
    assert_eq!(walked(&mut rig, None)[0].bounds.y, y - 250.0);
}

fn item(kind: Kind, label: &str) -> Item {
    Item {
        kind,
        label: label.into(),
        bounds: Rectangle::new(iced::Point::new(10.0, 20.0), Size::new(30.0, 40.0)),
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

#[test]
fn ids_without_a_widget_id_fall_back_to_the_name_and_place() {
    let one = [item(Kind::Button, "Pair"), item(Kind::Button, "Pair")];
    let a = node_id(&one[..0], &one[0]);
    let b = node_id(&one[..1], &one[1]);
    assert_ne!(a, b);
    assert_eq!(
        a,
        node_id(&[], &one[0]),
        "the same name in the same place is the same id"
    );
    assert_ne!(a, node_id(&[], &item(Kind::Button, "Forget")));
    assert!(a.0 % 2 == 1 && b.0 % 2 == 1, "never the window's 0");
}

/// A screen of `names`, one Pair button each, with ids from the names as the device list gives them.
fn devices<'a>(names: &[&'a str]) -> Rig<'a, u8> {
    let rows = names.iter().map(|n| {
        kit::small("Pair")
            .named(format!("Pair, {n}"))
            .id(format!("pair:{n}"))
            .on_press(1)
            .into()
    });
    Rig::new(column(rows), Size::new(300.0, 400.0))
}

#[test]
fn a_button_keeps_its_id_when_a_device_appears_above_it() {
    let before = walked(&mut devices(&["Bo", "Cy"]), None);
    let after = walked(&mut devices(&["Ada", "Bo", "Cy"]), None);
    for name in ["Pair, Bo", "Pair, Cy"] {
        assert_eq!(id_of(&before, name), id_of(&after, name), "{name}");
    }
    assert_ne!(id_of(&after, "Pair, Ada"), id_of(&after, "Pair, Bo"));
    // The id a reader holds for Bo still presses Bo's button, not the new first one.
    let mut rig = devices(&["Ada", "Bo", "Cy"]);
    let held = id_of(&before, "Pair, Bo");
    let items = walked(&mut rig, Some(Do::Press(held)));
    assert_eq!(
        items
            .iter()
            .filter(|i| i.focused)
            .map(|i| i.label.as_str())
            .collect::<Vec<_>>(),
        ["Pair, Bo"]
    );
}

#[test]
fn a_button_is_named_for_what_it_is_for_and_its_text_is_unchanged() {
    let items = walked(&mut devices(&["Ada"]), None);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "Pair, Ada");
}

#[test]
fn a_toggle_keeps_its_id_and_name_when_it_is_pressed() {
    let toggle = |on: bool| {
        let page = column![
            kit::small(if on { "Open at login: On" } else { "Open at login: Off" })
                .named("Open at login")
                .switch(on)
                .id("login")
                .on_press(1)
        ];
        Rig::<u8>::new(page, Size::new(300.0, 100.0))
    };
    let (off, on) = (walked(&mut toggle(false), None), walked(&mut toggle(true), None));
    assert_eq!(
        (off[0].label.as_str(), on[0].label.as_str()),
        ("Open at login", "Open at login")
    );
    assert_eq!(id_of(&off, "Open at login"), id_of(&on, "Open at login"));
    assert_eq!(
        (off[0].selected, on[0].selected),
        (Some(State::On(false)), Some(State::On(true)))
    );
}

#[test]
fn decorative_text_is_not_read() {
    let page = column![Fx::new(text("M")).decorative(), text("Ada")];
    let items = walked(&mut Rig::<u8>::new(page, Size::new(100.0, 100.0)), None);
    assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Ada"]);
}

#[test]
fn the_attach_is_retried_once_and_only_while_it_is_missing() {
    let tried = AtomicBool::new(false);
    assert!(!retry_due(true, &tried), "attached: nothing to retry");
    assert!(retry_due(false, &tried));
    assert!(!retry_due(false, &tried), "once");
}

#[test]
fn the_tree_has_a_window_over_every_item_in_order_with_pixels_for_points() {
    let mut chosen = item(Kind::Button, "On the left");
    (chosen.selected, chosen.focused) = (Some(State::Chosen(true)), true);
    let mut other = item(Kind::Button, "On the right");
    other.selected = Some(State::Chosen(false));
    let mut off = item(Kind::Button, "Forget");
    off.enabled = false;
    let items = [
        item(Kind::Heading, "Pair a device"),
        chosen,
        other,
        off,
        item(Kind::Button, "Pair"),
        item(Kind::Text, "Windows, connected"),
    ];
    let update = tree(&items, 2.0);

    assert_eq!(update.tree_id, TreeId::ROOT);
    assert_eq!(update.tree.as_ref().map(|t| t.root), Some(ROOT));
    assert_eq!(update.nodes.len(), 7);
    let (window_id, window) = update.nodes.last().unwrap();
    assert_eq!((*window_id, window.role()), (ROOT, Role::Window));
    let ids: Vec<_> = update.nodes[..6].iter().map(|(id, _)| *id).collect();
    assert_eq!(window.children(), ids);

    let node = |i: usize| &update.nodes[i].1;
    assert_eq!(
        (node(0).role(), node(0).label()),
        (Role::Heading, Some("Pair a device"))
    );
    assert_eq!(node(1).role(), Role::RadioButton);
    assert_eq!(node(1).toggled(), Some(Toggled::True));
    assert_eq!(node(2).toggled(), Some(Toggled::False));
    assert_eq!(node(4).role(), Role::Button);
    assert_eq!(node(4).toggled(), None);
    assert!(node(3).is_disabled() && !node(3).supports_action(Action::Click));
    assert!(node(4).supports_action(Action::Click) && node(4).supports_action(Action::Focus));
    assert!(!node(0).supports_action(Action::Click), "text is only read");
    assert_eq!(
        (node(5).role(), node(5).value(), node(5).label()),
        (Role::Label, Some("Windows, connected"), None),
        "Windows and Linux read plain text from the value alone"
    );
    assert_eq!(
        node(0).bounds(),
        Some(Rect {
            x0: 20.0,
            y0: 40.0,
            x1: 80.0,
            y1: 120.0
        })
    );
    assert_eq!(update.focus, ids[1], "the reader follows the keyboard focus");
}

#[test]
fn with_nothing_focused_the_focus_is_the_window() {
    assert_eq!(tree(&[item(Kind::Button, "Pair")], 1.0).focus, ROOT);
    let empty = tree(&[], 1.0);
    assert_eq!((empty.nodes.len(), empty.focus), (1, ROOT));
}

#[test]
fn the_readers_actions_become_the_apps_and_the_rest_are_ignored() {
    let req = |action, node: u64| ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: NodeId(node),
        data: None,
    };
    assert_eq!(ask_of(&req(Action::Click, 9)), Some(Ask::Press(9)));
    assert_eq!(ask_of(&req(Action::Focus, 9)), Some(Ask::Focus(9)));
    assert_eq!(ask_of(&req(Action::Click, 0)), None, "the window itself");
    assert_eq!(ask_of(&req(Action::ScrollDown, 9)), None);
    let set = |data| {
        ask_of(&ActionRequest {
            data,
            ..req(Action::SetValue, 9)
        })
    };
    assert_eq!(
        set(Some(ActionData::Value("10.0.0.2\n".into()))),
        Some(Ask::Set(9, Typed("10.0.0.2".into()))),
        "one line, as a paste is"
    );
    assert_eq!(set(Some(ActionData::NumericValue(1.0))), None, "a field holds text");
}

#[test]
fn nothing_is_walked_until_a_reader_listens() {
    assert!(!active(), "no test starts a reader");
    assert_eq!(listening(false).units(), 0);
    assert_eq!(beside(false, Task::none()).units(), 0);
    assert_eq!(snapshot().units(), 0);
    assert_eq!(listening(true).units(), 1, "ask for the window, then walk it");
    assert_eq!(beside(true, Task::none()).units(), 1);
}

#[test]
fn the_answers_to_a_reader() {
    assert_eq!(answer(Ask::Refresh).units(), 0);
    assert_eq!(answer(Ask::Press(1)).units(), 1);
    assert_eq!(
        answer(Ask::Set(1, Typed("typed".into()))).units(),
        1,
        "the text goes to the field"
    );
    assert!(answer(Ask::Focus(1)).units() >= 2, "focus, then scroll it into view");
}

#[test]
fn a_setting_reads_as_a_switch_and_a_show_hide_button_as_expanded_or_collapsed() {
    let mut login = item(Kind::Button, "Open at login");
    login.selected = Some(State::On(true));
    let mut paired = item(Kind::Button, "Paired devices");
    paired.selected = Some(State::Open(false));
    let update = tree(&[login, paired], 1.0);
    let (_, switch) = &update.nodes[0];
    assert_eq!((switch.role(), switch.toggled()), (Role::Switch, Some(Toggled::True)));
    let (_, shower) = &update.nodes[1];
    assert_eq!((shower.role(), shower.is_expanded()), (Role::Button, Some(false)));
    assert_eq!(shower.toggled(), None, "expanded, not checked");
}

/// A form: a labelled field, a masked one, a button, and a status line.
fn form<'a>() -> Rig<'a, u8> {
    let page: Element<'a, u8> = column![
        text("Proxy address"),
        iced::widget::text_input("http://proxy:8080", "http://10.0.0.1:3128").on_input(|_| 1),
        text("Password"),
        iced::widget::text_input("Optional", "hunter2")
            .secure(true)
            .on_input(|_| 2),
        kit::small("Save").on_press(3),
        kit::live(text("Saved.")),
    ]
    .into();
    Rig::new(page, Size::new(300.0, 400.0))
}

#[test]
fn a_field_is_named_by_its_label_and_reads_its_value_and_a_password_stays_masked() {
    let items = walked(&mut form(), None);
    let seen: Vec<_> = items
        .iter()
        .map(|i| (i.kind, i.label.as_str(), i.value.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            (Kind::Field, "Proxy address", Some("http://10.0.0.1:3128")),
            (
                Kind::Field,
                "Password",
                Some("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}")
            ),
            (Kind::Button, "Save", None),
            (Kind::Status, "Saved.", None),
        ],
        "the label is the field's name, not read twice; the password's letters never reach the reader"
    );
    let tree = tree(&items, 1.0);
    let role = |label: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .map(|(_, n)| (n.role(), n.value().map(str::to_owned), n.live()))
            .unwrap()
    };
    assert_eq!(
        role("Proxy address"),
        (Role::TextInput, Some("http://10.0.0.1:3128".into()), None)
    );
    assert_eq!(role("Saved."), (Role::Status, None, Some(accesskit::Live::Polite)));
}

#[test]
fn focusing_a_field_from_a_reader_moves_the_keyboard_there_and_off_the_button() {
    let mut rig = form();
    let items = walked(&mut rig, None);
    walked(&mut rig, Some(Do::Focus(id_of(&items, "Save"))));
    let items = walked(&mut rig, None);
    let field = id_of(&items, "Proxy address");
    assert_eq!(
        acting(&items, Do::Focus(field)),
        Some(Do::Focus(field)),
        "a field is a target"
    );
    let on: Vec<_> = walked(&mut rig, Some(Do::Focus(field)))
        .iter()
        .filter(|i| i.focused)
        .map(|i| i.label.clone())
        .collect();
    assert_eq!(on, ["Proxy address"]);
    let on: Vec<_> = walked(&mut rig, None)
        .iter()
        .filter(|i| i.focused)
        .map(|i| i.label.clone())
        .collect();
    assert_eq!(on, ["Proxy address"], "it stays");
}

#[test]
fn a_reader_sets_a_fields_text_as_typing_it_would_and_the_focus_stays() {
    let mut rig = typed("Password", "hunter2", true);
    let items = walked(&mut rig, None);
    let node = &tree(&items, 1.0).nodes[0].1;
    assert!(node.supports_action(Action::SetValue), "offered");
    let text = Typed("secret".into());
    assert!(!format!("{text:?}").contains("secret"), "never printed");
    let set = Do::Set(id_of(&items, "Password"), text.clone());
    assert_eq!(acting(&items, set.clone()), Some(set.clone()));
    assert!(walked(&mut rig, Some(Do::Set(7, text))).iter().all(|i| !i.focused));
    rig.frame(Instant::now());
    assert!(rig.msgs.is_empty(), "another field's text");
    assert!(walked(&mut rig, Some(set)).iter().all(|i| !i.focused));
    rig.frame(Instant::now());
    assert_eq!(rig.msgs, [6], "the field's own message, with the six letters");
    rig.frame(Instant::now());
    assert_eq!(rig.msgs, [6], "once");
}

#[test]
fn a_zoom_shortcut_in_a_focused_field_types_nothing() {
    use iced::keyboard::{Event as Key, Location, Modifiers, key};
    let press = |modifiers| {
        Event::Keyboard(Key::KeyPressed {
            key: key::Key::Character("0".into()),
            modified_key: key::Key::Character("0".into()),
            physical_key: key::Physical::Code(key::Code::Digit0),
            location: Location::Standard,
            modifiers,
            text: Some("0".into()),
            repeat: false,
        })
    };
    let mut rig = typed("Address", "10", false);
    let id = id_of(&walked(&mut rig, None), "Address");
    walked(&mut rig, Some(Do::Focus(id)));
    assert!(!rig.send(press(Modifiers::COMMAND)).1, "left for the app");
    assert!(rig.msgs.is_empty());
    assert!(rig.send(press(Modifiers::empty())).1);
    assert_eq!(rig.msgs, [3], "a plain 0 is typed");
}

/// A field that holds `typed` (or nothing), with `above` printed above it, wrapped as the app wraps its fields.
fn typed<'a>(above: &'a str, typed: &str, secure: bool) -> Rig<'a, u8> {
    let input = iced::widget::text_input("hint", typed).secure(secure);
    let wrap = if secure { kit::secret } else { kit::field };
    let page: Element<'a, u8> = column![text(above), wrap(input, typed, |t: String| t.len() as u8)].into();
    Rig::new(page, Size::new(300.0, 400.0))
}

#[test]
fn an_empty_field_reads_as_empty_with_its_hint_and_a_typed_one_reads_what_was_typed() {
    let items = walked(&mut typed("Address", "", false), None);
    assert_eq!(items[0].value.as_deref(), Some(""), "the placeholder is not a value");
    assert_eq!(items[0].placeholder.as_deref(), Some("hint"));
    let node = tree(&items, 1.0)
        .nodes
        .into_iter()
        .find(|(_, n)| n.label() == Some("Address"))
        .unwrap()
        .1;
    assert_eq!((node.value(), node.placeholder()), (Some(""), Some("hint")));
    let items = walked(&mut typed("Address", "10.0.0.1", false), None);
    assert_eq!(
        (items[0].value.as_deref(), items[0].placeholder.as_deref()),
        (Some("10.0.0.1"), None)
    );
    let items = walked(&mut typed("Password", "hunter2", true), None);
    assert_eq!(
        items[0].value.as_deref(),
        Some("\u{2022}".repeat(7).as_str()),
        "still masked"
    );
    let role = |items: &[Item]| {
        tree(items, 1.0)
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Password"))
            .map(|(_, n)| n.role())
    };
    assert_eq!(role(&items), Some(Role::PasswordInput), "a password field says so");
    let items = walked(&mut typed("Password", "", true), None);
    assert_eq!(role(&items), Some(Role::PasswordInput), "empty too");
    assert_eq!(items[0].placeholder.as_deref(), Some("hint"));
    let input = |v| iced::widget::text_input("hint", v);
    let page: Element<'_, u8> = column![kit::secret(input("x").secure(true), "x", |_| 1), input("y")].into();
    let items = walked(&mut Rig::new(page, Size::new(300.0, 400.0)), None);
    assert_eq!(
        items.iter().map(|i| i.secret).collect::<Vec<_>>(),
        [true, false],
        "only the field inside is secret, not a bare one after it"
    );
}

#[test]
fn a_field_takes_only_a_label_that_sits_just_above_or_left_of_it() {
    let r = |x, y, w, h| Rectangle::new(iced::Point::new(x, y), iced::Size::new(w, h));
    let field = r(10.0, 100.0, 100.0, 30.0);
    assert!(labels(r(10.0, 80.0, 60.0, 16.0), field), "above");
    assert!(labels(r(0.0, 105.0, 8.0, 16.0), field), "left");
    assert!(!labels(r(10.0, 20.0, 60.0, 16.0), field), "far above");
    assert!(!labels(r(300.0, 80.0, 60.0, 16.0), field), "above but elsewhere");
    assert!(!labels(r(10.0, 140.0, 60.0, 16.0), field), "below");
    let page: Element<'_, u8> = column![
        text("A paragraph."),
        iced::widget::space().height(60),
        iced::widget::text_input("hint", "x").on_input(|_| 1),
    ]
    .into();
    let items = walked(&mut Rig::new(page, Size::new(300.0, 400.0)), None);
    let seen: Vec<_> = items.iter().map(|i| (i.kind, i.label.as_str())).collect();
    assert_eq!(
        seen,
        [(Kind::Text, "A paragraph."), (Kind::Field, "")],
        "kept, not stolen"
    );
}

#[test]
fn a_heading_is_level_one_and_a_title_in_a_status_line_is_also_said() {
    let mut live = item(Kind::Heading, "Something went wrong");
    live.live = true;
    let update = tree(&[item(Kind::Heading, "Pair a device"), live], 1.0);
    let node = |i: usize| &update.nodes[i].1;
    for i in 0..2 {
        assert_eq!((node(i).role(), node(i).level()), (Role::Heading, Some(1)));
    }
    assert_ne!(
        node(0).live(),
        Some(accesskit::Live::Polite),
        "a plain title is not live"
    );
    assert_eq!(node(1).live(), Some(accesskit::Live::Polite));
}

#[test]
fn a_headings_level_reaches_the_reader() {
    let mut sub = item(Kind::Heading, "Your desk");
    sub.level = 2;
    let update = tree(&[sub], 1.0);
    assert_eq!(update.nodes[0].1.level(), Some(2));
}

#[test]
fn the_window_is_placed_in_physical_pixels_or_not_at_all() {
    let size = Size::new(400.0, 300.0);
    assert_eq!(
        window_bounds(Some(iced::Point::new(10.0, 20.0)), size, 2.0, 1.0),
        Some(Rect::new(20.0, 40.0, 820.0, 640.0)),
        "logical times the scale, as the tree"
    );
    assert_eq!(
        window_bounds(Some(iced::Point::new(10.0, 20.0)), size, 2.0, 1.5),
        Some(Rect::new(20.0, 40.0, 1220.0, 940.0)),
        "an enlarged page has larger points, but the window stays where it is"
    );
    assert_eq!(
        window_bounds(None, size, 2.0, 1.0),
        None,
        "Wayland keeps the position to itself"
    );
}

#[test]
fn a_custom_operation_state_the_walk_does_not_know_is_left_alone() {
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
    Operation::<Vec<Item>>::custom(&mut walk, None, Rectangle::default(), &mut 5_u8);
    assert!(walk.items.is_empty());
}
