//! Draws the Launchpad.

use std::path::Path;

use iced::widget::{Space, column, container, image, pin, row, stack, svg, text, text_input};
use iced::{Alignment, Border, Color, Element, Font, Length, Point, Rectangle, font};

use super::geometry::{self, CELL_MARGIN, Grid, ROW_ACTION, ROW_HEIGHT};
use super::launchpad::{FOLDER_NAME, Hit, Launchpad, Message, Row, SEARCH, Target};
use super::search::Found;
use crate::apps::App;
use crate::layout::Item;
use crate::theme::Theme;

pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};
const NAME_HEIGHT: f32 = 38.0;

pub fn view(launchpad: &Launchpad, theme: Theme) -> Element<'_, Message> {
    if launchpad.size.width == 0.0 {
        return Space::new().into();
    }

    let hovered = match launchpad.hit(launchpad.cursor) {
        _ if launchpad.dragged().is_some() => Hit::Empty,
        hit => hit,
    };
    let page_grid = geometry::apps(launchpad.size);
    let mut layers = stack![search_box(launchpad, theme)];
    if let Some(repo) = &launchpad.branch_of {
        layers = layers.push(message(
            format!(
                "Press Enter to create a worktree of {} for this branch.",
                repo.repo
            ),
            theme,
        ));
        return layers.into();
    }
    if launchpad.is_searching() {
        return layers
            .push(if launchpad.found.is_empty() {
                message("No results".into(), theme)
            } else {
                let cells = launchpad
                    .found
                    .iter()
                    .take(page_grid.len())
                    .map(|found| match found {
                        Found::App(app) => app_cell(app, page_grid, theme),
                        Found::Project(checkout) => cell(
                            letter(&checkout.repo, icon_size(page_grid), theme),
                            format!("{}\n{}", checkout.repo, checkout.branch),
                            page_grid,
                        ),
                    })
                    .collect();
                grid(page_grid, cells, launchpad.selected, hovered, theme)
            })
            .into();
    }

    let page = if launchpad.page == 0 {
        projects(launchpad, hovered, theme)
    } else {
        apps(launchpad, page_grid, hovered, theme)
    };
    layers = layers.push(page).push(dots(launchpad, theme));
    if let Some(folder) = launchpad.folder {
        layers = layers.push(open_folder(launchpad, folder, hovered, theme));
    }
    layers.push(dragged_icon(launchpad, theme)).into()
}

fn search_box(launchpad: &Launchpad, theme: Theme) -> Element<'_, Message> {
    let placeholder = match &launchpad.branch_of {
        Some(repo) => format!("New branch of {}", repo.repo),
        None => "Search".into(),
    };
    let area = geometry::search(launchpad.size);
    let input = text_input(&placeholder, &launchpad.query)
        .id(SEARCH)
        .on_input(Message::Query)
        .size(17)
        .padding([10, 18])
        .style(move |_, _| input_style(theme, 0.75));
    at(area, input)
}

pub fn input_style(theme: Theme, alpha: f32) -> text_input::Style {
    text_input::Style {
        background: theme.surface.scale_alpha(alpha).into(),
        border: Border {
            color: theme.outline.scale_alpha(alpha / 2.0),
            width: 1.0,
            radius: 14.0.into(),
        },
        icon: theme.text,
        placeholder: theme.text.scale_alpha(0.5),
        value: theme.text,
        selection: theme.primary.scale_alpha(0.4),
    }
}

fn message<'a>(content: String, theme: Theme) -> Element<'a, Message> {
    container(text(content).size(18).color(theme.text))
        .center(Length::Fill)
        .into()
}

fn apps(launchpad: &Launchpad, area: Grid, hovered: Hit, theme: Theme) -> Element<'_, Message> {
    let first = (launchpad.page - 1) * area.len();
    let is_in_folder = launchpad.folder.is_some();
    let dragged = launchpad.dragged().filter(|_| !is_in_folder);
    let cells = launchpad
        .items()
        .into_iter()
        .enumerate()
        .skip(first)
        .take(area.len())
        .map(|(index, (item, kind))| {
            if dragged == Some(index) {
                return Space::new().into();
            }
            let installed = launchpad.installed(item);
            match kind {
                Item::App(_) => app_cell(installed[0].1, area, theme),
                Item::Folder { name, .. } => {
                    let icons = installed.iter().map(|(_, app)| *app);
                    let icon = folder_icon(icons, icon_size(area), theme);
                    cell(icon, name.clone(), area)
                }
            }
        })
        .collect();

    let on_page = |index: usize| index.checked_sub(first);
    let selected = launchpad.selected.filter(|_| !is_in_folder);
    let hovered = match hovered {
        Hit::Item(index) if !is_in_folder => on_page(index).map_or(Hit::Empty, Hit::Item),
        _ => Hit::Empty,
    };
    let page = grid(area, cells, selected.and_then(on_page), hovered, theme);
    let marker = launchpad
        .target()
        .filter(|_| !is_in_folder)
        .and_then(|target| target_marker(target, first, area, theme));
    stack![page].push(marker).into()
}

/// Shows where a dragged icon goes: a line between two icons, or a frame around an icon.
fn target_marker<'a>(
    target: Target,
    first: usize,
    area: Grid,
    theme: Theme,
) -> Option<Element<'a, Message>> {
    let area = match target {
        Target::Onto(index) => area.highlight(index - first),
        Target::Gap(gap) => {
            let gap = gap - first;
            // The gap after the last cell of a row is at the end of this row.
            let (index, side) = if gap > 0 && gap.is_multiple_of(area.columns) {
                (gap - 1, area.cell.width)
            } else {
                (gap, 0.0)
            };
            let cell = area.highlight(index);
            let left = cell.center_x() - area.cell.width / 2.0 + side;
            Rectangle {
                x: left - 1.5,
                y: cell.y + 10.0,
                width: 3.0,
                height: cell.height - 20.0,
            }
        }
    };
    let is_line = matches!(target, Target::Gap(_));
    let mark = container(Space::new())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: is_line.then_some(theme.primary.into()),
            border: Border {
                color: theme.primary,
                width: if is_line { 0.0 } else { 2.0 },
                radius: if is_line { 1.5 } else { 18.0 }.into(),
            },
            ..Default::default()
        });
    Some(at(area, mark))
}

fn open_folder(
    launchpad: &Launchpad,
    folder: usize,
    hovered: Hit,
    theme: Theme,
) -> Element<'_, Message> {
    let installed = launchpad.installed(folder);
    let (panel, area) = geometry::folder(launchpad.size, installed.len());
    let Item::Folder { name, .. } = &launchpad.layout.items[folder] else {
        return Space::new().into();
    };
    let cells = installed
        .iter()
        .enumerate()
        .map(|(index, (_, app))| {
            if launchpad.dragged() == Some(index) {
                Space::new().into()
            } else {
                app_cell(app, area, theme)
            }
        })
        .collect();

    let title = Rectangle {
        x: panel.center_x() - 140.0,
        y: panel.y + 16.0,
        width: 280.0,
        height: 40.0,
    };
    let alpha = if launchpad.renaming { 0.8 } else { 0.0 };
    let name = text_input("Folder", name)
        .id(FOLDER_NAME)
        .on_input(Message::FolderName)
        .align_x(Alignment::Center)
        .size(20)
        .padding(6)
        .style(move |_, _| input_style(theme, alpha));
    let background = container(Space::new())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(theme.surface.into()),
            border: Border {
                color: theme.outline.scale_alpha(0.34),
                width: 1.0,
                radius: 28.0.into(),
            },
            ..Default::default()
        });
    let marker = launchpad
        .target()
        .and_then(|target| target_marker(target, 0, area, theme));
    stack![
        at(panel, background),
        at(title, name),
        grid(area, cells, launchpad.selected, hovered, theme),
    ]
    .push(marker)
    .into()
}

fn dragged_icon(launchpad: &Launchpad, theme: Theme) -> Option<Element<'_, Message>> {
    let dragged = launchpad.dragged()?;
    let size = icon_size(geometry::apps(launchpad.size));
    let icon = match launchpad.folder {
        Some(folder) => app_icon(launchpad.installed(folder)[dragged].1, size, theme),
        None => {
            let (item, kind) = launchpad.items()[dragged];
            let installed = launchpad.installed(item);
            match kind {
                Item::App(_) => app_icon(installed[0].1, size, theme),
                Item::Folder { .. } => {
                    folder_icon(installed.iter().map(|(_, app)| *app), size, theme)
                }
            }
        }
    };
    let center = launchpad.cursor;
    let area = Rectangle {
        x: center.x - size / 2.0,
        y: center.y - size / 2.0,
        width: size,
        height: size,
    };
    Some(at(area, icon))
}

fn projects(launchpad: &Launchpad, hovered: Hit, theme: Theme) -> Element<'_, Message> {
    let area = geometry::list(launchpad.size);
    let rows = launchpad.rows();
    if rows.is_empty() {
        return message("There are no Git repositories in ~/code.".into(), theme);
    }
    let selected = launchpad
        .selected
        .and_then(|index| rows.get(index).copied());
    let visible = (area.height / ROW_HEIGHT).round() as usize;
    let rows = rows
        .into_iter()
        .enumerate()
        .skip(launchpad.first_row)
        .take(visible)
        .map(|(index, row)| {
            let is_current = launchpad.selected == Some(index);
            let is_action = hovered == Hit::RowAction(index);
            let confirm = launchpad.confirm == Some(index);
            project_row(row, is_current, is_action, confirm, theme)
        });
    let is_worktree = matches!(selected, Some(Row::Worktree(_)));
    let hint = match (is_worktree, launchpad.confirm.is_some()) {
        (_, true) => "Press Delete again to remove the worktree.",
        (true, false) => "Enter: open    Ctrl+N: new worktree    Delete: close worktree",
        (false, false) => "Enter: open    Ctrl+N: new worktree",
    };
    let list = column![
        container(column(rows)).height(area.height),
        container(text(hint).size(13).color(theme.text.scale_alpha(0.6)))
            .center_x(Length::Fill)
            .padding([12, 0]),
    ];
    pin(container(list).width(area.width))
        .position(area.position())
        .into()
}

fn project_row(
    row: Row<'_>,
    is_current: bool,
    is_action: bool,
    confirm: bool,
    theme: Theme,
) -> Element<'_, Message> {
    let faint = theme.text.scale_alpha(0.65);
    let checkout = row.checkout();
    let (title, action) = match row {
        Row::Main(_) => (
            row![
                letter(&checkout.repo, 28.0, theme),
                text(&checkout.repo).size(17).font(BOLD).color(theme.text),
                text(&checkout.branch).size(15).color(faint),
            ],
            "New worktree",
        ),
        Row::Worktree(_) => (
            row![
                Space::new().width(28),
                text(&checkout.branch).size(16).color(theme.text),
            ],
            if confirm {
                "Remove worktree?"
            } else {
                "Close worktree"
            },
        ),
    };
    let color = match (confirm, is_action) {
        (true, _) => theme.error,
        (_, true) => theme.primary,
        _ => faint,
    };
    let action = (is_current || confirm).then(|| {
        container(text(action).size(14).color(color))
            .width(ROW_ACTION)
            .align_x(Alignment::End)
    });
    let content = row![
        container(title.spacing(12).align_y(Alignment::Center))
            .width(Length::Fill)
            .clip(true)
    ]
    .push(action)
    .align_y(Alignment::Center);
    container(content)
        .height(ROW_HEIGHT)
        .align_y(Alignment::Center)
        .padding([0, 16])
        .style(move |_| highlight(is_current.then_some(0.10), theme))
        .into()
}

fn dots(launchpad: &Launchpad, theme: Theme) -> Element<'_, Message> {
    let count = launchpad.page_count();
    let area = geometry::dots(launchpad.size, count);
    let dots = (0..count).map(|page| {
        let alpha = if page == launchpad.page { 0.95 } else { 0.35 };
        // The page of the projects has a square.
        let radius = if page == 0 { 2.0 } else { 4.0 };
        let dot = container(Space::new().width(8).height(8)).style(move |_| container::Style {
            background: Some(theme.text.scale_alpha(alpha).into()),
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        container(dot)
            .center_x(area.width / count as f32)
            .center_y(area.height)
            .into()
    });
    at(area, row(dots))
}

fn grid<'a>(
    area: Grid,
    cells: Vec<Element<'a, Message>>,
    selected: Option<usize>,
    hovered: Hit,
    theme: Theme,
) -> Element<'a, Message> {
    let mut rows = column![];
    let mut cells = cells.into_iter().enumerate().peekable();
    let width = area.highlight(0).width;
    while cells.peek().is_some() {
        let cells = cells.by_ref().take(area.columns).map(|(index, cell)| {
            let alpha = if selected == Some(index) {
                Some(0.18)
            } else {
                (hovered == Hit::Item(index)).then_some(0.08)
            };
            let cell = container(cell)
                .center_x(width)
                .center_y(area.cell.height - 2.0 * CELL_MARGIN)
                .style(move |_| highlight(alpha, theme));
            container(cell)
                .center_x(area.cell.width)
                .center_y(area.cell.height)
                .into()
        });
        rows = rows.push(row(cells));
    }
    pin(rows).position(area.origin).into()
}

fn highlight(alpha: Option<f32>, theme: Theme) -> container::Style {
    container::Style {
        background: alpha.map(|alpha| theme.text.scale_alpha(alpha).into()),
        border: Border {
            radius: 18.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn icon_size(area: Grid) -> f32 {
    (area.cell.height - 2.0 * CELL_MARGIN - NAME_HEIGHT - 18.0).clamp(24.0, 88.0)
}

fn app_cell<'a>(app: &App, area: Grid, theme: Theme) -> Element<'a, Message> {
    let icon = app_icon(app, icon_size(area), theme);
    cell(icon, app.name.clone(), area)
}

fn cell<'a>(icon: Element<'a, Message>, name: String, area: Grid) -> Element<'a, Message> {
    let name = text(name)
        .size(14)
        .line_height(1.2)
        .width(Length::Fill)
        .align_x(Alignment::Center);
    column![
        icon,
        container(name)
            .height(NAME_HEIGHT.min(area.cell.height / 3.0))
            .padding([0, 4])
            .clip(true),
    ]
    .spacing(6)
    .align_x(Alignment::Center)
    .into()
}

fn app_icon<'a>(app: &App, size: f32, theme: Theme) -> Element<'a, Message> {
    let is_svg = |path: &Path| path.extension().is_some_and(|kind| kind == "svg");
    match &app.icon {
        Some(path) if is_svg(path) => svg(svg::Handle::from_path(path))
            .width(size)
            .height(size)
            .into(),
        Some(path) => image(image::Handle::from_path(path))
            .width(size)
            .height(size)
            .into(),
        None => letter(&app.name, size, theme),
    }
}

/// An icon with the first letter of the name.
pub fn letter<'a, Message: 'a>(name: &str, size: f32, theme: Theme) -> Element<'a, Message> {
    let letter: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
    container(
        text(letter)
            .size(size * 0.5)
            .font(BOLD)
            .color(theme.surface),
    )
    .center_x(size)
    .center_y(size)
    .style(move |_| container::Style {
        background: Some(theme.primary.into()),
        border: Border {
            radius: (size * 0.24).into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

fn folder_icon<'a, 'b>(
    apps: impl Iterator<Item = &'b App>,
    size: f32,
    theme: Theme,
) -> Element<'a, Message> {
    let small = size * 0.25;
    let icons: Vec<_> = apps.take(9).collect();
    let rows = icons.chunks(3).map(|apps| {
        row(apps.iter().map(|app| app_icon(app, small, theme)))
            .spacing(size * 0.05)
            .into()
    });
    container(column(rows).spacing(size * 0.05))
        .width(size)
        .height(size)
        .padding(size * 0.075)
        .style(move |_| container::Style {
            background: Some(theme.text.scale_alpha(0.16).into()),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: (size * 0.24).into(),
            },
            ..Default::default()
        })
        .into()
}

fn at<'a>(area: Rectangle, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    pin(container(content).width(area.width).height(area.height))
        .position(Point::new(area.x, area.y))
        .into()
}
