//! The launcher: a search for apps, windows, projects, and commands. It also shows the recipes of a
//! justfile, and asks for the name of a workspace.

use std::path::PathBuf;

use iced::keyboard::Modifiers;
use iced::keyboard::key::{Key, Named};
use iced::widget::{
    Space, button, column, container, mouse_area, opaque, rich_text, row, scrollable, span, stack,
    text, text_input,
};
use iced::window::Id;
use iced::{Alignment, Border, Element, Length, Padding, Point, Size};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::icons::{Icon, picture};
use super::panel_view::scrollbar;
use super::view::{BOLD, input_style, letter};
use crate::action::Action;
use crate::ipc::{self, Request, Uses};
use crate::system::session::SessionAction;
use crate::system::{Control, System};
use crate::theme::Theme;

pub const SEARCH: &str = "launcher-search";
pub const LIST: &str = "launcher-list";
const WIDTH: f32 = 640.0;
const PADDING: f32 = 18.0;
const SPACING: f32 = 12.0;
const INPUT_HEIGHT: f32 = 44.0;
const ROW: f32 = 46.0;
const VISIBLE_ROWS: usize = 10;
const FOOTER_HEIGHT: f32 = 18.0;
/// The height of the card without the list.
const OTHER_HEIGHT: f32 = 2.0 * PADDING + INPUT_HEIGHT + FOOTER_HEIGHT + 2.0 * SPACING;
const ICON: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    App,
    Window,
    Project,
    Command,
    Recipe,
    Name,
}

/// What the launcher shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Search,
    Recipes,
    /// The user types the new name of this workspace.
    Rename {
        workspace: u64,
        old: String,
    },
}

#[derive(Debug, Clone)]
enum Picture {
    File(PathBuf),
    Icon(Icon),
    /// The first letter of the title.
    Letter,
}

#[derive(Debug, Clone)]
struct Item {
    kind: Kind,
    title: String,
    detail: String,
    /// The search also uses these texts.
    keywords: Vec<String>,
    picture: Picture,
    request: Request,
    /// The name in the file with the number of uses. A window has none, because it does not stay.
    key: Option<String>,
    uses: u32,
}

struct Found {
    /// The index of the item.
    item: usize,
    /// The positions of the matching letters in the title.
    letters: Vec<u32>,
}

pub struct Launcher {
    pub window: Id,
    pub content: Content,
    items: Vec<Item>,
    query: String,
    found: Vec<Found>,
    selected: usize,
    /// The first press on an item that ends the session asks for a second one.
    confirm: bool,
    /// A long press sends the same event many times, but it is only one press.
    enter_is_down: bool,
    /// The position of the list, in pixels.
    scroll: f32,
    size: Size,
    pointer: Option<Point>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Opened(Size),
    Query(String),
    Key(Key, Modifiers),
    KeyReleased(Key),
    Moved(Point),
    Scrolled(f32),
    /// A click on a row of the list.
    Open(usize),
    ClickOutside,
}

/// What the shell must do after a message.
#[derive(Debug, Default)]
pub struct Outcome {
    pub close: bool,
    pub focus: bool,
    pub requests: Vec<Request>,
    /// The new position of the list, in pixels.
    pub scroll: Option<f32>,
}

impl Launcher {
    pub fn search(window: Id, data: ipc::Launcher, system: &System) -> Self {
        Self::new(window, Content::Search, items(data, system))
    }

    pub fn recipes(window: Id, data: ipc::Recipes) -> Self {
        let justfile = &data.justfile;
        let recipes = data.recipes.into_iter().map(|(name, about)| Item {
            kind: Kind::Recipe,
            title: name.clone(),
            detail: about,
            keywords: Vec::new(),
            picture: Picture::Icon(Icon::Play),
            request: Request::Action(Action::RunRecipe {
                justfile: justfile.clone(),
                recipe: name,
            }),
            key: None,
            uses: 0,
        });
        Self::new(window, Content::Recipes, recipes.collect())
    }

    pub fn rename(window: Id, data: ipc::Rename) -> Self {
        let content = Content::Rename {
            workspace: data.workspace,
            old: data.name.clone(),
        };
        let mut launcher = Self::new(window, content, Vec::new());
        launcher.query = data.name;
        launcher.find();
        launcher
    }

    fn new(window: Id, content: Content, items: Vec<Item>) -> Self {
        let mut launcher = Self {
            window,
            content,
            items,
            query: String::new(),
            found: Vec::new(),
            selected: 0,
            confirm: false,
            enter_is_down: false,
            scroll: 0.0,
            size: Size::ZERO,
            pointer: None,
        };
        launcher.find();
        launcher
    }

    /// Finds the items for the current text.
    fn find(&mut self) {
        if let Content::Rename { workspace, old } = &self.content {
            self.items = vec![new_name(*workspace, old, &self.query)];
            self.found = vec![Found {
                item: 0,
                letters: Vec::new(),
            }];
        } else {
            self.found = search(&self.query, &self.items);
        }
    }

    fn list_height(&self) -> f32 {
        match self.content {
            Content::Rename { .. } => ROW,
            _ => ROW * VISIBLE_ROWS as f32,
        }
    }

    fn selected(&self) -> Option<&Item> {
        let found = self.found.get(self.selected)?;
        Some(&self.items[found.item])
    }

    fn select(&mut self, row: usize) {
        if row != self.selected {
            self.selected = row;
            self.confirm = false;
        }
    }

    pub fn update(&mut self, message: Message) -> Outcome {
        let mut outcome = Outcome::default();
        match message {
            Message::Opened(size) => {
                self.size = size;
                outcome.focus = true;
            }
            Message::Query(query) if query == self.query => {}
            Message::Query(query) => {
                self.query = query;
                self.find();
                self.selected = 0;
                self.confirm = false;
                self.scroll = 0.0;
                outcome.scroll = Some(0.0);
            }
            Message::Key(Key::Named(Named::Enter), modifiers) => {
                if !std::mem::replace(&mut self.enter_is_down, true) {
                    return self.open(modifiers.shift());
                }
            }
            Message::KeyReleased(Key::Named(Named::Enter)) => self.enter_is_down = false,
            Message::KeyReleased(_) => {}
            Message::Key(key, modifiers) => return self.press(&key, modifiers),
            Message::Moved(point) => {
                // The first position is only the place where the pointer already was. The pointer
                // must not select a row before the user moves it.
                let old = self.pointer.replace(point);
                if old.is_some_and(|old| old != point)
                    && let Some(row) = self.row_at(point)
                {
                    self.select(row);
                }
            }
            Message::Scrolled(scroll) => self.scroll = scroll,
            Message::Open(row) => {
                self.select(row);
                return self.open(false);
            }
            Message::ClickOutside => outcome.close = true,
        }
        outcome
    }

    fn press(&mut self, key: &Key, modifiers: Modifiers) -> Outcome {
        let last = self.found.len().saturating_sub(1);
        let down = (self.selected + 1).min(last);
        let up = self.selected.saturating_sub(1);
        let row = match key.as_ref() {
            Key::Named(Named::Escape) => {
                return Outcome {
                    close: true,
                    ..Outcome::default()
                };
            }
            Key::Named(Named::Tab) if modifiers.shift() => up,
            Key::Named(Named::ArrowUp) => up,
            Key::Named(Named::ArrowDown | Named::Tab) => down,
            Key::Character("p" | "k") if modifiers.control() => up,
            Key::Character("n" | "j") if modifiers.control() => down,
            Key::Named(Named::PageUp) => self.selected.saturating_sub(VISIBLE_ROWS),
            Key::Named(Named::PageDown) => (self.selected + VISIBLE_ROWS).min(last),
            _ => return Outcome::default(),
        };
        self.select(row);
        Outcome {
            scroll: self.scroll_to_selected(),
            ..Outcome::default()
        }
    }

    fn open(&mut self, new_window: bool) -> Outcome {
        let was_confirmed = std::mem::take(&mut self.confirm);
        let Some(item) = self.selected() else {
            return Outcome::default();
        };
        if ends_session(&item.request) && !was_confirmed {
            self.confirm = true;
            return Outcome::default();
        }
        let mut request = item.request.clone();
        if let Request::Action(Action::Launch {
            new_window: new, ..
        }) = &mut request
        {
            *new = new_window;
        }
        let count = item.key.clone().map(Request::CountUse);
        Outcome {
            close: true,
            requests: count.into_iter().chain([request]).collect(),
            ..Outcome::default()
        }
    }

    fn height(&self) -> f32 {
        OTHER_HEIGHT + self.list_height()
    }

    /// The shortest movement of the list that makes the selected row visible.
    fn scroll_to_selected(&mut self) -> Option<f32> {
        let top = self.selected as f32 * ROW;
        let new = self.scroll.min(top).max(top + ROW - self.list_height());
        if new == self.scroll {
            return None;
        }
        self.scroll = new;
        Some(new)
    }

    fn row_at(&self, point: Point) -> Option<usize> {
        let x = point.x - (self.size.width - WIDTH) / 2.0;
        let top = (self.size.height - self.height()) / 2.0 + PADDING + INPUT_HEIGHT + SPACING;
        let y = point.y - top;
        let is_inside =
            (PADDING..WIDTH - PADDING).contains(&x) && (0.0..self.list_height()).contains(&y);
        let row = ((y + self.scroll) / ROW) as usize;
        (is_inside && row < self.found.len()).then_some(row)
    }

    pub fn view(&self, theme: Theme) -> Element<'_, Message> {
        let faint = theme.label_dim;
        let hint = match self.content {
            Content::Search => "Search apps, windows, projects, and commands",
            Content::Recipes => "Search the recipes of the project",
            Content::Rename { .. } => "Name of the workspace",
        };
        let input = text_input(hint, &self.query)
            .id(SEARCH)
            .on_input(Message::Query)
            .size(17)
            .padding([11, 14])
            .style(move |_, _| input_style(theme, 0.75));
        let list: Element<'_, Message> = if self.found.is_empty() {
            container(text("No results").size(15).color(faint))
                .center_x(Length::Fill)
                .center_y(self.list_height())
                .into()
        } else {
            let rows = self.found.iter().enumerate();
            let rows = rows.map(|(row, found)| self.view_row(row, found, theme));
            // The scrollbar must not cover the rows.
            let has_scrollbar = self.found.len() > VISIBLE_ROWS;
            let right = if has_scrollbar { 10.0 } else { 0.0 };
            scrollable(container(column(rows)).padding(Padding::ZERO.right(right)))
                .id(LIST)
                .height(self.list_height())
                .on_scroll(|view| Message::Scrolled(view.absolute_offset().y))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new().width(4).scroller_width(4),
                ))
                .style(move |_, _| scrollbar(theme))
                .into()
        };
        let color = if self.confirm { theme.red } else { faint };
        let footer = container(text(self.hint()).size(13).color(color)).height(FOOTER_HEIGHT);
        let input = container(input).height(INPUT_HEIGHT);
        let card = container(column![input, list, footer].spacing(SPACING))
            .width(WIDTH)
            .height(self.height())
            .padding(PADDING)
            .style(move |_| container::Style {
                text_color: Some(theme.label),
                background: Some(theme.glass_thick.into()),
                border: Border {
                    color: theme.rim,
                    width: 1.0,
                    radius: 22.0.into(),
                },
                ..Default::default()
            });
        let outside = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(Message::ClickOutside);
        stack![outside, container(opaque(card)).center(Length::Fill)].into()
    }

    /// Only the keys that work on the selected item.
    fn hint(&self) -> String {
        let Some(item) = self.selected() else {
            return String::new();
        };
        if self.confirm {
            return format!("Press Enter again: {}", item.title);
        }
        match item.kind {
            Kind::App => "Enter: open    Shift+Enter: new window",
            Kind::Window => "Enter: go to the window",
            Kind::Project => "Enter: go to the workspace",
            Kind::Command | Kind::Recipe => "Enter: run",
            Kind::Name => "Enter: save    Esc: cancel",
        }
        .into()
    }

    fn view_row<'a>(&'a self, row: usize, found: &'a Found, theme: Theme) -> Element<'a, Message> {
        let item = &self.items[found.item];
        let is_selected = row == self.selected;
        // The selected row has the accent as its background.
        let (ink, faint, found_ink) = if is_selected {
            let ink = theme.on_accent;
            (ink, ink.scale_alpha(0.8), ink)
        } else {
            (theme.label, theme.label_dim, theme.accent)
        };
        let icon = match &item.picture {
            Picture::File(path) => picture(path, ICON, ink),
            Picture::Icon(icon) => container(icon.view(20.0, ink)).center(ICON).into(),
            Picture::Letter => letter(&item.title, ICON, theme),
        };
        let letters = parts(&item.title, &found.letters).map(|(part, is_match)| {
            let part = span::<(), _>(part);
            match is_match {
                true => part.color(found_ink).font(BOLD),
                false => part,
            }
        });
        let title = rich_text(letters.collect::<Vec<_>>())
            .size(15)
            .wrapping(text::Wrapping::None);
        let detail = text(&item.detail)
            .size(13)
            .color(faint)
            .wrapping(text::Wrapping::None);
        let texts = row![title, detail].spacing(10).align_y(Alignment::Center);
        let kind = match item.kind {
            Kind::App => "App",
            Kind::Window => "Window",
            Kind::Project => "Project",
            Kind::Command => "Command",
            // All items of the list have the same kind.
            Kind::Recipe | Kind::Name => "",
        };
        let content = row![
            icon,
            container(texts).width(Length::Fill).clip(true),
            text(kind).size(12).color(faint),
        ]
        .spacing(12)
        .height(Length::Fill)
        .align_y(Alignment::Center);
        button(content)
            .width(Length::Fill)
            .height(ROW)
            .padding(Padding::from([0, 12]).right(16))
            .on_press(Message::Open(row))
            .style(move |_, _| button::Style {
                background: is_selected.then(|| theme.accent.into()),
                text_color: ink,
                border: Border {
                    radius: 12.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
    }
}

fn new_name(workspace: u64, old: &str, new: &str) -> Item {
    let new = new.trim();
    let (title, detail) = match new {
        _ if new == old => ("Keep the name", old),
        "" => ("Remove the name", old),
        _ => ("Change the name", new),
    };
    Item {
        kind: Kind::Name,
        title: title.into(),
        detail: detail.into(),
        keywords: Vec::new(),
        picture: Picture::Icon(Icon::Window),
        request: Request::Action(Action::SetName {
            workspace,
            name: new.into(),
        }),
        key: None,
        uses: 0,
    }
}

fn ends_session(request: &Request) -> bool {
    matches!(
        request,
        Request::Control(Control::Session(action)) if *action != SessionAction::Lock
    )
}

fn items(data: ipc::Launcher, system: &System) -> Vec<Item> {
    let apps = data.apps.into_iter().map(|app| Item {
        kind: Kind::App,
        title: app.name,
        detail: String::new(),
        keywords: app.keywords,
        picture: app.icon.map_or(Picture::Letter, Picture::File),
        key: Some(format!("app:{}", app.id)),
        request: Request::Action(Action::Launch {
            id: app.id,
            new_window: false,
        }),
        uses: 0,
    });
    let windows = data.windows.into_iter().map(|window| Item {
        kind: Kind::Window,
        title: window.title,
        detail: window.detail,
        keywords: Vec::new(),
        picture: match window.icon {
            Some(path) => Picture::File(path),
            None => Picture::Icon(Icon::Window),
        },
        key: None,
        request: Request::FocusWindow(window.id),
        uses: 0,
    });
    let checkouts = data.projects.into_iter().flat_map(|project| {
        let main = std::iter::once(project.main);
        main.chain(project.worktrees)
    });
    let projects = checkouts.map(|checkout| Item {
        kind: Kind::Project,
        title: checkout.repo,
        detail: checkout.branch,
        keywords: Vec::new(),
        picture: Picture::Letter,
        key: Some(format!("project:{}", checkout.path.display())),
        request: Request::Action(Action::Open {
            path: checkout.path,
        }),
        uses: 0,
    });
    let items = apps.chain(windows).chain(projects).chain(commands(system));
    with_uses(items, &data.uses)
}

fn with_uses(items: impl Iterator<Item = Item>, uses: &Uses) -> Vec<Item> {
    let count = |item: &Item| Some(*uses.get(item.key.as_ref()?)?);
    let items = items.map(|item| Item {
        uses: count(&item).unwrap_or(0),
        ..item
    });
    let mut items: Vec<_> = items.collect();
    // The other items keep their order.
    items.sort_by_key(|item| std::cmp::Reverse(item.uses));
    items
}

fn commands(system: &System) -> impl Iterator<Item = Item> {
    let action = |action| Some(Request::Action(action));
    let control = |control| Some(Request::Control(control));
    let session = |action| control(Control::Session(action));
    let session_if = |is_possible: bool, action| session(action).filter(|_| is_possible);
    let is_on = |on: Option<bool>| on == Some(true);
    let commands = [
        (
            "control-center",
            Icon::Controls,
            "Control center",
            "settings volume wifi bluetooth",
            action(Action::ControlCenter),
        ),
        (
            "launchpad",
            Icon::Tray,
            "Launchpad",
            "all apps projects",
            action(Action::Launchpad),
        ),
        (
            "clipboard",
            Icon::BoxOn,
            "Clipboard history",
            "copy paste",
            action(Action::Clipboard),
        ),
        (
            "projection",
            Icon::Display,
            "External display",
            "projection mirror extend screen",
            action(Action::Projection),
        ),
        (
            "record",
            Icon::RadioOn,
            if system.recording {
                "Stop the recording"
            } else {
                "Record the screen"
            },
            "video capture area",
            action(Action::Record),
        ),
        (
            "lazygit",
            Icon::Network,
            "Show or hide lazygit",
            "git",
            action(Action::Lazygit),
        ),
        (
            "just",
            Icon::Play,
            "Run a just recipe",
            "justfile",
            action(Action::Just),
        ),
        (
            "rename",
            Icon::Window,
            "Rename the workspace",
            "name",
            action(Action::Rename),
        ),
        (
            "close-workspace",
            Icon::Close,
            "Close the workspace",
            "windows quit",
            action(Action::CloseWorkspace),
        ),
        (
            "dark",
            Icon::Sun,
            if is_on(system.dark) {
                "Use the light colors"
            } else {
                "Use the dark colors"
            },
            "theme mode appearance",
            system.dark.and_then(|dark| control(Control::Dark(!dark))),
        ),
        (
            "do-not-disturb",
            Icon::BellOff,
            if is_on(system.do_not_disturb) {
                "Turn off do not disturb"
            } else {
                "Turn on do not disturb"
            },
            "notifications silent dnd",
            system
                .do_not_disturb
                .and_then(|on| control(Control::DoNotDisturb(!on))),
        ),
        (
            "screens-off",
            Icon::Moon,
            "Turn off the screens",
            "display",
            action(Action::ScreensOff),
        ),
        (
            "lock",
            Icon::Lock,
            "Lock",
            "screen",
            session_if(system.can_lock, SessionAction::Lock),
        ),
        (
            "log-out",
            Icon::LogOut,
            "Log out",
            "quit exit session",
            session(SessionAction::LogOut),
        ),
        (
            "hibernate",
            Icon::Moon,
            "Hibernate",
            "sleep",
            session_if(system.can_hibernate, SessionAction::Hibernate),
        ),
        (
            "restart",
            Icon::Restart,
            "Restart",
            "reboot",
            session(SessionAction::Restart),
        ),
        (
            "shut-down",
            Icon::Shutdown,
            "Shut down",
            "power off",
            session(SessionAction::ShutDown),
        ),
    ];
    let commands = commands.into_iter();
    commands.filter_map(|(key, icon, title, keywords, request)| {
        Some(Item {
            kind: Kind::Command,
            title: title.into(),
            detail: String::new(),
            keywords: vec![keywords.into()],
            picture: Picture::Icon(icon),
            request: request?,
            key: Some(format!("command:{key}")),
            uses: 0,
        })
    })
}

/// The items that match, with the best match first. Without a text, all items match.
fn search(query: &str, items: &[Item]) -> Vec<Found> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buffer = Vec::new();
    let mut found = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let mut letters = Vec::new();
        let title = Utf32Str::new(&item.title, &mut buffer);
        let title = pattern.indices(title, &mut matcher, &mut letters);
        // A match in the title is better than the same match in the other texts. The branch of a
        // project is as important as its title.
        let all = format!("{} {}", item.title, item.detail);
        let all = pattern.score(Utf32Str::new(&all, &mut buffer), &mut matcher);
        let keywords = item.keywords.iter();
        let keywords = keywords
            .filter_map(|text| pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher))
            .max();
        let score = title
            .max(all.map(|score| score / if item.kind == Kind::Project { 1 } else { 2 }))
            .max(keywords.map(|score| score / 2));
        let Some(score) = score else {
            continue;
        };
        if title.is_none() {
            letters.clear();
        }
        letters.sort_unstable();
        letters.dedup();
        // An item with 15 uses gets the same points as one more matching letter.
        let uses = (item.uses + 1).ilog2() * 4;
        let item = Found {
            item: index,
            letters,
        };
        found.push((score + uses, item));
    }
    if !query.trim().is_empty() {
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    }
    found.into_iter().map(|(_, found)| found).collect()
}

/// Divides a text into parts that match and parts that do not match.
fn parts(text: &str, letters: &[u32]) -> impl Iterator<Item = (String, bool)> {
    let mut parts: Vec<(String, bool)> = Vec::new();
    for (index, letter) in text.chars().enumerate() {
        let is_match = letters.binary_search(&(index as u32)).is_ok();
        match parts.last_mut() {
            Some((part, old)) if *old == is_match => part.push(letter),
            _ => parts.push((letter.into(), is_match)),
        }
    }
    parts.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::App;
    use crate::ipc::OpenWindow;
    use crate::place::Checkout;
    use crate::projects::Project;

    const SCREEN: Size = Size::new(1504.0, 960.0);

    fn open(uses: &[(&str, u32)]) -> Launcher {
        let app = |name: &str, keywords: &[&str]| App {
            id: name.to_lowercase(),
            name: name.into(),
            keywords: keywords.iter().map(|text| (*text).into()).collect(),
            icon: None,
        };
        let data = ipc::Launcher {
            apps: vec![
                app("Files", &["folder"]),
                app("Helium", &["browser"]),
                app("設定", &[]),
            ],
            windows: vec![OpenWindow {
                id: 7,
                title: "Pull requests".into(),
                detail: "Helium · golem · main".into(),
                icon: None,
            }],
            projects: vec![Project {
                main: Checkout {
                    path: "/code/golem".into(),
                    repo: "golem".into(),
                    branch: "main".into(),
                },
                worktrees: Vec::new(),
            }],
            uses: uses
                .iter()
                .map(|(key, uses)| ((*key).into(), *uses))
                .collect(),
            output: None,
        };
        let system = System {
            can_lock: true,
            ..System::default()
        };
        let mut launcher = Launcher::search(Id::unique(), data, &system);
        assert!(launcher.update(Message::Opened(SCREEN)).focus);
        launcher
    }

    fn press(launcher: &mut Launcher, key: Named) -> Outcome {
        let outcome = launcher.update(Message::Key(Key::Named(key), Modifiers::empty()));
        launcher.update(Message::KeyReleased(Key::Named(key)));
        outcome
    }

    fn titles(launcher: &mut Launcher, query: &str) -> Vec<String> {
        launcher.update(Message::Query(query.into()));
        let found = launcher.found.iter();
        found
            .map(|one| launcher.items[one.item].title.clone())
            .collect()
    }

    #[test]
    fn finds_all_kinds_of_items() {
        let mut launcher = open(&[]);
        assert_eq!(titles(&mut launcher, "fil")[0], "Files");
        assert_eq!(titles(&mut launcher, "定"), ["設定"]);
        assert_eq!(titles(&mut launcher, "reboot"), ["Restart"]);
        // The app is before its window.
        assert_eq!(titles(&mut launcher, "helium"), ["Helium", "Pull requests"]);
        assert_eq!(titles(&mut launcher, "golem main")[0], "golem");
        assert!(titles(&mut launcher, "xyzzy").is_empty());
        assert!(press(&mut launcher, Named::Enter).requests.is_empty());
    }

    #[test]
    fn frequent_items_are_first() {
        let mut launcher = open(&[("app:helium", 2), ("command:lock", 9)]);
        assert_eq!(titles(&mut launcher, "")[..3], ["Lock", "Helium", "Files"]);
        let requests = press(&mut launcher, Named::Enter).requests;
        let lock = Request::Control(Control::Session(SessionAction::Lock));
        assert_eq!(requests, [Request::CountUse("command:lock".into()), lock]);
    }

    #[test]
    fn shift_opens_a_new_window() {
        let mut launcher = open(&[]);
        titles(&mut launcher, "helium");
        let enter = Message::Key(Key::Named(Named::Enter), Modifiers::SHIFT);
        let outcome = launcher.update(enter);
        let launch = Request::Action(Action::Launch {
            id: "helium".into(),
            new_window: true,
        });
        assert!(outcome.close);
        assert_eq!(outcome.requests[1], launch);
    }

    #[test]
    fn the_end_of_the_session_needs_two_presses() {
        let mut launcher = open(&[]);
        titles(&mut launcher, "shut down");
        let enter = Message::Key(Key::Named(Named::Enter), Modifiers::empty());
        // A long press is only one press.
        for _ in 0..3 {
            assert!(!launcher.update(enter.clone()).close);
        }
        launcher.update(Message::KeyReleased(Key::Named(Named::Enter)));
        assert!(launcher.hint().ends_with("Shut down"));
        let shut_down = Request::Control(Control::Session(SessionAction::ShutDown));
        assert!(launcher.update(enter).requests.contains(&shut_down));

        titles(&mut launcher, "restart");
        launcher.update(Message::KeyReleased(Key::Named(Named::Enter)));
        press(&mut launcher, Named::Enter);
        // A different search needs a new confirmation.
        titles(&mut launcher, "restar");
        assert!(!press(&mut launcher, Named::Enter).close);
    }

    #[test]
    fn the_pointer_selects_only_after_a_movement() {
        let mut launcher = open(&[]);
        let top = (SCREEN.height - launcher.height()) / 2.0 + PADDING + INPUT_HEIGHT + SPACING;
        let row = |row: f32| Point::new(SCREEN.width / 2.0, top + ROW * (row + 0.5));
        launcher.update(Message::Moved(row(3.0)));
        assert_eq!(launcher.selected, 0);
        launcher.update(Message::Moved(row(2.0)));
        assert_eq!(launcher.selected, 2);
        launcher.update(Message::Moved(Point::new(10.0, 10.0)));
        assert_eq!(launcher.selected, 2);
        press(&mut launcher, Named::ArrowDown);
        assert_eq!(launcher.selected, 3);
    }

    #[test]
    fn the_selected_row_is_visible() {
        let mut launcher = open(&[]);
        assert_eq!(press(&mut launcher, Named::Tab).scroll, None);
        assert_eq!(
            press(&mut launcher, Named::PageDown).scroll,
            Some(2.0 * ROW)
        );
        assert_eq!(press(&mut launcher, Named::PageUp).scroll, Some(ROW));
        let control_n = Message::Key(Key::Character("n".into()), Modifiers::CTRL);
        launcher.update(control_n);
        assert_eq!(launcher.selected, 2);
    }

    #[test]
    fn recipes_keep_the_order_of_the_file() {
        let recipe = |name: &str, about: &str| (name.to_owned(), about.to_owned());
        let data = ipc::Recipes {
            justfile: "/code/golem/justfile".into(),
            recipes: vec![recipe("test", ""), recipe("build", "Compile all")],
            output: None,
        };
        let mut launcher = Launcher::recipes(Id::unique(), data);
        assert_eq!(titles(&mut launcher, ""), ["test", "build"]);
        assert_eq!(titles(&mut launcher, "compile"), ["build"]);
        let run = Request::Action(Action::RunRecipe {
            justfile: "/code/golem/justfile".into(),
            recipe: "build".into(),
        });
        assert_eq!(press(&mut launcher, Named::Enter).requests, [run]);
    }

    #[test]
    fn the_text_is_the_new_name() {
        let data = ipc::Rename {
            workspace: 4,
            name: "chat".into(),
            output: None,
        };
        let mut launcher = Launcher::rename(Id::unique(), data);
        assert_eq!(launcher.query, "chat");
        assert_eq!(launcher.items[0].title, "Keep the name");
        assert_eq!(titles(&mut launcher, ""), ["Remove the name"]);
        assert_eq!(titles(&mut launcher, "music "), ["Change the name"]);
        let name = Request::Action(Action::SetName {
            workspace: 4,
            name: "music".into(),
        });
        assert_eq!(press(&mut launcher, Named::Enter).requests, [name]);
    }

    #[test]
    fn the_matching_letters_are_marked() {
        let parts: Vec<_> = parts("a設定b", &[1, 2]).collect();
        let part = |text: &str, is_match| (text.to_owned(), is_match);
        assert_eq!(
            parts,
            [part("a", false), part("設定", true), part("b", false)]
        );
    }
}
