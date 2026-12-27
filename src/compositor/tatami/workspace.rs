//! The windows of one workspace: a row of tiles with the full height, a view that scrolls, and the
//! floating windows in front of them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::floating::{self, Float, Item};
use super::monitor::Rect;
use super::motion::Motion;

/// The space between the tiles, and around them.
pub const GAP: f64 = 10.0;
/// The width of a new window, as a part of the width of the output.
pub const DEFAULT_WIDTH: f64 = 0.5;
pub const MIN_WIDTH: f64 = 0.1;

#[derive(Debug, Clone)]
pub struct Tile<W> {
    pub window: W,
    /// A part of the width of the output, from `MIN_WIDTH` to 1.
    pub width: f64,
    /// The tile uses the full width now, and `width` is for later.
    pub is_full_width: bool,
    /// The distance from the place of the tile. It is not 0 while the tile moves to its place.
    pub offset: Motion,
    /// The same for the height, after the user drops the tile.
    pub lift: Motion,
    /// How far the window is open, from 0 to 1.
    pub opening: Motion,
    /// How much wider and higher the user sees the tile, while its size changes.
    pub extra: (Motion, Motion),
    /// The last place of the window when it was floating.
    pub floated: Option<Rect>,
    pub fullscreen: Option<Fullscreen>,
}

/// The window fills the output, also behind the bars. This is the way back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fullscreen {
    /// The distance from the tile to the view.
    pub view: f64,
    pub was_floating: bool,
}

impl<W> Tile<W> {
    pub fn new(window: W) -> Self {
        Self {
            window,
            width: DEFAULT_WIDTH,
            is_full_width: false,
            offset: Motion::Rest(0.0),
            lift: Motion::Rest(0.0),
            opening: Motion::Rest(1.0),
            extra: (Motion::Rest(0.0), Motion::Rest(0.0)),
            floated: None,
            fullscreen: None,
        }
    }

    /// The width that the user sees, as a part of the width of the output.
    pub fn part(&self) -> f64 {
        if self.is_full_width { 1.0 } else { self.width }
    }

    /// The width in pixels. Two tiles with a half of the width fill the output.
    pub fn pixels(&self, output_width: f64) -> f64 {
        if self.fullscreen.is_some() {
            return output_width;
        }
        ((output_width - GAP) * self.part() - GAP).max(1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// A position where the view can stop, and the tile that defines this position.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stop {
    view: f64,
    tile: usize,
}

#[derive(Debug)]
pub struct Workspace<W> {
    pub id: u64,
    /// The core finds the project from this name. The names are the same as in niri.
    pub name: Option<String>,
    /// The removed output that had this workspace. The workspace goes back when the output comes
    /// back.
    pub origin: Option<String>,
    /// The ID of an agent. The workspace shows the screen of this agent, and has no windows.
    pub agent: Option<u64>,
    pub tiles: Vec<Tile<W>>,
    /// The index of the focused tile. It is 0 if there are no tiles.
    pub focus: usize,
    /// The position of the left edge of the output. The first tile is at 0.
    pub view: Motion,
    /// The first one is in front of the others.
    pub floats: Vec<Float<W>>,
    /// The floating window with the focus. If there is none, the focused tile has it.
    pub float_focus: Option<W>,
    /// Whether the user worked with the floating windows after the tiles. A window that fills the
    /// screen hides them only if this is false.
    pub floats_in_front: bool,
    /// The distance from the place of the workspace in the overview, as a number of workspaces.
    pub shift: Motion,
}

impl<W: Clone + PartialEq> Workspace<W> {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            name: None,
            origin: None,
            agent: None,
            tiles: Vec::new(),
            focus: 0,
            view: Motion::Rest(-GAP),
            floats: Vec::new(),
            float_focus: None,
            floats_in_front: false,
            shift: Motion::Rest(0.0),
        }
    }

    /// Whether the workspace can go away.
    pub fn is_spare(&self) -> bool {
        self.is_empty() && self.name.is_none() && self.agent.is_none()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty() && self.floats.is_empty()
    }

    pub fn focused(&self) -> Option<&W> {
        let tile = || self.tiles.get(self.focus).map(|tile| &tile.window);
        self.float_focus.as_ref().or_else(tile)
    }

    pub fn has(&self, window: &W) -> bool {
        self.position(window).is_some() || self.float(window).is_some()
    }

    /// The index of a floating window.
    pub fn float(&self, window: &W) -> Option<usize> {
        self.floats.iter().position(|float| float.window == *window)
    }

    /// The floating window with the focus.
    pub fn focused_float(&mut self) -> Option<&mut Float<W>> {
        let index = self.float(self.float_focus.as_ref()?)?;
        self.floats.get_mut(index)
    }

    /// Adds a floating window in front of the others, and gives it the focus.
    pub fn insert_float(&mut self, float: Float<W>) {
        self.float_focus = Some(float.window.clone());
        self.floats_in_front = true;
        self.floats.insert(0, float);
    }

    /// Gives the focus to a floating window, and moves it to the front.
    pub fn focus_float(&mut self, index: usize) {
        let float = self.floats.remove(index);
        self.insert_float(float);
    }

    /// Keeps each dialog in front of its parent.
    pub fn raise_dialogs(&mut self, is_dialog_of: impl Fn(&W, &W) -> bool) {
        // Each step corrects one dialog. The limit is for apps with a circle of parents.
        for _ in 0..self.floats.len() {
            let covered = self.floats.iter().enumerate().find_map(|(index, parent)| {
                let mut behind = self.floats[index + 1..].iter();
                let dialog = behind.position(|float| is_dialog_of(&float.window, &parent.window));
                dialog.map(|dialog| (index, index + 1 + dialog))
            });
            let Some((parent, dialog)) = covered else {
                return;
            };
            let float = self.floats.remove(dialog);
            self.floats.insert(parent, float);
        }
    }

    /// Goes to the next floating window, if a floating window has the focus.
    pub fn focus_float_side(&mut self, side: Side) {
        let focused = self.float_focus.as_ref();
        let next = focused.and_then(|window| floating::next(&self.floats, window, side));
        if let Some(index) = next {
            self.focus_float(index);
        }
    }

    /// The focus goes from the floating windows to the tiles, or back.
    pub fn switch_focus(&mut self) {
        if self.float_focus.is_some() && !self.tiles.is_empty() {
            self.float_focus = None;
            self.floats_in_front = false;
        } else if !self.floats.is_empty() {
            self.focus_float(0);
        }
    }

    /// Removes a window. If it had the focus, the next floating window gets it.
    pub fn take(&mut self, window: &W, output_width: f64, now: Duration) -> Option<Item<W>> {
        let item = if let Some(index) = self.float(window) {
            Item::Float(self.floats.remove(index))
        } else {
            Item::Tile(self.remove(window, output_width, now)?)
        };
        if self.tiles.is_empty() || self.float_focus.as_ref() == Some(window) {
            let front = self.floats.first();
            self.float_focus = front.map(|float| float.window.clone());
        }
        Some(item)
    }

    /// Adds a window, and gives it the focus. A tile goes to the place `index`.
    pub fn give(&mut self, index: usize, item: Item<W>, output_width: f64, now: Duration) {
        match item {
            Item::Tile(tile) => self.insert(index, tile, output_width, now),
            Item::Float(float) => self.insert_float(float),
        }
    }

    pub fn position(&self, window: &W) -> Option<usize> {
        self.tiles.iter().position(|tile| tile.window == *window)
    }

    /// The place of a tile in the row, and its width.
    pub fn span(&self, index: usize, output_width: f64) -> (f64, f64) {
        let before = self.tiles[..index].iter();
        let start = before.map(|tile| tile.pixels(output_width) + GAP).sum();
        (start, self.tiles[index].pixels(output_width))
    }

    /// The position of a tile on the output.
    pub fn on_screen(&self, index: usize, output_width: f64, now: Duration) -> f64 {
        let (start, _) = self.span(index, output_width);
        start + self.tiles[index].offset.value(now) - self.view.value(now)
    }

    fn center(&self, index: usize, output_width: f64) -> f64 {
        let (start, width) = self.span(index, output_width);
        start - (output_width - width) / 2.0
    }

    fn fit_together(&self, first: usize, last: usize, output_width: f64) -> bool {
        let (start, _) = self.span(first, output_width);
        let (end, width) = self.span(last, output_width);
        // The numbers have small rounding errors.
        end + width - start + 2.0 * GAP <= output_width + 0.5
    }

    /// The views with the tile at the left edge and at the right edge of the output.
    fn edges(&self, index: usize, output_width: f64) -> (f64, f64) {
        let (start, width) = self.span(index, output_width);
        let padding = ((output_width - width) / 2.0).clamp(0.0, GAP);
        (start - padding, start + width + padding - output_width)
    }

    /// The view that shows the focused tile. If the tile and the last focused tile do not fit
    /// together, the focused tile is in the center. If not, the view moves as little as possible.
    fn view_for_focus(&self, last: Option<usize>, output_width: f64) -> f64 {
        if self.tiles.is_empty() {
            return -GAP;
        }
        let focus = self.focus;
        if let Some(last) = last.filter(|last| *last != focus && *last < self.tiles.len())
            && !self.fit_together(last.min(focus), last.max(focus), output_width)
        {
            return self.center(focus, output_width);
        }
        let (left, right) = self.edges(focus, output_width);
        let view = self.view.target().clamp(right, left);
        let (_, end) = self.edges(self.tiles.len() - 1, output_width);
        // There is no empty space next to the tiles if it is not necessary.
        view.clamp(right, left.min(end.max(-GAP)).max(right))
    }

    /// The positions where the view can stop after a swipe, from left to right.
    fn stops(&self, output_width: f64) -> Vec<Stop> {
        let count = self.tiles.len();
        let mut stops = Vec::new();
        for tile in 0..count {
            let (left, right) = self.edges(tile, output_width);
            let center = self.center(tile, output_width);
            let next_fits = tile + 1 == count || self.fit_together(tile, tile + 1, output_width);
            let last_fits = tile == 0 || self.fit_together(tile - 1, tile, output_width);
            stops.push((if next_fits { left } else { center }, tile, true));
            stops.push((if last_fits { right } else { center }, tile, false));
        }
        let first = stops.first().map_or(-GAP, |stop| stop.0);
        // If all tiles fit on the output, the view does not move.
        let end = stops.last().map_or(first, |stop| stop.0).max(first);
        let mut stops: Vec<_> = stops
            .into_iter()
            .filter(|(view, ..)| (first..=end).contains(view))
            .map(|(view, tile, _)| Stop { view, tile })
            .collect();
        stops.sort_by(|a, b| a.view.total_cmp(&b.view));
        stops
    }

    /// The first and the last position of the view.
    pub fn limits(&self, output_width: f64) -> (f64, f64) {
        let stops = self.stops(output_width);
        let view = |stop: Option<&Stop>| stop.map_or(-GAP, |stop| stop.view);
        (view(stops.first()), view(stops.last()))
    }

    /// Ends a swipe. `start` is the view at the start, and `end` is the view where the fingers
    /// would stop. The view goes to the nearest stop, and the focus goes to the last visible tile
    /// in the direction of the swipe.
    pub fn release(
        &mut self,
        (start, end): (f64, f64),
        velocity: f64,
        output_width: f64,
        now: Duration,
    ) {
        let stops = self.stops(output_width);
        let distance = |stop: &Stop| (stop.view - end).abs();
        let nearest = stops
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)));
        let Some(stop) = nearest.copied() else {
            self.view.release(-GAP, velocity, now);
            return;
        };
        let is_visible = |index: usize| {
            let (left, right) = self.edges(index, output_width);
            right - 0.5 <= stop.view && stop.view <= left + 0.5
        };
        if !is_visible(self.focus) {
            let mut visible = (0..self.tiles.len()).filter(|index| is_visible(*index));
            let tile = if end < start {
                visible.next()
            } else {
                visible.next_back()
            };
            self.focus = tile.unwrap_or(stop.tile);
        }
        self.view.release(stop.view, velocity, now);
    }

    /// Changes the tiles. The tiles go to their new places and widths from the ones that the user sees.
    pub fn rearrange<T>(
        &mut self,
        output_width: f64,
        now: Duration,
        change: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let places = |row: &Self| -> Vec<_> {
            let place = |index: usize| {
                let width = row.tiles[index].pixels(output_width);
                (row.on_screen(index, output_width, now), width)
            };
            (0..row.tiles.len()).map(place).collect()
        };
        let windows = self.tiles.iter().map(|tile| tile.window.clone());
        let mut old: Vec<_> = windows.zip(places(self)).collect();
        for (tile, (_, (_, width))) in self.tiles.iter().zip(&mut old) {
            *width += tile.extra.0.value(now);
        }
        let result = change(self);
        for tile in &mut self.tiles {
            tile.offset = Motion::Rest(0.0);
        }
        for (index, new) in places(self).into_iter().enumerate() {
            let tile = &mut self.tiles[index];
            if let Some((_, old)) = old.iter().find(|(window, _)| *window == tile.window) {
                tile.offset = Motion::from_to(old.0 - new.0, 0.0, 0.0, now);
                tile.extra.0 = Motion::from_to(old.1 - new.1, 0.0, 0.0, now);
            }
        }
        result
    }

    /// Moves the view so that the focused tile is visible. The fingers have priority.
    fn show_focus(&mut self, last: Option<usize>, output_width: f64) {
        if !matches!(self.view, Motion::Fingers(_)) {
            self.view = Motion::Rest(self.view_for_focus(last, output_width));
        }
    }

    /// Adds a tile, and gives it the focus.
    pub fn insert(&mut self, index: usize, tile: Tile<W>, output_width: f64, now: Duration) {
        self.rearrange(output_width, now, |row| {
            let last = (!row.tiles.is_empty()).then(|| {
                // The index after the new tile is in the row.
                row.focus + usize::from(row.focus >= index)
            });
            row.tiles.insert(index, tile);
            row.focus = index;
            row.float_focus = None;
            row.floats_in_front = false;
            row.show_focus(last, output_width);
        });
    }

    /// Adds a tile where the user dropped it. The view moves only if the tile is not visible.
    pub fn insert_here(&mut self, index: usize, tile: Tile<W>, output_width: f64, now: Duration) {
        self.rearrange(output_width, now, |row| {
            row.tiles.insert(index, tile);
            row.focus = index;
            row.float_focus = None;
            row.floats_in_front = false;
            row.show_focus(None, output_width);
        });
    }

    pub fn remove(&mut self, window: &W, output_width: f64, now: Duration) -> Option<Tile<W>> {
        let index = self.position(window)?;
        Some(self.rearrange(output_width, now, |row| {
            let tile = row.tiles.remove(index);
            if row.focus > index {
                row.focus -= 1;
            }
            row.focus = row.focus.min(row.tiles.len().saturating_sub(1));
            row.show_focus(None, output_width);
            tile
        }))
    }

    /// Exchanges the focused tile and the tile next to it.
    pub fn move_focused(&mut self, side: Side, output_width: f64, now: Duration) {
        let Some(other) = self.next_to_focus(side) else {
            return;
        };
        self.rearrange(output_width, now, |row| {
            row.tiles.swap(row.focus, other);
            let last = std::mem::replace(&mut row.focus, other);
            row.show_focus(Some(last), output_width);
        });
    }

    pub fn resize_focused(&mut self, width: f64, output_width: f64, now: Duration) {
        if let Some(tile) = self.tiles.get(self.focus) {
            let window = tile.window.clone();
            self.resize(&window, width, output_width, now);
        }
    }

    /// Changes the width of a tile. Returns whether the window is in this workspace.
    pub fn resize(&mut self, window: &W, width: f64, output_width: f64, now: Duration) -> bool {
        let Some(index) = self.position(window) else {
            return false;
        };
        self.rearrange(output_width, now, |row| {
            let tile = &mut row.tiles[index];
            if tile.fullscreen.is_none() {
                tile.width = width.clamp(MIN_WIDTH, 1.0);
                tile.is_full_width = false;
            }
            row.show_focus(None, output_width);
        });
        true
    }

    /// Gives the focused tile the full width, or its width from before.
    pub fn toggle_full_width(&mut self, output_width: f64, now: Duration) {
        self.rearrange(output_width, now, |row| {
            if let Some(tile) = row.tiles.get_mut(row.focus)
                && tile.fullscreen.is_none()
            {
                tile.is_full_width = !tile.is_full_width;
            }
            row.show_focus(None, output_width);
        });
    }

    /// Makes a tile as large as the output.
    pub fn enter_fullscreen(
        &mut self,
        index: usize,
        was_floating: bool,
        output_width: f64,
        now: Duration,
    ) {
        self.rearrange(output_width, now, |row| {
            let (start, _) = row.span(index, output_width);
            let view = row.view.target() - start;
            row.tiles[index].fullscreen = Some(Fullscreen { view, was_floating });
            row.show_focus(None, output_width);
        });
    }

    /// Gives a tile the size from before, and shows the same tiles next to it.
    pub fn leave_fullscreen(&mut self, index: usize, output_width: f64, now: Duration) {
        self.rearrange(output_width, now, |row| {
            let Some(old) = row.tiles[index].fullscreen.take() else {
                return;
            };
            if index == row.focus && !matches!(row.view, Motion::Fingers(_)) {
                let (start, _) = row.span(index, output_width);
                row.view = Motion::Rest(start + old.view);
            }
            row.show_focus(None, output_width);
        });
    }

    /// Whether the focused tile fills the output, and nothing moves.
    pub fn is_filled(&self) -> bool {
        let is_still = |motion: Motion| matches!(motion, Motion::Rest(_));
        let tile = self.tiles.get(self.focus);
        is_still(self.view)
            && tile.is_some_and(|tile| {
                tile.fullscreen.is_some()
                    && [
                        tile.offset,
                        tile.lift,
                        tile.opening,
                        tile.extra.0,
                        tile.extra.1,
                    ]
                    .into_iter()
                    .all(is_still)
            })
    }

    /// Whether a tile that fills the output hides the floating windows.
    pub fn hides_floats(&self) -> bool {
        self.is_filled() && !self.floats_in_front
    }

    /// Finds the places again after the width of the output changed.
    pub fn fit(&mut self, output_width: f64, now: Duration) {
        self.rearrange(output_width, now, |row| row.show_focus(None, output_width));
    }

    fn next_to_focus(&self, side: Side) -> Option<usize> {
        let index = match side {
            Side::Left => self.focus.checked_sub(1)?,
            Side::Right => self.focus + 1,
        };
        (index < self.tiles.len()).then_some(index)
    }

    pub fn focus_side(&mut self, side: Side, output_width: f64, now: Duration) {
        if let Some(index) = self.next_to_focus(side) {
            self.focus_tile(index, output_width, now);
        }
    }

    /// Gives the focus to a tile, and scrolls to it.
    pub fn focus_tile(&mut self, index: usize, output_width: f64, now: Duration) {
        self.float_focus = None;
        self.floats_in_front = false;
        let last = std::mem::replace(&mut self.focus, index);
        if !matches!(self.view, Motion::Fingers(_)) {
            let view = self.view_for_focus(Some(last), output_width);
            self.view.go_to(view, now);
        }
    }

    /// Stops the movements that are at their end. Returns whether something still moves.
    pub fn settle(&mut self, now: Duration) -> bool {
        let mut moves = self.view.settle(now) | self.shift.settle(now);
        for tile in &mut self.tiles {
            moves |= tile.offset.settle(now) | tile.lift.settle(now) | tile.opening.settle(now);
            moves |= tile.extra.0.settle(now) | tile.extra.1.settle(now);
        }
        for float in &mut self.floats {
            moves |= float.offset.settle(now) | float.lift.settle(now) | float.opening.settle(now);
            moves |= float.extra.0.settle(now) | float.extra.1.settle(now);
        }
        moves
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f64 = 1000.0;
    const START: Duration = Duration::ZERO;
    const LATER: Duration = Duration::from_secs(5);

    fn workspace(widths: &[f64]) -> Workspace<usize> {
        let mut row = Workspace::new();
        for (window, width) in widths.iter().enumerate() {
            let tile = Tile {
                width: *width,
                ..Tile::new(window)
            };
            row.insert(window, tile, WIDTH, START);
        }
        row.settle(LATER);
        row
    }

    fn windows(row: &Workspace<usize>) -> Vec<usize> {
        row.tiles.iter().map(|tile| tile.window).collect()
    }

    #[test]
    fn two_halves_fill_the_output() {
        let row = workspace(&[0.5, 0.5]);
        assert_eq!(row.span(0, WIDTH), (0.0, 485.0));
        assert_eq!(row.span(1, WIDTH), (495.0, 485.0));
        assert_eq!(row.view.value(LATER), -GAP);
    }

    #[test]
    fn the_view_moves_as_little_as_possible() {
        let mut row = workspace(&[0.5, 0.5, 0.5]);
        // The last tile is at the right edge.
        assert_eq!(row.view.target(), 485.0);
        row.focus_side(Side::Left, WIDTH, LATER);
        assert_eq!(row.view.target(), 485.0);
        row.focus_side(Side::Left, WIDTH, LATER);
        assert_eq!(row.view.target(), -GAP);
        row.focus_side(Side::Left, WIDTH, LATER);
        assert_eq!(row.focus, 0);
    }

    #[test]
    fn tiles_that_do_not_fit_together_are_in_the_center() {
        let mut row = workspace(&[0.5, 0.8, 0.5]);
        row.focus_side(Side::Left, WIDTH, LATER);
        let (start, width) = row.span(1, WIDTH);
        let left = start - row.view.target();
        assert_eq!(left, WIDTH - left - width);
    }

    #[test]
    fn a_swipe_stops_at_the_nearest_tile() {
        let mut row = workspace(&[0.5, 0.5, 0.5, 0.5]);
        assert_eq!(row.focus, 3);
        row.view = Motion::Fingers(700.0);
        row.release((980.0, 560.0), -500.0, WIDTH, LATER);
        assert_eq!(row.view.target(), 485.0);
        // The focus goes to the visible tile in the direction of the swipe.
        assert_eq!(row.focus, 1);
        // The focused tile is still visible, so it keeps the focus.
        row.view = Motion::Fingers(300.0);
        row.release((485.0, 200.0), -100.0, WIDTH, LATER);
        assert_eq!((row.view.target(), row.focus), (-GAP, 1));
    }

    #[test]
    fn a_swipe_does_not_go_past_the_last_tile() {
        let mut row = workspace(&[0.5, 0.5, 0.5]);
        assert_eq!(row.limits(WIDTH), (-GAP, 485.0));
        row.view = Motion::Fingers(600.0);
        row.release((485.0, 5000.0), 900.0, WIDTH, LATER);
        assert_eq!((row.view.target(), row.focus), (485.0, 2));

        let mut row = workspace(&[0.3]);
        assert_eq!(row.limits(WIDTH), (-GAP, -GAP));
        row.release((-GAP, -300.0), -900.0, WIDTH, LATER);
        assert_eq!(row.view.target(), -GAP);
    }

    #[test]
    fn a_swipe_in_an_empty_workspace_does_nothing() {
        let mut row = workspace(&[]);
        assert_eq!(row.limits(WIDTH), (-GAP, -GAP));
        row.release((-GAP, 100.0), 0.0, WIDTH, LATER);
        assert_eq!(row.view.target(), -GAP);
    }

    #[test]
    fn a_new_tile_is_after_the_focused_tile_and_nothing_jumps() {
        let mut row = workspace(&[0.5, 0.5]);
        row.focus_side(Side::Left, WIDTH, LATER);
        let before = row.on_screen(1, WIDTH, LATER);
        row.insert(1, Tile::new(7), WIDTH, LATER);
        assert_eq!((windows(&row), row.focus), (vec![0, 7, 1], 1));
        assert_eq!(row.on_screen(2, WIDTH, LATER), before);
        let end = LATER * 2;
        assert!(row.on_screen(2, WIDTH, end) > before);
        assert!(!row.settle(end));
    }

    #[test]
    fn the_view_moves_as_little_as_possible_for_a_dropped_tile() {
        let mut row = workspace(&[0.5, 0.5, 0.5]);
        assert_eq!((row.focus, row.view.target()), (2, 485.0));
        row.insert_here(0, Tile::new(7), WIDTH, LATER);
        assert_eq!((row.focus, row.view.target()), (0, -GAP));
        row.insert_here(1, Tile::new(8), WIDTH, LATER);
        assert_eq!((row.focus, row.view.target()), (1, -GAP));
    }

    #[test]
    fn the_focus_goes_to_a_neighbor_of_a_closed_tile() {
        let mut row = workspace(&[0.5, 0.5, 0.5]);
        row.remove(&2, WIDTH, LATER);
        assert_eq!((windows(&row), row.focus), (vec![0, 1], 1));
        assert_eq!(row.view.target(), -GAP);
        row.remove(&0, WIDTH, LATER);
        assert_eq!((windows(&row), row.focus), (vec![1], 0));
        assert_eq!(row.view.target(), -GAP);
        row.remove(&1, WIDTH, LATER);
        assert!(row.is_spare());
        assert!(row.remove(&1, WIDTH, LATER).is_none());
    }

    #[test]
    fn tiles_move_and_get_a_new_width() {
        let mut row = workspace(&[0.5, 0.5, 0.5]);
        row.move_focused(Side::Left, WIDTH, LATER);
        assert_eq!((windows(&row), row.focus), (vec![0, 2, 1], 1));
        row.move_focused(Side::Right, WIDTH, LATER);
        row.move_focused(Side::Right, WIDTH, LATER);
        assert_eq!((windows(&row), row.focus), (vec![0, 1, 2], 2));
        row.resize_focused(5.0, WIDTH, LATER);
        assert_eq!(row.tiles[2].width, 1.0);
        assert_eq!(row.span(2, WIDTH).0 - row.view.target(), GAP);
        row.resize_focused(0.0, WIDTH, LATER);
        assert_eq!(row.tiles[2].width, MIN_WIDTH);
    }
}
