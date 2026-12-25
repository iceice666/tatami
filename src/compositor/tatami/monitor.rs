//! The workspaces of one output, from top to bottom, and the gestures that move them.
//!
//! In the overview, the workspaces are smaller, so more than one is visible, and the user can drag the
//! windows. The numbers for the gestures come from niri 26.04. Copyright: Ivan Molodetskikh and the
//! niri contributors, GPL-3.0-or-later.

use std::time::Duration;

use super::motion::{Motion, RubberBand, Swipe};
use super::workspace::{GAP, Side, Tile, Workspace};

/// The fingers must move this far before the direction is clear.
const THRESHOLD: f64 = 16.0;
/// The movement of the fingers for one workspace.
const WORKSPACE_DISTANCE: f64 = 300.0;
/// The movement of the fingers for the width of the output.
const OUTPUT_DISTANCE: f64 = 1200.0;
/// The movement of the fingers that opens the overview.
const OVERVIEW_DISTANCE: f64 = 300.0;
/// The size of the workspaces in the overview.
const OVERVIEW_ZOOM: f64 = 0.5;
/// The space between the workspaces in the overview, as a part of their height.
const OVERVIEW_GAP: f64 = 0.1;
/// Near the edges of the output, a dragged window scrolls the overview.
const EDGE_HEIGHT: f64 = 50.0;
const EDGE_WIDTH: f64 = 30.0;
const EDGE_SPEED: f64 = 1500.0;
const EDGE_DELAY: Duration = Duration::from_millis(100);
/// The width of the mark between two windows, where the dragged window will go.
const MARK: f64 = 60.0;
const UNIT_BAND: RubberBand = RubberBand {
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
    /// The size on the output, as a part of the size of the window.
    pub zoom: f64,
    /// Whether the window has the line around it.
    pub focused: bool,
    /// Whether the user drags the window.
    pub dragged: bool,
}

#[derive(Debug)]
enum Gesture {
    /// The direction is not clear yet. `row` is the workspace that scrolls.
    Start { x: f64, y: f64, row: usize },
    /// Scrolls the tiles. `start` is the view at the start of the gesture.
    View {
        swipe: Swipe,
        start: f64,
        row: usize,
    },
    /// Goes to the workspace above or below. `from` is the nearest workspace at the start.
    Workspaces {
        swipe: Swipe,
        start: f64,
        from: usize,
    },
    /// Opens or closes the overview.
    Overview { swipe: Swipe, start: f64 },
    /// Changes the width of the focused tile.
    Width { start: f64 },
}

/// A tile that is not in a workspace, because the user drags it.
#[derive(Debug)]
pub struct Drag<W> {
    tile: Tile<W>,
    /// The place on the tile that the pointer holds, as parts of its size.
    grab: (f64, f64),
    pointer: (f64, f64),
    /// The ID of the workspace where the tile was, and its index there.
    home: (u64, usize),
}

/// The place where a dragged tile goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    /// The index of the workspace, and the index of the tile in it.
    Row(usize, usize),
    /// A new workspace with this index.
    New(usize),
}

/// The positions of the workspaces on the output at one time.
#[derive(Debug, Clone, Copy)]
struct Stack {
    zoom: f64,
    left: f64,
    top: f64,
    /// The distance from one workspace to the next one.
    step: f64,
    view: f64,
}

#[derive(Debug)]
pub struct Monitor<W> {
    width: f64,
    height: f64,
    /// The parts of the height that the bars use, at the top and at the bottom.
    bars: (f64, f64),
    /// The last workspace is always empty.
    workspaces: Vec<Workspace<W>>,
    active: usize,
    /// The index of the visible workspace. Between two workspaces, it is not an integer.
    view: Motion,
    gesture: Option<Gesture>,
    /// 1 if the overview is open, and 0 if it is closed.
    overview: Motion,
    is_overview: bool,
    drag: Option<Drag<W>>,
    /// The ID of the workspace that is active again after the drag.
    back_to: Option<u64>,
    /// The time when the pointer came to an edge with a dragged window.
    edge: Option<Duration>,
    last_frame: Duration,
}

impl<W: Clone + PartialEq> Monitor<W> {
    pub fn new(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            bars: (0.0, 0.0),
            workspaces: vec![Workspace::new()],
            active: 0,
            view: Motion::Rest(0.0),
            gesture: None,
            overview: Motion::Rest(0.0),
            is_overview: false,
            drag: None,
            back_to: None,
            edge: None,
            last_frame: Duration::ZERO,
        }
    }

    /// Adds workspaces that stay when they are empty. The first one is active.
    pub fn add_named(&mut self, names: &[&str]) {
        let rows = names.iter().map(|name| Workspace {
            name: Some((*name).to_owned()),
            ..Workspace::new()
        });
        self.workspaces.splice(0..0, rows);
    }

    pub fn resize(&mut self, width: f64, height: f64, now: Duration) {
        self.gesture_end(now);
        (self.width, self.height) = (width, height);
        for workspace in &mut self.workspaces {
            workspace.fit(width, now);
        }
    }

    /// Takes the windows of a removed output. They keep their workspaces.
    pub fn adopt(&mut self, mut other: Self, now: Duration) {
        self.gesture_end(now);
        other.gesture_end(now);
        other.cancel_drag(now);
        for mut row in other.workspaces {
            if !row.is_spare() {
                row.fit(self.width, now);
                // The last workspace stays empty.
                self.workspaces.insert(self.workspaces.len() - 1, row);
            }
        }
        self.tidy(now);
    }

    fn active(&self) -> &Workspace<W> {
        &self.workspaces[self.active]
    }

    /// The window that gets the keyboard, if the overview is not open.
    pub fn focused(&self) -> Option<&W> {
        let row = self.active();
        let dragged = self.drag.as_ref().map(|drag| &drag.tile);
        dragged
            .or_else(|| row.tiles.get(row.focus))
            .map(|tile| &tile.window)
    }

    /// All windows and their sizes.
    pub fn windows(&self) -> impl Iterator<Item = (&W, (f64, f64))> {
        let tiles = self.workspaces.iter().flat_map(|row| &row.tiles);
        let dragged = self.drag.as_ref().map(|drag| &drag.tile);
        tiles.chain(dragged).map(|tile| {
            let size = (tile.pixels(self.width), self.tile_height());
            (&tile.window, size)
        })
    }

    fn tile_height(&self) -> f64 {
        (self.height - self.bars.0 - self.bars.1 - 2.0 * GAP).max(1.0)
    }

    /// The distance from the top of a workspace to its tiles.
    fn tile_top(&self) -> f64 {
        self.bars.0 + GAP
    }

    /// Changes the space for the bars. Returns whether it is different from before.
    pub fn set_bars(&mut self, top: f64, bottom: f64) -> bool {
        std::mem::replace(&mut self.bars, (top, bottom)) != (top, bottom)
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
        self.tidy(now);
    }

    /// Removes a closed window. Returns whether it was on this output.
    pub fn remove(&mut self, window: &W, now: Duration) -> bool {
        let is_dragged = |drag: &mut Drag<W>| drag.tile.window == *window;
        if self.drag.take_if(is_dragged).is_some() {
            return true;
        }
        let width = self.width;
        let mut rows = self.workspaces.iter_mut();
        let was_here = rows.any(|row| row.remove(window, width, now).is_some());
        self.tidy(now);
        was_here
    }

    /// All workspaces, from top to bottom.
    pub fn workspaces(&self) -> &[Workspace<W>] {
        &self.workspaces
    }

    /// The ID of the workspace with the focus.
    pub fn active_id(&self) -> u64 {
        self.active().id
    }

    fn workspace(&mut self, id: u64) -> Option<&mut Workspace<W>> {
        self.workspaces.iter_mut().find(|row| row.id == id)
    }

    /// Changes the name of a workspace. Returns whether the workspace is on this output.
    pub fn set_name(&mut self, id: u64, name: Option<String>, now: Duration) -> bool {
        let Some(row) = self.workspace(id) else {
            return false;
        };
        row.name = name;
        self.tidy(now);
        true
    }

    /// Goes to a workspace. Returns whether the workspace is on this output.
    pub fn show_workspace(&mut self, id: u64, now: Duration) -> bool {
        let Some(index) = self.workspaces.iter().position(|row| row.id == id) else {
            return false;
        };
        self.gesture_end(now);
        self.go_to(index, now);
        true
    }

    /// Goes to a window on any workspace. Returns whether the window is on this output.
    pub fn show_window(&mut self, window: &W, now: Duration) -> bool {
        let mut rows = self.workspaces.iter();
        let Some(row) = rows.position(|row| row.position(window).is_some()) else {
            return false;
        };
        self.gesture_end(now);
        self.go_to(row, now);
        self.focus_window(window, now);
        true
    }

    /// Takes a window out of its workspace, to give it to a different one.
    pub fn take(&mut self, window: &W, now: Duration) -> Option<Tile<W>> {
        let width = self.width;
        let mut rows = self.workspaces.iter_mut();
        rows.find_map(|row| row.remove(window, width, now))
    }

    /// Adds a window at the end of a workspace. The active workspace does not change.
    pub fn give(&mut self, id: u64, tile: Tile<W>, now: Duration) {
        let width = self.width;
        if let Some(row) = self.workspace(id) {
            row.insert(row.tiles.len(), tile, width, now);
        }
        self.tidy(now);
    }

    /// Changes the width of a window. Returns whether the window is on this output.
    pub fn set_width(&mut self, window: &W, part: f64, now: Duration) -> bool {
        let width = self.width;
        let mut rows = self.workspaces.iter_mut();
        rows.any(|row| row.resize(window, part, width, now))
    }

    /// Keeps one empty workspace at the end, and removes the other empty ones. The number of a
    /// workspace does not change while the view moves.
    fn tidy(&mut self, now: Duration) {
        if self.workspaces.last().is_none_or(|last| !last.is_spare()) {
            self.workspaces.push(Workspace::new());
        }
        let is_busy = self.gesture.is_some() || self.drag.is_some() || self.back_to.is_some();
        if is_busy || !matches!(self.view, Motion::Rest(_)) {
            return;
        }
        let last = self.workspaces.len() - 1;
        // The active workspace can be empty in front of the last one, which is also empty.
        let is_unused = |monitor: &Self, index: usize| {
            let is_active = index == monitor.active;
            monitor.workspaces[index].is_spare() && (!is_active || index + 1 == last)
        };
        if !(0..last).any(|index| is_unused(self, index)) {
            return;
        }
        self.rearrange(now, |monitor| {
            for index in (0..last).rev() {
                if index != monitor.active && monitor.workspaces[index].is_spare() {
                    monitor.workspaces.remove(index);
                    if index < monitor.active {
                        monitor.active -= 1;
                    }
                }
            }
            let count = monitor.workspaces.len();
            if monitor.active + 2 == count && monitor.active().is_spare() {
                monitor.workspaces.pop();
            }
            monitor.view = Motion::Rest(monitor.active as f64);
        });
    }

    /// Changes the list of workspaces. In the overview, they move to their new places.
    fn rearrange(&mut self, now: Duration, change: impl FnOnce(&mut Self)) {
        let place = |monitor: &Self, index: usize| index as f64 - monitor.view.value(now);
        let rows = self.workspaces.iter().enumerate();
        let old: Vec<_> = rows
            .map(|(index, row)| (row.id, place(self, index) + row.shift.value(now)))
            .collect();
        change(self);
        for index in 0..self.workspaces.len() {
            let new = place(self, index);
            let id = self.workspaces[index].id;
            let old = old.iter().find(|(other, _)| *other == id);
            let distance = old.map_or(0.0, |(_, old)| old - new);
            self.workspaces[index].shift = if self.is_overview {
                Motion::from_to(distance, 0.0, 0.0, now)
            } else {
                Motion::Rest(0.0)
            };
        }
    }

    /// Stops the movements that are at their end. Returns whether something still moves.
    pub fn settle(&mut self, now: Duration) -> bool {
        let mut moves = self.scroll_at_edge(now);
        moves |= self.view.settle(now) | self.overview.settle(now);
        for row in &mut self.workspaces {
            moves |= row.settle(now);
        }
        self.tidy(now);
        // The workspaces can start to move to new places.
        let mut rows = self.workspaces.iter();
        moves | rows.any(|row| matches!(row.shift, Motion::Spring(_)))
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
            self.go_to(target, now);
        }
    }

    fn go_to(&mut self, index: usize, now: Duration) {
        self.active = index;
        self.view.go_to(index as f64, now);
    }

    /// Moves the focused window to the workspace below or above, and goes along.
    pub fn move_to_workspace(&mut self, down: bool, now: Duration) {
        self.gesture_end(now);
        let row = self.active();
        let window = row.tiles.get(row.focus).map(|tile| tile.window.clone());
        let (Some(target), Some(window)) = (self.next_workspace(down), window) else {
            return;
        };
        let row = &mut self.workspaces[self.active];
        if let Some(tile) = row.remove(&window, self.width, now) {
            let row = &mut self.workspaces[target];
            let index = (row.focus + 1).min(row.tiles.len());
            row.insert(index, tile, self.width, now);
        }
        self.go_to(target, now);
        self.tidy(now);
    }

    fn next_workspace(&self, down: bool) -> Option<usize> {
        let target = if down {
            self.active + 1
        } else {
            self.active.checked_sub(1)?
        };
        (target < self.workspaces.len()).then_some(target)
    }

    pub fn is_overview(&self) -> bool {
        self.is_overview
    }

    pub fn show_overview(&mut self, show: bool, now: Duration) {
        self.gesture_end(now);
        self.is_overview = show;
        self.overview.go_to(f64::from(u8::from(show)), now);
    }

    fn stack(&self, now: Duration) -> Stack {
        let progress = self.overview.value(now);
        let zoom = 1.0 - progress * (1.0 - OVERVIEW_ZOOM);
        let height = self.height * zoom;
        Stack {
            zoom,
            left: (self.width - self.width * zoom) / 2.0,
            top: (self.height - height) / 2.0,
            step: height + height * OVERVIEW_GAP * progress.clamp(0.0, 1.0),
            view: self.view.value(now),
        }
    }

    /// The top of a workspace on the output.
    fn row_top(&self, stack: &Stack, index: usize, now: Duration) -> f64 {
        let place = index as f64 + self.workspaces[index].shift.value(now);
        stack.top + (place - stack.view) * stack.step
    }

    /// The workspace at this height, or `None` if there is only the background.
    fn row_at(&self, y: f64, now: Duration) -> Option<usize> {
        let stack = self.stack(now);
        let height = self.height * stack.zoom;
        (0..self.workspaces.len()).find(|index| {
            let top = self.row_top(&stack, *index, now);
            (top..top + height).contains(&y)
        })
    }

    /// Selects the window or the workspace at this position of the overview. Returns whether there
    /// was one.
    pub fn select(&mut self, x: f64, y: f64, now: Duration) -> bool {
        let Some(index) = self.row_at(y, now) else {
            return false;
        };
        let placements = self.placements(now);
        let mut windows = placements.iter().filter(|place| place.rect.contains(x, y));
        if let Some(place) = windows.next() {
            let row = &mut self.workspaces[index];
            if let Some(tile) = row.position(&place.window) {
                row.focus_tile(tile, self.width, now);
            }
        }
        self.gesture_end(now);
        self.go_to(index, now);
        true
    }

    /// Starts a swipe. In the overview, the workspace at the height `y` scrolls.
    pub fn swipe_begin(&mut self, y: f64, now: Duration) {
        self.gesture_end(now);
        let row = self.row_at(y, now).filter(|_| self.is_overview);
        self.gesture = Some(Gesture::Start {
            x: 0.0,
            y: 0.0,
            row: row.unwrap_or(self.active),
        });
    }

    /// `x` and `y` are the movement of the fingers. The content goes in the same direction.
    pub fn swipe_update(&mut self, x: f64, y: f64, now: Duration) {
        if let Some(Gesture::Start {
            x: sum_x,
            y: sum_y,
            row,
        }) = &mut self.gesture
        {
            *sum_x += x;
            *sum_y += y;
            if sum_x.hypot(*sum_y) < THRESHOLD {
                return;
            }
            let swipe = Swipe::default();
            self.gesture = Some(if sum_x.abs() > sum_y.abs() {
                let row = *row;
                let start = self.workspaces[row].view.value(now);
                Gesture::View { swipe, start, row }
            } else {
                let start = self.view.value(now);
                let from = self.active;
                Gesture::Workspaces { swipe, start, from }
            });
        }

        let zoom = self.stack(now).zoom;
        match &mut self.gesture {
            Some(Gesture::View { swipe, start, row }) => {
                swipe.push(-x, now);
                let row = &mut self.workspaces[*row];
                let view = *start + swipe.position() * self.width / OUTPUT_DISTANCE;
                let (min, max) = row.limits(self.width);
                row.view = Motion::Fingers(VIEW_BAND.clamp(min, max, view));
            }
            Some(Gesture::Workspaces { swipe, start, from }) => {
                // The workspaces are smaller in the overview, so they move a little less.
                swipe.push(-y * ((zoom - 1.0) / 2.5 + 1.0), now);
                let view = *start + swipe.position() / WORKSPACE_DISTANCE;
                let (min, max) = workspace_limits(*from, self.workspaces.len());
                self.view = Motion::Fingers(UNIT_BAND.clamp(min, max, view));
            }
            Some(Gesture::Overview { .. } | Gesture::Start { .. } | Gesture::Width { .. })
            | None => {}
        }
    }

    pub fn overview_begin(&mut self, now: Duration) {
        self.gesture_end(now);
        self.is_overview = true;
        self.gesture = Some(Gesture::Overview {
            swipe: Swipe::default(),
            start: self.overview.value(now),
        });
    }

    /// The fingers go up to open the overview, and down to close it.
    pub fn overview_update(&mut self, y: f64, now: Duration) {
        if let Some(Gesture::Overview { swipe, start }) = &mut self.gesture {
            swipe.push(-y, now);
            let progress = *start + swipe.position() / OVERVIEW_DISTANCE;
            self.overview = Motion::Fingers(UNIT_BAND.clamp(0.0, 1.0, progress));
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
        let Some(mut gesture) = self.gesture.take() else {
            return;
        };
        // The fingers can stop before they leave the touchpad.
        if let Gesture::View { swipe, .. }
        | Gesture::Workspaces { swipe, .. }
        | Gesture::Overview { swipe, .. } = &mut gesture
        {
            swipe.push(0.0, now);
        }
        match gesture {
            Gesture::Start { .. } | Gesture::Width { .. } => {}
            Gesture::View { swipe, start, row } => {
                let scale = self.width / OUTPUT_DISTANCE;
                let end = start + swipe.end() * scale;
                let row = &mut self.workspaces[row];
                row.release((start, end), swipe.velocity() * scale, self.width, now);
            }
            Gesture::Workspaces { swipe, start, from } => {
                let (min, max) = workspace_limits(from, self.workspaces.len());
                let end = (start + swipe.end() / WORKSPACE_DISTANCE).clamp(min, max);
                self.active = end.round() as usize;
                let velocity = swipe.velocity() / WORKSPACE_DISTANCE;
                self.view.release(self.active as f64, velocity, now);
            }
            Gesture::Overview { swipe, start } => {
                let end = (start + swipe.end() / OVERVIEW_DISTANCE).clamp(0.0, 1.0);
                self.is_overview = end >= 0.5;
                let velocity = swipe.velocity() / OVERVIEW_DISTANCE;
                self.overview.release(end.round(), velocity, now);
            }
        }
        self.tidy(now);
    }

    /// Takes a window out of its workspace, at this position of the pointer. If the overview is not
    /// open, the active workspace is active again after the drag.
    pub fn drag_begin(&mut self, window: &W, (x, y): (f64, f64), now: Duration) -> bool {
        self.gesture_end(now);
        let mut placements = self.placements(now).into_iter();
        let Some(place) = placements.find(|place| place.window == *window) else {
            return false;
        };
        let mut rows = self.workspaces.iter();
        let Some(row) = rows.position(|row| row.position(window).is_some()) else {
            return false;
        };
        let active = self.active().id;
        let row = &mut self.workspaces[row];
        let index = row.position(window).unwrap_or_default();
        let Some(tile) = row.remove(window, self.width, now) else {
            return false;
        };
        let part = |position: f64, start: f64, size: f64| ((position - start) / size).clamp(0., 1.);
        self.drag = Some(Drag {
            tile,
            grab: (
                part(x, place.rect.x, place.rect.width),
                part(y, place.rect.y, place.rect.height),
            ),
            pointer: (x, y),
            home: (row.id, index),
        });
        if !self.is_overview {
            self.back_to = Some(active);
        }
        true
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn drag_to(&mut self, x: f64, y: f64) {
        if let Some(drag) = &mut self.drag {
            drag.pointer = (x, y);
        }
    }

    /// The pointer goes to a different output.
    pub fn give_drag(&mut self, now: Duration) -> Option<Drag<W>> {
        self.stop_scroll(now);
        self.drag.take()
    }

    pub fn take_drag(&mut self, drag: Drag<W>) {
        self.drag = Some(drag);
    }

    fn drag_rect(&self, drag: &Drag<W>, now: Duration) -> Rect {
        let zoom = self.stack(now).zoom;
        let (width, height) = (
            drag.tile.pixels(self.width) * zoom,
            self.tile_height() * zoom,
        );
        Rect {
            x: drag.pointer.0 - drag.grab.0 * width,
            y: drag.pointer.1 - drag.grab.1 * height,
            width,
            height,
        }
    }

    /// The place where the dragged window goes, and the mark that shows it.
    fn target(&self, drag: &Drag<W>, now: Duration) -> (Target, Rect) {
        let stack = self.stack(now);
        let last = self.workspaces.len() - 1;
        let place = (drag.pointer.1 - stack.top) / stack.step + stack.view;
        let height = self.height * stack.zoom;
        let gap = |index: usize| Rect {
            x: stack.left,
            y: stack.top + (index as f64 - stack.view) * stack.step + height - stack.step,
            width: self.width * stack.zoom,
            height: stack.step - height,
        };
        if place < 0.0 && !self.workspaces[0].tiles.is_empty() {
            return (Target::New(0), gap(0));
        }
        let mut index = (place.max(0.0) as usize).min(last);
        if (place - index as f64) * stack.step >= height {
            index += 1;
            if index < last {
                return (Target::New(index), gap(index));
            }
            index = last;
        }

        let row = &self.workspaces[index];
        let x = (drag.pointer.0 - stack.left) / stack.zoom + row.view.value(now);
        let spans = (0..row.tiles.len()).map(|tile| row.span(tile, self.width));
        let tile = spans
            .filter(|(start, width)| start + width / 2.0 < x)
            .count();
        let (start, width) = if row.tiles.is_empty() {
            (0.0, drag.tile.pixels(self.width))
        } else {
            let end = row.tiles.get(tile).map_or_else(
                || {
                    let (start, width) = row.span(tile - 1, self.width);
                    start + width + GAP
                },
                |_| row.span(tile, self.width).0,
            );
            (end - (GAP + MARK) / 2.0, MARK)
        };
        let mark = Rect {
            x: stack.left + (start - row.view.value(now)) * stack.zoom,
            y: self.row_top(&stack, index, now) + self.tile_top() * stack.zoom,
            width: width * stack.zoom,
            height: self.tile_height() * stack.zoom,
        };
        (Target::Row(index, tile), mark)
    }

    /// Drops the dragged window where the mark is.
    pub fn drop_here(&mut self, now: Duration) {
        self.stop_scroll(now);
        let Some(drag) = self.drag.take() else {
            return;
        };
        let (row, tile) = match self.target(&drag, now).0 {
            Target::Row(row, tile) => (row, tile),
            Target::New(index) => {
                self.rearrange(now, |monitor| {
                    monitor.workspaces.insert(index, Workspace::new());
                    if index <= monitor.active {
                        monitor.active += 1;
                        monitor.view.shift(1.0);
                    }
                });
                (index, 0)
            }
        };
        self.land(drag, row, tile, now);
    }

    /// Puts the dragged window back to the place where it was.
    pub fn cancel_drag(&mut self, now: Duration) {
        self.stop_scroll(now);
        let Some(drag) = self.drag.take() else {
            return;
        };
        let (id, tile) = drag.home;
        let row = self.workspaces.iter().position(|row| row.id == id);
        let row = row.unwrap_or(self.active);
        let tile = tile.min(self.workspaces[row].tiles.len());
        self.land(drag, row, tile, now);
    }

    /// Adds the dragged tile to a workspace. It moves there from the place where the user sees it.
    fn land(&mut self, drag: Drag<W>, row: usize, index: usize, now: Duration) {
        let rect = self.drag_rect(&drag, now);
        let stack = self.stack(now);
        let top = self.row_top(&stack, row, now);
        let x = (rect.x - stack.left) / stack.zoom;
        let y = (rect.y - top) / stack.zoom;
        let (width, tile_top) = (self.width, self.tile_top());
        let row = &mut self.workspaces[row];
        row.insert_here(index, drag.tile, width, now);
        let place = row.on_screen(index, width, now);
        row.tiles[index].offset = Motion::from_to(x - place, 0.0, 0.0, now);
        row.tiles[index].lift = Motion::from_to(y - tile_top, 0.0, 0.0, now);
    }

    /// After the drag, the workspace from its start is active again. Returns whether the overview was
    /// open only for this drag.
    pub fn drag_end(&mut self, now: Duration) -> bool {
        let Some(id) = self.back_to.take() else {
            self.tidy(now);
            return false;
        };
        let row = self.workspaces.iter().position(|row| row.id == id);
        self.go_to(row.unwrap_or(self.active), now);
        self.tidy(now);
        true
    }

    /// Scrolls while the user holds a window near an edge. Returns whether it scrolls.
    fn scroll_at_edge(&mut self, now: Duration) -> bool {
        let time = now.saturating_sub(self.last_frame);
        let time = time.min(Duration::from_millis(50)).as_secs_f64();
        self.last_frame = now;
        let Some(drag) = self.drag.as_ref().filter(|_| self.is_overview) else {
            return false;
        };
        let (x, y) = drag.pointer;
        let stack = self.stack(now);
        let is_on_row = (stack.left..self.width - stack.left).contains(&x);
        let speed_x = edge_speed(x, self.width, EDGE_WIDTH);
        let speed_y = edge_speed(y, self.height, EDGE_HEIGHT) * f64::from(u8::from(is_on_row));
        if speed_x == 0.0 && speed_y == 0.0 {
            self.stop_scroll(now);
            return false;
        }
        if now.saturating_sub(*self.edge.get_or_insert(now)) < EDGE_DELAY {
            return true;
        }
        if speed_y != 0.0 {
            let step = self.height * (1.0 + OVERVIEW_GAP);
            let last = self.workspaces.len() - 1;
            let view = self.view.value(now) + speed_y * time / step;
            self.view = Motion::Fingers(view.clamp(0.0, last as f64));
        }
        if speed_x != 0.0
            && let Some(row) = self.row_at(y, now)
        {
            let row = &mut self.workspaces[row];
            let (min, max) = row.limits(self.width);
            let view = row.view.value(now) + speed_x * time;
            row.view = Motion::Fingers(view.clamp(min, max));
        }
        true
    }

    /// Goes to the nearest place after the scroll at an edge.
    fn stop_scroll(&mut self, now: Duration) {
        self.edge = None;
        if self.gesture.is_some() {
            return;
        }
        if let Motion::Fingers(view) = self.view {
            self.go_to(view.round() as usize, now);
        }
        for row in &mut self.workspaces {
            if let Motion::Fingers(view) = row.view {
                row.release((view, view), 0.0, self.width, now);
            }
        }
    }

    /// The visible windows. The first one is in front of the others.
    pub fn placements(&self, now: Duration) -> Vec<Placement<W>> {
        let stack = self.stack(now);
        let dragged = self.drag.as_ref().map(|drag| Placement {
            window: drag.tile.window.clone(),
            rect: self.drag_rect(drag, now),
            zoom: stack.zoom,
            focused: true,
            dragged: true,
        });
        let mut front = Vec::from_iter(dragged);
        let mut back = Vec::new();
        for (index, row) in self.workspaces.iter().enumerate() {
            let top = self.row_top(&stack, index, now);
            for (tile_index, tile) in row.tiles.iter().enumerate() {
                let is_focused = tile_index == row.focus;
                let x = row.on_screen(tile_index, self.width, now);
                let y = self.tile_top() + tile.lift.value(now);
                let rect = Rect {
                    x: stack.left + x * stack.zoom,
                    y: top + y * stack.zoom,
                    width: tile.pixels(self.width) * stack.zoom,
                    height: self.tile_height() * stack.zoom,
                };
                if self.is_visible(&rect) {
                    let list = if is_focused { &mut front } else { &mut back };
                    list.push(Placement {
                        window: tile.window.clone(),
                        rect,
                        zoom: stack.zoom,
                        // In the overview, only one window has the line.
                        focused: is_focused
                            && self.drag.is_none()
                            && (index == self.active || !self.is_overview),
                        dragged: false,
                    });
                }
            }
        }
        front.append(&mut back);
        front
    }

    fn is_visible(&self, rect: &Rect) -> bool {
        rect.x < self.width
            && rect.x + rect.width > 0.0
            && rect.y < self.height
            && rect.y + rect.height > 0.0
    }

    /// The size of the workspaces, as a part of the size of the output.
    pub fn zoom(&self, now: Duration) -> f64 {
        self.stack(now).zoom
    }

    /// The IDs and the places of the visible workspaces, if they do not fill the output.
    pub fn rows(&self, now: Duration) -> Vec<(u64, Rect)> {
        let stack = self.stack(now);
        if stack.zoom == 1.0 {
            return Vec::new();
        }
        let rows = self.workspaces.iter().enumerate();
        rows.map(|(index, row)| {
            let rect = Rect {
                x: stack.left,
                y: self.row_top(&stack, index, now),
                width: self.width * stack.zoom,
                height: self.height * stack.zoom,
            };
            (row.id, rect)
        })
        .filter(|(_, rect)| self.is_visible(rect))
        .collect()
    }

    /// The place where the dragged window goes.
    pub fn mark(&self, now: Duration) -> Option<Rect> {
        let drag = self.drag.as_ref()?;
        Some(self.target(drag, now).1)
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

/// The speed is higher near the edge. It is negative at the start, and 0 away from the edges.
fn edge_speed(position: f64, length: f64, edge: f64) -> f64 {
    let part = if position < edge {
        position.max(0.0) / edge - 1.0
    } else {
        1.0 - (length - position).clamp(0.0, edge) / edge
    };
    part * EDGE_SPEED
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
    fn swipe(monitor: &mut Monitor<usize>, x: f64, y: f64, start: u64) {
        monitor.swipe_begin(300.0, ms(start));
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
        swipe(&mut monitor, 3.0, -150.0, 6000);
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

        swipe(&mut monitor, 0.0, -100.0, 13000);
        rest_and_end(&mut monitor, 14000);
        // 100 of 300 is less than a half.
        assert_eq!(monitor.active, 1);
        // A fast swipe goes on, but only to the next workspace.
        swipe(&mut monitor, 0.0, 100.0, 20000);
        monitor.gesture_end(ms(20100));
        assert_eq!(monitor.active, 0);
    }

    #[test]
    fn the_tiles_follow_the_fingers() {
        let mut monitor = monitor(&[4]);
        assert_eq!(monitor.focused(), Some(&3));
        let before = monitor.placements(ms(6000));
        swipe(&mut monitor, 120.0, 4.0, 6000);
        let after = monitor.placements(ms(6100));
        let x = |list: &[Placement<usize>]| list.iter().find(|p| p.window == 2).unwrap().rect.x;
        // 1200 is the width of the output.
        assert!((x(&after) - x(&before) - 100.0).abs() < 0.01);
        rest_and_end(&mut monitor, 7000);
        assert_eq!(monitor.focused(), Some(&3));
        swipe(&mut monitor, 700.0, 0.0, 13000);
        rest_and_end(&mut monitor, 14000);
        assert_eq!(monitor.focused(), Some(&1));
    }

    #[test]
    fn a_short_movement_does_nothing() {
        let mut monitor = monitor(&[3, 1]);
        let before = monitor.placements(ms(6000));
        monitor.swipe_begin(300.0, ms(6000));
        monitor.swipe_update(8.0, 8.0, ms(6010));
        assert_eq!(monitor.placements(ms(6100)), before);
        rest_and_end(&mut monitor, 6100);
        assert_eq!(monitor.placements(ms(12000)), before);
    }

    #[test]
    fn a_window_that_opens_during_a_gesture_does_not_break_it() {
        let mut monitor = monitor(&[3, 1]);
        swipe(&mut monitor, 200.0, 0.0, 6000);
        let view = monitor.active().view;
        monitor.insert(9, ms(6100));
        assert_eq!(monitor.active().view, view);
        monitor.swipe_update(10.0, 0.0, ms(6110));
        rest_and_end(&mut monitor, 6200);
        swipe(&mut monitor, 200.0, 0.0, 13000);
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
    fn the_windows_of_a_removed_output_go_to_a_different_one() {
        let mut first = monitor(&[1]);
        let mut other = Monitor::new(2000.0, 900.0);
        other.insert(7, ms(0));
        other.move_to_workspace(true, ms(0));
        other.insert(8, ms(0));
        first.adopt(other, ms(6000));
        assert!(!first.settle(ms(12000)));
        assert_eq!(windows(&first), [vec![0], vec![7, 8], vec![]]);
        assert_eq!((first.active, first.focused()), (0, Some(&0)));
        first.focus_workspace(true, ms(12000));
        first.settle(ms(18000));
        let rects = first.placements(ms(18000));
        assert_eq!(rects.len(), 2);
        assert!(rects.iter().all(|place| first.is_fully_visible(place)));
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

    /// Opens the overview. Each workspace is 500 x 300, at x = 250, with a step of 330.
    fn overview(counts: &[usize]) -> Monitor<usize> {
        let mut monitor = monitor(counts);
        monitor.show_overview(true, ms(5000));
        assert!(!monitor.settle(ms(6000)));
        monitor
    }

    fn rect_of(monitor: &Monitor<usize>, window: usize, now: u64) -> Rect {
        let placements = monitor.placements(ms(now));
        let mut windows = placements.iter().filter(|place| place.window == window);
        windows.next().expect("the window is visible").rect
    }

    /// Drags a window from its center, and drops it.
    fn drag(monitor: &mut Monitor<usize>, window: usize, to: (f64, f64), now: u64) {
        let rect = rect_of(monitor, window, now);
        let center = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        assert!(monitor.drag_begin(&window, center, ms(now)));
        assert_eq!(rect_of(monitor, window, now), rect);
        monitor.drag_to(to.0, to.1);
        let held = rect_of(monitor, window, now + 100);
        assert!((held.x + held.width / 2.0 - to.0).abs() < 0.01);
        monitor.drop_here(ms(now + 100));
        // It starts where the user dropped it.
        let start = rect_of(monitor, window, now + 100);
        assert!((start.x - held.x).abs() < 0.01 && (start.y - held.y).abs() < 0.01);
        monitor.drag_end(ms(now + 100));
        for step in 1..20 {
            monitor.settle(ms(now + 100 + step * 100));
        }
        assert!(!monitor.settle(ms(now + 5000)));
    }

    #[test]
    fn four_fingers_open_and_close_the_overview() {
        let mut monitor = monitor(&[2, 1]);
        monitor.overview_begin(ms(6000));
        for step in 1..=10 {
            monitor.overview_update(-15.0, ms(6000 + step * 10));
        }
        assert!((monitor.stack(ms(6100)).zoom - 0.75).abs() < 0.01);
        monitor.overview_update(-30.0, ms(6110));
        rest_and_end(&mut monitor, 7000);
        assert!(monitor.is_overview());
        assert_eq!(monitor.rows(ms(13000)).len(), 2);
        let rect = rect_of(&monitor, 2, 13000);
        assert_eq!((rect.x, rect.y), (255.0, 150.0 + 330.0 + 5.0));
        monitor.overview_begin(ms(13000));
        monitor.overview_update(60.0, ms(13010));
        monitor.overview_update(60.0, ms(13020));
        monitor.gesture_end(ms(13020));
        assert!(!monitor.is_overview());
        assert!(!monitor.settle(ms(19000)));
        assert!(monitor.rows(ms(19000)).is_empty());
    }

    #[test]
    fn the_overview_shows_all_workspaces_and_selects_one() {
        let mut monitor = overview(&[2, 1]);
        // Only the active workspace has a window with a line.
        let placements = monitor.placements(ms(6000));
        assert_eq!(placements.len(), 3);
        assert_eq!(placements.iter().filter(|place| place.focused).count(), 1);
        assert!(!monitor.select(500.0, 465.0, ms(6000)));
        assert!(monitor.select(300.0, 500.0, ms(6000)));
        assert_eq!((monitor.active, monitor.focused()), (1, Some(&2)));
    }

    #[test]
    fn a_drag_moves_a_window_in_its_workspace() {
        let mut monitor = overview(&[2]);
        drag(&mut monitor, 0, (740.0, 300.0), 6000);
        assert_eq!(windows(&monitor), [vec![1, 0], vec![]]);
        drag(&mut monitor, 0, (260.0, 300.0), 13000);
        assert_eq!(windows(&monitor), [vec![0, 1], vec![]]);
    }

    #[test]
    fn a_drag_moves_a_window_to_a_different_workspace() {
        let mut monitor = overview(&[2, 1]);
        drag(&mut monitor, 0, (740.0, 550.0), 6000);
        assert_eq!(windows(&monitor), [vec![1], vec![2, 0], vec![]]);
        // The overview stays, and the active workspace too.
        assert!(monitor.is_overview());
        assert_eq!(monitor.active, 0);
        drag(&mut monitor, 1, (500.0, 465.0), 13000);
        // The active workspace stays, but it is empty now.
        assert_eq!(windows(&monitor), [vec![], vec![1], vec![2, 0], vec![]]);
    }

    #[test]
    fn a_drag_between_two_workspaces_makes_a_new_one() {
        let mut monitor = overview(&[2, 1]);
        let below = rect_of(&monitor, 2, 6000);
        drag(&mut monitor, 0, (500.0, 465.0), 6000);
        assert_eq!(windows(&monitor), [vec![1], vec![0], vec![2], vec![]]);
        assert_eq!(rect_of(&monitor, 0, 12000).y, below.y);
        drag(&mut monitor, 0, (500.0, 140.0), 13000);
        assert_eq!(windows(&monitor), [vec![0], vec![1], vec![2], vec![]]);
        assert_eq!(monitor.active, 1);
    }

    #[test]
    fn a_drag_outside_the_overview_goes_back() {
        let mut monitor = monitor(&[2, 1]);
        assert!(monitor.drag_begin(&1, (750.0, 300.0), ms(6000)));
        monitor.show_overview(true, ms(6000));
        monitor.settle(ms(7000));
        monitor.drag_to(260.0, 550.0);
        assert_eq!(monitor.mark(ms(7000)).map(|mark| mark.height), Some(290.0));
        monitor.drop_here(ms(7000));
        assert!(monitor.drag_end(ms(7000)));
        monitor.show_overview(false, ms(7000));
        assert!(!monitor.settle(ms(12000)));
        assert_eq!(windows(&monitor), [vec![0], vec![1, 2], vec![]]);
        assert_eq!((monitor.active, monitor.focused()), (0, Some(&0)));
    }

    #[test]
    fn a_cancelled_drag_changes_nothing() {
        let mut monitor = overview(&[1, 3]);
        let before = monitor.placements(ms(6000));
        assert!(monitor.drag_begin(&0, (300.0, 300.0), ms(6000)));
        monitor.drag_to(700.0, 550.0);
        monitor.settle(ms(6100));
        monitor.cancel_drag(ms(6200));
        monitor.drag_end(ms(6200));
        assert!(!monitor.settle(ms(12000)));
        assert_eq!(monitor.placements(ms(12000)), before);
    }

    #[test]
    fn a_drag_at_the_edge_scrolls() {
        let mut monitor = overview(&[1, 1, 1, 1]);
        assert!(monitor.drag_begin(&0, (300.0, 300.0), ms(6000)));
        monitor.drag_to(500.0, 595.0);
        for step in 0..150 {
            assert!(monitor.settle(ms(6000 + step * 16)));
        }
        // It stops at the last workspace.
        assert_eq!(monitor.view.value(ms(8400)), 4.0);
        monitor.drag_to(500.0, 300.0);
        monitor.settle(ms(8400));
        monitor.drop_here(ms(8400));
        monitor.drag_end(ms(8400));
        monitor.settle(ms(9000));
        assert!(!monitor.settle(ms(15000)));
        assert_eq!(
            windows(&monitor),
            [vec![1], vec![2], vec![3], vec![0], vec![]]
        );
        assert_eq!(monitor.focused(), Some(&0));
    }

    #[test]
    fn a_dragged_window_can_close_or_change_its_output() {
        let mut first = overview(&[2]);
        assert!(first.drag_begin(&0, (300.0, 300.0), ms(6000)));
        assert!(first.remove(&0, ms(6000)));
        first.drop_here(ms(6000));
        assert_eq!(windows(&first), [vec![1], vec![]]);

        let mut second = overview(&[1]);
        assert!(first.drag_begin(&1, (300.0, 300.0), ms(7000)));
        let drag = first
            .give_drag(ms(7000))
            .expect("there is a dragged window");
        second.take_drag(drag);
        second.drag_to(740.0, 300.0);
        second.drop_here(ms(7100));
        first.drag_end(ms(7100));
        second.drag_end(ms(7100));
        assert_eq!(windows(&first), [Vec::<usize>::new()]);
        assert_eq!(windows(&second), [vec![0, 1], vec![]]);
    }

    #[test]
    fn a_swipe_in_the_overview_scrolls_the_workspace_under_the_pointer() {
        let mut monitor = overview(&[1, 4]);
        monitor.swipe_begin(550.0, ms(6000));
        for step in 1..=10 {
            monitor.swipe_update(-60.0, 0.0, ms(6000 + step * 10));
        }
        rest_and_end(&mut monitor, 7000);
        assert_eq!(monitor.active, 0);
        assert!(monitor.workspaces[1].view.value(ms(12000)) > 0.0);
    }

    #[test]
    fn a_bar_makes_the_windows_smaller() {
        let mut monitor = monitor(&[1]);
        assert!(monitor.set_bars(40.0, 0.0));
        assert!(!monitor.set_bars(40.0, 0.0));
        let rect = rect_of(&monitor, 0, 6000);
        assert_eq!((rect.y, rect.height), (50.0, 540.0));
        monitor.show_overview(true, ms(6000));
        monitor.settle(ms(12000));
        let rect = rect_of(&monitor, 0, 12000);
        assert_eq!((rect.y, rect.height), (150.0 + 25.0, 270.0));
        drag(&mut monitor, 0, (300.0, 500.0), 12000);
        assert_eq!(rect_of(&monitor, 0, 19000).height, 270.0);
    }

    #[test]
    fn the_core_moves_windows_and_names_workspaces() {
        let mut monitor = monitor(&[2, 1]);
        let ids: Vec<_> = monitor.workspaces().iter().map(|row| row.id).collect();
        // The window goes to the other workspace, and the user stays.
        let tile = monitor.take(&0, ms(6000)).expect("the window is there");
        monitor.give(ids[1], tile, ms(6000));
        assert_eq!(windows(&monitor), [vec![1], vec![2, 0], vec![]]);
        assert_eq!(monitor.active_id(), ids[0]);

        assert!(monitor.show_window(&2, ms(7000)));
        assert_eq!((monitor.active_id(), monitor.focused()), (ids[1], Some(&2)));
        assert!(monitor.show_workspace(ids[0], ms(8000)));
        assert_eq!(monitor.focused(), Some(&1));
        assert!(!monitor.show_window(&9, ms(8000)) && !monitor.show_workspace(0, ms(8000)));

        // An empty workspace with a name stays, and there is a new empty one after it.
        assert!(monitor.set_name(ids[2], Some("home".into()), ms(9000)));
        monitor.settle(ms(15000));
        assert_eq!(windows(&monitor), [vec![1], vec![2, 0], vec![], vec![]]);
        assert!(monitor.set_name(ids[2], None, ms(16000)));
        monitor.settle(ms(17000));
        assert_eq!(windows(&monitor), [vec![1], vec![2, 0], vec![]]);
    }
}
