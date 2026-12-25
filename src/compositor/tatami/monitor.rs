//! The workspaces of one output, from top to bottom, and the gestures that move them.

use std::time::Duration;

use super::motion::{Motion, RubberBand, Swipe};
use super::workspace::{GAP, Side, Tile, Workspace};

/// The fingers must move this far before the direction is clear.
const THRESHOLD: f64 = 16.0;
/// The movement of the fingers for one workspace.
const WORKSPACE_DISTANCE: f64 = 300.0;
/// The movement of the fingers for the width of the output.
const OUTPUT_DISTANCE: f64 = 1200.0;
const WORKSPACE_BAND: RubberBand = RubberBand {
    stiffness: 0.5,
    limit: 0.05,
};
const VIEW_BAND: RubberBand = RubberBand {
    stiffness: 0.5,
    limit: 120.0,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }
}

/// A window that is visible on the output.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement<W> {
    pub window: W,
    pub rect: Rect,
    /// Whether this is the focused window of its workspace.
    pub focused: bool,
}

#[derive(Debug)]
enum Gesture<W> {
    /// The direction is not clear yet.
    Start { moves_window: bool, x: f64, y: f64 },
    /// Scrolls the tiles. `start` is the view at the start of the gesture.
    View { swipe: Swipe, start: f64 },
    /// Goes to the workspace above or below. A window can go along.
    Workspaces {
        swipe: Swipe,
        start: f64,
        /// The nearest workspace at the start.
        from: usize,
        held: Option<Held<W>>,
    },
    /// Moves the focused tile in its row. `start` is its position on the output.
    Tile { swipe: Swipe, start: f64 },
    /// Changes the width of the focused tile.
    Width { start: f64 },
}

/// A tile that is not in a workspace, because the fingers hold it.
#[derive(Debug)]
struct Held<W> {
    tile: Tile<W>,
    /// The position on the output.
    x: f64,
}

#[derive(Debug)]
pub struct Monitor<W> {
    width: f64,
    height: f64,
    /// The last workspace is always empty.
    workspaces: Vec<Workspace<W>>,
    active: usize,
    /// The index of the visible workspace. Between two workspaces, it is not an integer.
    view: Motion,
    gesture: Option<Gesture<W>>,
}

impl<W: Clone + PartialEq> Monitor<W> {
    pub fn new(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            workspaces: vec![Workspace::new()],
            active: 0,
            view: Motion::Rest(0.0),
            gesture: None,
        }
    }

    pub fn resize(&mut self, width: f64, height: f64, now: Duration) {
        self.gesture_end(now);
        (self.width, self.height) = (width, height);
        for workspace in &mut self.workspaces {
            if !workspace.tiles.is_empty() {
                let focused = workspace.tiles[workspace.focus].width;
                workspace.resize_focused(focused, width, now);
            }
        }
    }

    fn active(&self) -> &Workspace<W> {
        &self.workspaces[self.active]
    }

    fn held(&self) -> Option<&Held<W>> {
        match &self.gesture {
            Some(Gesture::Workspaces { held, .. }) => held.as_ref(),
            _ => None,
        }
    }

    /// The window that gets the keyboard.
    pub fn focused(&self) -> Option<&W> {
        let row = self.active();
        let held = self.held().map(|held| &held.tile);
        held.or_else(|| row.tiles.get(row.focus))
            .map(|tile| &tile.window)
    }

    /// All windows and their sizes.
    pub fn windows(&self) -> impl Iterator<Item = (&W, (f64, f64))> {
        let tiles = self.workspaces.iter().flat_map(|row| &row.tiles);
        let held = self.held().map(|held| &held.tile);
        tiles.chain(held).map(|tile| {
            let size = (tile.pixels(self.width), self.tile_height());
            (&tile.window, size)
        })
    }

    fn tile_height(&self) -> f64 {
        (self.height - 2.0 * GAP).max(1.0)
    }

    /// The size of a new window.
    pub fn new_size(&self) -> (f64, f64) {
        (Tile::new(()).pixels(self.width), self.tile_height())
    }

    /// Adds a window next to the focused one, and gives it the focus.
    pub fn insert(&mut self, window: W, now: Duration) {
        let row = &mut self.workspaces[self.active];
        let index = (row.focus + 1).min(row.tiles.len());
        row.insert(index, Tile::new(window), self.width, now);
        self.tidy();
    }

    /// Removes a closed window. Returns whether it was on this output.
    pub fn remove(&mut self, window: &W, now: Duration) -> bool {
        if self.held().is_some_and(|held| held.tile.window == *window) {
            if let Some(Gesture::Workspaces { held, .. }) = &mut self.gesture {
                *held = None;
            }
            return true;
        }
        let width = self.width;
        let mut rows = self.workspaces.iter_mut();
        let was_here = rows.any(|row| row.remove(window, width, now).is_some());
        self.tidy();
        was_here
    }

    /// Keeps one empty workspace at the end, and removes the other empty ones. The number of a
    /// workspace does not change while the view moves.
    fn tidy(&mut self) {
        if self.workspaces.last().is_none_or(|last| !last.is_spare()) {
            self.workspaces.push(Workspace::new());
        }
        if self.gesture.is_some() || !matches!(self.view, Motion::Rest(_)) {
            return;
        }
        for index in (0..self.workspaces.len() - 1).rev() {
            if index != self.active && self.workspaces[index].is_spare() {
                self.workspaces.remove(index);
                if index < self.active {
                    self.active -= 1;
                }
            }
        }
        // The active workspace can be empty in front of the last one, which is also empty.
        let count = self.workspaces.len();
        if self.active + 2 == count && self.active().is_spare() {
            self.workspaces.pop();
        }
        self.view = Motion::Rest(self.active as f64);
    }

    /// Stops the movements that are at their end. Returns whether something still moves.
    pub fn settle(&mut self, now: Duration) -> bool {
        let mut moves = self.view.settle(now);
        for row in &mut self.workspaces {
            moves |= row.settle(now);
        }
        self.tidy();
        moves
    }

    pub fn focus_side(&mut self, side: Side, now: Duration) {
        self.gesture_end(now);
        self.workspaces[self.active].focus_side(side, self.width, now);
    }

    /// Gives the focus to a window of the active workspace.
    pub fn focus_window(&mut self, window: &W, now: Duration) {
        let row = &mut self.workspaces[self.active];
        if let Some(index) = row.position(window)
            && index != row.focus
        {
            row.focus_tile(index, self.width, now);
        }
    }

    /// Gives the focus to a visible window, and scrolls nothing.
    pub fn hover(&mut self, window: &W) {
        let row = &mut self.workspaces[self.active];
        if let Some(index) = row.position(window)
            && self.gesture.is_none()
        {
            row.focus = index;
        }
    }

    pub fn move_side(&mut self, side: Side, now: Duration) {
        self.gesture_end(now);
        self.workspaces[self.active].move_focused(side, self.width, now);
    }

    pub fn resize_by(&mut self, change: f64, now: Duration) {
        let row = &self.workspaces[self.active];
        if let Some(tile) = row.tiles.get(row.focus) {
            let width = tile.width + change;
            self.workspaces[self.active].resize_focused(width, self.width, now);
        }
    }

    /// Goes to the workspace below or above.
    pub fn focus_workspace(&mut self, down: bool, now: Duration) {
        self.gesture_end(now);
        if let Some(target) = self.next_workspace(down) {
            self.active = target;
            self.view.go_to(target as f64, now);
        }
    }

    /// Moves the focused window to the workspace below or above, and goes along.
    pub fn move_to_workspace(&mut self, down: bool, now: Duration) {
        self.gesture_end(now);
        let (Some(target), Some(window)) = (self.next_workspace(down), self.focused().cloned())
        else {
            return;
        };
        let row = &mut self.workspaces[self.active];
        if let Some(tile) = row.remove(&window, self.width, now) {
            let row = &mut self.workspaces[target];
            let index = (row.focus + 1).min(row.tiles.len());
            row.insert(index, tile, self.width, now);
        }
        self.active = target;
        self.view.go_to(target as f64, now);
        self.tidy();
    }

    fn next_workspace(&self, down: bool) -> Option<usize> {
        let target = if down {
            self.active + 1
        } else {
            self.active.checked_sub(1)?
        };
        (target < self.workspaces.len()).then_some(target)
    }

    /// Starts a swipe with three fingers. With `moves_window`, the focused window goes along.
    pub fn swipe_begin(&mut self, moves_window: bool, now: Duration) {
        self.gesture_end(now);
        self.gesture = Some(Gesture::Start {
            moves_window,
            x: 0.0,
            y: 0.0,
        });
    }

    /// `x` and `y` are the movement of the fingers. The content goes in the same direction.
    pub fn swipe_update(&mut self, x: f64, y: f64, now: Duration) {
        if let Some(Gesture::Start {
            moves_window,
            x: sum_x,
            y: sum_y,
        }) = &mut self.gesture
        {
            *sum_x += x;
            *sum_y += y;
            if sum_x.hypot(*sum_y) < THRESHOLD {
                return;
            }
            let (moves_window, is_horizontal) = (*moves_window, sum_x.abs() > sum_y.abs());
            self.gesture = Some(self.select_gesture(moves_window, is_horizontal, now));
        }

        let row = &mut self.workspaces[self.active];
        match &mut self.gesture {
            Some(Gesture::View { swipe, start }) => {
                swipe.push(-x, now);
                let view = *start + swipe.position() * self.width / OUTPUT_DISTANCE;
                let (min, max) = row.limits(self.width);
                row.view = Motion::Fingers(VIEW_BAND.clamp(min, max, view));
            }
            Some(Gesture::Workspaces {
                swipe, start, from, ..
            }) => {
                swipe.push(-y, now);
                let view = *start + swipe.position() / WORKSPACE_DISTANCE;
                let (min, max) = workspace_limits(*from, self.workspaces.len());
                self.view = Motion::Fingers(WORKSPACE_BAND.clamp(min, max, view));
            }
            Some(Gesture::Tile { swipe, .. }) => {
                swipe.push(x, now);
                self.exchange_tiles(now);
            }
            Some(Gesture::Start { .. } | Gesture::Width { .. }) | None => {}
        }
    }

    fn select_gesture(
        &mut self,
        moves_window: bool,
        is_horizontal: bool,
        now: Duration,
    ) -> Gesture<W> {
        let row = &mut self.workspaces[self.active];
        let swipe = Swipe::default();
        let moves_window = moves_window && !row.tiles.is_empty();
        if is_horizontal && moves_window {
            let start = row.on_screen(row.focus, self.width, now);
            return Gesture::Tile { swipe, start };
        }
        if is_horizontal {
            let start = row.view.value(now);
            return Gesture::View { swipe, start };
        }
        let held = moves_window.then(|| {
            let x = row.on_screen(row.focus, self.width, now);
            let window = row.tiles[row.focus].window.clone();
            let tile = row.remove(&window, self.width, now);
            let tile = tile.expect("the focused tile is in the row");
            Held { tile, x }
        });
        Gesture::Workspaces {
            swipe,
            start: self.view.value(now),
            from: self.active,
            held,
        }
    }

    /// The position of the tile that the fingers move, on the output.
    fn moved_tile(&self) -> Option<f64> {
        let Some(Gesture::Tile { swipe, start }) = &self.gesture else {
            return None;
        };
        let row = self.active();
        let width = row.tiles.get(row.focus)?.pixels(self.width);
        let x = start + swipe.position() * self.width / OUTPUT_DISTANCE;
        // A half of the tile is always visible.
        Some(x.clamp(-width / 2.0, self.width - width / 2.0))
    }

    /// Exchanges the moved tile with its neighbor when its center goes past the center of the
    /// neighbor.
    fn exchange_tiles(&mut self, now: Duration) {
        while let Some(x) = self.moved_tile() {
            let row = &mut self.workspaces[self.active];
            let center = |index: usize| {
                let (start, width) = row.span(index, self.width);
                start + width / 2.0
            };
            let width = row.tiles[row.focus].pixels(self.width);
            let middle = x + row.view.target() + width / 2.0;
            let side = if row.focus + 1 < row.tiles.len() && middle > center(row.focus + 1) {
                Side::Right
            } else if row.focus > 0 && middle < center(row.focus - 1) {
                Side::Left
            } else {
                return;
            };
            row.move_focused(side, self.width, now);
        }
    }

    pub fn pinch_begin(&mut self, now: Duration) {
        self.gesture_end(now);
        let row = self.active();
        if let Some(tile) = row.tiles.get(row.focus) {
            let start = tile.width;
            self.gesture = Some(Gesture::Width { start });
        }
    }

    /// `scale` is the distance between the fingers, as a part of the distance at the start.
    pub fn pinch_update(&mut self, scale: f64, now: Duration) {
        if let Some(Gesture::Width { start }) = self.gesture {
            let row = &mut self.workspaces[self.active];
            row.resize_focused(start * scale, self.width, now);
            // The fingers hold the edge of the tile, so there is no spring.
            row.settle(Duration::MAX);
        }
    }

    /// The fingers leave the touchpad. Everything goes to the nearest place.
    pub fn gesture_end(&mut self, now: Duration) {
        let moved = self.moved_tile();
        let Some(mut gesture) = self.gesture.take() else {
            return;
        };
        // The fingers can stop before they leave the touchpad.
        if let Gesture::View { swipe, .. }
        | Gesture::Workspaces { swipe, .. }
        | Gesture::Tile { swipe, .. } = &mut gesture
        {
            swipe.push(0.0, now);
        }
        let row = &mut self.workspaces[self.active];
        match gesture {
            Gesture::Start { .. } | Gesture::Width { .. } => {}
            Gesture::View { swipe, start } => {
                let scale = self.width / OUTPUT_DISTANCE;
                let end = start + swipe.end() * scale;
                row.release((start, end), swipe.velocity() * scale, self.width, now);
            }
            Gesture::Tile { .. } => {
                if let Some(x) = moved {
                    let place = row.on_screen(row.focus, self.width, now);
                    let tile = &mut row.tiles[row.focus];
                    let offset = tile.offset.value(now) + x - place;
                    tile.offset = Motion::from_to(offset, 0.0, 0.0, now);
                }
            }
            Gesture::Workspaces {
                swipe,
                start,
                from,
                held,
            } => {
                let (min, max) = workspace_limits(from, self.workspaces.len());
                let end = (start + swipe.end() / WORKSPACE_DISTANCE).clamp(min, max);
                self.active = end.round() as usize;
                let velocity = swipe.velocity() / WORKSPACE_DISTANCE;
                self.view.release(self.active as f64, velocity, now);
                if let Some(held) = held {
                    self.put_down(held, now);
                }
            }
        }
        self.tidy();
    }

    /// Adds a held tile to the active workspace, at the place where the user sees it.
    fn put_down(&mut self, Held { tile, x }: Held<W>, now: Duration) {
        let width = self.width;
        let row = &mut self.workspaces[self.active];
        let middle = x + tile.pixels(width) / 2.0;
        let index = (0..row.tiles.len())
            .filter(|index| {
                let pixels = row.tiles[*index].pixels(width);
                row.on_screen(*index, width, now) + pixels / 2.0 < middle
            })
            .count();
        row.insert(index, tile, width, now);
        let place = row.on_screen(index, width, now);
        row.tiles[index].offset = Motion::from_to(x - place, 0.0, 0.0, now);
    }

    /// The visible windows. The first one is in front of the others.
    pub fn placements(&self, now: Duration) -> Vec<Placement<W>> {
        let height = self.tile_height();
        let rect = |x, y, width| Rect {
            x,
            y,
            width,
            height,
        };
        let is_visible = |rect: &Rect| {
            rect.x < self.width
                && rect.x + rect.width > 0.0
                && rect.y < self.height
                && rect.y + rect.height > 0.0
        };
        let held = self.held().map(|held| Placement {
            window: held.tile.window.clone(),
            rect: rect(held.x, GAP, held.tile.pixels(self.width)),
            focused: true,
        });
        let view = self.view.value(now);
        let moved = self.moved_tile();
        let mut front = Vec::from_iter(held);
        let mut back = Vec::new();
        for (index, row) in self.workspaces.iter().enumerate() {
            let y = (index as f64 - view) * self.height + GAP;
            for (tile_index, tile) in row.tiles.iter().enumerate() {
                let focused = tile_index == row.focus;
                let moved = moved.filter(|_| focused && index == self.active);
                let x = moved.unwrap_or_else(|| row.on_screen(tile_index, self.width, now));
                let placement = Placement {
                    window: tile.window.clone(),
                    rect: rect(x, y, tile.pixels(self.width)),
                    focused,
                };
                if is_visible(&placement.rect) {
                    let list = if focused { &mut front } else { &mut back };
                    list.push(placement);
                }
            }
        }
        front.append(&mut back);
        front
    }

    /// Whether the full width of a window is visible.
    pub fn is_fully_visible(&self, placement: &Placement<W>) -> bool {
        let rect = placement.rect;
        rect.x >= -0.5 && rect.x + rect.width <= self.width + 0.5
    }
}

/// A swipe goes to the next workspace, and not further.
fn workspace_limits(from: usize, count: usize) -> (f64, f64) {
    let last = (from + 1).min(count - 1);
    (from.saturating_sub(1) as f64, last as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(time: u64) -> Duration {
        Duration::from_millis(time)
    }

    /// A monitor with these numbers of windows on its workspaces. The first one is active.
    fn monitor(counts: &[usize]) -> Monitor<usize> {
        let mut monitor = Monitor::new(1000.0, 600.0);
        let mut window = 0;
        for count in counts {
            for _ in 0..*count {
                monitor.insert(window, ms(0));
                window += 1;
            }
            monitor.focus_workspace(true, ms(0));
        }
        for _ in counts {
            monitor.focus_workspace(false, ms(0));
        }
        assert!(!monitor.settle(ms(5000)));
        monitor
    }

    fn windows(monitor: &Monitor<usize>) -> Vec<Vec<usize>> {
        let rows = monitor.workspaces.iter();
        rows.map(|row| row.tiles.iter().map(|tile| tile.window).collect())
            .collect()
    }

    /// Moves the fingers in 10 steps, 10 ms each, from the time `start`.
    fn swipe(monitor: &mut Monitor<usize>, moves_window: bool, x: f64, y: f64, start: u64) {
        monitor.swipe_begin(moves_window, ms(start));
        // This is not enough for a direction.
        let part = 15.0 / x.hypot(y);
        monitor.swipe_update(x * part, y * part, ms(start));
        for step in 1..=10 {
            monitor.swipe_update(x / 10.0, y / 10.0, ms(start + step * 10));
        }
    }

    /// Ends the swipe after the fingers rested, so that nothing slides on.
    fn rest_and_end(monitor: &mut Monitor<usize>, time: u64) {
        monitor.gesture_end(ms(time));
        assert!(!monitor.settle(ms(time + 5000)));
    }

    #[test]
    fn there_is_always_one_empty_workspace_at_the_end() {
        let mut monitor = monitor(&[2, 1]);
        assert_eq!(windows(&monitor), [vec![0, 1], vec![2], vec![]]);
        monitor.focus_workspace(true, ms(6000));
        monitor.remove(&2, ms(6000));
        // The active workspace stays while the view moves.
        assert_eq!(windows(&monitor), [vec![0, 1], vec![], vec![]]);
        monitor.settle(ms(9000));
        assert_eq!(windows(&monitor), [vec![0, 1], vec![]]);
        assert_eq!(monitor.active, 1);
        monitor.focus_workspace(true, ms(9000));
        assert_eq!(monitor.active, 1);
        monitor.remove(&0, ms(9000));
        monitor.remove(&1, ms(9000));
        monitor.settle(ms(12000));
        assert_eq!((windows(&monitor), monitor.active), (vec![vec![]], 0));
    }

    #[test]
    fn the_workspaces_follow_the_fingers() {
        let mut monitor = monitor(&[1, 1, 1]);
        // The fingers go up, so the next workspace comes from below.
        swipe(&mut monitor, false, 3.0, -150.0, 6000);
        assert!((monitor.view.value(ms(6100)) - 0.5).abs() < 0.01);
        let y: Vec<_> = monitor
            .placements(ms(6100))
            .iter()
            .map(|p| p.rect.y)
            .collect();
        assert_eq!(y.len(), 2);
        assert!((y[0] + 290.0).abs() < 5.0 && (y[1] - 310.0).abs() < 5.0);
        monitor.swipe_update(0.0, -30.0, ms(6110));
        rest_and_end(&mut monitor, 7000);
        assert_eq!(monitor.active, 1);

        swipe(&mut monitor, false, 0.0, -100.0, 13000);
        rest_and_end(&mut monitor, 14000);
        // 100 of 300 is less than a half.
        assert_eq!(monitor.active, 1);
        // A fast swipe goes on, but only to the next workspace.
        swipe(&mut monitor, false, 0.0, 100.0, 20000);
        monitor.gesture_end(ms(20100));
        assert_eq!(monitor.active, 0);
    }

    #[test]
    fn the_tiles_follow_the_fingers() {
        let mut monitor = monitor(&[4]);
        assert_eq!(monitor.focused(), Some(&3));
        let before = monitor.placements(ms(6000));
        swipe(&mut monitor, false, 120.0, 4.0, 6000);
        let after = monitor.placements(ms(6100));
        let x = |list: &[Placement<usize>]| list.iter().find(|p| p.window == 2).unwrap().rect.x;
        // 1200 is the width of the output.
        assert!((x(&after) - x(&before) - 100.0).abs() < 0.01);
        rest_and_end(&mut monitor, 7000);
        assert_eq!(monitor.focused(), Some(&3));
        swipe(&mut monitor, false, 700.0, 0.0, 13000);
        rest_and_end(&mut monitor, 14000);
        assert_eq!(monitor.focused(), Some(&1));
    }

    #[test]
    fn a_short_movement_does_nothing() {
        let mut monitor = monitor(&[3, 1]);
        let before = monitor.placements(ms(6000));
        monitor.swipe_begin(false, ms(6000));
        monitor.swipe_update(8.0, 8.0, ms(6010));
        assert_eq!(monitor.placements(ms(6100)), before);
        rest_and_end(&mut monitor, 6100);
        assert_eq!(monitor.placements(ms(12000)), before);
    }

    #[test]
    fn the_fingers_move_a_window_in_its_row() {
        let mut monitor = monitor(&[3]);
        let start = monitor.placements(ms(6000))[0].rect.x;
        swipe(&mut monitor, true, -240.0, 0.0, 6000);
        // The window is always under the fingers.
        let placement = monitor.placements(ms(6100))[0].clone();
        assert_eq!(placement.window, 2);
        assert!((placement.rect.x - (start - 200.0)).abs() < 0.01);
        assert_eq!(windows(&monitor)[0], [0, 1, 2]);
        for _ in 0..4 {
            monitor.swipe_update(-100.0, 0.0, ms(6200));
        }
        assert_eq!(windows(&monitor)[0], [0, 2, 1]);
        let before = monitor.placements(ms(6300))[0].rect.x;
        monitor.gesture_end(ms(6300));
        // It starts at the fingers and then goes to its place.
        assert!((monitor.placements(ms(6300))[0].rect.x - before).abs() < 0.01);
        assert!(!monitor.settle(ms(12000)));
        assert_eq!(monitor.focused(), Some(&2));
    }

    #[test]
    fn the_fingers_carry_a_window_to_a_different_workspace() {
        let mut monitor = monitor(&[2, 1]);
        let start = monitor.placements(ms(6000))[0].clone();
        assert_eq!(start.window, 1);
        swipe(&mut monitor, true, 0.0, -200.0, 6000);
        // The window stays, and the workspaces move behind it.
        assert_eq!(monitor.placements(ms(6100))[0], start);
        assert_eq!(monitor.focused(), Some(&1));
        assert_eq!(monitor.windows().count(), 3);
        rest_and_end(&mut monitor, 7000);
        assert_eq!(windows(&monitor), [vec![0], vec![2, 1], vec![]]);
        assert_eq!((monitor.active, monitor.focused()), (1, Some(&1)));
        assert_eq!(monitor.placements(ms(13000))[0].rect, start.rect);
    }

    #[test]
    fn a_held_window_can_close() {
        let mut monitor = monitor(&[1, 1]);
        swipe(&mut monitor, true, 0.0, -200.0, 6000);
        assert!(monitor.remove(&0, ms(6100)));
        assert_eq!(monitor.windows().count(), 1);
        rest_and_end(&mut monitor, 7000);
        assert_eq!(windows(&monitor), [vec![1], vec![]]);
        assert_eq!(monitor.focused(), Some(&1));
    }

    #[test]
    fn a_window_that_opens_during_a_gesture_does_not_break_it() {
        let mut monitor = monitor(&[3, 1]);
        swipe(&mut monitor, false, 200.0, 0.0, 6000);
        let view = monitor.active().view;
        monitor.insert(9, ms(6100));
        assert_eq!(monitor.active().view, view);
        monitor.swipe_update(10.0, 0.0, ms(6110));
        rest_and_end(&mut monitor, 6200);
        swipe(&mut monitor, true, 200.0, 0.0, 13000);
        let focused = *monitor.focused().unwrap();
        monitor.remove(&focused, ms(13100));
        monitor.swipe_update(500.0, 0.0, ms(13110));
        rest_and_end(&mut monitor, 13200);
        assert_eq!(monitor.windows().count(), 4);
    }

    #[test]
    fn the_keys_move_a_window_to_a_different_workspace() {
        let mut monitor = monitor(&[1]);
        monitor.move_to_workspace(true, ms(6000));
        monitor.settle(ms(12000));
        assert_eq!(
            (windows(&monitor), monitor.active),
            (vec![vec![0], vec![]], 0)
        );
        monitor.move_to_workspace(false, ms(12000));
        assert_eq!(monitor.active, 0);
    }

    #[test]
    fn a_pinch_changes_the_width() {
        let mut monitor = monitor(&[1]);
        monitor.pinch_begin(ms(6000));
        monitor.pinch_update(1.5, ms(6010));
        assert_eq!(monitor.active().tiles[0].width, 0.75);
        monitor.pinch_update(9.0, ms(6020));
        monitor.gesture_end(ms(6030));
        assert_eq!(monitor.active().tiles[0].width, 1.0);
        monitor.resize_by(-0.1, ms(6040));
        assert!((monitor.active().tiles[0].width - 0.9).abs() < 1e-9);
    }
}
