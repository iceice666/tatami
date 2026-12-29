//! Draws the bar at the top of each output.

use iced::mouse::ScrollDelta;
use iced::widget::{Svg, button, column, container, mouse_area, row, svg, text};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding, font};

use super::center::Center;
use super::clock;
use super::icons::{Icon, picture};
use super::panel::{self, Page};
use crate::bar::{Bar, Group, Item, Share, Waiting};
use crate::compositor::{Agent, AgentAction, AgentState};
use crate::system::System;
use crate::system::load::Load;
use crate::system::power::Battery;
use crate::system::tray::{self, Status};
use crate::theme::{Theme, see_through};

pub const HEIGHT: u32 = 44;
const ISLAND: f32 = 40.0;
/// The space above the islands.
const TOP: f32 = 4.0;
const SPACING: f32 = 4.0;
const ICON: f32 = 24.0;
const RING: f32 = 32.0;
const TEXT: f32 = 13.0;
const SMALL: f32 = 11.0;
/// The largest width of a text, in Latin letters.
const MAX_TITLE: usize = 28;
const MAX_MEDIA: usize = 52;
const MAX_QUESTION: usize = 60;

#[derive(Debug, Clone)]
pub enum Message {
    /// Gives the focus to a window.
    Focus(u64),
    Open(Page),
    Tray(Click, String),
    Scroll(String, ScrollDelta),
    /// The mouse is on this part, so the part shows more.
    Enter(Part),
    Leave(Part),
    Agent(u64, AgentAction),
    /// Ends the sharing of a screen or a window.
    StopShare(u64),
    StopRecording,
    /// A click on an empty part of the bar.
    Press,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Battery,
    Tray,
}

pub struct Options<'a> {
    pub pinned: &'a [String],
    pub battery_open: bool,
    pub tray_open: bool,
}

/// The colors and the font of the bar.
#[derive(Clone, Copy)]
pub struct Look {
    pub theme: Theme,
    pub font: Font,
}

impl Look {
    fn text<'a>(self, content: impl text::IntoFragment<'a>, size: f32) -> text::Text<'a> {
        text(content)
            .size(size)
            .font(self.font)
            .wrapping(text::Wrapping::None)
    }

    fn bold<'a>(self, content: impl text::IntoFragment<'a>, size: f32) -> text::Text<'a> {
        self.text(content, size).font(Font {
            weight: font::Weight::Bold,
            ..self.font
        })
    }

    /// The color of the glass with a part of a different color. The renderer mixes colors that
    /// are not opaque in a different way, and the result is too bright.
    fn glass(self, other: Color, part: f32) -> Color {
        let ground = self.theme.ground;
        let mix = |a: f32, b: f32| a + (b - a) * part;
        let mixed = Color::from_rgb(
            mix(ground.r, other.r),
            mix(ground.g, other.g),
            mix(ground.b, other.b),
        );
        see_through(mixed, self.theme.glass.a)
    }

    fn hover(self) -> Color {
        self.glass(self.theme.label, 0.1)
    }
}

pub fn view<'a>(
    bar: &'a Bar,
    system: &'a System,
    options: Options<'_>,
    look: Look,
) -> Element<'a, Message> {
    let here = bar.workspace.as_ref().map(|group| group.id);
    let is_here = |agent: &&Agent| Some(agent.workspace) == here;
    let agent = bar.agents.iter().find(is_here);
    let left = bar.workspace.as_ref();
    let left = left.map(|group| view_group(group, agent, look));

    let others = bar.agents.iter().filter(|agent| !is_here(agent));
    let windows = bar.workspace.as_ref().map(|group| &group.windows);
    let has_window =
        windows.is_some_and(|windows| windows.iter().any(|window| window.title.is_some()));
    let others = others.map(|agent| view_other_agent(agent, has_window, look));
    let waiting = bar.waiting.iter().map(|one| view_waiting(one, look));
    let shares = bar.shares.iter().map(|share| view_share(share, look));
    let recording = system
        .recording
        .then(|| view_live("Recording".into(), Message::StopRecording, look));
    let mut right = row![]
        .spacing(SPACING)
        .extend(shares)
        .extend(recording)
        .extend(others)
        .extend(waiting);
    if let Some(load) = &system.load {
        right = right.push(island(view_load(load, look), [0.0, 8.0], look));
    }
    if let Some(battery) = &system.battery {
        right = right.push(view_battery(battery, system, options.battery_open, look));
    }
    right = right.push(view_tray(&system.tray, &options, look));
    let clock = column![
        look.text(clock::date(), TEXT),
        look.bold(clock::time(), 16.0).color(look.theme.accent),
    ]
    .align_x(Alignment::Center);
    right = right.push(press(
        clock,
        [0.0, 9.0],
        Message::Open(Page::Calendar),
        look,
    ));
    right = right.push(view_control(system, look));

    let content = Center {
        left: left.unwrap_or_else(|| row![].into()),
        middle: view_media(system, look).unwrap_or_else(|| row![].into()),
        right: right.into(),
        spacing: 2.0 * SPACING,
    };
    let content = container(Element::new(content))
        .padding(Padding::from([0.0, 5.0]).top(TOP))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            text_color: Some(look.theme.label),
            ..Default::default()
        });
    mouse_area(content).on_press(Message::Press).into()
}

/// A part of the bar that is not a button.
fn island<'a>(
    content: impl Into<Element<'a, Message>>,
    padding: [f32; 2],
    look: Look,
) -> Element<'a, Message> {
    container(content)
        .height(ISLAND)
        .padding(padding)
        .align_y(Alignment::Center)
        .clip(true)
        .style(move |_| container::Style {
            background: Some(look.theme.glass.into()),
            border: outline(look.theme.rim),
            ..Default::default()
        })
        .into()
}

fn press<'a>(
    content: impl Into<Element<'a, Message>>,
    padding: [f32; 2],
    message: Message,
    look: Look,
) -> Element<'a, Message> {
    let border = look.theme.rim;
    let background = look.theme.glass;
    press_with(content, padding, message, border, background, look)
}

/// An island that is a button.
fn press_with<'a>(
    content: impl Into<Element<'a, Message>>,
    padding: [f32; 2],
    message: Message,
    border: Color,
    background: Color,
    look: Look,
) -> Element<'a, Message> {
    let content = container(content)
        .height(Length::Fill)
        .align_y(Alignment::Center);
    button(content)
        .padding(padding)
        .height(ISLAND)
        .on_press(message)
        .style(move |_, status| {
            let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let background = if is_hovered { look.hover() } else { background };
            button::Style {
                background: Some(background.into()),
                text_color: look.theme.label,
                border: outline(border),
                ..Default::default()
            }
        })
        .into()
}

fn outline(color: Color) -> Border {
    Border {
        color,
        width: 1.0,
        radius: 14.0.into(),
    }
}

/// The text without the part that is too long. A Chinese character is as wide as two letters.
fn short(content: &str, limit: usize) -> String {
    let mut width = 0;
    let mut result = String::new();
    for letter in content.chars() {
        width += if letter >= '\u{1100}' { 2 } else { 1 };
        if width > limit {
            result.push('…');
            break;
        }
        result.push(letter);
    }
    result
}

/// The name of the workspace, and an island for each window.
fn view_group<'a>(group: &'a Group, agent: Option<&'a Agent>, look: Look) -> Element<'a, Message> {
    let branch = group.branch.as_deref().map(|branch| {
        let branch = format!("· {}", short(branch, MAX_TITLE));
        look.text(branch, TEXT).color(look.theme.label_dim)
    });
    let name = row![look.bold(short(&group.title, MAX_TITLE), TEXT)]
        .push(branch)
        .spacing(6);
    let windows = group.windows.iter().map(|item| view_window(item, look));
    row![island(name, [0.0, 12.0], look)]
        .extend(windows)
        .extend(agent.map(|agent| view_agent(agent, look)))
        .spacing(SPACING)
        .into()
}

/// What the agent on this workspace does, and the buttons for it.
fn view_agent(agent: &Agent, look: Look) -> Element<'_, Message> {
    let theme = look.theme;
    let (state, icon, label, action) = match &agent.state {
        AgentState::Running => (
            "The agent works here".into(),
            Icon::Pause,
            "Take control",
            AgentAction::TakeControl,
        ),
        AgentState::Paused => (
            "You have the control".into(),
            Icon::Play,
            "Continue",
            AgentAction::Continue,
        ),
        AgentState::Waiting(text) => (
            short(text, MAX_QUESTION),
            Icon::Check,
            "Done",
            AgentAction::Continue,
        ),
        AgentState::WantsWindow(_) => (
            "The agent wants to see one of your windows".into(),
            Icon::Close,
            "Refuse",
            AgentAction::Continue,
        ),
    };
    let color = agent_color(agent, look);
    let state = row![Icon::Agent.view(20.0, color), look.text(state, TEXT)]
        .spacing(8)
        .align_y(Alignment::Center);
    let part = |icon: Icon, label, action| {
        let content = row![icon.view(16.0, theme.label), look.bold(label, TEXT)]
            .spacing(6)
            .align_y(Alignment::Center);
        press(content, [0.0, 10.0], Message::Agent(agent.id, action), look)
    };
    row![
        island(state, [0.0, 12.0], look),
        part(icon, label, action),
        part(Icon::Close, "Stop", AgentAction::Stop),
    ]
    .spacing(SPACING)
    .into()
}

/// An agent on a different workspace. A click goes there. If the agent wants to see a window, the
/// user can share the focused one.
fn view_other_agent(agent: &Agent, has_window: bool, look: Look) -> Element<'_, Message> {
    let color = agent_color(agent, look);
    if let AgentState::WantsWindow(text) = &agent.state {
        let text = format!("wants to see a window: {}", short(text, MAX_TITLE));
        let content = row![Icon::Agent.view(ICON, color), look.text(text, TEXT)]
            .spacing(6)
            .align_y(Alignment::Center);
        let part = |label, action| {
            let message = Message::Agent(agent.id, action);
            press(look.bold(label, TEXT), [0.0, 10.0], message, look)
        };
        let share = has_window.then(|| part("Share this window", AgentAction::ShareWindow));
        return row![island(content, [0.0, 10.0], look)]
            .push(share)
            .push(part("Refuse", AgentAction::Continue))
            .spacing(SPACING)
            .into();
    }
    let is_waiting = matches!(agent.state, AgentState::Waiting(_));
    let (border, background) = if is_waiting {
        (color, look.glass(color, 0.3))
    } else {
        let border = look.theme.rim;
        (border, look.theme.glass)
    };
    let label = is_waiting.then(|| look.bold("needs you", TEXT));
    let content = row![Icon::Agent.view(ICON, color)]
        .push(label)
        .spacing(6)
        .align_y(Alignment::Center);
    let show = Message::Agent(agent.id, AgentAction::Show);
    press_with(content, [0.0, 8.0], show, border, background, look)
}

fn view_share(share: &Share, look: Look) -> Element<'_, Message> {
    let label = match share.window.as_deref() {
        None => "Sharing the screen".into(),
        Some("") => "Sharing a window".into(),
        Some(title) => format!("Sharing {}", short(title, MAX_TITLE)),
    };
    view_live(label, Message::StopShare(share.session), look)
}

/// Somebody can see the screen now, or later in a file. The button ends this.
fn view_live<'a>(label: String, stop: Message, look: Look) -> Element<'a, Message> {
    let color = look.theme.red;
    let content = row![
        Icon::RadioOn.view(18.0, look.theme.label),
        look.text(label, TEXT),
        look.bold("Stop", TEXT),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    press_with(
        content,
        [0.0, 10.0],
        stop,
        color,
        look.glass(color, 0.3),
        look,
    )
}

/// The same colors as the line around the screen of the agent.
fn agent_color(agent: &Agent, look: Look) -> Color {
    match agent.state {
        AgentState::Running => look.theme.purple,
        AgentState::Paused => look.theme.label_dim,
        AgentState::Waiting(_) | AgentState::WantsWindow(_) => look.theme.red,
    }
}

/// A window on a hidden workspace that needs the user. A click goes there.
fn view_waiting(waiting: &Waiting, look: Look) -> Element<'_, Message> {
    let color = look.theme.red;
    let icon = match &waiting.icon {
        Some(path) => picture(path, ICON, look.theme.label),
        None => Icon::Window.view(ICON, look.theme.label).into(),
    };
    let label = look.bold(short(&waiting.place, MAX_TITLE), TEXT);
    let content = row![icon, label].spacing(6).align_y(Alignment::Center);
    let focus = Message::Focus(waiting.window);
    press_with(
        content,
        [0.0, 8.0],
        focus,
        color,
        look.glass(color, 0.3),
        look,
    )
}

fn view_window(item: &Item, look: Look) -> Element<'_, Message> {
    let theme = look.theme;
    let icon = match &item.icon {
        Some(path) => picture(path, ICON, theme.label),
        None => Icon::Window.view(ICON, theme.label).into(),
    };
    let title = item.title.as_deref();
    let title = title.map(|title| look.text(short(title, MAX_TITLE), TEXT).color(theme.accent));
    let (border, background) = if item.urgent {
        (theme.red, look.glass(theme.red, 0.3))
    } else if item.title.is_some() {
        (theme.accent, look.glass(theme.accent, 0.1))
    } else {
        let border = theme.rim;
        (border, look.theme.glass)
    };
    let content = row![icon].push(title).spacing(6).align_y(Alignment::Center);
    let focus = Message::Focus(item.id);
    press_with(content, [0.0, 8.0], focus, border, background, look)
}

/// The player that plays, or else the first player.
fn view_media(system: &System, look: Look) -> Option<Element<'_, Message>> {
    let mut players = system.players.iter();
    let playing = players.clone().find(|player| player.playing);
    let player = playing.or_else(|| players.find(|player| !player.title.is_empty()))?;
    let content = match player.artist.as_str() {
        "" => short(&player.title, MAX_MEDIA),
        artist => short(&format!("{artist} - {}", player.title), MAX_MEDIA),
    };
    let content = container(look.text(content, TEXT)).clip(true);
    Some(press(content, [0.0, 10.0], Message::Open(Page::Home), look))
}

fn view_load(load: &Load, look: Look) -> Element<'_, Message> {
    let mut content = row![].spacing(8);
    for (name, percent) in [
        ("CPU", load.processor),
        ("RAM", load.memory),
        ("GPU", load.graphics),
    ] {
        let percent = percent.map_or_else(|| "--".into(), |percent| format!("{percent}%"));
        content = content.push(
            column![
                look.text(name, SMALL).color(look.theme.label_dim),
                look.text(percent, SMALL).color(look.theme.accent),
            ]
            // The width is fixed, so that the other parts of the bar do not move.
            .width(28)
            .align_x(Alignment::Center),
        );
    }
    let line = |name, bytes| {
        look.text(format!("{name} {}/s", rate(bytes)), SMALL)
            .color(look.theme.accent)
    };
    content
        .push(column![line("UP", load.sent), line("DN", load.received)].width(56))
        .into()
}

/// The amount in KiB or MiB.
fn rate(bytes: u64) -> String {
    match bytes / 1024 {
        kilobytes @ 0..1024 => format!("{kilobytes}K"),
        kilobytes => format!("{:.1}M", kilobytes as f64 / 1024.0),
    }
}

fn view_battery<'a>(
    battery: &Battery,
    system: &System,
    is_open: bool,
    look: Look,
) -> Element<'a, Message> {
    let color = if battery.charging {
        look.theme.accent
    } else {
        level_color(battery.percent, look.theme)
    };
    let icon = if battery.charging {
        Icon::Plug
    } else {
        Icon::Leaf
    };
    let picture = iced::widget::stack![
        ring(battery.percent, color),
        container(icon.view(20.0, look.theme.label)).center(RING),
    ];
    let detail = is_open.then(|| {
        let mut content = format!("{}%", battery.percent);
        if let Some(profiles) = &system.profiles {
            content = format!("{content} - {}", panel::profile_name(&profiles.active));
        }
        container(look.text(content, SMALL))
            .padding([2, 6])
            .style(move |_| container::Style {
                background: Some(look.glass(look.theme.label, 0.18).into()),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
    });
    let content = row![picture]
        .push(detail)
        .spacing(6)
        .align_y(Alignment::Center);
    let content = press(content, [0.0, 8.0], Message::Open(Page::Power), look);
    hover(content, Part::Battery)
}

fn hover(content: Element<'_, Message>, part: Part) -> Element<'_, Message> {
    mouse_area(content)
        .on_enter(Message::Enter(part))
        .on_exit(Message::Leave(part))
        .into()
}

fn level_color(percent: u8, theme: Theme) -> Color {
    match percent {
        0..10 => theme.red,
        10..30 => theme.orange,
        30..50 => theme.yellow,
        50..80 => theme.green,
        _ => theme.cyan,
    }
}

/// A circle that shows the percent. It starts at the top and goes to the right.
fn ring<'a>(percent: u8, color: Color) -> Svg<'a> {
    let [red, green, blue, _] = color.into_rgba8();
    let color = format!("rgb({red},{green},{blue})");
    let radius = RING / 2.0 - 1.5;
    let length = std::f32::consts::TAU * radius;
    let part = length * f32::from(percent.min(100)) / 100.0;
    let circle = format!(
        r#"<circle cx="16" cy="16" r="{radius}" fill="none" stroke-width="3" stroke="{color}""#
    );
    let source = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">{circle} stroke-opacity="0.2"/>{circle} stroke-dasharray="{part} {length}" transform="rotate(-90 16 16)"/></svg>"#
    );
    svg(svg::Handle::from_memory(source.into_bytes()))
        .width(RING)
        .height(RING)
}

/// One icon, and the icons of the apps while the mouse is on this part.
fn view_tray<'a>(
    tray: &'a tray::Tray,
    options: &Options<'_>,
    look: Look,
) -> Option<Element<'a, Message>> {
    if tray.items.iter().all(|item| item.status == Status::Passive) {
        return None;
    }
    let slot = container(Icon::Tray.view(20.0, look.theme.label)).center(RING);
    let items = visible(tray, options).map(|item| view_item(item, look));
    let content = row![slot]
        .extend(items)
        .spacing(2)
        .align_y(Alignment::Center);
    Some(hover(island(content, [0.0, 5.0], look), Part::Tray))
}

fn visible<'a>(
    tray: &'a tray::Tray,
    options: &Options<'_>,
) -> impl Iterator<Item = &'a tray::Item> {
    tray.items.iter().filter(|item| match item.status {
        Status::Passive => false,
        Status::NeedsAttention => true,
        Status::Active => options.tray_open || options.pinned.contains(&item.id),
    })
}

fn view_item(item: &tray::Item, look: Look) -> Element<'_, Message> {
    let theme = look.theme;
    let icon = match &item.icon {
        Some(path) => picture(path, ICON, theme.label),
        None => Icon::Window.view(ICON, theme.label).into(),
    };
    let base = if item.status == Status::NeedsAttention {
        look.glass(theme.red, 0.4)
    } else {
        Color::TRANSPARENT
    };
    let click = |click| Message::Tray(click, item.address.clone());
    let content = button(icon)
        .padding([3, 4])
        .on_press(click(Click::Left))
        .style(move |_, status| {
            let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let background = if is_hovered { look.hover() } else { base };
            button::Style {
                background: Some(background.into()),
                border: Border {
                    radius: 9.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        });
    let address = item.address.clone();
    mouse_area(content)
        .on_right_press(click(Click::Right))
        .on_middle_press(click(Click::Middle))
        .on_scroll(move |delta| Message::Scroll(address.clone(), delta))
        .into()
}

/// The control center. The number of new notifications opens the page with the notifications.
fn view_control(system: &System, look: Look) -> Element<'_, Message> {
    let theme = look.theme;
    let count = system.notifications.unread();
    let count = (count > 0).then(|| {
        let count = look.bold(count.to_string(), 10.0).color(theme.ground);
        button(count)
            .padding([1, 5])
            .on_press(Message::Open(Page::Notifications))
            .style(move |_, _| button::Style {
                background: Some(theme.red.into()),
                border: Border {
                    radius: 99.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
    });
    let content = row![Icon::Controls.view(23.0, theme.label)]
        .push(count)
        .spacing(3)
        .align_y(Alignment::Center);
    press(content, [0.0, 9.0], Message::Open(Page::Home), look)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_rate() {
        assert_eq!(rate(1000), "0K");
        assert_eq!(rate(999 * 1024), "999K");
        assert_eq!(rate(1536 * 1024), "1.5M");
    }

    #[test]
    fn the_closed_tray_shows_only_some_icons() {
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
        let pinned = ["pinned".into(), "passive".into()];
        let ids = |tray_open| -> Vec<_> {
            let options = Options {
                pinned: &pinned,
                battery_open: false,
                tray_open,
            };
            visible(&tray, &options).map(|item| &*item.id).collect()
        };
        assert_eq!(ids(false), ["pinned", "chat"]);
        assert_eq!(ids(true), ["pinned", "other", "chat"]);
    }

    #[test]
    fn shortens_long_titles() {
        assert_eq!(short("字", 2), "字");
        assert_eq!(short("a title", 7), "a title");
        assert_eq!(short("a title", 5), "a tit…");
        assert_eq!(short("字字字", 5), "字字…");
    }
}
