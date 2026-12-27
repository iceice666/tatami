//! Draws the control center and the projection menu.

use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, progress_bar, row, scrollable,
    slider, stack, text, text_input,
};
use iced::{Alignment, Border, Color, Element, Length, Padding};

use super::arrangement;
use super::clock::Month;
use super::icons::{Icon, picture};
use super::panel::{Cell, Key, Kind, Message, Page, Panel, Row};
use super::view::BOLD;
use crate::system::System;
use crate::system::media::{Player, now};
use crate::theme::Theme;

const WIDTH: f32 = 420.0;
const MARGIN: f32 = 12.0;
const ART: f32 = 56.0;
pub const LIST: &str = "panel-list";

/// The ID of a text input.
pub fn input_id(key: &Key) -> &'static str {
    match key {
        Key::Identity => "panel-identity",
        Key::Password => "panel-password",
        Key::Domain => "panel-domain",
        // No widget has this ID. To give it the focus removes the focus from the text inputs.
        _ => "panel-none",
    }
}

pub fn view<'a>(panel: &'a Panel, system: &'a System, theme: Theme) -> Element<'a, Message> {
    let mut rows = panel.rows(system).into_iter();
    let title = text(panel.page.title()).size(19).font(BOLD);
    let mut header = row![].spacing(10).align_y(Alignment::Center);
    let mut list = column![].spacing(8);
    if panel.page != panel.first
        && let Some(Row::Cells(cells)) = rows.next()
    {
        header = header.extend(cells.into_iter().map(|cell| view_cell(cell, panel, theme)));
    }
    for row in rows {
        list = list.push(view_row(row, panel, theme));
    }

    let list = scrollable(container(list).padding(Padding::ZERO.right(10)))
        .id(LIST)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new().width(4).scroller_width(4),
        ))
        .style(move |_, _| scrollbar(theme));
    let card = container(column![header.push(title), list].spacing(14))
        .width(WIDTH)
        .padding(Padding::new(18.0).right(8))
        .style(move |_| container::Style {
            text_color: Some(theme.text),
            background: Some(theme.surface.into()),
            border: Border {
                color: theme.outline.scale_alpha(0.34),
                width: 1.0,
                radius: 22.0.into(),
            },
            ..Default::default()
        });
    let place = container(opaque(card)).padding(MARGIN);
    let place = if panel.first == Page::Projection {
        place.center(Length::Fill)
    } else {
        place.align_right(Length::Fill).height(Length::Fill)
    };
    let outside = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
        .on_press(Message::ClickOutside);
    stack![outside, place].into()
}

pub fn scrollbar(theme: Theme) -> scrollable::Style {
    let rail = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: theme.outline.scale_alpha(0.5).into(),
            border: Border {
                radius: 2.0.into(),
                ..Default::default()
            },
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: theme.surface.into(),
            border: Border::default(),
            shadow: Default::default(),
            icon: theme.text,
        },
    }
}

fn view_row<'a>(content: Row, panel: &'a Panel, theme: Theme) -> Element<'a, Message> {
    match content {
        Row::Heading(heading) => container(text(heading).size(14).font(BOLD))
            .padding(Padding::ZERO.top(6))
            .into(),
        Row::Text(content) => text(content)
            .size(13)
            .color(theme.text.scale_alpha(0.7))
            .into(),
        Row::Error(error) => text(error).size(13).color(theme.error).into(),
        Row::Player(player) => view_player(&player, panel.cover(&player), theme),
        Row::Cells(cells) => view_cells(cells, panel, theme),
        Row::Month(month) => view_month(&month, theme),
        Row::Arrangement(screens) => arrangement::view(screens, theme, Message::Place),
    }
}

fn view_month<'a>(month: &Month, theme: Theme) -> Element<'a, Message> {
    let line = |days: [String; 7], strength: f32| {
        let days = days.into_iter().map(|day| {
            let is_today = month.today.is_some_and(|today| day == today.to_string());
            container(text(day).size(14).color(theme.text.scale_alpha(strength)))
                .center_x(Length::Fill)
                .center_y(34)
                .style(move |_| container::Style {
                    background: is_today.then(|| theme.primary.scale_alpha(0.3).into()),
                    border: Border {
                        radius: 10.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .into()
        });
        row(days).spacing(4)
    };
    let names = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].map(String::from);
    let mut content = column![line(names, 0.6)].spacing(4);
    for week in &month.weeks {
        let days = week.map(|day| day.map_or_else(String::new, |day| day.to_string()));
        content = content.push(line(days, 1.0));
    }
    content.into()
}

fn view_cells<'a>(cells: Vec<Cell>, panel: &'a Panel, theme: Theme) -> Element<'a, Message> {
    let mut content = row![].spacing(8).align_y(Alignment::Center);
    let mut cells = cells.into_iter().peekable();
    while let Some(cell) = cells.next() {
        // The small button of a tile is inside the tile, so both tiles have the same width.
        let is_tile = cell.kind == Kind::Tile;
        let mut element = view_cell(cell, panel, theme);
        if is_tile && let Some(small) = cells.next_if(|cell| cell.kind == Kind::Small) {
            element = row![element, view_cell(small, panel, theme)]
                .spacing(4)
                .align_y(Alignment::Center)
                .width(Length::FillPortion(1))
                .into();
        }
        content = content.push(element);
    }
    content.into()
}

fn view_cell<'a>(cell: Cell, panel: &'a Panel, theme: Theme) -> Element<'a, Message> {
    let is_focused = panel.focus.as_ref() == Some(&cell.key);
    let is_pending = panel.is_pending(&cell.key);
    let ring = Border {
        color: if is_focused {
            theme.primary
        } else {
            Color::TRANSPARENT
        },
        width: 2.0,
        radius: 14.0.into(),
    };
    let is_strong = cell.on && !matches!(cell.kind, Kind::Slider(_) | Kind::Input { .. });
    let color = match (cell.enabled, is_strong) {
        (false, _) => theme.text.scale_alpha(0.4),
        (_, true) => theme.primary,
        _ => theme.text,
    };
    let icon = |size| cell.icon.map(|icon: Icon| icon.view(size, color));
    let content: Element<'a, Message> = match cell.kind {
        Kind::Label => {
            let label = text(cell.label).size(14).font(BOLD);
            return container(label.wrapping(text::Wrapping::None))
                .width(Length::Fill)
                .clip(true)
                .into();
        }
        Kind::Slider(percent) => {
            let key = cell.key.clone();
            let control = slider(0..=100, percent, move |new| {
                Message::Slide(key.clone(), new)
            })
            .step(1u8)
            .style(move |_, _| slider_style(theme));
            let label = row![
                text(cell.label)
                    .size(13)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None),
                text(format!("{percent} %")).size(13),
            ]
            .spacing(8);
            let icon = cell.icon.map(|icon| icon.view(20.0, color));
            return container(
                row![icon, column![label, control].spacing(4)]
                    .spacing(12)
                    .align_y(Alignment::Center),
            )
            .padding([6, 10])
            .width(Length::Fill)
            .clip(true)
            .style(move |_| container::Style {
                border: ring,
                ..Default::default()
            })
            .into();
        }
        Kind::Input {
            text: value,
            secure,
        } => {
            let key = cell.key.clone();
            return text_input(&cell.label, &value)
                .id(input_id(&cell.key))
                .secure(secure)
                .on_input(move |text| Message::Edit(key.clone(), text))
                .size(15)
                .padding([9, 14])
                .style(move |_, status| {
                    let is_focused = matches!(status, text_input::Status::Focused { .. });
                    text_input::Style {
                        background: theme.text.scale_alpha(0.06).into(),
                        border: Border {
                            color: if is_focused {
                                theme.primary
                            } else {
                                theme.outline.scale_alpha(0.34)
                            },
                            width: 1.0,
                            radius: 12.0.into(),
                        },
                        icon: theme.text,
                        placeholder: theme.text.scale_alpha(0.5),
                        value: theme.text,
                        selection: theme.primary.scale_alpha(0.4),
                    }
                })
                .into();
        }
        Kind::Tile | Kind::Item => {
            let detail = if is_pending && cell.kind == Kind::Tile {
                Some("Please wait…".into())
            } else {
                cell.detail
            };
            let label = column![text(cell.label).size(15).wrapping(text::Wrapping::None)]
                .push(detail.map(|detail| {
                    text(detail)
                        .size(12)
                        .wrapping(text::Wrapping::None)
                        .color(color.scale_alpha(0.7))
                }))
                .spacing(2);
            let image = match &cell.picture {
                Some(path) => Some(picture(path, 28.0, color)),
                None => icon(20.0).map(Into::into),
            };
            row![image, container(label).width(Length::Fill).clip(true)]
                .spacing(12)
                .align_y(Alignment::Center)
                .into()
        }
        Kind::Button => {
            let label = (!cell.label.is_empty()).then(|| text(cell.label).size(14));
            container(
                row![icon(18.0), label]
                    .spacing(8)
                    .align_y(Alignment::Center),
            )
            .center_x(Length::Fill)
            .clip(true)
            .into()
        }
        Kind::Small => container(icon(18.0).unwrap_or_else(|| Icon::More.view(18.0, color)))
            .center(Length::Shrink)
            .into(),
    };
    let (width, padding) = match cell.kind {
        Kind::Small => (Length::Shrink, [11, 9]),
        Kind::Button => (Length::Fill, [9, 8]),
        _ => (Length::Fill, [10, 14]),
    };
    // A setting that the system did not confirm is less visible.
    let strength = if is_pending { 0.5 } else { 1.0 };
    let base = match (cell.kind, is_strong) {
        (_, true) => theme.primary.scale_alpha(0.18),
        (Kind::Small, _) => Color::TRANSPARENT,
        _ => theme.text.scale_alpha(0.06),
    };
    button(content)
        .width(width)
        .padding(padding)
        .on_press_maybe(cell.enabled.then_some(Message::Activate(cell.key)))
        .style(move |_, status| {
            let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let background = if is_hovered {
                color.scale_alpha(0.24)
            } else {
                base
            };
            button::Style {
                background: Some(background.scale_alpha(strength).into()),
                text_color: color.scale_alpha(strength),
                border: ring,
                ..Default::default()
            }
        })
        .into()
}

fn slider_style(theme: Theme) -> slider::Style {
    slider::Style {
        rail: slider::Rail {
            backgrounds: (theme.primary.into(), theme.text.scale_alpha(0.16).into()),
            width: 6.0,
            border: Border {
                radius: 3.0.into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 8.0 },
            background: theme.primary.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

fn view_player<'a>(
    player: &Player,
    cover: Option<image::Handle>,
    theme: Theme,
) -> Element<'a, Message> {
    let art: Element<'a, Message> = match cover {
        Some(cover) => image(cover)
            .width(ART)
            .height(ART)
            .content_fit(iced::ContentFit::Cover)
            .border_radius(10.0)
            .into(),
        None => container(Icon::Play.view(24.0, theme.text.scale_alpha(0.6)))
            .center(ART)
            .style(move |_| container::Style {
                background: Some(theme.text.scale_alpha(0.06).into()),
                border: Border {
                    radius: 10.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into(),
    };
    let line = |content: String, size: f32, alpha: f32| {
        text(content)
            .size(size)
            .wrapping(text::Wrapping::None)
            .color(theme.text.scale_alpha(alpha))
    };
    let source = match player.artist.as_str() {
        "" => player.name.clone(),
        artist => format!("{artist} · {}", player.name),
    };
    let mut details = column![
        line(player.title.clone(), 15.0, 1.0),
        line(source, 12.0, 0.7),
    ]
    .spacing(4);
    if let Some(position) = player.position {
        let current = position.at(now(), player.playing);
        details = details.push(
            row![
                line(time(current), 11.0, 0.7),
                progress_bar(0.0..=position.length as f32, current as f32)
                    .girth(4)
                    .style(move |_| progress_bar::Style {
                        background: theme.text.scale_alpha(0.16).into(),
                        bar: theme.primary.into(),
                        border: Border {
                            radius: 2.0.into(),
                            ..Default::default()
                        },
                    }),
                line(time(position.length), 11.0, 0.7),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    container(
        row![art, container(details).width(Length::Fill).clip(true)]
            .spacing(12)
            .align_y(Alignment::Center),
    )
    .padding(Padding::ZERO.top(6))
    .into()
}

fn time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        hours => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_time() {
        assert_eq!(time(65_000), "1:05");
        assert_eq!(time(3_661_000), "1:01:01");
    }
}
