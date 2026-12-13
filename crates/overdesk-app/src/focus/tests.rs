use super::*;
use crate::motion::Fx;
use crate::motion::tests::Rig;
use iced::advanced::widget::operation::{black_box, focusable};
use iced::widget::{column, container, scrollable, space};
use iced::{Element, Length, Size};

#[test]
fn the_page_scrolls_only_as_far_as_the_focused_control_needs() {
    let page = Rectangle::new(iced::Point::new(0.0, 100.0), iced::Size::new(600.0, 400.0));
    let at = |y: f32| Rectangle::new(iced::Point::new(0.0, y), iced::Size::new(100.0, 40.0));
    assert_eq!(offset_to_show(page, 0.0, at(300.0)), None, "already in view");
    assert_eq!(
        offset_to_show(page, 0.0, at(560.0)),
        Some(116.0),
        "below: its bottom plus the margin"
    );
    assert_eq!(
        offset_to_show(page, 500.0, at(300.0)),
        Some(184.0),
        "above: its top minus the margin"
    );
    assert_eq!(offset_to_show(page, 50.0, at(100.0)), Some(0.0), "never before the top");
    assert_eq!(
        offset_to_show(
            page,
            0.0,
            Rectangle {
                height: 900.0,
                ..at(300.0)
            }
        ),
        Some(184.0),
        "a control taller than the page shows its top"
    );
}

/// A 200 by 200 window whose page holds `above` pixels of nothing, then a control, then more.
fn page<'a>(above: f32, id: &'static str) -> Rig<'a, ()> {
    let control = Fx::new(container(space().width(50).height(20))).activate(|| ());
    let body: Element<'a, ()> = column![space().width(Length::Fill).height(above), control, space().height(600)].into();
    Rig::new(scrollable(body).id(id), Size::new(200.0, 200.0))
}

/// Where the page must scroll for the focused control, as the Tab handling works it out.
fn reveal(rig: &mut Rig<'_, ()>) -> Option<f32> {
    let mut op = Reveal { page: None, to: None };
    rig.el.as_widget_mut().operate(
        &mut rig.tree,
        iced::advanced::layout::Layout::new(&rig.node),
        &rig.r,
        &mut black_box(&mut op),
    );
    op.to
}

#[test]
fn tab_scrolls_a_control_below_the_fold_into_view_and_leaves_one_in_view() {
    let mut far = page(500.0, PAGE);
    assert_eq!(reveal(&mut far), None, "nothing has the focus yet");
    far.run(focusable::focus_next());
    // Control at y 500..520 in a page 200 tall: its bottom plus the margin, minus the page.
    assert_eq!(reveal(&mut far), Some(500.0 + 20.0 + MARGIN - 200.0));

    let mut near = page(40.0, PAGE);
    near.run(focusable::focus_next());
    assert_eq!(reveal(&mut near), None, "already in view");

    let mut other = page(500.0, "not the page");
    other.run(focusable::focus_next());
    assert_eq!(reveal(&mut other), None, "only the page scrolls");
}

#[test]
fn the_operation_reports_where_to_scroll_when_it_ends() {
    let end = Reveal {
        page: None,
        to: Some(42.0),
    }
    .finish();
    assert!(matches!(end, Outcome::Some(Some(y)) if y == 42.0));
}

#[test]
fn scrolling_is_a_task_only_when_there_is_somewhere_to_go() {
    assert_eq!(scroll(None).units(), 0);
    assert_eq!(scroll(Some(30.0)).units(), 1);
    assert_eq!(to("name").units(), 2, "the focus, then its reveal");
    assert!(
        step(false).units() >= 2 && step(true).units() >= 2,
        "move the focus, then reveal it"
    );
}

#[test]
fn the_focus_search_visits_what_is_inside_a_container() {
    let mut visited = false;
    AnyFocused(false).traverse(&mut |_| visited = true);
    assert!(visited, "it hands itself to the container's children");
}
