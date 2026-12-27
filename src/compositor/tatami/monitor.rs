//! The workspaces of one output, from top to bottom, and the gestures that move them.
//!
//! In the overview, the workspaces are smaller, so more than one is visible, and the user can drag the
//! windows. The numbers for the gestures come from niri 26.04. Copyright: Ivan Molodetskikh and the
//! niri contributors, GPL-3.0-or-later.

use std::time::Duration;

use super::floating::{self, Float, Item};
use super::motion::{Motion, RubberBand, Swipe};
use super::workspace::{GAP, MIN_WIDTH, Side, Tile, Workspace};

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

    /// The same center with a part of the size.
    pub fn part(self, part: f64) -> Self {
        Self {
            x: self.x + self.width * (1.0 - part) / 2.0,
            y: self.y + self.height * (1.0 - part) / 2.0,
            width: self.width * part,
            height: self.height * part,
        }
    }

    /// The same corner with more pixels of a window that has this zoom.
    pub fn larger(self, extra: (f64, f64), zoom: f64) -> Self {
        Self {
            width: (self.width + extra.0 * zoom).max(1.0),
            height: (self.height + extra.1 * zoom).max(1.0),
            ..self
        }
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
    pub floating: bool,
    pub fullscreen: bool,
    /// How far the window is open, from 0 to 1. `rect` and `zoom` are always for an open window.
    pub opening: f64,
    /// How much wider and higher the user sees the window than `rect`, while its size changes. The
    /// unit is a pixel of the window, so `zoom` is not in it.
    pub extra: (f64, f64),
}

/// What the layout wants from an app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request {
    pub size: (f64, f64),
    pub floating: bool,
    pub fullscreen: bool,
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
    /// Changes the size of the focused floating window.
    Size { start: (f64, f64) },
}

/// A window that is not in a workspace, because the user drags it.
#[derive(Debug)]
pub struct Drag<W> {
    item: Item<W>,
    /// The place on the window that the pointer holds, as parts of its size.
    grab: (f64, f64),
    pointer: (f64, f64),
    /// The ID of the workspace where the window was, and the index of a tile there.
    home: (u64, usize),
}

/// The place where a dragged window goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    /// The index of the workspace, and the index of the tile in it. The second number has no meaning
    /// for a floating window.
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
        for row in &mut self.workspaces {
            row.fit(width, now);
        }
        self.keep_floats();
    }

    /// Moves the floating windows back to the screen after its size changed.
    fn keep_floats(&mut self) {
        let area = self.free_area();
        for float in self.workspaces.iter_mut().flat_map(|row| &mut row.floats) {
            float.rect = floating::reachable(&area, float.rect);
        }
    }

    /// The part of a workspace that the bars do not use.
    fn free_area(&self) -> Rect {
        Rect {
            x: 0.0,
            y: self.bars.0,
            width: self.width,
            height: (self.height - self.bars.0 - self.bars.1).max(1.0),
        }
    }

    /// Takes the windows of a removed output. They keep their workspaces.
    pub fn adopt(&mut self, mut other: Self, output: &str, now: Duration) {
        self.gesture_end(now);
        other.gesture_end(now);
        other.cancel_drag(now);
        for mut row in other.workspaces {
            if !row.is_spare() {
                row.fit(self.width, now);
                row.origin.get_or_insert_with(|| output.to_owned());
                // The last workspace stays empty.
                self.workspaces.insert(self.workspaces.len() - 1, row);
            }
        }
        self.keep_floats();
        self.tidy(now);
    }

    /// Removes the workspaces that came from this output.
    pub fn give_back(&mut self, output: &str, now: Duration) -> Vec<Workspace<W>> {
        let is_theirs = |row: &mut Workspace<W>| row.origin.as_deref() == Some(output);
        if !self.workspaces.iter_mut().any(is_theirs) {
            return Vec::new();
        }
        self.gesture_end(now);
        self.cancel_drag(now);
        let active = self.active().id;
        let rows = self.workspaces.extract_if(.., is_theirs).collect();
        if self.workspaces.is_empty() {
            self.workspaces.push(Workspace::new());
        }
        let place = self.workspaces.iter().position(|row| row.id == active);
        self.active = place.unwrap_or(self.active.min(self.workspaces.len() - 1));
        self.view = Motion::Rest(self.active as f64);
        self.tidy(now);
        rows
    }

    /// Takes workspaces that were on this output before.
    pub fn receive(&mut self, rows: Vec<Workspace<W>>, now: Duration) {
        for mut row in rows {
            row.origin = None;
            row.fit(self.width, now);
            self.workspaces.insert(self.workspaces.len() - 1, row);
        }
        self.keep_floats();
        self.tidy(now);
    }

    fn active(&self) -> &Workspace<W> {
        &self.workspaces[self.active]
    }

    /// The window that gets the keyboard, if the overview is not open.
    pub fn focused(&self) -> Option<&W> {
        let dragged = self.drag.as_ref().map(|drag| drag.item.window());
        dragged.or_else(|| self.active().focused())
    }

    /// All windows, and what they must do.
    pub fn windows(&self) -> impl Iterator<Item = (&W, Request)> {
        let tile = |tile: &Tile<W>| Request {
            size: (tile.pixels(self.width), self.vertical(tile).1),
            floating: false,
            fullscreen: tile.fullscreen.is_some(),
        };
        let float = |float: &Float<W>| Request {
            size: float.ask.unwrap_or((float.rect.width, float.rect.height)),
            floating: true,
            fullscreen: false,
        };
        let rows = self.workspaces.iter().flat_map(move |row| {
            let tiles = row.tiles.iter().map(move |one| (&one.window, tile(one)));
            let floats = row.floats.iter().map(move |one| (&one.window, float(one)));
            tiles.chain(floats)
        });
        let dragged = self.drag.as_ref().map(move |drag| match &drag.item {
            Item::Tile(one) => (&one.window, tile(one)),
            Item::Float(one) => (&one.window, float(one)),
        });
        rows.chain(dragged)
    }

    /// The floating window, also while the user drags it.
    fn float(&mut self, window: &W) -> Option<&mut Float<W>> {
        let dragged = self.drag.as_mut().and_then(|drag| match &mut drag.item {
            Item::Float(float) => Some(float),
            Item::Tile(_) => None,
        });
        let floats = self.workspaces.iter_mut().flat_map(|row| &mut row.floats);
        floats.chain(dragged).find(|float| float.window == *window)
    }

    /// The app drew a window with this size. Returns whether a floating window has a new size.
    pub fn drew(&mut self, window: &W, size: (f64, f64), is_answer: bool) -> bool {
        self.float(window)
            .is_some_and(|float| float.drew(size, is_answer))
    }

    fn tile_height(&self) -> f64 {
        (self.height - self.bars.0 - self.bars.1 - 2.0 * GAP).max(1.0)
    }

    /// The distance from the top of a workspace to its tiles.
    fn tile_top(&self) -> f64 {
        self.bars.0 + GAP
    }

    /// The distance from the top of the workspace to a tile, and the height of the tile.
    fn vertical(&self, tile: &Tile<W>) -> (f64, f64) {
        if tile.fullscreen.is_some() {
            (0.0, self.height)
        } else {
            (self.tile_top(), self.tile_height())
        }
    }

    /// Changes the space for the bars. Returns whether it is different from before.
    pub fn set_bars(&mut self, top: f64, bottom: f64) -> bool {
        let is_new = std::mem::replace(&mut self.bars, (top, bottom)) != (top, bottom);
        if is_new {
            self.keep_floats();
        }
        is_new
    }

    /// The size of a new window. The width is a part of the screen.
    pub fn new_size(&self, width: f64) -> (f64, f64) {
        let tile = Tile {
            width,
            ..Tile::new(())
        };
        (tile.pixels(self.width), self.tile_height())
    }

    /// The ID of the workspace with this name.
    pub fn find_name(&self, name: &str) -> Option<u64> {
        let mut rows = self.workspaces.iter();
        let row = rows.find(|row| row.name.as_deref() == Some(name))?;
        Some(row.id)
    }

    /// The position of a workspace. The default is the active one.
    fn row_or_active(&self, id: Option<u64>) -> usize {
        let mut rows = self.workspaces.iter();
        rows.position(|row| Some(row.id) == id)
            .unwrap_or(self.active)
    }

    /// The position of the workspace for a new window. If the user looks at an agent, the window opens
    /// in a new workspace below, and the user goes there.
    fn row_for_window(&mut self, id: Option<u64>, now: Duration) -> usize {
        let row = self.row_or_active(id);
        if self.workspaces[row].agent.is_none() {
            return row;
        }
        self.gesture_end(now);
        let row = self.row_or_active(id) + 1;
        // The last workspace is always empty.
        if row + 1 < self.workspaces.len() {
            self.insert_row(row, Workspace::new(), now);
        }
        self.go_to(row, now);
        row
    }

    /// Adds a workspace. The user continues to see the same one.
    fn insert_row(&mut self, index: usize, row: Workspace<W>, now: Duration) {
        self.rearrange(now, |monitor| {
            monitor.workspaces.insert(index, row);
            if index <= monitor.active {
                monitor.active += 1;
                monitor.view.shift(1.0);
            }
        });
    }

    /// Adds a workspace for the screen of an agent, below the other ones.
    pub fn add_agent(&mut self, agent: u64, name: &str, now: Duration) {
        let row = Workspace {
            name: Some(name.to_owned()),
            agent: Some(agent),
            ..Workspace::new()
        };
        // The last workspace stays empty.
        self.gesture_end(now);
        self.insert_row(self.workspaces.len() - 1, row, now);
    }

    /// The workspace of a stopped agent goes away when the user leaves it.
    pub fn remove_agent(&mut self, agent: u64, now: Duration) {
        let mut rows = self.workspaces.iter_mut();
        if let Some(row) = rows.find(|row| row.agent == Some(agent)) {
            row.agent = None;
            row.name = None;
            self.tidy(now);
        }
    }

    /// The visible workspaces of agents: the ID of the agent, and the space without the bars.
    pub fn agents(&self, now: Duration) -> Vec<(u64, Rect)> {
        let stack = self.stack(now);
        let area = self.free_area();
        let rows = self.workspaces.iter().enumerate();
        rows.filter_map(|(index, row)| {
            let rect = Rect {
                x: stack.left + area.x * stack.zoom,
                y: self.row_top(&stack, index, now) + area.y * stack.zoom,
                width: area.width * stack.zoom,
                height: area.height * stack.zoom,
            };
            Some((row.agent?, rect)).filter(|(_, rect)| self.is_visible(rect))
        })
        .collect()
    }

    /// The agent on the active workspace.
    pub fn active_agent(&self) -> Option<u64> {
        self.workspaces[self.active].agent
    }

    pub fn agent_name(&self, agent: u64) -> Option<&str> {
        let mut rows = self.workspaces.iter();
        let row = rows.find(|row| row.agent == Some(agent))?;
        row.name.as_deref()
    }

    /// Goes to the workspace of an agent. Returns whether it is here.
    pub fn show_agent(&mut self, agent: u64, now: Duration) -> bool {
        let mut rows = self.workspaces.iter();
        let id = rows.find(|row| row.agent == Some(agent)).map(|row| row.id);
        if let Some(id) = id {
            self.show_workspace(id, now);
        }
        id.is_some()
    }

    /// Adds a window next to the focused one in a workspace, or in the active workspace. The new
    /// window gets the focus of this workspace.
    pub fn insert(&mut self, id: Option<u64>, window: W, width: f64, now: Duration) {
        let row = self.row_for_window(id, now);
        let row = &mut self.workspaces[row];
        let index = (row.focus + 1).min(row.tiles.len());
        let tile = Tile {
            width,
            opening: Motion::open(now),
            ..Tile::new(window)
        };
        row.insert(index, tile, self.width, now);
        self.tidy(now);
    }

    pub fn size(&self) -> (f64, f64) {
        (self.width, self.height)
    }

    /// The size of a floating window, as parts of the free space.
    pub fn part_of_area(&self, (width, height): (f64, f64)) -> (f64, f64) {
        let area = self.free_area();
        ((area.width * width).round(), (area.height * height).round())
    }

    /// Adds a floating window with this size. A dialog opens in the center of its parent, and the
    /// other windows open in the center of the screen.
    pub fn insert_float(
        &mut self,
        id: Option<u64>,
        window: W,
        size: (f64, f64),
        parent: Option<&W>,
        now: Duration,
    ) {
        let area = self.free_area();
        let mut rows = self.workspaces.iter();
        let row = parent.and_then(|parent| rows.position(|row| row.has(parent)));
        let place = row.and_then(|index| self.place_in_row(index, parent?, now));
        let rect = floating::centered(&place.unwrap_or(area), size);
        let rect = floating::inside(&area, rect);
        let row = row.unwrap_or_else(|| self.row_for_window(id, now));
        let mut float = Float::new(window, rect);
        float.opening = Motion::open(now);
        self.workspaces[row].insert_float(float);
        self.tidy(now);
    }

    /// The place of a window in its workspace.
    fn place_in_row(&self, row: usize, window: &W, now: Duration) -> Option<Rect> {
        let row = &self.workspaces[row];
        if let Some(index) = row.float(window) {
            return Some(row.floats[index].rect);
        }
        let index = row.position(window)?;
        let (top, height) = self.vertical(&row.tiles[index]);
        Some(Rect {
            x: row.on_screen(index, self.width, now),
            y: top + row.tiles[index].lift.value(now),
            width: row.tiles[index].pixels(self.width),
            height,
        })
    }

    pub fn has(&self, window: &W) -> bool {
        self.workspaces.iter().any(|row| row.has(window))
    }

    pub fn is_floating(&self, window: &W) -> bool {
        self.workspaces
            .iter()
            .any(|row| row.float(window).is_some())
    }

    /// Makes the focused window floating, or puts it back into the row.
    pub fn toggle_floating(&mut self, now: Duration) {
        self.gesture_end(now);
        let Some(window) = self.active().focused().cloned() else {
            return;
        };
        let is_floating = self.is_floating(&window);
        self.leave_fullscreen(&window, now);
        if self.is_floating(&window) == is_floating {
            self.switch_kind(self.active, &window, now);
        }
    }

    /// Makes a tile floating, or puts a floating window into the row.
    fn switch_kind(&mut self, row: usize, window: &W, now: Duration) {
        let area = self.free_area();
        let width = self.width;
        let Some(old) = self.place_in_row(row, window, now) else {
            return;
        };
        let (tile_top, tile_height) = (self.tile_top(), self.tile_height());
        let row = &mut self.workspaces[row];
        // The window goes to its new size from the size that the user sees.
        let shrink = |extra: (Motion, Motion), size: (f64, f64)| {
            let width = old.width + extra.0.value(now) - size.0;
            let height = old.height + extra.1.value(now) - size.1;
            let extra = |distance| Motion::from_to(distance, 0.0, 0.0, now);
            (extra(width), extra(height))
        };
        match row.take(window, width, now) {
            Some(Item::Tile(tile)) => {
                let moved = Rect {
                    x: old.x + floating::STEP,
                    y: old.y + floating::STEP,
                    ..old
                };
                let rect = floating::inside(&area, tile.floated.unwrap_or(moved));
                let mut float = Float::new(tile.window, rect);
                float.resize((rect.width, rect.height), (0.0, 0.0));
                float.come_from((old.x, old.y), now);
                float.opening = tile.opening;
                float.extra = shrink(tile.extra, (rect.width, rect.height));
                row.insert_float(float);
            }
            Some(Item::Float(float)) => {
                // The window can still be on its way to its place.
                let (x, y) = float.position(now);
                let mut tile = Tile::new(float.window);
                tile.width = ((old.width + GAP) / (width - GAP)).clamp(MIN_WIDTH, 1.0);
                tile.floated = Some(old);
                tile.opening = float.opening;
                let index = (row.focus + 1).min(row.tiles.len());
                row.insert(index, tile, width, now);
                let place = row.on_screen(index, width, now);
                let tile = &mut row.tiles[index];
                tile.offset = Motion::from_to(x - place, 0.0, 0.0, now);
                tile.lift = Motion::from_to(y - tile_top, 0.0, 0.0, now);
                tile.extra = shrink(float.extra, (tile.pixels(width), tile_height));
            }
            None => {}
        }
    }

    /// The workspace with this window, and the index of its tile.
    fn find_tile(&self, window: &W) -> Option<(usize, usize)> {
        let mut rows = self.workspaces.iter().enumerate();
        rows.find_map(|(index, row)| Some((index, row.position(window)?)))
    }

    /// Makes a window as large as the screen. Returns whether the window is in a workspace here.
    pub fn enter_fullscreen(&mut self, window: &W, now: Duration) -> bool {
        self.gesture_end(now);
        let Some(row) = self.workspaces.iter().position(|row| row.has(window)) else {
            return false;
        };
        let was_floating = self.is_floating(window);
        if was_floating {
            self.switch_kind(row, window, now);
        }
        let (width, top) = (self.width, self.tile_top());
        let (full, height) = (self.height, self.tile_height());
        let row = &mut self.workspaces[row];
        if let Some(index) = row.position(window)
            && row.tiles[index].fullscreen.is_none()
        {
            row.enter_fullscreen(index, was_floating, width, now);
            let lift = &mut row.tiles[index].lift;
            *lift = Motion::from_to(lift.value(now) + top, 0.0, 0.0, now);
            let extra = &mut row.tiles[index].extra.1;
            *extra = Motion::from_to(extra.value(now) + height - full, 0.0, 0.0, now);
        }
        true
    }

    /// Gives a window its size and place from before.
    pub fn leave_fullscreen(&mut self, window: &W, now: Duration) {
        let Some((place, index)) = self.find_tile(window) else {
            return;
        };
        let (width, top) = (self.width, self.tile_top());
        let (full, height) = (self.height, self.tile_height());
        let Some(old) = self.workspaces[place].tiles[index].fullscreen else {
            return;
        };
        self.gesture_end(now);
        let row = &mut self.workspaces[place];
        row.leave_fullscreen(index, width, now);
        let lift = &mut row.tiles[index].lift;
        *lift = Motion::from_to(lift.value(now) - top, 0.0, 0.0, now);
        let extra = &mut row.tiles[index].extra.1;
        *extra = Motion::from_to(extra.value(now) + full - height, 0.0, 0.0, now);
        if old.was_floating {
            self.switch_kind(place, window, now);
        }
    }

    pub fn toggle_fullscreen(&mut self, now: Duration) {
        let Some(window) = self.active().focused().cloned() else {
            return;
        };
        let tile = self.find_tile(&window);
        if tile.is_some_and(|(row, tile)| self.workspaces[row].tiles[tile].fullscreen.is_some()) {
            self.leave_fullscreen(&window, now);
        } else {
            self.enter_fullscreen(&window, now);
        }
    }

    /// Whether a window fills the screen now, so that the bars are not visible.
    pub fn is_filled(&self) -> bool {
        let is_still = matches!(self.view, Motion::Rest(_)) && self.overview == Motion::Rest(0.0);
        is_still && self.drag.is_none() && self.active().is_filled()
    }

    /// The focus goes from the floating windows to the tiles, or back.
    pub fn switch_focus(&mut self, now: Duration) {
        self.gesture_end(now);
        self.workspaces[self.active].switch_focus();
    }

    /// Asks a floating window for a new size. The point `anchor` of the window stays.
    pub fn resize_float(&mut self, window: &W, size: (f64, f64), anchor: (f64, f64)) {
        if let Some(float) = self.float(window) {
            float.resize(size, anchor);
        }
    }

    /// Keeps each dialog in front of its parent.
    pub fn raise_dialogs(&mut self, is_dialog_of: impl Fn(&W, &W) -> bool) {
        for row in &mut self.workspaces {
            row.raise_dialogs(&is_dialog_of);
        }
    }

    /// Moves a floating window to the center of the screen.
    pub fn center(&mut self, window: &W, now: Duration) {
        let area = self.free_area();
        if let Some(float) = self.float(window) {
            let place = floating::centered(&area, (float.rect.width, float.rect.height));
            let place = floating::inside(&area, place);
            float.go_to((place.x, place.y), now);
        }
    }

    /// Removes a closed window. Returns whether it was on this output.
    pub fn remove(&mut self, window: &W, now: Duration) -> bool {
        let is_dragged = |drag: &mut Drag<W>| drag.item.window() == window;
        if self.drag.take_if(is_dragged).is_some() {
            return true;
        }
        let was_here = self.take(window, now).is_some();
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
        let Some(row) = rows.position(|row| row.has(window)) else {
            return false;
        };
        self.gesture_end(now);
        self.go_to(row, now);
        self.focus_window(window, now);
        true
    }

    /// Takes a window out of its workspace, to give it to a different one.
    pub fn take(&mut self, window: &W, now: Duration) -> Option<Item<W>> {
        let width = self.width;
        let mut rows = self.workspaces.iter_mut();
        rows.find_map(|row| row.take(window, width, now))
    }

    /// Adds a window at the end of a workspace. The active workspace does not change.
    pub fn give(&mut self, id: u64, item: Item<W>, now: Duration) {
        let width = self.width;
        let mut rows = self.workspaces.iter();
        // The workspace of an agent has no space for the window. The last one is always free.
        let row = rows.position(|row| row.id == id && row.agent.is_none());
        let row = row.unwrap_or(self.workspaces.len() - 1);
        let row = &mut self.workspaces[row];
        row.give(row.tiles.len(), item, width, now);
        // The window can come from a larger screen.
        self.keep_floats();
        self.tidy(now);
    }

    /// Changes the width of a tile, or the size of a floating window. The sizes are parts of the
    /// screen. Returns whether the window is on this output.
    pub fn set_size(&mut self, window: &W, (part, height): (f64, f64), now: Duration) -> bool {
        let size = self.part_of_area((part, height));
        if let Some(float) = self.float(window) {
            float.resize(size, (0.5, 0.5));
            return true;
        }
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
        let row = &mut self.workspaces[self.active];
        if row.float_focus.is_some() {
            row.focus_float_side(side);
        } else {
            row.focus_side(side, self.width, now);
        }
    }

    /// Gives the focus to a window of the active workspace.
    pub fn focus_window(&mut self, window: &W, now: Duration) {
        let row = &mut self.workspaces[self.active];
        if let Some(index) = row.float(window) {
            row.focus_float(index);
        } else if let Some(index) = row.position(window)
            && (index != row.focus || row.float_focus.is_some() || row.floats_in_front)
        {
            row.focus_tile(index, self.width, now);
        }
    }

    /// Gives the focus to a visible window, and scrolls nothing.
    pub fn hover(&mut self, window: &W) {
        let row = &mut self.workspaces[self.active];
        if self.gesture.is_some() {
            return;
        }
        if let Some(index) = row.position(window) {
            row.focus = index;
            row.float_focus = None;
        } else if row.float(window).is_some() {
            row.float_focus = Some(window.clone());
        }
    }

    pub fn move_side(&mut self, side: Side, now: Duration) {
        self.gesture_end(now);
        let area = self.free_area();
        let row = &mut self.workspaces[self.active];
        if let Some(float) = row.focused_float() {
            let step = match side {
                Side::Left => -floating::STEP,
                Side::Right => floating::STEP,
            };
            let rect = Rect {
                x: float.rect.x + step,
                ..float.rect
            };
            let rect = floating::reachable(&area, rect);
            float.go_to((rect.x, rect.y), now);
        } else {
            row.move_focused(side, self.width, now);
        }
    }

    pub fn resize_by(&mut self, change: f64, now: Duration) {
        let step = change * self.width;
        let row = &mut self.workspaces[self.active];
        if let Some(float) = row.focused_float() {
            // The app can still draw the last size.
            let (width, height) = float.ask.unwrap_or((float.rect.width, float.rect.height));
            float.resize((width + step, height), (0.5, 0.5));
        } else if let Some(tile) = row.tiles.get(row.focus) {
            let width = tile.part() + change;
            self.workspaces[self.active].resize_focused(width, self.width, now);
        }
    }

    /// Gives the focused tile the full width, or its width from before. As in niri, this does
    /// nothing for a floating window.
    pub fn toggle_full_width(&mut self, now: Duration) {
        self.gesture_end(now);
        let row = &mut self.workspaces[self.active];
        if row.float_focus.is_none() {
            row.toggle_full_width(self.width, now);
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
        let window = self.active().focused().cloned();
        let (Some(target), Some(window)) = (self.next_free_workspace(down), window) else {
            return;
        };
        let row = &mut self.workspaces[self.active];
        if let Some(item) = row.take(&window, self.width, now) {
            let row = &mut self.workspaces[target];
            let index = (row.focus + 1).min(row.tiles.len());
            row.give(index, item, self.width, now);
        }
        self.go_to(target, now);
        self.tidy(now);
    }

    /// The next workspace that can get a window.
    fn next_free_workspace(&self, down: bool) -> Option<usize> {
        let is_free = |index: &usize| self.workspaces[*index].agent.is_none();
        if down {
            (self.active + 1..self.workspaces.len()).find(is_free)
        } else {
            (0..self.active).rev().find(is_free)
        }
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
            } else if let Some(float) = row.float(&place.window) {
                row.focus_float(float);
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
            Some(
                Gesture::Overview { .. }
                | Gesture::Start { .. }
                | Gesture::Width { .. }
                | Gesture::Size { .. },
            )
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
        let row = &mut self.workspaces[self.active];
        if let Some(float) = row.focused_float() {
            let start = (float.rect.width, float.rect.height);
            self.gesture = Some(Gesture::Size { start });
        } else if let Some(tile) = row.tiles.get(row.focus) {
            let start = tile.part();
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
        } else if let Some(Gesture::Size { start }) = self.gesture
            && let Some(float) = self.workspaces[self.active].focused_float()
        {
            float.resize((start.0 * scale, start.1 * scale), (0.5, 0.5));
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
            Gesture::Start { .. } | Gesture::Width { .. } | Gesture::Size { .. } => {}
            Gesture::View { swipe, start, row } => {
                let scale = self.width / OUTPUT_DISTANCE;
                let end = start + swipe.end() * scale;
                let row = &mut self.workspaces[row];
                row.release((start, end), swipe.velocity() * scale, self.width, now);
                if !row.tiles.is_empty() {
                    row.float_focus = None;
                }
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
    /// open, it opens for a tile, and the active workspace is active again after the drag.
    pub fn drag_begin(&mut self, window: &W, (x, y): (f64, f64), now: Duration) -> bool {
        self.gesture_end(now);
        let mut placements = self.placements(now).into_iter();
        let Some(place) = placements.find(|place| place.window == *window) else {
            return false;
        };
        let mut rows = self.workspaces.iter();
        let Some(row) = rows.position(|row| row.has(window)) else {
            return false;
        };
        let active = self.active().id;
        let row = &mut self.workspaces[row];
        let index = row.position(window).unwrap_or_default();
        let Some(item) = row.take(window, self.width, now) else {
            return false;
        };
        let is_tile = matches!(item, Item::Tile(_));
        let part = |position: f64, start: f64, size: f64| ((position - start) / size).clamp(0., 1.);
        self.drag = Some(Drag {
            item,
            grab: (
                part(x, place.rect.x, place.rect.width),
                part(y, place.rect.y, place.rect.height),
            ),
            pointer: (x, y),
            home: (row.id, index),
        });
        if !self.is_overview && is_tile {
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
        let (width, height) = match &drag.item {
            Item::Tile(tile) => (tile.pixels(self.width), self.tile_height()),
            Item::Float(float) => (float.rect.width, float.rect.height),
        };
        let (width, height) = (width * zoom, height * zoom);
        Rect {
            x: drag.pointer.0 - drag.grab.0 * width,
            y: drag.pointer.1 - drag.grab.1 * height,
            width,
            height,
        }
    }

    /// The place where the dragged window goes, and the mark that shows it. A floating window stays
    /// where the user drops it, so it needs no mark in a workspace.
    fn target(&self, drag: &Drag<W>, now: Duration) -> (Target, Option<Rect>) {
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
        if !self.is_overview && self.back_to.is_none() {
            return (Target::Row(self.active, 0), None);
        }
        if place < 0.0 && !self.workspaces[0].is_empty() {
            return (Target::New(0), Some(gap(0)));
        }
        let mut index = (place.max(0.0) as usize).min(last);
        let is_agent = self.workspaces[index].agent.is_some();
        if is_agent || (place - index as f64) * stack.step >= height {
            index += 1;
            if index < last {
                return (Target::New(index), Some(gap(index)));
            }
            index = last;
        }
        let Item::Tile(dragged) = &drag.item else {
            return (Target::Row(index, 0), None);
        };

        let row = &self.workspaces[index];
        let x = (drag.pointer.0 - stack.left) / stack.zoom + row.view.value(now);
        let spans = (0..row.tiles.len()).map(|tile| row.span(tile, self.width));
        let tile = spans
            .filter(|(start, width)| start + width / 2.0 < x)
            .count();
        let (start, width) = if row.tiles.is_empty() {
            (0.0, dragged.pixels(self.width))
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
        (Target::Row(index, tile), Some(mark))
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
                self.insert_row(index, Workspace::new(), now);
                (index, 0)
            }
        };
        self.land(drag, row, Some(tile), now);
    }

    /// Puts the dragged window back to the place where it was.
    pub fn cancel_drag(&mut self, now: Duration) {
        self.stop_scroll(now);
        let Some(drag) = self.drag.take() else {
            return;
        };
        let mut rows = self.workspaces.iter();
        let row = rows.position(|row| row.id == drag.home.0);
        self.land(drag, row.unwrap_or(self.active), None, now);
    }

    /// Adds the dragged window to a workspace. It moves there from the place where the user sees it.
    /// Without an index, the window goes back to its old place.
    fn land(&mut self, drag: Drag<W>, row: usize, index: Option<usize>, now: Duration) {
        let row = if self.workspaces[row].agent.is_some() {
            self.workspaces.len() - 1
        } else {
            row
        };
        let rect = self.drag_rect(&drag, now);
        let stack = self.stack(now);
        let top = self.row_top(&stack, row, now);
        let x = (rect.x - stack.left) / stack.zoom;
        let y = (rect.y - top) / stack.zoom;
        let (width, tile_top) = (self.width, self.tile_top());
        let area = self.free_area();
        let row = &mut self.workspaces[row];
        match drag.item {
            Item::Tile(tile) => {
                let index = index.unwrap_or(drag.home.1).min(row.tiles.len());
                row.insert_here(index, tile, width, now);
                let place = row.on_screen(index, width, now);
                row.tiles[index].offset = Motion::from_to(x - place, 0.0, 0.0, now);
                row.tiles[index].lift = Motion::from_to(y - tile_top, 0.0, 0.0, now);
            }
            Item::Float(mut float) => {
                if index.is_some() {
                    float.rect = floating::reachable(&area, Rect { x, y, ..float.rect });
                }
                float.come_from((x, y), now);
                row.insert_float(float);
            }
        }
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
            && matches!(drag.item, Item::Tile(_))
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
            window: drag.item.window().clone(),
            rect: self.drag_rect(drag, now),
            zoom: stack.zoom,
            focused: true,
            dragged: true,
            floating: matches!(drag.item, Item::Float(_)),
            fullscreen: false,
            opening: match &drag.item {
                Item::Tile(tile) => tile.opening.value(now),
                Item::Float(float) => float.opening.value(now),
            },
            extra: (0.0, 0.0),
        });
        let mut floats = Vec::from_iter(dragged);
        let mut front = Vec::new();
        let mut back = Vec::new();
        for (index, row) in self.workspaces.iter().enumerate() {
            let top = self.row_top(&stack, index, now);
            // In the overview, only one window has the line.
            let has_line = self.drag.is_none() && (index == self.active || !self.is_overview);
            let is_hidden = index == self.active && row.hides_floats() && self.is_filled();
            for float in row.floats.iter().filter(|_| !is_hidden) {
                let (x, y) = float.position(now);
                let rect = Rect {
                    x: stack.left + x * stack.zoom,
                    y: top + y * stack.zoom,
                    width: float.rect.width * stack.zoom,
                    height: float.rect.height * stack.zoom,
                };
                let extra = (float.extra.0.value(now), float.extra.1.value(now));
                if self.is_visible(&rect.larger(extra, stack.zoom)) {
                    floats.push(Placement {
                        window: float.window.clone(),
                        rect,
                        zoom: stack.zoom,
                        focused: has_line && row.float_focus.as_ref() == Some(&float.window),
                        dragged: false,
                        floating: true,
                        fullscreen: false,
                        opening: float.opening.value(now),
                        extra,
                    });
                }
            }
            for (tile_index, tile) in row.tiles.iter().enumerate() {
                let is_focused = tile_index == row.focus;
                let x = row.on_screen(tile_index, self.width, now);
                let (tile_top, height) = self.vertical(tile);
                let y = tile_top + tile.lift.value(now);
                let fullscreen = tile.fullscreen.is_some();
                let rect = Rect {
                    x: stack.left + x * stack.zoom,
                    y: top + y * stack.zoom,
                    width: tile.pixels(self.width) * stack.zoom,
                    height: height * stack.zoom,
                };
                let extra = (tile.extra.0.value(now), tile.extra.1.value(now));
                if self.is_visible(&rect.larger(extra, stack.zoom)) {
                    let list = if is_focused { &mut front } else { &mut back };
                    list.push(Placement {
                        window: tile.window.clone(),
                        rect,
                        zoom: stack.zoom,
                        focused: is_focused
                            && has_line
                            && row.float_focus.is_none()
                            && (!fullscreen || self.is_overview),
                        dragged: false,
                        floating: false,
                        fullscreen,
                        opening: tile.opening.value(now),
                        extra,
                    });
                }
            }
        }
        floats.append(&mut front);
        floats.append(&mut back);
        floats
    }

    /// The ID of the workspace with a visible window, and the place of the window in it. The place does
    /// not depend on the overview, and not on the other workspaces.
    pub fn place_in_workspace(&self, window: &W, now: Duration) -> Option<(u64, Placement<W>)> {
        let mut places = self.placements(now).into_iter();
        let place = places.find(|place| place.window == *window && !place.dragged)?;
        let index = self.workspaces.iter().position(|row| row.has(window))?;
        let stack = self.stack(now);
        let rect = Rect {
            x: (place.rect.x - stack.left) / stack.zoom,
            y: (place.rect.y - self.row_top(&stack, index, now)) / stack.zoom,
            width: place.rect.width / stack.zoom,
            height: place.rect.height / stack.zoom,
        };
        let place = Placement {
            rect,
            zoom: 1.0,
            ..place
        };
        Some((self.workspaces[index].id, place))
    }

    /// Where the user sees this area of a workspace, if it is visible.
    pub fn on_output(&self, row: u64, rect: Rect, now: Duration) -> Option<Rect> {
        let index = self.workspaces.iter().position(|one| one.id == row)?;
        let stack = self.stack(now);
        let rect = Rect {
            x: stack.left + rect.x * stack.zoom,
            y: self.row_top(&stack, index, now) + rect.y * stack.zoom,
            width: rect.width * stack.zoom,
            height: rect.height * stack.zoom,
        };
        self.is_visible(&rect).then_some(rect)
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
        self.target(drag, now).1
    }

    /// Whether the full width of a window is visible. This is not important for a floating window,
    /// because the view does not move to it.
    pub fn is_fully_visible(&self, placement: &Placement<W>) -> bool {
        let rect = placement.rect;
        placement.floating || rect.x >= -0.5 && rect.x + rect.width <= self.width + 0.5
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
    use super::super::workspace::DEFAULT_WIDTH;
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
                monitor.insert(None, window, DEFAULT_WIDTH, ms(0));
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

    fn opening_of(monitor: &Monitor<usize>, window: usize, now: Duration) -> f64 {
        let mut places = monitor.placements(now).into_iter();
        places.find(|place| place.window == window).unwrap().opening
    }

    #[test]
    fn only_a_new_window_opens_slowly() {
        let mut monitor = monitor(&[1]);
        monitor.insert(None, 7, DEFAULT_WIDTH, ms(6000));
        assert_eq!(opening_of(&monitor, 7, ms(6000)), 0.0);
        assert_eq!(opening_of(&monitor, 0, ms(6000)), 1.0);
        // The layout has the full size from the start.
        let width = |now| place_of(&monitor, 7, now).unwrap().2;
        assert_eq!(width(ms(6000)), width(ms(9000)));
        assert!(monitor.settle(ms(6050)));
        // The window continues to open when it becomes a floating window.
        let before = opening_of(&monitor, 7, ms(6050));
        monitor.toggle_floating(ms(6050));
        assert!(monitor.is_floating(&7));
        assert_eq!(opening_of(&monitor, 7, ms(6050)), before);
        assert!(!monitor.settle(ms(9000)));
        assert_eq!(opening_of(&monitor, 7, ms(9000)), 1.0);
        monitor.toggle_floating(ms(9000));
        monitor.move_to_workspace(true, ms(9000));
        assert_eq!(opening_of(&monitor, 7, ms(9050)), 1.0);
    }

    /// The place and the size of a window that the user sees.
    fn seen(monitor: &Monitor<usize>, window: usize, now: u64) -> Rect {
        let mut places = monitor.placements(ms(now)).into_iter();
        let place = places.find(|place| place.window == window).unwrap();
        place.rect.larger(place.extra, place.zoom)
    }

    fn is_near(one: Rect, other: Rect) -> bool {
        let pairs = [
            (one.x, other.x),
            (one.y, other.y),
            (one.width, other.width),
            (one.height, other.height),
        ];
        pairs.iter().all(|(one, other)| (one - other).abs() < 0.01)
    }

    #[test]
    fn a_tile_gets_its_new_width_slowly() {
        let mut monitor = monitor(&[2]);
        monitor.focus_side(Side::Left, ms(5000));
        monitor.settle(ms(6000));
        let before = seen(&monitor, 0, 6000);
        monitor.set_size(&0, (0.3, 1.0), ms(6000));
        assert!(is_near(seen(&monitor, 0, 6000), before));
        // The layout has the new width from the start.
        let (_, _, width) = place_of(&monitor, 0, ms(6000)).unwrap();
        assert!((width - (990.0 * 0.3 - GAP)).abs() < 0.01);
        for now in [6000, 6020, 6050, 6100] {
            // The next tile stays at the edge.
            let (left, right) = (seen(&monitor, 0, now), seen(&monitor, 1, now));
            assert!((left.x + left.width + GAP - right.x).abs() < 0.01);
        }
        // A second change continues from the width that the user sees.
        let before = seen(&monitor, 0, 6050);
        assert!(before.width > width && before.width < 485.0);
        monitor.set_size(&0, (0.8, 1.0), ms(6050));
        assert!(is_near(seen(&monitor, 0, 6050), before));
        assert!(monitor.settle(ms(6100)));
        assert!(!monitor.settle(ms(9000)));
        let place = &monitor.placements(ms(9000))[0];
        assert_eq!((place.window, place.extra), (0, (0.0, 0.0)));
    }

    #[test]
    fn nothing_jumps_when_a_window_changes_its_kind() {
        let mut monitor = monitor(&[1]);
        monitor.set_bars(40.0, 0.0);
        let changes: [fn(&mut Monitor<usize>, Duration); 6] = [
            |monitor, now| monitor.toggle_fullscreen(now),
            |monitor, now| monitor.toggle_fullscreen(now),
            |monitor, now| monitor.toggle_floating(now),
            |monitor, now| monitor.toggle_fullscreen(now),
            |monitor, now| monitor.toggle_fullscreen(now),
            |monitor, now| monitor.toggle_floating(now),
        ];
        // The second time is in the middle of a movement.
        for (start, pause) in [(6000, 3000), (40_000, 40)] {
            for (step, change) in changes.iter().enumerate() {
                let now = start + pause * step as u64;
                monitor.settle(ms(now));
                let before = seen(&monitor, 0, now);
                change(&mut monitor, ms(now));
                let after = seen(&monitor, 0, now);
                assert!(
                    is_near(after, before),
                    "{pause} {step}: {before:?} {after:?}"
                );
            }
        }
        assert!(!monitor.settle(ms(90_000)));
    }

    #[test]
    fn the_picture_of_a_closed_window_stays_in_its_workspace() {
        let mut monitor = monitor(&[2, 1]);
        monitor.show_overview(true, ms(6000));
        // The overview is on its way.
        let before = seen(&monitor, 1, 6050);
        let (row, place) = monitor.place_in_workspace(&1, ms(6050)).unwrap();
        assert_eq!(place.zoom, 1.0);
        assert!((place.rect.width - 485.0).abs() < 0.01);
        monitor.remove(&1, ms(6050));
        let rect = |monitor: &Monitor<usize>, now| monitor.on_output(row, place.rect, ms(now));
        assert!(is_near(rect(&monitor, 6050).unwrap(), before));
        monitor.show_overview(false, ms(6050));
        monitor.settle(ms(9000));
        assert!(is_near(rect(&monitor, 9000).unwrap(), place.rect));
        // The user goes to a different workspace.
        monitor.focus_workspace(true, ms(9000));
        assert!(rect(&monitor, 9050).unwrap().y < place.rect.y);
        assert_eq!(rect(&monitor, 12000), None);
    }

    #[test]
    fn a_window_can_open_in_the_full_screen() {
        let mut monitor = monitor(&[1]);
        monitor.insert_float(None, 7, (200.0, 100.0), None, ms(6000));
        monitor.enter_fullscreen(&7, ms(6000));
        assert_eq!(opening_of(&monitor, 7, ms(6000)), 0.0);
        assert!(!monitor.is_filled());
        assert!(!monitor.settle(ms(9000)));
        assert!(monitor.is_filled());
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
        monitor.insert(None, 9, DEFAULT_WIDTH, ms(6100));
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
        other.insert(None, 7, DEFAULT_WIDTH, ms(0));
        other.move_to_workspace(true, ms(0));
        other.insert(None, 8, DEFAULT_WIDTH, ms(0));
        first.adopt(other, "DP-1", ms(6000));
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
    fn the_windows_go_back_when_the_output_comes_back() {
        let mut first = monitor(&[1]);
        let mut other = Monitor::new(2000.0, 900.0);
        other.insert(None, 7, DEFAULT_WIDTH, ms(0));
        first.adopt(other, "DP-1", ms(6000));
        first.focus_workspace(true, ms(6000));
        first.settle(ms(9000));
        assert_eq!(first.focused(), Some(&7));
        assert!(first.give_back("DP-2", ms(9000)).is_empty());
        let rows = first.give_back("DP-1", ms(9000));
        assert_eq!((rows.len(), windows(&first)), (1, vec![vec![0], vec![]]));
        let mut other = Monitor::new(2000.0, 900.0);
        other.receive(rows, ms(9000));
        other.settle(ms(12000));
        assert_eq!(windows(&other), [vec![7], vec![]]);
        assert_eq!(other.focused(), Some(&7));
        let place = other.placements(ms(12000));
        assert!(other.is_fully_visible(&place[0]));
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

    /// Two tiles, and a floating window with the number 9 in the center.
    fn with_float() -> Monitor<usize> {
        let mut monitor = monitor(&[2, 1]);
        monitor.insert_float(None, 9, (400.0, 200.0), None, ms(5000));
        monitor
    }

    #[test]
    fn a_floating_window_is_in_front() {
        let mut monitor = with_float();
        assert_eq!(monitor.focused(), Some(&9));
        assert_eq!(monitor.placements(ms(6000))[0].window, 9);
        let rect = rect_of(&monitor, 9, 6000);
        assert_eq!((rect.x, rect.y), (300.0, 200.0));
        monitor.switch_focus(ms(6000));
        assert_eq!(monitor.focused(), Some(&1));
        // It stays in front without the focus.
        assert_eq!(monitor.placements(ms(6000))[0].window, 9);
        monitor.switch_focus(ms(6000));
        monitor.move_side(Side::Right, ms(6000));
        assert_eq!(rect_of(&monitor, 9, 9000).x, 350.0);
        // A dialog opens in the center of its parent, and gives the focus back to it.
        monitor.insert_float(None, 10, (100.0, 100.0), Some(&9), ms(9000));
        let rect = rect_of(&monitor, 10, 9000);
        assert_eq!((rect.x, rect.y), (500.0, 250.0));
        monitor.remove(&10, ms(9000));
        assert_eq!(monitor.focused(), Some(&9));
        monitor.remove(&9, ms(9000));
        assert_eq!(monitor.focused(), Some(&1));
    }

    #[test]
    fn a_dialog_stays_in_front_of_its_parent() {
        let mut monitor = with_float();
        for window in [10, 11, 12] {
            monitor.insert_float(None, window, (100.0, 100.0), None, ms(5000));
        }
        let order = |monitor: &Monitor<usize>| {
            let floats = &monitor.workspaces[0].floats;
            floats.iter().map(|float| float.window).collect::<Vec<_>>()
        };
        // 11 is a dialog of 10, and 10 is a dialog of 9.
        monitor.focus_window(&9, ms(5000));
        assert_eq!(order(&monitor), [9, 12, 11, 10]);
        monitor.raise_dialogs(|dialog, parent| dialog - 1 == *parent && *dialog < 12);
        assert_eq!(order(&monitor), [11, 10, 9, 12]);
        assert_eq!(monitor.focused(), Some(&9));
        // A circle of parents does not stop the compositor.
        monitor.raise_dialogs(|_, _| true);
    }

    #[test]
    fn a_window_floats_and_goes_back() {
        let mut monitor = monitor(&[2]);
        monitor.toggle_floating(ms(6000));
        assert_eq!(windows(&monitor)[0], [0]);
        assert_eq!(monitor.focused(), Some(&1));
        // The size is the same, so the window can go to the right only until the edge.
        let rect = rect_of(&monitor, 1, 9000);
        assert_eq!((rect.x, rect.width), (515.0, 485.0));
        monitor.toggle_floating(ms(9000));
        assert_eq!(windows(&monitor)[0], [0, 1]);
        assert!((monitor.workspaces[0].tiles[1].width - 0.5).abs() < 0.001);
        // The last window of a workspace can float too, and the workspace stays.
        monitor.move_to_workspace(true, ms(9000));
        monitor.toggle_floating(ms(9000));
        monitor.settle(ms(12000));
        assert_eq!((monitor.active, monitor.workspaces.len()), (1, 3));
        assert_eq!(monitor.focused(), Some(&1));
    }

    #[test]
    fn a_drag_moves_a_floating_window() {
        let mut monitor = with_float();
        assert!(monitor.drag_begin(&9, (400.0, 250.0), ms(6000)));
        monitor.drag_to(200.0, 300.0);
        // There is no place in the row for it.
        assert_eq!(monitor.mark(ms(6000)), None);
        monitor.drop_here(ms(6100));
        assert!(!monitor.drag_end(ms(6100)));
        let rect = rect_of(&monitor, 9, 9000);
        assert_eq!((rect.x, rect.y), (100.0, 250.0));

        // In the overview, it can go to a different workspace.
        monitor.show_overview(true, ms(9000));
        monitor.settle(ms(12000));
        let rect = rect_of(&monitor, 9, 12000);
        monitor.drag_begin(&9, (rect.x + 5.0, rect.y + 5.0), ms(12000));
        monitor.drag_to(rect.x + 5.0, rect.y + 235.0);
        monitor.drop_here(ms(12000));
        monitor.drag_end(ms(12000));
        assert_eq!(monitor.workspaces[1].floats.len(), 1);
        // And it goes back after Esc.
        let rect = rect_of(&monitor, 9, 15000);
        let old = monitor.workspaces[1].floats[0].rect;
        monitor.drag_begin(&9, (rect.x, rect.y), ms(15000));
        monitor.drag_to(0.0, 0.0);
        monitor.cancel_drag(ms(15000));
        assert_eq!(monitor.workspaces[1].floats[0].rect, old);
    }

    fn place_of(monitor: &Monitor<usize>, window: usize, now: Duration) -> Option<(f64, f64, f64)> {
        let places = monitor.placements(now);
        let place = places.iter().find(|place| place.window == window)?;
        Some((place.rect.x, place.rect.y, place.rect.width))
    }

    #[test]
    fn a_window_fills_the_screen_and_goes_back() {
        let mut monitor = monitor(&[3]);
        monitor.set_bars(40.0, 0.0);
        monitor.focus_side(Side::Left, ms(6000));
        assert!(!monitor.settle(ms(9000)));
        let before = monitor.placements(ms(9000));
        monitor.toggle_fullscreen(ms(9000));
        // It starts at its old place, and the bar goes away at the end.
        let (x, y, _) = place_of(&monitor, 1, ms(9000)).unwrap();
        let old = before.iter().find(|place| place.window == 1).unwrap().rect;
        assert!((x - old.x).abs() < 0.01 && (y - old.y).abs() < 0.01);
        assert!(!monitor.is_filled());
        assert!(!monitor.settle(ms(12000)));
        assert!(monitor.is_filled());
        assert_eq!(place_of(&monitor, 1, ms(12000)), Some((0.0, 0.0, 1000.0)));
        let request = monitor.windows().find(|(window, _)| **window == 1);
        let request = request.unwrap().1;
        assert_eq!((request.size, request.fullscreen), ((1000.0, 600.0), true));
        // The width stays the same for later.
        monitor.resize_by(0.1, ms(12000));
        monitor.toggle_fullscreen(ms(13000));
        assert!(!monitor.settle(ms(16000)));
        assert_eq!(monitor.placements(ms(16000)), before);
    }

    #[test]
    fn a_window_gets_the_full_width_and_goes_back() {
        let mut monitor = monitor(&[2]);
        monitor.resize_by(-0.1, ms(6000));
        monitor.settle(ms(9000));
        let before = monitor.placements(ms(9000));
        let full = Some((GAP, GAP, 1000.0 - 2.0 * GAP));
        monitor.toggle_full_width(ms(9000));
        monitor.settle(ms(12000));
        assert_eq!(place_of(&monitor, 1, ms(12000)), full);
        assert!(!monitor.is_filled());
        // The full width stays when the size of the screen changes, and after the full screen.
        monitor.resize(800.0, 600.0, ms(12000));
        monitor.resize(1000.0, 600.0, ms(12000));
        monitor.toggle_fullscreen(ms(12000));
        monitor.toggle_full_width(ms(12000));
        monitor.toggle_fullscreen(ms(15000));
        monitor.settle(ms(18000));
        assert_eq!(place_of(&monitor, 1, ms(18000)), full);
        monitor.toggle_full_width(ms(18000));
        monitor.settle(ms(21000));
        assert_eq!(monitor.placements(ms(21000)), before);
        // The next change of the width starts from the full width.
        monitor.toggle_full_width(ms(21000));
        monitor.resize_by(-0.1, ms(21000));
        monitor.settle(ms(24000));
        let (_, _, width) = place_of(&monitor, 1, ms(24000)).unwrap();
        assert!((width - (990.0 * 0.9 - GAP)).abs() < 0.01);
    }

    #[test]
    fn a_floating_window_does_not_get_the_full_width() {
        let mut monitor = monitor(&[1]);
        monitor.insert_float(None, 7, (200.0, 100.0), None, ms(6000));
        let before = monitor.placements(ms(9000));
        monitor.toggle_full_width(ms(6000));
        assert_eq!(monitor.placements(ms(9000)), before);
        Monitor::<usize>::new(1000.0, 600.0).toggle_full_width(ms(0));
    }

    #[test]
    fn the_windows_of_the_user_do_not_go_to_an_agent() {
        // The user is on an empty workspace, which is the last one.
        let mut monitor = monitor(&[1]);
        monitor.focus_workspace(true, ms(6000));
        monitor.settle(ms(9000));
        let last = monitor.active_id();
        monitor.add_agent(5, "agent", ms(9000));
        assert_eq!(
            (monitor.active_id(), monitor.agents(ms(9000))),
            (last, vec![])
        );
        assert_eq!(windows(&monitor), [vec![0], vec![], vec![]]);
        // The user looks at the agent, and opens a window. It opens below.
        monitor.focus_workspace(false, ms(9000));
        monitor.settle(ms(12000));
        let place = Rect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 600.0,
        };
        assert_eq!(monitor.agents(ms(12000)), [(5, place)]);
        assert!(!monitor.is_filled() && monitor.focused().is_none());
        monitor.insert(None, 7, DEFAULT_WIDTH, ms(12000));
        monitor.settle(ms(15000));
        assert_eq!(windows(&monitor), [vec![0], vec![], vec![7], vec![]]);
        assert_eq!(monitor.focused(), Some(&7));
        // A window goes past the agent.
        monitor.move_to_workspace(false, ms(15000));
        monitor.settle(ms(18000));
        assert_eq!(windows(&monitor), [vec![0, 7], vec![], vec![]]);
        let agent = monitor.workspaces()[1].id;
        let item = monitor.take(&7, ms(18000)).unwrap();
        monitor.give(agent, item, ms(18000));
        assert_eq!(windows(&monitor), [vec![0], vec![], vec![7], vec![]]);
        // The workspace goes away with the agent.
        monitor.remove_agent(5, ms(18000));
        assert_eq!(windows(&monitor), [vec![0], vec![7], vec![]]);
    }

    #[test]
    fn a_window_that_is_dropped_on_an_agent_gets_a_new_workspace() {
        let mut monitor = monitor(&[2]);
        monitor.add_agent(5, "agent", ms(6000));
        monitor.show_overview(true, ms(6000));
        monitor.settle(ms(9000));
        let (_, place) = monitor.agents(ms(9000))[0];
        assert_eq!((place.width, place.height), (500.0, 300.0));
        assert!(monitor.drag_begin(&1, (600.0, 300.0), ms(9000)));
        monitor.drag_to(500.0, place.y + 20.0);
        monitor.drop_here(ms(9000));
        monitor.drag_end(ms(9000));
        assert_eq!(windows(&monitor), [vec![0], vec![], vec![1], vec![]]);
    }

    #[test]
    fn the_bar_is_visible_while_the_view_moves() {
        let mut monitor = monitor(&[1, 1]);
        monitor.toggle_fullscreen(ms(6000));
        monitor.settle(ms(9000));
        assert!(monitor.is_filled());
        monitor.show_overview(true, ms(9000));
        assert!(!monitor.is_filled());
        monitor.show_overview(false, ms(12000));
        monitor.settle(ms(15000));
        assert!(monitor.is_filled());
        monitor.focus_workspace(true, ms(15000));
        assert!(!monitor.is_filled());
        monitor.settle(ms(18000));
        assert!(!monitor.is_filled());
        monitor.focus_workspace(false, ms(18000));
        monitor.settle(ms(21000));
        assert!(monitor.is_filled());
    }

    #[test]
    fn a_full_screen_hides_the_floating_windows_behind_it() {
        let mut monitor = monitor(&[1]);
        monitor.insert_float(None, 7, (200.0, 100.0), None, ms(6000));
        monitor.focus_window(&0, ms(6000));
        monitor.toggle_fullscreen(ms(6000));
        monitor.settle(ms(9000));
        assert_eq!(place_of(&monitor, 7, ms(9000)), None);
        // A new dialog is visible, also when the pointer leaves it.
        monitor.insert_float(None, 8, (200.0, 100.0), Some(&0), ms(9000));
        assert!(place_of(&monitor, 8, ms(9000)).is_some());
        assert!(monitor.is_filled());
        monitor.hover(&0);
        assert_eq!(monitor.focused(), Some(&0));
        assert!(place_of(&monitor, 8, ms(9000)).is_some());
        monitor.focus_window(&0, ms(9000));
        assert_eq!(place_of(&monitor, 8, ms(9000)), None);
    }

    #[test]
    fn a_floating_window_floats_again_after_the_full_screen() {
        let mut monitor = monitor(&[1]);
        monitor.insert_float(None, 7, (200.0, 100.0), None, ms(6000));
        let before = place_of(&monitor, 7, ms(6000));
        assert!(monitor.enter_fullscreen(&7, ms(6000)));
        monitor.settle(ms(9000));
        assert!(!monitor.is_floating(&7) && monitor.is_filled());
        monitor.leave_fullscreen(&7, ms(9000));
        monitor.settle(ms(12000));
        assert!(monitor.is_floating(&7));
        monitor.drew(&7, (200.0, 100.0), true);
        assert_eq!(place_of(&monitor, 7, ms(12000)), before);
        assert_eq!(monitor.focused(), Some(&7));
        // Mod+F also ends the full screen.
        monitor.enter_fullscreen(&0, ms(12000));
        monitor.settle(ms(15000));
        monitor.focus_window(&0, ms(15000));
        monitor.toggle_floating(ms(15000));
        assert!(monitor.is_floating(&0));
        assert!(!monitor.enter_fullscreen(&99, ms(15000)));
    }

    #[test]
    fn a_full_window_goes_to_a_different_workspace() {
        let mut monitor = monitor(&[2]);
        monitor.toggle_fullscreen(ms(6000));
        monitor.settle(ms(9000));
        monitor.move_to_workspace(true, ms(9000));
        monitor.settle(ms(12000));
        assert!(monitor.is_filled());
        assert_eq!(windows(&monitor), [vec![0], vec![1], vec![]]);
        // A window that opens next to it takes the focus.
        monitor.insert(None, 5, DEFAULT_WIDTH, ms(12000));
        monitor.settle(ms(15000));
        assert!(!monitor.is_filled());
        monitor.remove(&5, ms(15000));
        monitor.settle(ms(18000));
        assert!(monitor.is_filled());
    }

    #[test]
    fn a_window_can_open_on_a_different_workspace() {
        let mut monitor = monitor(&[1, 1]);
        let ids: Vec<_> = monitor.workspaces().iter().map(|row| row.id).collect();
        monitor.set_name(ids[1], Some("home".into()), ms(0));
        let active = monitor.active_id();
        let home = monitor.find_name("home");
        assert_eq!(home, Some(ids[1]));
        assert_eq!(monitor.find_name("work"), None);
        monitor.insert(home, 8, 0.25, ms(1000));
        monitor.insert_float(home, 9, (100.0, 100.0), None, ms(1000));
        assert_eq!(monitor.active_id(), active);
        let home = &monitor.workspaces()[1];
        assert!(home.has(&8) && home.has(&9));
        let width = home.tiles.iter().find(|tile| tile.window == 8);
        assert_eq!(width.map(|tile| tile.width), Some(0.25));
    }
}
