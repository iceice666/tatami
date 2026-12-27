//! The menu of a tray icon. The core has the content, and this module has the open submenus and
//! the selected entry.

use iced::keyboard::key::{Key, Named};
use iced::widget::{
    Space, button, column, container, mouse_area, opaque, pin, responsive, row, scrollable, stack,
    text,
};
use iced::window::Id;
use iced::{Alignment, Border, Color, Element, Length, Size};

use super::icons::{Icon, picture};
use super::panel_view::scrollbar;
use crate::system::tray::{self, Entry, TrayControl};
use crate::theme::Theme;

const WIDTH: f32 = 280.0;
const ENTRY: f32 = 32.0;
const SEPARATOR: f32 = 9.0;
const PADDING: f32 = 6.0;
const MARGIN: f32 = 6.0;

pub struct Menu {
    pub window: Id,
    /// The horizontal position of the tray icon.
    x: f32,
    /// The entries whose submenus are open.
    path: Vec<i32>,
    /// The selected entry.
    focus: Option<i32>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Key(Key),
    /// The mouse is on an entry. The first value is the level of the menu.
    Enter(usize, i32),
    Click(usize, i32),
    ClickOutside,
}

/// What the shell must do after a message.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub control: Option<TrayControl>,
    /// The level that must scroll, and its new position from 0 to 1.
    pub scroll: Option<(usize, f32)>,
}

impl From<TrayControl> for Outcome {
    fn from(control: TrayControl) -> Self {
        Self {
            control: Some(control),
            scroll: None,
        }
    }
}

pub fn list_id(level: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("menu-{level}"))
}

fn can_select(entry: &Entry) -> bool {
    entry.enabled && !entry.separator
}

impl Menu {
    pub fn new(window: Id, x: f32) -> Self {
        Self {
            window,
            x,
            path: Vec::new(),
            focus: None,
        }
    }

    /// The main menu and the open submenus.
    fn levels<'a>(&self, menu: &'a tray::Menu) -> Vec<&'a [Entry]> {
        let mut levels = vec![&*menu.entries];
        for id in &self.path {
            let entry = levels[levels.len() - 1].iter().find(|item| item.id == *id);
            match entry.and_then(|entry| entry.children.as_deref()) {
                Some(children) => levels.push(children),
                None => break,
            }
        }
        levels
    }

    pub fn update(&mut self, message: Message, menu: &tray::Menu) -> Outcome {
        let levels = self.levels(menu);
        // The app can remove an entry while its submenu is open.
        self.path.truncate(levels.len() - 1);
        match message {
            Message::Key(Key::Named(key)) => self.press(key, &levels),
            Message::Key(_) => Outcome::default(),
            Message::Enter(level, id) => self.enter(level, id, &levels),
            Message::Click(level, id) => match find(&levels, level, id) {
                Some(entry) if entry.children.is_none() => TrayControl::Select(id).into(),
                _ => self.enter(level, id, &levels),
            },
            Message::ClickOutside => TrayControl::CloseMenu.into(),
        }
    }

    fn enter(&mut self, level: usize, id: i32, levels: &[&[Entry]]) -> Outcome {
        let Some(entry) = find(levels, level, id) else {
            return Outcome::default();
        };
        self.focus = Some(id);
        if self.path.get(level) == Some(&id) {
            self.path.truncate(level + 1);
            return Outcome::default();
        }
        self.path.truncate(level);
        if entry.children.is_none() {
            return Outcome::default();
        }
        self.path.push(id);
        TrayControl::OpenSubmenu(id).into()
    }

    fn press(&mut self, key: Named, levels: &[&[Entry]]) -> Outcome {
        let level = levels.len() - 1;
        let entries = levels[level];
        let focused = entries.iter().find(|entry| Some(entry.id) == self.focus);
        match key {
            Named::ArrowDown | Named::Tab => self.move_focus(1, level, entries),
            Named::ArrowUp => self.move_focus(-1, level, entries),
            Named::Enter | Named::Space | Named::ArrowRight => match focused {
                Some(entry) if entry.children.is_some() => {
                    let outcome = self.enter(level, entry.id, levels);
                    let children = entry.children.iter().flatten();
                    let mut children = children.filter(|entry| can_select(entry));
                    self.focus = children.next().map(|entry| entry.id);
                    outcome
                }
                Some(entry) if key != Named::ArrowRight => TrayControl::Select(entry.id).into(),
                _ => Outcome::default(),
            },
            Named::Escape | Named::ArrowLeft => match self.path.pop() {
                Some(parent) => {
                    self.focus = Some(parent);
                    Outcome::default()
                }
                None if key == Named::Escape => TrayControl::CloseMenu.into(),
                None => Outcome::default(),
            },
            _ => Outcome::default(),
        }
    }

    fn move_focus(&mut self, step: isize, level: usize, entries: &[Entry]) -> Outcome {
        let choices: Vec<_> = entries.iter().filter(|entry| can_select(entry)).collect();
        let old = choices.iter().position(|item| Some(item.id) == self.focus);
        let Some(new) = super::panel::next(old, step, choices.len()) else {
            return Outcome::default();
        };
        self.focus = Some(choices[new].id);
        let last = choices.len().saturating_sub(1).max(1);
        Outcome {
            control: None,
            scroll: Some((level, new as f32 / last as f32)),
        }
    }

    pub fn view<'a>(&'a self, menu: &'a tray::Menu, theme: Theme) -> Element<'a, Message> {
        responsive(move |size| self.view_in(size, menu, theme)).into()
    }

    fn view_in<'a>(
        &'a self,
        size: Size,
        menu: &'a tray::Menu,
        theme: Theme,
    ) -> Element<'a, Message> {
        let outside = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(Message::ClickOutside)
            .on_right_press(Message::ClickOutside);
        let mut layers = stack![outside];
        let levels = self.levels(menu);
        let left = left(self.x, levels.len(), size.width);
        let mut top = MARGIN;
        for (level, entries) in levels.iter().enumerate() {
            let card = self.view_level(level, entries, menu.ready, theme);
            // A submenu starts at the entry that opens it.
            let highest = (size.height - content_height(entries) - MARGIN).max(MARGIN);
            top = top.min(highest);
            let card = container(opaque(card)).max_height(size.height - top - MARGIN);
            let x = left + level as f32 * (WIDTH + 4.0);
            layers = layers.push(pin(card).x(x).y(top));
            if let Some(id) = self.path.get(level) {
                let before = entries.iter().take_while(|entry| entry.id != *id);
                top += before.map(height).sum::<f32>();
            }
        }
        layers.into()
    }

    fn view_level<'a>(
        &self,
        level: usize,
        entries: &'a [Entry],
        ready: bool,
        theme: Theme,
    ) -> Element<'a, Message> {
        let list: Element<'a, Message> = if entries.is_empty() {
            let content = if ready {
                "The menu is empty"
            } else {
                "Please wait…"
            };
            container(text(content).size(13).color(theme.label_dim))
                .height(ENTRY)
                .padding([0, 10])
                .align_y(Alignment::Center)
                .into()
        } else {
            // A space for the marks and the icons, if one of the entries has them.
            let has_marks = entries.iter().any(|entry| entry.toggle.is_some());
            let has_icons = entries.iter().any(|entry| entry.icon.is_some());
            let entries = entries.iter().map(|entry| {
                let is_focused =
                    self.focus == Some(entry.id) || self.path.get(level) == Some(&entry.id);
                view_entry(entry, level, is_focused, (has_marks, has_icons), theme)
            });
            scrollable(column(entries))
                .id(list_id(level))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new().width(4).scroller_width(4),
                ))
                .style(move |_, _| scrollbar(theme))
                .into()
        };
        container(list)
            .width(WIDTH)
            .padding(PADDING)
            .style(move |_| container::Style {
                text_color: Some(theme.label),
                background: Some(theme.glass_thick.into()),
                border: Border {
                    color: theme.rim,
                    width: 1.0,
                    radius: 14.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}

/// The position of the first level. All levels must be on the screen.
fn left(x: f32, levels: usize, width: f32) -> f32 {
    let needed = levels as f32 * (WIDTH + 4.0) - 4.0;
    (x - WIDTH / 2.0).min(width - needed - MARGIN).max(MARGIN)
}

fn height(entry: &Entry) -> f32 {
    if entry.separator { SEPARATOR } else { ENTRY }
}

fn content_height(entries: &[Entry]) -> f32 {
    let entries: f32 = entries.iter().map(height).sum();
    entries.max(ENTRY) + 2.0 * PADDING
}

fn find<'a>(levels: &[&'a [Entry]], level: usize, id: i32) -> Option<&'a Entry> {
    let mut entries = levels.get(level)?.iter();
    entries.find(|entry| entry.id == id && can_select(entry))
}

fn view_entry(
    entry: &Entry,
    level: usize,
    is_focused: bool,
    (has_marks, has_icons): (bool, bool),
    theme: Theme,
) -> Element<'_, Message> {
    if entry.separator {
        let line = container(Space::new())
            .width(Length::Fill)
            .height(1)
            .style(move |_| theme.rim.into());
        return container(line).padding([4, 6]).height(SEPARATOR).into();
    }
    let is_selected = is_focused && entry.enabled;
    // The focused entry has the accent as its background.
    let color = match (is_selected, entry.enabled) {
        (true, _) => theme.on_accent,
        (_, true) => theme.label,
        _ => theme.label.scale_alpha(0.4),
    };
    let mark = has_marks.then(|| {
        let icon = entry.toggle.map(|toggle| match (toggle.radio, toggle.on) {
            (true, true) => Icon::RadioOn,
            (true, false) => Icon::RadioOff,
            (false, true) => Icon::BoxOn,
            (false, false) => Icon::BoxOff,
        });
        container(row![icon.map(|icon| icon.view(16.0, color))]).width(16)
    });
    let icon = has_icons.then(|| {
        let icon = entry.icon.as_ref().map(|path| picture(path, 16.0, color));
        container(row![icon]).width(16)
    });
    let arrow = entry.children.is_some();
    let arrow = arrow.then(|| Icon::Open.view(12.0, color.scale_alpha(0.7)));
    let label = text(&entry.label).size(14).wrapping(text::Wrapping::None);
    let content = row![
        mark,
        icon,
        container(label).width(Length::Fill).clip(true),
        arrow
    ]
    .spacing(10)
    .height(Length::Fill)
    .align_y(Alignment::Center);
    let background = if is_selected {
        theme.accent
    } else {
        Color::TRANSPARENT
    };
    let content = button(content)
        .height(ENTRY)
        .padding([0, 10])
        .on_press_maybe(entry.enabled.then_some(Message::Click(level, entry.id)))
        .style(move |_, _| button::Style {
            background: Some(background.into()),
            text_color: color,
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
    mouse_area(content)
        .on_enter(Message::Enter(level, entry.id))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i32, children: Option<Vec<Entry>>) -> Entry {
        Entry {
            id,
            label: format!("entry {id}"),
            enabled: true,
            separator: false,
            toggle: None,
            icon: None,
            children,
        }
    }

    fn content() -> tray::Menu {
        let disabled = Entry {
            enabled: false,
            ..entry(1, None)
        };
        let submenu = entry(3, Some(vec![entry(31, None), entry(32, None)]));
        tray::Menu {
            item: ":1.1/a".into(),
            entries: vec![disabled, entry(2, None), submenu],
            ready: true,
        }
    }

    fn press(menu: &mut Menu, key: Named) -> Option<TrayControl> {
        menu.update(Message::Key(Key::Named(key)), &content())
            .control
    }

    #[test]
    fn the_keyboard_can_select_in_a_submenu() {
        let mut menu = Menu::new(Id::unique(), 0.0);
        assert_eq!(press(&mut menu, Named::ArrowDown), None);
        assert_eq!(menu.focus, Some(2));
        press(&mut menu, Named::ArrowDown);
        let open = press(&mut menu, Named::ArrowRight);
        assert_eq!(open, Some(TrayControl::OpenSubmenu(3)));
        assert_eq!(menu.focus, Some(31));
        press(&mut menu, Named::ArrowDown);
        assert_eq!(
            press(&mut menu, Named::Enter),
            Some(TrayControl::Select(32))
        );

        assert_eq!(press(&mut menu, Named::Escape), None);
        assert_eq!(menu.focus, Some(3));
        assert_eq!(
            press(&mut menu, Named::Escape),
            Some(TrayControl::CloseMenu)
        );
    }

    #[test]
    fn the_mouse_opens_and_closes_submenus() {
        let mut menu = Menu::new(Id::unique(), 0.0);
        let mut update = |message| menu.update(message, &content()).control;
        assert_eq!(update(Message::Enter(0, 1)), None);
        let open = Some(TrayControl::OpenSubmenu(3));
        assert_eq!(update(Message::Enter(0, 3)), open);
        assert_eq!(update(Message::Enter(1, 31)), None);
        // The submenu is open, so the core knows it.
        assert_eq!(update(Message::Enter(0, 3)), None);
        assert_eq!(update(Message::Click(0, 1)), None);
        assert_eq!(update(Message::Click(0, 2)), Some(TrayControl::Select(2)));
        assert_eq!(update(Message::Enter(0, 2)), None);
        assert!(menu.path.is_empty());
    }

    #[test]
    fn forgets_a_submenu_that_the_app_removed() {
        let mut menu = Menu::new(Id::unique(), 0.0);
        menu.update(Message::Enter(0, 3), &content());
        let mut new = content();
        new.entries.pop();
        assert_eq!(menu.levels(&new).len(), 1);
        menu.update(Message::Key(Key::Named(Named::ArrowDown)), &new);
        assert_eq!((menu.path.len(), menu.focus), (0, Some(2)));
    }

    #[test]
    fn all_levels_stay_on_the_screen() {
        assert_eq!(left(500.0, 1, 1500.0), 360.0);
        assert_eq!(left(1490.0, 1, 1500.0), 1500.0 - WIDTH - MARGIN);
        assert_eq!(left(1490.0, 2, 1500.0), 1500.0 - 2.0 * WIDTH - 4.0 - MARGIN);
        assert_eq!(left(0.0, 1, 1500.0), MARGIN);
    }
}
