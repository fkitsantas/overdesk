use super::*;
use crate::motion::Fx;
use crate::motion::tests::Rig;
use iced::advanced::widget::operation::focusable;
use iced::keyboard;
use iced::widget::Id;
use iced::widget::{container, space};

/// The page of devices `keys`: each a focusable control whose Enter sends its own key and which is named by it.
fn page<'a>(keys: &[u8]) -> Element<'a, u8, Theme, Renderer> {
    keyed_column(
        keys.iter().map(|&k| {
            let row = Fx::new(container(space().width(40).height(20)))
                .activate(move || k)
                .id(format!("go:{k}"));
            (k, row.into())
        }),
        10.0,
    )
}

/// What Enter sends now: the device that has the keyboard focus.
fn enter(rig: &mut Rig<'_, u8>) -> Option<u8> {
    rig.msgs.clear();
    let event = Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Named(keyboard::key::Named::Enter),
        modified_key: keyboard::Key::Named(keyboard::key::Named::Enter),
        physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    });
    rig.send(event);
    rig.msgs.first().copied()
}

/// Focuses device `from` in the page of `before`, swaps in the page of `after`, and says who has the focus.
fn focus_after(before: &[u8], after: &[u8], from: u8) -> Option<u8> {
    let size = Size::new(100.0, 400.0);
    let mut rig = Rig::new(page(before), size);
    rig.run(focusable::focus(Id::from(format!("go:{from}"))));
    rig.el = page(after);
    rig.tree.diff(&rig.el);
    rig.node = rig
        .el
        .as_widget_mut()
        .layout(&mut rig.tree, &rig.r, &layout::Limits::new(Size::ZERO, size));
    enter(&mut rig)
}

#[test]
fn focus_stays_with_its_device_when_the_list_grows_or_shrinks() {
    assert_eq!(focus_after(&[1, 2], &[1, 2, 3], 1), Some(1), "append");
    assert_eq!(focus_after(&[1, 2], &[1, 2, 3], 2), Some(2), "append, last focused");
    assert_eq!(focus_after(&[1, 3], &[1, 2, 3], 3), Some(3), "insert in the middle");
    assert_eq!(
        focus_after(&[1, 3], &[1, 2, 3], 1),
        Some(1),
        "insert in the middle, first focused"
    );
    assert_eq!(focus_after(&[2, 3], &[1, 2, 3], 2), Some(2), "insert at the front");
    assert_eq!(focus_after(&[1, 2, 3], &[1, 3], 3), Some(3), "removal");
    assert_eq!(focus_after(&[1, 2, 3], &[1, 2], 2), Some(2), "removal at the end");
    assert_eq!(
        focus_after(&[1, 2], &[2], 1),
        None,
        "the focused device left: nothing is focused"
    );
}
