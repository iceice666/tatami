//! Windows with a free position, in front of the row of tiles.
//!
//! The rules for the positions come from niri 26.04 (`layout/floating.rs`). Copyright: Ivan
//! Molodetskikh and the niri contributors, GPL-3.0-or-later.

use std::time::Duration;

use super::monitor::Rect;
use super::motion::Motion;
use super::workspace::{Side, Tile};

/// One key press moves a window this far.
pub const STEP: f64 = 50.0;
/// This much of a window is always on the screen, so the user can take it back.
const VISIBLE: f64 = 75.0;
const MIN_SIZE: f64 = 50.0;

#[derive(Debug, Clone)]
pub struct Float<W> {
    pub window: W,
    /// The place in the workspace, with the size that the app drew last.
    pub rect: Rect,
    /// The size that the app must draw next.
    pub ask: Option<(f64, f64)>,
    /// The point of the window that stays when the size changes, as parts of the size.
    pub anchor: (f64, f64),
    /// The distance from the place, while the window moves there.
    pub offset: Motion,
    pub lift: Motion,
    /// How far the window is open, from 0 to 1.
    pub opening: Motion,
    /// How much wider and higher the user sees the window, after it was a tile.
    pub extra: (Motion, Motion),
}

impl<W> Float<W> {
    pub fn new(window: W, rect: Rect) -> Self {
        Self {
            window,
            rect,
            ask: None,
            anchor: (0.0, 0.0),
            offset: Motion::Rest(0.0),
            lift: Motion::Rest(0.0),
            opening: Motion::Rest(1.0),
            extra: (Motion::Rest(0.0), Motion::Rest(0.0)),
        }
    }

    /// Asks the app for a new size.
    pub fn resize(&mut self, (width, height): (f64, f64), anchor: (f64, f64)) {
        self.ask = Some((width.max(MIN_SIZE).round(), height.max(MIN_SIZE).round()));
        self.anchor = anchor;
    }

    /// The app drew this size. `is_answer` is false if the app does not know the last size yet.
    /// Returns whether the size is different from before.
    pub fn drew(&mut self, (width, height): (f64, f64), is_answer: bool) -> bool {
        if is_answer {
            self.ask = None;
        }
        let rect = &mut self.rect;
        if (rect.width, rect.height) == (width, height) {
            return false;
        }
        rect.x += (rect.width - width) * self.anchor.0;
        rect.y += (rect.height - height) * self.anchor.1;
        (rect.width, rect.height) = (width, height);
        true
    }

    /// Goes to a new place from the place where the user sees the window.
    pub fn go_to(&mut self, (x, y): (f64, f64), now: Duration) {
        let (left, top) = self.position(now);
        (self.rect.x, self.rect.y) = (x, y);
        self.come_from((left, top), now);
    }

    /// Moves to the current place from a different one.
    pub fn come_from(&mut self, (x, y): (f64, f64), now: Duration) {
        self.offset = Motion::from_to(x - self.rect.x, 0.0, 0.0, now);
        self.lift = Motion::from_to(y - self.rect.y, 0.0, 0.0, now);
    }

    /// The position where the user sees the window.
    pub fn position(&self, now: Duration) -> (f64, f64) {
        (
            self.rect.x + self.offset.value(now),
            self.rect.y + self.lift.value(now),
        )
    }

    fn center(&self) -> f64 {
        self.rect.x + self.rect.width / 2.0
    }
}

/// The place in the center of a different window, or of the free space.
pub fn centered(other: &Rect, (width, height): (f64, f64)) -> Rect {
    Rect {
        x: other.x + ((other.width - width) / 2.0).round(),
        y: other.y + ((other.height - height) / 2.0).round(),
        width,
        height,
    }
}

/// Moves a window completely into the area. A window that is too large starts at the corner.
pub fn inside(area: &Rect, rect: Rect) -> Rect {
    let x = rect.x.min(area.x + area.width - rect.width).max(area.x);
    let y = rect.y.min(area.y + area.height - rect.height).max(area.y);
    Rect { x, y, ..rect }
}

/// Keeps a part of the window visible, and its top below the bar.
pub fn reachable(area: &Rect, rect: Rect) -> Rect {
    let part = VISIBLE.min(rect.width);
    let x = rect
        .x
        .min(area.x + area.width - part)
        .max(area.x + part - rect.width);
    let y = rect.y.min(area.y + area.height - part).max(area.y);
    Rect { x, y, ..rect }
}

/// The nearest window on this side.
pub fn next<W: PartialEq>(floats: &[Float<W>], from: &W, side: Side) -> Option<usize> {
    let from = floats.iter().find(|float| float.window == *from)?.center();
    let distance = |float: &Float<W>| match side {
        Side::Left => from - float.center(),
        Side::Right => float.center() - from,
    };
    let floats = floats.iter().map(distance).enumerate();
    let floats = floats.filter(|(_, distance)| *distance > 0.0);
    let nearest = floats.min_by(|(_, a), (_, b)| a.total_cmp(b));
    nearest.map(|(index, _)| index)
}

/// A window that is not in a workspace now.
#[derive(Debug)]
pub enum Item<W> {
    Tile(Tile<W>),
    Float(Float<W>),
}

impl<W> Item<W> {
    pub fn window(&self) -> &W {
        match self {
            Self::Tile(tile) => &tile.window,
            Self::Float(float) => &float.window,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0.0,
        y: 40.0,
        width: 1000.0,
        height: 600.0,
    };

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_window_stays_reachable() {
        assert_eq!(
            centered(&AREA, (400.0, 200.0)),
            rect(300., 240., 400., 200.)
        );
        let large = inside(&AREA, centered(&AREA, (400.0, 900.0)));
        assert_eq!(large, rect(300., 40., 400., 900.));
        let far = rect(5000.0, 5000.0, 400.0, 200.0);
        assert_eq!(inside(&AREA, far), rect(600.0, 440.0, 400.0, 200.0));
        assert_eq!(reachable(&AREA, far), rect(925.0, 565.0, 400.0, 200.0));
        let near = rect(-5000.0, -5000.0, 400.0, 200.0);
        assert_eq!(reachable(&AREA, near), rect(-325.0, 40.0, 400.0, 200.0));
    }

    #[test]
    fn the_anchor_stays_when_the_size_changes() {
        let mut float = Float::new(1, rect(100.0, 100.0, 400.0, 200.0));
        // The user holds the left edge, so the right edge stays.
        float.resize((500.0, 200.0), (1.0, 0.0));
        assert!(!float.drew((400.0, 200.0), false));
        assert_eq!(float.ask, Some((500.0, 200.0)));
        assert!(float.drew((498.0, 200.0), true));
        assert_eq!(float.rect, rect(2.0, 100.0, 498.0, 200.0));
        assert_eq!(float.ask, None);
    }
}
