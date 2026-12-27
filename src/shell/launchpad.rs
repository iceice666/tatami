//! The state of the Launchpad. `view.rs` draws it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use iced::mouse::ScrollDelta;
use iced::window::Id;
use iced::{Point, Size};

use super::geometry;
use super::search::{Found, search};
use crate::action::Action;
use crate::apps::App;
use crate::ipc::{self, Request};
use crate::layout::{Item, Layout};
use crate::place::Checkout;
use crate::projects::Project;

pub const SEARCH: &str = "launchpad-search";
pub const FOLDER_NAME: &str = "launchpad-folder-name";

const DRAG_DISTANCE: f32 = 8.0;
/// Near the left and right edges of the screen, a dragged icon changes the page.
const EDGE: f32 = 48.0;
pub const EDGE_DELAY: Duration = Duration::from_millis(600);
/// The distance of a touchpad swipe that changes the page.
const SWIPE: f32 = 60.0;
/// A pause of this length ends a swipe.
const SWIPE_END: Duration = Duration::from_millis(150);

pub struct Launchpad {
    pub window: Id,
    pub apps: Vec<App>,
    pub layout: Layout,
    pub projects: Vec<Project>,
    pub size: Size,
    /// The text in the search box. If `branch_of` is set, this is the name of the new branch.
    pub query: String,
    pub found: Vec<Found>,
    /// Page 0 has the projects. The other pages have the apps.
    pub page: usize,
    /// The selected item of the current list: the search results, the apps in the open folder,
    /// the rows of the projects page, or the items of all app pages.
    pub selected: Option<usize>,
    /// The index in the layout of the open folder.
    pub folder: Option<usize>,
    pub renaming: bool,
    /// The repository that gets a new worktree.
    pub branch_of: Option<Checkout>,
    /// The first visible row of the projects page.
    pub first_row: usize,
    /// The row with the worktree that a second click removes.
    pub confirm: Option<usize>,
    /// The second press of Delete removes a worktree. A long press sends the same event many times,
    /// so only a press after a release counts.
    delete_is_down: bool,
    pub cursor: Point,
    press: Option<Press>,
    swipe: Swipe,
    /// The number of times that the dragged icon came to an edge, and whether it is there now.
    edge: (u64, bool),
}

struct Press {
    hit: Hit,
    at: Point,
    dragging: bool,
}

struct Swipe {
    distance: f32,
    last: Instant,
    finished: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Opened(Size),
    Query(String),
    FolderName(String),
    Key(Key, Modifiers),
    KeyReleased(Key),
    Moved(Point),
    Pressed,
    Released,
    Scrolled(ScrollDelta),
    /// The dragged icon was at the edge for some time.
    Edge(u64),
}

/// The work that the shell must do after a message.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub focus: Option<&'static str>,
    pub edge_timer: Option<u64>,
    pub request: Option<Request>,
    pub close: bool,
}

/// The part of the Launchpad at a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// An item of the current list.
    Item(usize),
    RowAction(usize),
    Dot(usize),
    Search,
    FolderName,
    FolderPanel,
    Empty,
}

/// The position where a dragged icon goes. The numbers are indexes of `Launchpad::items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Gap(usize),
    Onto(usize),
}

/// A row of the projects page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row<'a> {
    Main(&'a Checkout),
    Worktree(&'a Checkout),
}

impl<'a> Row<'a> {
    pub fn checkout(self) -> &'a Checkout {
        match self {
            Self::Main(checkout) | Self::Worktree(checkout) => checkout,
        }
    }
}

impl Launchpad {
    pub fn new(window: Id, data: ipc::Launchpad) -> Self {
        Self {
            window,
            apps: data.apps,
            layout: data.layout,
            projects: data.projects,
            size: Size::ZERO,
            query: String::new(),
            found: Vec::new(),
            page: 1,
            selected: None,
            folder: None,
            renaming: false,
            branch_of: None,
            first_row: 0,
            confirm: None,
            delete_is_down: false,
            cursor: Point::new(-1.0, -1.0),
            press: None,
            swipe: Swipe {
                distance: 0.0,
                last: Instant::now(),
                finished: false,
            },
            edge: (0, false),
        }
    }

    pub fn update(&mut self, message: Message) -> Outcome {
        let pointer_moved = matches!(message, Message::Moved(_) | Message::Scrolled(_));
        let outcome = self.handle(message);
        if self.shows_projects() {
            self.select_row(pointer_moved);
        }
        outcome
    }

    /// The keys use the selected row, so the projects page always has one. The pointer also selects.
    fn select_row(&mut self, pointer_moved: bool) {
        if !pointer_moved && self.selected.is_some() {
            return;
        }
        let row = match self.hit(self.cursor) {
            Hit::Item(row) | Hit::RowAction(row) => Some(row),
            _ => None,
        };
        let first = (!self.rows().is_empty()).then_some(self.first_row);
        let new = row.or(self.selected).or(first);
        if new != self.selected {
            self.selected = new;
            self.confirm = None;
        }
    }

    fn handle(&mut self, message: Message) -> Outcome {
        let mut outcome = Outcome::default();
        match message {
            Message::Opened(size) => {
                self.size = size;
                self.page = self.page.min(self.page_count() - 1);
                outcome.focus = Some(self.input());
            }
            // The text input also sends this message if the Delete key changes nothing.
            Message::Query(query) if query == self.query => {}
            Message::Query(query) => {
                self.query = query;
                self.folder = None;
                self.renaming = false;
                self.confirm = None;
                self.found = if self.is_searching() {
                    search(&self.query, &self.apps, &self.projects)
                } else {
                    Vec::new()
                };
                self.selected = (!self.found.is_empty()).then_some(0);
            }
            Message::FolderName(name) => {
                if let Some(folder) = self.folder {
                    self.layout.rename(folder, &name);
                }
            }
            Message::Key(Key::Named(Named::Delete), _)
                if std::mem::replace(&mut self.delete_is_down, true) => {}
            Message::Key(key, modifiers) => return self.key(&key, modifiers),
            Message::KeyReleased(Key::Named(Named::Delete)) => self.delete_is_down = false,
            Message::KeyReleased(_) => {}
            Message::Moved(point) => {
                self.cursor = point;
                outcome.edge_timer = self.drag();
            }
            Message::Pressed => {
                self.press = Some(Press {
                    hit: self.hit(self.cursor),
                    at: self.cursor,
                    dragging: false,
                });
            }
            Message::Released => {
                let Some(press) = self.press.take() else {
                    return outcome;
                };
                self.edge.1 = false;
                outcome = if press.dragging {
                    self.drop_item(press.hit)
                } else if press.hit == self.hit(self.cursor) {
                    self.click(press.hit)
                } else {
                    outcome
                };
                // A click outside the text input removes the focus from it.
                if press.hit != Hit::Search {
                    outcome.focus = Some(self.input());
                }
            }
            Message::Scrolled(delta) => self.scroll(delta, Instant::now()),
            Message::Edge(count) if self.edge == (count, true) => {
                let next = if self.cursor.x < EDGE {
                    self.page.saturating_sub(1)
                } else {
                    self.page + 1
                };
                self.page = next.clamp(1, self.page_count() - 1);
                self.edge.0 += 1;
                outcome.edge_timer = Some(self.edge.0);
            }
            Message::Edge(_) => {}
        }
        outcome
    }

    /// The text input that must have the focus.
    fn input(&self) -> &'static str {
        if self.renaming { FOLDER_NAME } else { SEARCH }
    }

    pub fn is_searching(&self) -> bool {
        self.branch_of.is_none() && !self.query.trim().is_empty()
    }

    fn shows_projects(&self) -> bool {
        self.page == 0 && self.branch_of.is_none() && !self.is_searching() && self.folder.is_none()
    }

    pub fn app(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|app| app.id == id)
    }

    /// The items that have an installed app, with their indexes in the layout.
    pub fn items(&self) -> Vec<(usize, &Item)> {
        self.layout
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.apps().iter().any(|id| self.app(id).is_some()))
            .collect()
    }

    /// The installed apps of an item, with their indexes in the folder.
    pub fn installed(&self, item: usize) -> Vec<(usize, &App)> {
        self.layout.items[item]
            .apps()
            .iter()
            .enumerate()
            .filter_map(|(index, id)| Some((index, self.app(id)?)))
            .collect()
    }

    pub fn rows(&self) -> Vec<Row<'_>> {
        self.projects
            .iter()
            .flat_map(|project| {
                std::iter::once(Row::Main(&project.main))
                    .chain(project.worktrees.iter().map(Row::Worktree))
            })
            .collect()
    }

    pub fn page_count(&self) -> usize {
        1 + self
            .items()
            .len()
            .div_ceil(geometry::apps(self.size).len())
            .max(1)
    }

    /// The number of items in the current list.
    fn len(&self) -> usize {
        if self.branch_of.is_some() {
            0
        } else if self.is_searching() {
            // There is only one page of results.
            self.found.len().min(geometry::apps(self.size).len())
        } else if let Some(folder) = self.folder {
            self.installed(folder).len()
        } else if self.page == 0 {
            self.rows().len()
        } else {
            self.items().len()
        }
    }

    fn visible_rows(&self) -> usize {
        (geometry::list(self.size).height / geometry::ROW_HEIGHT).round() as usize
    }

    /// The dragged item: its index in the current list.
    pub fn dragged(&self) -> Option<usize> {
        match self.press {
            Some(Press {
                hit: Hit::Item(index),
                dragging: true,
                ..
            }) => Some(index),
            _ => None,
        }
    }

    pub fn hit(&self, point: Point) -> Hit {
        if geometry::search(self.size).contains(point) {
            return Hit::Search;
        }
        if self.branch_of.is_some() {
            return Hit::Empty;
        }
        let item = |index: usize| {
            if index < self.len() {
                Hit::Item(index)
            } else {
                Hit::Empty
            }
        };
        let grid = geometry::apps(self.size);
        if self.is_searching() {
            return grid.cell_at(point).map_or(Hit::Empty, item);
        }
        if self.folder.is_some() {
            let (panel, grid) = geometry::folder(self.size, self.len());
            return if !panel.contains(point) {
                Hit::Empty
            } else if point.y < panel.y + geometry::FOLDER_TITLE {
                Hit::FolderName
            } else {
                match grid.cell_at(point).map(item) {
                    Some(hit @ Hit::Item(_)) => hit,
                    _ => Hit::FolderPanel,
                }
            };
        }
        if let Some(page) = geometry::dot_at(self.size, self.page_count(), point) {
            return Hit::Dot(page);
        }
        if self.page == 0 {
            let list = geometry::list(self.size);
            if !list.contains(point) {
                return Hit::Empty;
            }
            let row = self.first_row + ((point.y - list.y) / geometry::ROW_HEIGHT) as usize;
            return match item(row) {
                Hit::Item(row) if point.x > list.x + list.width - geometry::ROW_ACTION => {
                    Hit::RowAction(row)
                }
                hit => hit,
            };
        }
        grid.cell_at(point)
            .map_or(Hit::Empty, |cell| item((self.page - 1) * grid.len() + cell))
    }

    fn click(&mut self, hit: Hit) -> Outcome {
        let confirm = self.confirm.take();
        self.renaming = hit == Hit::FolderName;
        match hit {
            Hit::Item(index) => return self.open(index, false),
            Hit::RowAction(row) => return self.row_action(row, confirm),
            Hit::Dot(page) => self.go_to(page),
            Hit::Empty => return self.back(),
            Hit::Search | Hit::FolderName | Hit::FolderPanel => {}
        }
        self.save_if_renamed(hit)
    }

    /// Saves the layout after the end of a change of the folder name.
    fn save_if_renamed(&self, hit: Hit) -> Outcome {
        Outcome {
            request: (self.folder.is_some() && hit != Hit::FolderName).then(|| self.save()),
            ..Default::default()
        }
    }

    fn save(&self) -> Request {
        Request::SaveLayout(self.layout.clone())
    }

    /// Goes back one step: first out of the current mode, then out of the Launchpad.
    fn back(&mut self) -> Outcome {
        let mut outcome = Outcome {
            focus: Some(SEARCH),
            ..Default::default()
        };
        self.confirm = None;
        self.selected = None;
        if self.branch_of.take().is_some() || !self.query.is_empty() {
            self.query.clear();
            self.found.clear();
        } else if self.folder.is_some() {
            outcome.request = Some(self.save());
            if !std::mem::take(&mut self.renaming) {
                self.folder = None;
            }
        } else {
            outcome.close = true;
        }
        outcome
    }

    fn go_to(&mut self, page: usize) {
        let page = page.min(self.page_count() - 1);
        if page != self.page {
            self.page = page;
            self.selected = None;
            self.confirm = None;
        }
    }

    fn open(&mut self, index: usize, new_window: bool) -> Outcome {
        let launch = |app: &App| Action::Launch {
            id: app.id.clone(),
            new_window,
        };
        let open = |checkout: &Checkout| Action::Open {
            path: checkout.path.clone(),
        };
        let action = if self.is_searching() {
            match &self.found[index] {
                Found::App(app) => launch(app),
                Found::Project(checkout) => open(checkout),
            }
        } else if let Some(folder) = self.folder {
            launch(self.installed(folder)[index].1)
        } else if self.page == 0 {
            open(self.rows()[index].checkout())
        } else {
            let (item, kind) = self.items()[index];
            if matches!(kind, Item::Folder { .. }) {
                self.folder = Some(item);
                self.selected = None;
                return Outcome::default();
            }
            launch(self.installed(item)[0].1)
        };
        finish(action)
    }

    fn row_action(&mut self, row: usize, confirm: Option<usize>) -> Outcome {
        match self.rows()[row] {
            Row::Main(checkout) => {
                self.branch_of = Some(checkout.clone());
                self.selected = None;
                Outcome::default()
            }
            Row::Worktree(checkout) if confirm == Some(row) => finish(Action::CloseWorktree {
                path: checkout.path.clone(),
            }),
            Row::Worktree(_) => {
                self.confirm = Some(row);
                Outcome::default()
            }
        }
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> Outcome {
        if *key == Key::Named(Named::Escape) {
            return self.back();
        }
        if self.renaming {
            if *key == Key::Named(Named::Enter) {
                self.renaming = false;
                return Outcome {
                    focus: Some(SEARCH),
                    request: Some(self.save()),
                    ..Default::default()
                };
            }
            return Outcome::default();
        }
        if let Some(repo) = &self.branch_of {
            if *key == Key::Named(Named::Enter) && !self.query.trim().is_empty() {
                return finish(Action::NewWorktree {
                    repo: repo.path.clone(),
                    branch: self.query.trim().to_owned(),
                });
            }
            return Outcome::default();
        }

        match key.as_ref() {
            Key::Named(Named::Enter) => {
                if let Some(index) = self.selected {
                    return self.open(index, modifiers.shift());
                }
            }
            Key::Named(Named::ArrowLeft) => self.move_selection(-1, 0),
            Key::Named(Named::ArrowRight) => self.move_selection(1, 0),
            Key::Named(Named::ArrowUp) => self.move_selection(0, -1),
            Key::Named(Named::ArrowDown) => self.move_selection(0, 1),
            Key::Named(Named::PageUp) => self.turn_page(-1),
            Key::Named(Named::PageDown) => self.turn_page(1),
            Key::Named(Named::Delete) if self.shows_projects() => {
                let confirm = self.confirm.take();
                if let Some(row) = self.selected
                    && matches!(self.rows()[row], Row::Worktree(_))
                {
                    return self.row_action(row, confirm);
                }
            }
            Key::Character("n") if modifiers.command() => {
                if let Some(repo) = self.selected_repo() {
                    self.branch_of = Some(repo);
                    self.query.clear();
                    self.found.clear();
                    self.selected = None;
                }
            }
            _ => {}
        }
        Outcome::default()
    }

    /// The main worktree of the selected project.
    fn selected_repo(&self) -> Option<Checkout> {
        let path: PathBuf = if self.is_searching() {
            match self.found.get(self.selected?)? {
                Found::App(_) => return None,
                Found::Project(checkout) => checkout.path.clone(),
            }
        } else if self.page == 0 {
            self.rows().get(self.selected?)?.checkout().path.clone()
        } else {
            return None;
        };
        self.projects
            .iter()
            .find(|project| {
                std::iter::once(&project.main)
                    .chain(&project.worktrees)
                    .any(|checkout| checkout.path == path)
            })
            .map(|project| project.main.clone())
    }

    fn turn_page(&mut self, step: isize) {
        if !self.is_searching() && self.branch_of.is_none() && self.folder.is_none() {
            self.go_to(self.page.saturating_add_signed(step));
        }
    }

    fn move_selection(&mut self, x: isize, y: isize) {
        let len = self.len();
        self.confirm = None;
        let grid = geometry::apps(self.size);
        let in_pages = !self.is_searching() && self.folder.is_none();

        if in_pages && self.page == 0 {
            if x > 0 {
                return self.go_to(1);
            }
            if len == 0 || y == 0 {
                return;
            }
            let row = self
                .selected
                .map_or(0, |row| row.saturating_add_signed(y).min(len - 1));
            self.selected = Some(row);
            let visible = self.visible_rows();
            self.first_row = self.first_row.clamp((row + 1).saturating_sub(visible), row);
            return;
        }
        if len == 0 {
            return;
        }
        let columns = match self.folder {
            Some(_) => geometry::folder(self.size, len).1.columns,
            None => grid.columns,
        };
        let Some(old) = self.selected else {
            let first = if in_pages {
                (self.page - 1) * grid.len()
            } else {
                0
            };
            self.selected = Some(first.min(len - 1));
            return;
        };
        if in_pages && old == 0 && x < 0 {
            return self.go_to(0);
        }
        let new = old.saturating_add_signed(x + y * columns as isize);
        // In the first row, the up key does nothing. In the last row, the down key does nothing,
        // but it can go to a shorter last row.
        let new = if y < 0 && old < columns {
            old
        } else if new >= len {
            if y > 0 && old / columns == (len - 1) / columns {
                old
            } else {
                len - 1
            }
        } else {
            new
        };
        self.selected = Some(new);
        if in_pages {
            self.page = 1 + new / grid.len();
        }
    }

    fn scroll(&mut self, delta: ScrollDelta, now: Instant) {
        if self.dragged().is_some() {
            return;
        }
        let (x, y, is_touchpad) = match delta {
            ScrollDelta::Lines { x, y } => (x, y, false),
            ScrollDelta::Pixels { x, y } => (x, y, true),
        };
        let is_vertical = y.abs() > x.abs();
        let distance = if is_vertical { y } else { x };
        if now.duration_since(self.swipe.last) > SWIPE_END {
            self.swipe.distance = 0.0;
            self.swipe.finished = false;
        }
        self.swipe.last = now;

        let hidden_rows = self.rows().len().saturating_sub(self.visible_rows());
        let in_list = self.page == 0 && !self.is_searching() && self.branch_of.is_none();
        if in_list && is_vertical && hidden_rows > 0 {
            self.swipe.distance += if is_touchpad {
                distance / geometry::ROW_HEIGHT
            } else {
                distance * 2.0
            };
            let rows = self.swipe.distance.trunc();
            self.swipe.distance -= rows;
            self.first_row = self
                .first_row
                .saturating_add_signed(-rows as isize)
                .min(hidden_rows);
            return;
        }

        if is_touchpad {
            // One swipe changes the page only one time.
            self.swipe.distance += distance;
            if self.swipe.finished || self.swipe.distance.abs() < SWIPE {
                return;
            }
            self.swipe.finished = true;
        }
        if distance != 0.0 {
            self.turn_page(if distance < 0.0 { 1 } else { -1 });
        }
    }

    /// Starts or continues to drag. Returns the number of the new timer for the page change.
    fn drag(&mut self) -> Option<u64> {
        let can_drag = !self.is_searching() && (self.folder.is_some() || self.page > 0);
        let press = self.press.as_mut()?;
        if !can_drag || !matches!(press.hit, Hit::Item(_)) {
            return None;
        }
        press.dragging |= press.at.distance(self.cursor) > DRAG_DISTANCE;
        let at_edge = press.dragging
            && self.folder.is_none()
            && (self.cursor.x < EDGE || self.cursor.x > self.size.width - EDGE);
        let was_at_edge = std::mem::replace(&mut self.edge.1, at_edge);
        (at_edge && !was_at_edge).then(|| {
            self.edge.0 += 1;
            self.edge.0
        })
    }

    /// The position where the dragged icon goes now. `None` means that it leaves its folder.
    pub fn target(&self) -> Option<Target> {
        let dragged = self.dragged()?;
        let len = self.len();
        let (grid, first, is_app) = match self.folder {
            Some(_) => {
                let (panel, grid) = geometry::folder(self.size, len);
                if !panel.contains(self.cursor) {
                    return None;
                }
                (grid, 0, false)
            }
            None => {
                let grid = geometry::apps(self.size);
                let is_app = matches!(self.items()[dragged].1, Item::App(_));
                (grid, (self.page - 1) * grid.len(), is_app)
            }
        };
        let (cell, x) = grid.nearest(self.cursor);
        let index = first + cell;
        Some(if index >= len {
            Target::Gap(len)
        } else if is_app && index != dragged && (0.25..0.75).contains(&x) {
            Target::Onto(index)
        } else {
            Target::Gap(if x < 0.5 { index } else { index + 1 })
        })
    }

    fn drop_item(&mut self, hit: Hit) -> Outcome {
        let Hit::Item(from) = hit else {
            return Outcome::default();
        };
        // `target` needs the press.
        self.press = Some(Press {
            hit,
            at: self.cursor,
            dragging: true,
        });
        let target = self.target();
        self.press = None;
        self.selected = None;

        if let Some(folder) = self.folder {
            let apps: Vec<_> = self.installed(folder).iter().map(|(app, _)| *app).collect();
            match target {
                Some(Target::Gap(gap)) => {
                    let end = self.layout.items[folder].apps().len();
                    let gap = apps.get(gap).copied().unwrap_or(end);
                    self.layout.move_in_folder(folder, apps[from], gap);
                }
                _ => {
                    self.layout.take_out(folder, apps[from]);
                    self.folder = None;
                }
            }
        } else {
            let items: Vec<_> = self.items().iter().map(|(item, _)| *item).collect();
            match target {
                Some(Target::Gap(gap)) => {
                    let end = self.layout.items.len();
                    let gap = items.get(gap).copied().unwrap_or(end);
                    self.layout.move_item(items[from], gap);
                }
                Some(Target::Onto(onto)) => self.layout.merge(items[from], items[onto]),
                None => {}
            }
            self.page = self.page.min(self.page_count() - 1);
        }
        Outcome {
            request: Some(self.save()),
            ..Default::default()
        }
    }
}

/// Starts an action, and closes the Launchpad.
fn finish(action: Action) -> Outcome {
    Outcome {
        request: Some(Request::Action(action)),
        close: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Size = Size::new(1504.0, 1002.0);

    fn checkout(branch: &str) -> Checkout {
        Checkout {
            path: format!("/code/golem/{branch}").into(),
            repo: "golem".into(),
            branch: branch.into(),
        }
    }

    fn open(app_count: usize) -> Launchpad {
        let apps: Vec<_> = (0..app_count)
            .map(|index| App {
                id: format!("app{index}"),
                name: format!("App {index}"),
                keywords: Vec::new(),
                icon: None,
            })
            .collect();
        let mut layout = Layout::default();
        // This app is not installed.
        layout.items.push(Item::App("removed".into()));
        layout.add_new(apps.iter().map(|app| &*app.id));
        let data = ipc::Launchpad {
            apps,
            layout,
            projects: vec![Project {
                main: checkout("main"),
                worktrees: vec![checkout("fix")],
            }],
            output: None,
        };
        let mut launchpad = Launchpad::new(Id::unique(), data);
        let outcome = launchpad.update(Message::Opened(SCREEN));
        assert_eq!(outcome.focus, Some(SEARCH));
        launchpad
    }

    fn press(launchpad: &mut Launchpad, key: Named) -> Outcome {
        let outcome = launchpad.update(Message::Key(Key::Named(key), Modifiers::empty()));
        launchpad.update(Message::KeyReleased(Key::Named(key)));
        outcome
    }

    fn type_text(launchpad: &mut Launchpad, text: &str) {
        launchpad.update(Message::Query(text.into()));
    }

    fn click(launchpad: &mut Launchpad, point: Point) -> Outcome {
        launchpad.update(Message::Moved(point));
        launchpad.update(Message::Pressed);
        launchpad.update(Message::Released)
    }

    fn drag(launchpad: &mut Launchpad, from: Point, to: Point) -> Outcome {
        launchpad.update(Message::Moved(from));
        launchpad.update(Message::Pressed);
        launchpad.update(Message::Moved(to));
        launchpad.update(Message::Released)
    }

    fn cell(index: usize) -> Point {
        geometry::apps(SCREEN).highlight(index).center()
    }

    fn left_of(index: usize) -> Point {
        cell(index) - iced::Vector::new(80.0, 0.0)
    }

    fn launch(id: &str, new_window: bool) -> Option<Request> {
        Some(Request::Action(Action::Launch {
            id: id.into(),
            new_window,
        }))
    }

    fn ids(launchpad: &Launchpad) -> Vec<String> {
        launchpad
            .items()
            .iter()
            .map(|(_, item)| item.apps().join("+"))
            .collect()
    }

    #[test]
    fn click_opens_an_app_and_closes_the_launchpad() {
        let mut launchpad = open(3);
        let outcome = click(&mut launchpad, cell(1));
        assert_eq!(outcome.request, launch("app1", false));
        assert!(outcome.close);
        // There is no fourth app.
        let outcome = click(&mut launchpad, cell(3));
        assert!(outcome.close && outcome.request.is_none());
    }

    #[test]
    fn escape_clears_the_search_and_then_closes() {
        let mut launchpad = open(3);
        type_text(&mut launchpad, "app 2");
        assert!(!press(&mut launchpad, Named::Escape).close);
        assert_eq!(launchpad.query, "");
        assert!(press(&mut launchpad, Named::Escape).close);
    }

    #[test]
    fn enter_opens_the_best_result() {
        let mut launchpad = open(30);
        assert!(press(&mut launchpad, Named::Enter).request.is_none());
        type_text(&mut launchpad, "app 27");
        let enter = Message::Key(Key::Named(Named::Enter), Modifiers::SHIFT);
        assert_eq!(launchpad.update(enter).request, launch("app27", true));

        type_text(&mut launchpad, "golem fix");
        let request = press(&mut launchpad, Named::Enter).request;
        let path = checkout("fix").path;
        assert_eq!(request, Some(Request::Action(Action::Open { path })));

        type_text(&mut launchpad, "no such name");
        assert!(press(&mut launchpad, Named::Enter).request.is_none());
    }

    #[test]
    fn arrows_move_between_the_pages() {
        let mut launchpad = open(40);
        assert_eq!(launchpad.page_count(), 3);
        press(&mut launchpad, Named::ArrowDown);
        assert_eq!(launchpad.selected, Some(0));
        for _ in 0..5 {
            press(&mut launchpad, Named::ArrowDown);
        }
        assert_eq!((launchpad.selected, launchpad.page), (Some(35), 2));
        press(&mut launchpad, Named::ArrowDown);
        assert_eq!(launchpad.selected, Some(35));
        press(&mut launchpad, Named::ArrowLeft);
        assert_eq!((launchpad.selected, launchpad.page), (Some(34), 1));

        launchpad.selected = Some(0);
        press(&mut launchpad, Named::ArrowUp);
        assert_eq!(launchpad.selected, Some(0));
        press(&mut launchpad, Named::ArrowLeft);
        assert_eq!((launchpad.selected, launchpad.page), (Some(0), 0));
        press(&mut launchpad, Named::ArrowRight);
        assert_eq!(launchpad.page, 1);
        press(&mut launchpad, Named::PageDown);
        press(&mut launchpad, Named::PageDown);
        assert_eq!(launchpad.page, 2);
    }

    #[test]
    fn one_swipe_changes_one_page() {
        let mut launchpad = open(100);
        let start = Instant::now();
        let swipe = |launchpad: &mut Launchpad, x, time| {
            let delta = ScrollDelta::Pixels { x, y: 0.0 };
            launchpad.scroll(delta, start + Duration::from_millis(time));
        };
        for time in 200..220 {
            swipe(&mut launchpad, -20.0, time);
        }
        assert_eq!(launchpad.page, 2);
        for time in 600..620 {
            swipe(&mut launchpad, 20.0, time);
        }
        assert_eq!(launchpad.page, 1);
        launchpad.update(Message::Scrolled(ScrollDelta::Lines { x: 0.0, y: -1.0 }));
        launchpad.update(Message::Scrolled(ScrollDelta::Lines { x: 0.0, y: -1.0 }));
        assert_eq!(launchpad.page, 3);
    }

    #[test]
    fn drag_changes_the_order() {
        let mut launchpad = open(3);
        let outcome = drag(&mut launchpad, cell(2), left_of(0));
        assert_eq!(ids(&launchpad), ["app2", "app0", "app1"]);
        assert_eq!(outcome.request, Some(launchpad.save()));
        assert!(!outcome.close);
        // The app that is not installed keeps its position.
        assert_eq!(launchpad.layout.items[0], Item::App("removed".into()));

        drag(&mut launchpad, cell(0), cell(20));
        assert_eq!(ids(&launchpad), ["app0", "app1", "app2"]);
    }

    #[test]
    fn drag_creates_a_folder_and_empties_it() {
        let mut launchpad = open(3);
        drag(&mut launchpad, cell(0), cell(2));
        assert_eq!(ids(&launchpad), ["app1", "app2+app0"]);

        click(&mut launchpad, cell(1));
        let (panel, grid) = geometry::folder(SCREEN, 2);
        let title = Point::new(panel.center_x(), panel.y + 30.0);
        assert_eq!(click(&mut launchpad, title).focus, Some(FOLDER_NAME));
        launchpad.update(Message::FolderName("Work".into()));
        let outcome = press(&mut launchpad, Named::Enter);
        assert_eq!(outcome.focus, Some(SEARCH));
        assert_eq!(outcome.request, Some(launchpad.save()));

        let first = grid.highlight(0).center();
        let after_second = grid.highlight(1).center() + iced::Vector::new(60.0, 0.0);
        drag(&mut launchpad, first, after_second);
        assert_eq!(ids(&launchpad), ["app1", "app0+app2"]);
        drag(&mut launchpad, first, Point::new(5.0, 500.0));
        assert_eq!(ids(&launchpad), ["app1", "app2", "app0"]);
        assert_eq!(launchpad.folder, None);
    }

    #[test]
    fn drag_to_the_edge_changes_the_page() {
        let mut launchpad = open(40);
        launchpad.update(Message::Moved(cell(0)));
        launchpad.update(Message::Pressed);
        let edge = Message::Moved(Point::new(1500.0, 500.0));
        let timer = launchpad.update(edge.clone()).edge_timer.unwrap();
        assert_eq!(launchpad.update(edge).edge_timer, None);
        let next = launchpad.update(Message::Edge(timer)).edge_timer;
        assert_eq!(launchpad.page, 2);

        launchpad.update(Message::Moved(left_of(1)));
        launchpad.update(Message::Edge(next.unwrap()));
        assert_eq!(launchpad.page, 2);
        launchpad.update(Message::Released);
        assert_eq!(ids(&launchpad)[35], "app0");
    }

    #[test]
    fn create_and_remove_a_worktree() {
        let mut launchpad = open(1);
        let list = geometry::list(SCREEN);
        let button = |row: f32| {
            Point::new(
                list.x + list.width - 20.0,
                list.y + geometry::ROW_HEIGHT * (row + 0.5),
            )
        };
        launchpad.go_to(0);
        click(&mut launchpad, button(0.0));
        assert_eq!(launchpad.branch_of, Some(checkout("main")));
        assert!(!press(&mut launchpad, Named::Enter).close);
        type_text(&mut launchpad, "feat/a");
        let outcome = press(&mut launchpad, Named::Enter);
        let action = Action::NewWorktree {
            repo: checkout("main").path,
            branch: "feat/a".into(),
        };
        assert_eq!(outcome, finish(action));
        press(&mut launchpad, Named::Escape);
        assert_eq!(
            (launchpad.branch_of.is_none(), &*launchpad.query),
            (true, "")
        );

        let outcome = click(&mut launchpad, button(1.0));
        assert!(!outcome.close && outcome.request.is_none());
        let action = Action::CloseWorktree {
            path: checkout("fix").path,
        };
        let outcome = click(&mut launchpad, button(1.0));
        assert_eq!(outcome.request, Some(Request::Action(action)));

        // The keys use the row below the pointer. The first press only asks.
        press(&mut launchpad, Named::Escape);
        launchpad.update(Message::Moved(button(1.0)));
        assert!(!press(&mut launchpad, Named::Delete).close);
        assert!(press(&mut launchpad, Named::Delete).close);
        // A long press is only one press.
        launchpad.update(Message::Moved(button(0.0)));
        launchpad.update(Message::Moved(button(1.0)));
        let delete = Message::Key(Key::Named(Named::Delete), Modifiers::empty());
        for _ in 0..3 {
            assert!(!launchpad.update(delete.clone()).close);
        }
        launchpad.update(Message::KeyReleased(Key::Named(Named::Delete)));
        assert!(launchpad.update(delete).close);
        launchpad.update(Message::KeyReleased(Key::Named(Named::Delete)));
        // A different row is not confirmed.
        press(&mut launchpad, Named::Delete);
        launchpad.update(Message::Moved(button(0.0)));
        launchpad.update(Message::Moved(button(1.0)));
        assert!(!press(&mut launchpad, Named::Delete).close);

        // The keys do the same, but the main worktree cannot be removed.
        for (row, closes) in [(0, false), (1, true)] {
            launchpad.selected = Some(row);
            press(&mut launchpad, Named::Delete);
            type_text(&mut launchpad, "");
            assert_eq!(press(&mut launchpad, Named::Delete).close, closes);
        }
        launchpad.selected = Some(1);
        launchpad.update(Message::Key(Key::Character("n".into()), Modifiers::CTRL));
        assert_eq!(launchpad.branch_of, Some(checkout("main")));
    }

    #[test]
    fn the_projects_page_always_has_a_selected_row() {
        let mut launchpad = open(1);
        press(&mut launchpad, Named::PageUp);
        assert_eq!((launchpad.page, launchpad.selected), (0, Some(0)));
        let new = Message::Key(Key::Character("n".into()), Modifiers::CTRL);
        launchpad.update(new);
        assert_eq!(launchpad.branch_of, Some(checkout("main")));
        press(&mut launchpad, Named::Escape);
        assert_eq!(launchpad.selected, Some(0));
        press(&mut launchpad, Named::ArrowDown);
        assert_eq!(launchpad.selected, Some(1));
        launchpad.projects.clear();
        launchpad.selected = None;
        press(&mut launchpad, Named::Delete);
        assert_eq!(launchpad.selected, None);
    }
}
