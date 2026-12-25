//! The windows of new notifications, at the top right of the screen.

use iced::widget::{button, column, container, mouse_area, row, text};
use iced::{Alignment, Border, Color, Element, Length};

use super::icons::{Icon, picture};
use super::view::BOLD;
use crate::system::notifications::{Notification, Notifications, Urgency};
use crate::theme::Theme;

pub const WIDTH: u32 = 400;
/// The space between two notifications.
const SPACING: u32 = 8;
const BASE_HEIGHT: u32 = 104;
/// The height of two lines.
const BODY_HEIGHT: f32 = 36.0;
const BUTTONS_HEIGHT: u32 = 38;
/// The largest number of notifications that are visible at the same time.
const LIMIT: usize = 4;
/// The largest number of buttons of a notification.
const MAX_BUTTONS: usize = 3;

/// The visible notifications. The newest one is first.
#[derive(Default)]
pub struct Popups {
    /// The ID of each notification, and a number. An old timer must not close a newer popup.
    list: Vec<(u32, u64)>,
    count: u64,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Runs the default action, or hides the popup.
    Click(u32),
    Close(u32),
    Invoke(u32, String),
}

impl Popups {
    /// Shows a notification. Returns the number for its timer.
    pub fn add(&mut self, id: u32) -> u64 {
        self.count += 1;
        self.list.retain(|(other, _)| *other != id);
        self.list.insert(0, (id, self.count));
        self.list.truncate(LIMIT);
        self.count
    }

    pub fn expire(&mut self, count: u64) {
        self.list.retain(|(_, other)| *other != count);
    }

    pub fn hide(&mut self, id: u32) {
        self.list.retain(|(other, _)| *other != id);
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    /// Removes the notifications that do not exist now.
    pub fn update(&mut self, notifications: &Notifications) {
        self.list.retain(|(id, _)| notifications.get(*id).is_some());
    }

    fn items<'a>(
        &self,
        notifications: &'a Notifications,
    ) -> impl Iterator<Item = &'a Notification> {
        self.list
            .iter()
            .filter_map(|(id, _)| notifications.get(*id))
    }

    /// The height of the window, or `None` if there is nothing to show.
    pub fn height(&self, notifications: &Notifications) -> Option<u32> {
        let heights = self.items(notifications).map(height);
        heights.reduce(|sum, height| sum + SPACING + height)
    }

    pub fn view<'a>(&self, notifications: &'a Notifications, theme: Theme) -> Element<'a, Message> {
        let cards = self.items(notifications).map(|item| card(item, theme));
        column(cards).spacing(SPACING).into()
    }
}

/// The height does not depend on the text, so the window always has the correct size.
fn height(item: &Notification) -> u32 {
    let has_buttons = item.actions.iter().any(|button| button.key != "default");
    BASE_HEIGHT + if has_buttons { BUTTONS_HEIGHT } else { 0 }
}

fn card<'a>(item: &'a Notification, theme: Theme) -> Element<'a, Message> {
    let image = item.image.as_ref().or(item.icon.as_ref());
    let image = image.map(|path| picture(path, 44.0, theme.text));
    let is_critical = item.urgency == Urgency::Critical;
    let accent = if is_critical {
        theme.error
    } else {
        theme.outline.scale_alpha(0.34)
    };
    let line = |content: &'a str| text(content).wrapping(text::Wrapping::None);
    let header = row![
        container(line(&item.app).size(12).color(theme.text.scale_alpha(0.7)))
            .width(Length::Fill)
            .clip(true),
        button(Icon::Close.view(14.0, theme.text))
            .padding(2)
            .on_press(Message::Close(item.id))
            .style(move |_, status| flat(status, theme)),
    ]
    .align_y(Alignment::Center);
    let body = (!item.body.is_empty()).then(|| {
        let body = text(&item.body)
            .size(13)
            .line_height(text::LineHeight::Absolute(18.into()));
        container(body).max_height(BODY_HEIGHT).clip(true)
    });
    let content = column![header, line(&item.summary).size(15).font(BOLD),]
        .push(body)
        .spacing(2);
    let content = row![image, container(content).width(Length::Fill).clip(true)]
        .spacing(12)
        .align_y(Alignment::Center);
    let content = container(content)
        .height(BASE_HEIGHT - 20)
        .align_y(Alignment::Center)
        .clip(true);

    let buttons = item.actions.iter().filter(|button| button.key != "default");
    let buttons = buttons.take(MAX_BUTTONS).map(|action| {
        let label = container(line(&action.label).size(13))
            .center_x(Length::Fill)
            .clip(true);
        button(label)
            .padding([5, 8])
            .width(Length::Fill)
            .on_press(Message::Invoke(item.id, action.key.clone()))
            .style(move |_, status| raised(status, theme))
            .into()
    });
    let buttons = row(buttons).spacing(6);
    let card = container(column![content, buttons].spacing(6))
        .width(Length::Fill)
        .height(height(item))
        .padding([10, 14])
        .style(move |_| container::Style {
            text_color: Some(theme.text),
            background: Some(theme.surface.scale_alpha(0.96).into()),
            border: Border {
                color: accent,
                width: 1.0,
                radius: 16.0.into(),
            },
            ..Default::default()
        });
    mouse_area(card)
        .on_press(Message::Click(item.id))
        .on_right_press(Message::Close(item.id))
        .into()
}

fn flat(status: button::Status, theme: Theme) -> button::Style {
    colored(status, Color::TRANSPARENT, theme)
}

fn raised(status: button::Status, theme: Theme) -> button::Style {
    colored(status, theme.text.scale_alpha(0.08), theme)
}

fn colored(status: button::Status, base: Color, theme: Theme) -> button::Style {
    let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let background = if is_hovered {
        theme.text.scale_alpha(0.2)
    } else {
        base
    };
    button::Style {
        background: Some(background.into()),
        text_color: theme.text,
        border: Border {
            radius: 10.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::notifications::Button;

    #[test]
    fn an_old_timer_does_not_hide_a_new_popup() {
        let item = |id, has_button: bool| Notification {
            id,
            app: "a".into(),
            icon: None,
            image: None,
            summary: String::new(),
            body: String::new(),
            actions: Vec::from_iter(has_button.then(|| Button {
                key: "reply".into(),
                label: "Reply".into(),
            })),
            urgency: Urgency::Normal,
            time: 0,
            unread: true,
        };
        let list = (1..=6).map(|id| item(id, id == 6)).collect();
        let mut notifications = Notifications {
            list,
            muted: Vec::new(),
        };
        let mut popups = Popups::default();
        assert_eq!(popups.height(&notifications), None);
        let old = popups.add(1);
        let new = popups.add(1);
        popups.expire(old);
        assert_eq!(popups.height(&notifications), Some(BASE_HEIGHT));
        popups.expire(new);
        assert_eq!(popups.height(&notifications), None);

        for id in 1..=6 {
            popups.add(id);
        }
        let height = 4 * BASE_HEIGHT + BUTTONS_HEIGHT + 3 * SPACING;
        assert_eq!(popups.height(&notifications), Some(height));
        notifications.list.retain(|item| item.id == 5);
        popups.update(&notifications);
        assert_eq!(popups.height(&notifications), Some(BASE_HEIGHT));
    }
}
