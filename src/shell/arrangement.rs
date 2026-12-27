//! A small picture of the screens. The user drags the external display to its place.

use iced::widget::canvas::{self, Action, Frame, Geometry, Path, Stroke, Text};
use iced::{
    Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Vector, alignment, mouse,
};

use crate::projection::Position;
use crate::theme::Theme;

const HEIGHT: f32 = 190.0;
const RADIUS: f32 = 6.0;
const MARGIN: f32 = 4.0;

/// The sizes of the screens, and the place of the external display.
#[derive(Debug, Clone, PartialEq)]
pub struct Arrangement {
    pub laptop: (i32, i32),
    pub external: (i32, i32),
    pub position: Position,
    pub name: String,
}

struct Picture<Message> {
    arrangement: Arrangement,
    theme: Theme,
    place: fn(Position) -> Message,
}

/// The distance from the pointer to the corner of the display, and the pointer.
type Drag = Option<(Vector, Point)>;

pub fn view<'a, Message: 'a>(
    arrangement: Arrangement,
    theme: Theme,
    place: fn(Position) -> Message,
) -> Element<'a, Message> {
    canvas::Canvas::new(Picture {
        arrangement,
        theme,
        place,
    })
    .width(Length::Fill)
    .height(HEIGHT)
    .into()
}

fn size((width, height): (i32, i32), factor: f32) -> Size {
    Size::new(width as f32 * factor, height as f32 * factor)
}

impl Arrangement {
    /// The size of a pixel of the screens. The external display has space on each side.
    fn factor(&self, bounds: Size) -> f32 {
        let (laptop, external) = (size(self.laptop, 1.0), size(self.external, 1.0));
        let width = (bounds.width - MARGIN) / (laptop.width + 2.0 * external.width);
        width.min((bounds.height - MARGIN) / (laptop.height + 2.0 * external.height))
    }

    fn laptop(&self, bounds: Size) -> Rectangle {
        let size = size(self.laptop, self.factor(bounds));
        let corner = Point::new(
            (bounds.width - size.width) / 2.0,
            (bounds.height - size.height) / 2.0,
        );
        Rectangle::new(corner, size)
    }

    fn external(&self, bounds: Size, position: Position) -> Rectangle {
        let factor = self.factor(bounds);
        let (x, y) = position.corner(self.laptop, self.external);
        let corner = self.laptop(bounds).position();
        let corner = corner + Vector::new(x as f32 * factor, y as f32 * factor);
        Rectangle::new(corner, size(self.external, factor))
    }

    /// The nearest possible place for a display that the user drags to this corner.
    fn nearest(&self, bounds: Size, corner: Point) -> Position {
        let distance = (corner - self.laptop(bounds).position()) * (1.0 / self.factor(bounds));
        let corner = (distance.x.round() as i32, distance.y.round() as i32);
        Position::nearest(self.laptop, self.external, corner)
    }
}

impl<Message> canvas::Program<Message> for Picture<Message> {
    type State = Drag;

    fn update(
        &self,
        drag: &mut Drag,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        let Event::Mouse(event) = event else {
            return None;
        };
        let area = bounds.size();
        let display = self.arrangement.external(area, self.arrangement.position);
        match event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let pointer = cursor.position_in(bounds)?;
                if !display.contains(pointer) {
                    return None;
                }
                *drag = Some((display.position() - pointer, pointer));
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::CursorMoved { .. } => {
                let (_, pointer) = drag.as_mut()?;
                *pointer = cursor.position_from(bounds.position())?;
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                let (distance, pointer) = drag.take()?;
                let position = self.arrangement.nearest(area, pointer + distance);
                if position == self.arrangement.position {
                    return Some(Action::request_redraw().and_capture());
                }
                Some(Action::publish((self.place)(position)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        drag: &Drag,
        renderer: &Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let area = bounds.size();
        let mut screen = |place: Rectangle, name: &str, color: Color, alpha: f32| {
            // The lines of two screens do not cover each other.
            let place = place.shrink(1.0);
            let path = Path::rounded_rectangle(place.position(), place.size(), RADIUS.into());
            frame.fill(&path, color.scale_alpha(alpha));
            frame.stroke(&path, Stroke::default().with_color(color).with_width(1.5));
            if name.is_empty() {
                return;
            }
            // A letter is approximately half as wide as it is high.
            let letters = (place.width / 6.5) as usize;
            let name = match name.chars().count() > letters {
                true => {
                    name.chars()
                        .take(letters.saturating_sub(1))
                        .collect::<String>()
                        + "…"
                }
                false => name.to_owned(),
            };
            frame.fill_text(Text {
                content: name,
                position: place.center(),
                color: self.theme.text,
                size: 12.0.into(),
                align_x: alignment::Horizontal::Center.into(),
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
        };
        let (primary, dim) = (self.theme.primary, self.theme.text.scale_alpha(0.6));
        screen(self.arrangement.laptop(area), "Laptop", dim, 0.1);
        let mut place = self.arrangement.external(area, self.arrangement.position);
        if let Some((distance, pointer)) = *drag {
            let corner = pointer + distance;
            let next = self.arrangement.nearest(area, corner);
            screen(self.arrangement.external(area, next), "", primary, 0.1);
            place = Rectangle::new(corner, place.size());
        }
        screen(place, &self.arrangement.name, primary, 0.25);
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        drag: &Drag,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let display = self
            .arrangement
            .external(bounds.size(), self.arrangement.position);
        let pointer = cursor.position_in(bounds);
        match drag {
            Some(_) => mouse::Interaction::Grabbing,
            None if pointer.is_some_and(|pointer| display.contains(pointer)) => {
                mouse::Interaction::Grab
            }
            None => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::Side;

    #[test]
    fn a_drag_gives_the_place_on_the_screens() {
        let arrangement = Arrangement {
            laptop: (1500, 1000),
            external: (1920, 1080),
            position: Position {
                side: Side::Right,
                offset: 0,
            },
            name: "Projector".into(),
        };
        let bounds = Size::new(380.0, HEIGHT);
        for side in Side::ALL {
            let position = Position { side, offset: 0 };
            let place = arrangement.external(bounds, position);
            assert!(place.x >= 0.0 && place.y >= 0.0, "{side:?}");
            assert!(place.x + place.width <= bounds.width, "{side:?}");
            assert!(place.y + place.height <= bounds.height, "{side:?}");
            // A small movement does not change the place.
            let corner = place.position() + Vector::new(2.0, -2.0);
            assert_eq!(arrangement.nearest(bounds, corner), position);
        }
    }
}
