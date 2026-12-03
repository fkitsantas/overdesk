use super::*;
use crate::motion::Fx;
use crate::motion::tests::Rig;
use iced::advanced::widget::operation::focusable;
use iced::keyboard;
use iced::widget::Id;
use iced::widget::{container, space};

/// The page of `(key, tag)` rows: a row's Enter sends and its id carries its tag, so repeated keys stay told apart.
fn tagged<'a>(rows: &[(u8, u8)]) -> Element<'a, u8, Theme, Renderer> {
    keyed_column(
        rows.iter().map(|&(k, tag)| {
            let row = Fx::new(container(space().width(40).height(20)))
                .activate(move || tag)
                .id(format!("go:{tag}"));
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
    let pair = |keys: &[u8]| keys.iter().map(|&k| (k, k)).collect::<Vec<_>>();
    focus_after_rows(&pair(before), &pair(after), from)
}

/// [`focus_after`] for `(key, tag)` rows, the focus put on the row tagged `from`.
fn focus_after_rows(before: &[(u8, u8)], after: &[(u8, u8)], from: u8) -> Option<u8> {
    let size = Size::new(100.0, 400.0);
    let mut rig = Rig::new(tagged(before), size);
    rig.run(focusable::focus(Id::from(format!("go:{from}"))));
    rig.el = tagged(after);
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

#[test]
fn focus_follows_its_device_when_the_list_is_reordered() {
    // A positional column would hand the focus to whichever device now stands in the old place.
    assert_eq!(focus_after(&[1, 2, 3], &[3, 2, 1], 1), Some(1), "reversed");
    assert_eq!(focus_after(&[1, 2], &[2, 1], 2), Some(2), "swapped");
}

#[test]
fn repeated_keys_share_the_old_state_one_row_each_and_the_rest_start_fresh() {
    // Rows are (key, tag): two rows under key 7.
    assert_eq!(
        focus_after_rows(&[(7, 1), (8, 2)], &[(8, 2), (7, 1), (7, 3)], 1),
        Some(1),
        "the first of a repeated key keeps the old state, wherever it moved"
    );
    assert_eq!(
        focus_after_rows(&[(7, 1), (7, 2)], &[(7, 1), (7, 2)], 2),
        None,
        "the second of a repeated key had no state of its own to carry"
    );
}
