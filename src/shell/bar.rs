//! Draws the bar at the top of each output.

use iced::mouse::ScrollDelta;
use iced::widget::{Space, button, container, mouse_area, row, text};
use iced::{Alignment, Border, Color, Element, Length, Padding};

use super::clock;
use super::icons::{Icon, picture};
use super::panel::Page;
use super::view::BOLD;
use crate::bar::{Bar, Group, Item};
use crate::ipc::Focus;
use crate::system::System;
use crate::system::load::Load;
use crate::system::tray::{self, Status};
use crate::theme::Theme;

pub const HEIGHT: u32 = 36;
const ISLAND: f32 = 30.0;
const ICON: f32 = 18.0;
/// The largest length of a text, in characters.
const MAX_TEXT: usize = 40;

#[derive(Debug, Clone)]
pub enum Message {
    Focus(Focus),
    Open(Page),
    Tray(Click, String),
    Scroll(String, ScrollDelta),
    /// Shows or hides the tray icons that are not pinned.
    ToggleTray,
    /// A click on an empty part of the bar.
    Press,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Middle,
    Right,
}

pub struct Options<'a> {
    pub pinned: &'a [String],
    pub tray_open: bool,
}

pub fn view<'a>(
    bar: &'a Bar,
    system: &'a System,
    options: Options<'_>,
    theme: Theme,
) -> Element<'a, Message> {
    let groups = bar.workspaces.iter().map(|group| view_group(group, theme));
    let left = row(groups).spacing(6);
    let playing = system.players.iter().find(|player| player.playing);
    let middle = playing.map(|player| {
        let content = match player.artist.as_str() {
            "" => short(&player.title),
            artist => short(&format!("{artist} – {}", player.title)),
        };
        island(
            [press(label(content), Message::Open(Page::Home), theme)],
            theme,
        )
    });

    let mut right = row![].spacing(6);
    if let Some(load) = &system.load {
        right = right.push(island([view_load(load)], theme));
    }
    let tray = view_tray(&system.tray, &options, theme);
    if !tray.is_empty() {
        right = right.push(island(tray, theme));
    }
    let mut status = Vec::new();
    if let Some(battery) = &system.battery {
        let is_low = battery.percent <= 15 && !battery.charging;
        let color = if is_low { theme.error } else { theme.text };
        let icon = if battery.charging {
            Icon::Charging
        } else {
            Icon::Battery
        };
        let percent = label(format!("{} %", battery.percent)).color(color);
        let content = row![icon.view(ICON, color), percent]
            .spacing(5)
            .align_y(Alignment::Center);
        status.push(press(content, Message::Open(Page::Power), theme));
    }
    let clock = label(clock::bar_text()).font(BOLD);
    status.push(press(clock, Message::Open(Page::Calendar), theme));
    status.push(view_unread(system, theme));
    status.push(press(
        Icon::Settings.view(ICON, theme.text),
        Message::Open(Page::Home),
        theme,
    ));
    right = right.push(island(status, theme));

    let content = row![
        // The other parts get their width first. A long list of windows must not hide them.
        container(left).width(Length::Fill).clip(true),
        middle,
        right,
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let content = container(content)
        .padding(Padding::new(8.0).top(5).bottom(1))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            text_color: Some(theme.text),
            ..Default::default()
        });
    mouse_area(content).on_press(Message::Press).into()
}

fn island<'a>(
    content: impl IntoIterator<Item = Element<'a, Message>>,
    theme: Theme,
) -> Element<'a, Message> {
    container(row(content).spacing(2).align_y(Alignment::Center))
        .height(ISLAND)
        .padding([0, 5])
        .align_y(Alignment::Center)
        .style(move |_| container::Style {
            background: Some(theme.surface.scale_alpha(0.92).into()),
            border: Border {
                color: theme.outline.scale_alpha(0.34),
                width: 1.0,
                radius: 14.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn press<'a>(
    content: impl Into<Element<'a, Message>>,
    message: Message,
    theme: Theme,
) -> Element<'a, Message> {
    button(content)
        .padding([2, 6])
        .on_press(message)
        .style(move |_, status| style(status, Color::TRANSPARENT, theme))
        .into()
}

fn style(status: button::Status, base: Color, theme: Theme) -> button::Style {
    let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let background = if is_hovered {
        theme.text.scale_alpha(0.14)
    } else {
        base
    };
    button::Style {
        background: Some(background.into()),
        text_color: theme.text,
        border: Border {
            radius: 9.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn label<'a>(content: String) -> text::Text<'a> {
    text(content).size(13).wrapping(text::Wrapping::None)
}

fn short(content: &str) -> String {
    let mut letters = content.chars();
    let mut result: String = letters.by_ref().take(MAX_TEXT).collect();
    if letters.next().is_some() {
        result.push('…');
    }
    result
}

fn view_group(group: &Group, theme: Theme) -> Element<'_, Message> {
    let color = if group.active {
        theme.primary
    } else {
        theme.text.scale_alpha(0.7)
    };
    let name = match &group.branch {
        Some(branch) => format!("{} · {}", short(&group.title), short(branch)),
        None => short(&group.title),
    };
    let name = label(name).font(BOLD).color(color);
    let focus = Message::Focus(Focus::Workspace(group.id));
    let windows = group.windows.iter().map(|item| view_window(item, theme));
    let content = std::iter::once(press(name, focus, theme)).chain(windows);
    island(content, theme)
}

fn view_window(item: &Item, theme: Theme) -> Element<'_, Message> {
    let icon = match &item.icon {
        Some(path) => picture(path, ICON, theme.text),
        None => Icon::Window.view(ICON, theme.text).into(),
    };
    let title = item.title.as_deref().map(|title| label(short(title)));
    let base = if item.urgent {
        theme.error.scale_alpha(0.5)
    } else if item.title.is_some() {
        theme.primary.scale_alpha(0.18)
    } else {
        Color::TRANSPARENT
    };
    button(row![icon].push(title).spacing(6).align_y(Alignment::Center))
        .padding([2, 6])
        .on_press(Message::Focus(Focus::Window(item.id)))
        .style(move |_, status| style(status, base, theme))
        .into()
}

fn view_load(load: &Load) -> Element<'_, Message> {
    let mut content = row![].spacing(8).padding([0, 6]);
    for (name, percent) in [
        ("CPU", load.processor),
        ("RAM", load.memory),
        ("GPU", load.graphics),
    ] {
        // The width is fixed, so that the other parts of the bar do not move.
        content = content.push(percent.map(|percent| {
            label(format!("{name} {percent}%"))
                .size(12)
                .width(56)
                .align_x(Alignment::End)
        }));
    }
    for (arrow, bytes) in [("↑", load.sent), ("↓", load.received)] {
        content = content.push(
            label(format!("{arrow} {}", rate(bytes)))
                .size(12)
                .width(44)
                .align_x(Alignment::End),
        );
    }
    content.into()
}

/// Bytes per second with a unit.
fn rate(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes}B"),
        1_000..1_000_000 => format!("{}K", bytes / 1_000),
        1_000_000..10_000_000 => format!("{:.1}M", bytes as f64 / 1e6),
        _ => format!("{}M", bytes / 1_000_000),
    }
}

/// The icons that are always visible, and then the others if the user opened the tray.
fn view_tray<'a>(
    tray: &'a tray::Tray,
    options: &Options<'_>,
    theme: Theme,
) -> Vec<Element<'a, Message>> {
    let (always, others) = split(tray, options.pinned);
    let mut content = Vec::new();
    if !others.is_empty() {
        let icon = if options.tray_open {
            Icon::Open
        } else {
            Icon::Back
        };
        let icon = icon.view(ICON - 4.0, theme.text);
        content.push(press(icon, Message::ToggleTray, theme));
        if options.tray_open {
            content.extend(others.into_iter().map(|item| view_item(item, theme)));
        }
    }
    content.extend(always.into_iter().map(|item| view_item(item, theme)));
    content
}

fn split<'a>(
    tray: &'a tray::Tray,
    pinned: &[String],
) -> (Vec<&'a tray::Item>, Vec<&'a tray::Item>) {
    tray.items
        .iter()
        .filter(|item| item.status != Status::Passive)
        .partition(|item| item.status == Status::NeedsAttention || pinned.contains(&item.id))
}

fn view_item(item: &tray::Item, theme: Theme) -> Element<'_, Message> {
    let icon = match &item.icon {
        Some(path) => picture(path, ICON, theme.text),
        None => Icon::Window.view(ICON, theme.text).into(),
    };
    let base = if item.status == Status::NeedsAttention {
        theme.error.scale_alpha(0.5)
    } else {
        Color::TRANSPARENT
    };
    let click = |click| Message::Tray(click, item.address.clone());
    let content = button(icon)
        .padding([2, 6])
        .on_press(click(Click::Left))
        .style(move |_, status| style(status, base, theme));
    let address = item.address.clone();
    mouse_area(content)
        .on_right_press(click(Click::Right))
        .on_middle_press(click(Click::Middle))
        .on_scroll(move |delta| Message::Scroll(address.clone(), delta))
        .into()
}

fn view_unread(system: &System, theme: Theme) -> Element<'_, Message> {
    let is_quiet = system.do_not_disturb == Some(true);
    let icon = if is_quiet { Icon::BellOff } else { Icon::Bell };
    let count = system.notifications.unread();
    let color = if count > 0 { theme.primary } else { theme.text };
    let count = (count > 0).then(|| label(count.to_string()).font(BOLD).color(color));
    let content = row![icon.view(ICON, color)]
        .push(count)
        .push(Space::new())
        .spacing(4)
        .align_y(Alignment::Center);
    press(content, Message::Open(Page::Notifications), theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_rate() {
        assert_eq!(rate(999), "999B");
        assert_eq!(rate(45_600), "45K");
        assert_eq!(rate(1_250_000), "1.2M");
        assert_eq!(rate(45_600_000), "45M");
    }

    #[test]
    fn an_icon_with_a_message_is_always_visible() {
        let item = |id: &str, status| tray::Item {
            address: format!(":1.1/{id}"),
            id: id.into(),
            title: String::new(),
            status,
            icon: None,
            only_menu: false,
            menu: None,
        };
        let tray = tray::Tray {
            items: vec![
                item("pinned", Status::Active),
                item("other", Status::Active),
                item("passive", Status::Passive),
                item("chat", Status::NeedsAttention),
            ],
            menu: None,
        };
        let (always, others) = split(&tray, &["pinned".into(), "passive".into()]);
        let ids = |items: Vec<&tray::Item>| -> Vec<_> {
            items.into_iter().map(|item| item.id.clone()).collect()
        };
        assert_eq!(ids(always), ["pinned", "chat"]);
        assert_eq!(ids(others), ["other"]);
    }

    #[test]
    fn shortens_long_titles() {
        assert_eq!(short("字").as_str(), "字");
        assert_eq!(short(&"字".repeat(50)).chars().count(), MAX_TEXT + 1);
    }
}
