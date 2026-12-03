// SPDX-License-Identifier: AGPL-3.0-only
//! A column whose rows keep their state (keyboard focus, hover) with the device they show.
//!
//! iced's own `keyed_column` matches old and new rows correctly only for a removal or an insert at the
//! front: on an append, or an insert in the middle, the state of one row lands on its neighbour and the
//! focus ring moves to another computer. This one hands each row the old state of the same key.

use iced::Renderer;
use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::widget::Column;
use iced::{Element, Event, Length, Rectangle, Size, Theme, Vector};

/// The keys the rows had at the last diff, in order.
struct Keys<K>(Vec<K>);

/// A column of rows, each under a key; see the module docs.
struct Keyed<'a, K, M> {
    /// The keys of the rows, in order.
    keys: Vec<K>,
    /// The plain column the rows are laid out and drawn by.
    column: Element<'a, M, Theme, Renderer>,
}

/// A column of `rows`, `spacing` apart, whose rows keep their state by key. Keys need not all differ:
/// a repeated key takes the old state of its first match once and a fresh one after that.
pub fn keyed_column<'a, K: PartialEq + Clone + 'static, M: 'a>(
    rows: impl IntoIterator<Item = (K, Element<'a, M, Theme, Renderer>)>,
    spacing: f32,
) -> Element<'a, M, Theme, Renderer> {
    let (keys, rows): (Vec<K>, Vec<_>) = rows.into_iter().unzip();
    let column = Column::with_children(rows).spacing(spacing).into();
    Element::new(Keyed { keys, column })
}

impl<K: PartialEq + Clone + 'static, M> Widget<M, Theme, Renderer> for Keyed<'_, K, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Keys<K>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Keys(self.keys.clone()))
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.column)]
    }

    fn diff(&self, tree: &mut Tree) {
        let old = std::mem::replace(&mut tree.state.downcast_mut::<Keys<K>>().0, self.keys.clone());
        let column = &mut tree.children[0];
        let mut had: Vec<Option<Tree>> = std::mem::take(&mut column.children).into_iter().map(Some).collect();
        // A key not seen before gets an empty tree, which the column's own diff then builds afresh.
        column.children = self
            .keys
            .iter()
            .map(|k| {
                old.iter()
                    .position(|o| o == k)
                    .and_then(|i| had.get_mut(i)?.take())
                    .unwrap_or_else(Tree::empty)
            })
            .collect();
        self.column.as_widget().diff(column);
    }

    fn size(&self) -> Size<Length> {
        self.column.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.column
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, op: &mut dyn Operation) {
        self.column
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, op);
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
        self.column.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.column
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
        self.column
            .as_widget()
            .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.column
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests;
