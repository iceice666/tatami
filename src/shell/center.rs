//! A row with three parts. The middle part is in the center of the row, if there is space.

use iced::advanced::layout::{Layout, Limits, Node};
use iced::advanced::renderer::{Renderer as _, Style};
use iced::advanced::widget::{Operation, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, mouse};

/// A middle part that is less wide has no useful text, so it is not visible.
const MIN_MIDDLE: f32 = 100.0;

/// The right part gets its width first, then the left part, and then the middle part.
pub struct Center<'a, Message> {
    pub left: Element<'a, Message>,
    pub middle: Element<'a, Message>,
    pub right: Element<'a, Message>,
    pub spacing: f32,
}

impl<'a, Message> Center<'a, Message> {
    fn parts(&self) -> [&Element<'a, Message>; 3] {
        [&self.left, &self.middle, &self.right]
    }

    fn parts_mut(&mut self) -> [&mut Element<'a, Message>; 3] {
        [&mut self.left, &mut self.middle, &mut self.right]
    }
}

/// The positions of the middle part and the right part, and the visible width of the left part.
#[derive(Debug, PartialEq)]
struct Places {
    left_width: f32,
    /// `None` if there is no space.
    middle: Option<f32>,
    right: f32,
}

/// The largest width of the middle part.
fn middle_space(total: f32, left: f32, right: f32, spacing: f32) -> f32 {
    (total - left - right - 2.0 * spacing).max(0.0)
}

fn places(total: f32, [left, middle, right]: [f32; 3], spacing: f32) -> Places {
    let right = (total - right).max(0.0);
    let start = left + spacing;
    let end = right - spacing - middle;
    let is_visible = middle > 0.0 && start <= end;
    Places {
        left_width: left.min((right - spacing).max(0.0)),
        middle: is_visible.then(|| ((total - middle) / 2.0).clamp(start, end)),
        right,
    }
}

impl<Message> Widget<Message, Theme, Renderer> for Center<'_, Message> {
    fn children(&self) -> Vec<Tree> {
        self.parts().map(Tree::new).into()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.parts());
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        let size = limits.max();
        let spacing = self.spacing;
        let mut trees = tree.children.iter_mut();
        let layout = |part: &mut Element<'_, Message>, tree: Option<&mut Tree>, width| {
            let limits = Limits::new(Size::ZERO, Size::new(width, size.height));
            let tree = tree.expect("each part has a tree");
            part.as_widget_mut().layout(tree, renderer, &limits)
        };
        // The left part can be wider than the bar. The rest of it is not visible.
        let left = layout(&mut self.left, trees.next(), f32::INFINITY);
        let middle_tree = trees.next();
        let right = layout(&mut self.right, trees.next(), size.width);
        let widths = [left.size().width, right.size().width];
        let space = middle_space(size.width, widths[0], widths[1], spacing);
        let middle = layout(&mut self.middle, middle_tree, space.max(MIN_MIDDLE));
        let places = places(
            size.width,
            [widths[0], middle.size().width, widths[1]],
            spacing,
        );
        // A part that is not visible is outside the bar.
        let middle_place = places.middle.unwrap_or(-2.0 * size.width - MIN_MIDDLE);
        let left_size = Size::new(places.left_width, size.height);
        Node::with_children(
            size,
            vec![
                Node::with_children(left_size, vec![left]),
                middle.move_to(Point::new(middle_place, 0.0)),
                right.move_to(Point::new(places.right, 0.0)),
            ],
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.traverse(&mut |operation| {
            let parts = self.parts_mut().into_iter().zip(&mut tree.children);
            for ((part, tree), layout) in parts.zip(part_layouts(layout)) {
                part.as_widget_mut()
                    .operate(tree, layout, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let cursors = cursors(layout, cursor);
        let parts = self.parts_mut().into_iter().zip(&mut tree.children);
        for (((part, tree), layout), cursor) in parts.zip(part_layouts(layout)).zip(cursors) {
            part.as_widget_mut().update(
                tree, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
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
        let parts = self.parts().into_iter().zip(&tree.children);
        parts
            .zip(part_layouts(layout))
            .zip(cursors(layout, cursor))
            .map(|(((part, tree), layout), cursor)| {
                part.as_widget()
                    .mouse_interaction(tree, layout, cursor, viewport, renderer)
            })
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let parts = self.parts().into_iter().zip(&tree.children);
        let parts = parts.zip(part_layouts(layout)).zip(cursors(layout, cursor));
        for ((((part, tree), content), cursor), slot) in parts.zip(layout.children()) {
            let Some(clip) = slot.bounds().intersection(viewport) else {
                continue;
            };
            renderer.with_layer(clip, |renderer| {
                part.as_widget()
                    .draw(tree, renderer, theme, style, content, cursor, &clip);
            });
        }
    }
}

/// The left part has its full size inside a node with the visible size.
fn part_layouts(layout: Layout<'_>) -> impl Iterator<Item = Layout<'_>> {
    layout.children().enumerate().map(|(index, slot)| {
        let content = (index == 0).then(|| slot.children().next()).flatten();
        content.unwrap_or(slot)
    })
}

/// The mouse has no effect on the parts that are not visible.
fn cursors(layout: Layout<'_>, cursor: mouse::Cursor) -> impl Iterator<Item = mouse::Cursor> {
    layout.children().map(move |slot| {
        if cursor.is_over(slot.bounds()) {
            cursor
        } else {
            mouse::Cursor::Unavailable
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_part_moves_only_if_necessary() {
        let middle = |left, middle| places(1000.0, [left, middle, 300.0], 10.0).middle;
        assert_eq!(middle(100.0, 200.0), Some(400.0));
        assert_eq!(middle(450.0, 200.0), Some(460.0));
        // The right part starts at 700.
        assert_eq!(middle(100.0, 500.0), Some(190.0));
        assert_eq!(middle(600.0, 200.0), None);
        assert_eq!(middle(100.0, 0.0), None);
    }

    #[test]
    fn the_right_part_is_always_visible() {
        let places = places(1000.0, [2000.0, 0.0, 300.0], 10.0);
        assert_eq!((places.left_width, places.right), (690.0, 700.0));
    }
}
