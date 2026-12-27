//! The state of the control center and of the projection menu. This module does not draw.
//!
//! Each page is a list of rows, and each row has cells. The keyboard and the mouse use the same
//! cells.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use iced::keyboard::{Modifiers, key};
use iced::widget::image;
use iced::window::Id;

use super::arrangement::Arrangement;
use super::clock;
use super::icons::Icon;
use crate::compositor::Resolution;
use crate::projection::{Display, Mode, Position, Projection, ProjectionControl, SCALES, Side};
use crate::system::audio::{Device, Level, Target};
use crate::system::images;
use crate::system::media::{Player, PlayerCommand};
use crate::system::network::{Link, Network, Security};
use crate::system::notifications::{Notification, NotificationControl};
use crate::system::session::SessionAction;
use crate::system::tailscale::Status;
use crate::system::{Control, Login, Secret, System};

/// The change of a slider for each key press, in percent.
const STEP: u8 = 5;
/// The lowest brightness. The screen of some laptops is off at 0.
const MIN_BRIGHTNESS: u8 = 1;
/// The largest file for a cover, in bytes.
const MAX_COVER: u64 = 16 * 1024 * 1024;
/// The seconds between two scans.
const SCAN_INTERVAL: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Home,
    Wifi,
    Bluetooth,
    Sound,
    Power,
    Projection,
    Displays,
    Notifications,
    Calendar,
    Session,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Control center",
            Self::Wifi => "Wi-Fi",
            Self::Bluetooth => "Bluetooth",
            Self::Sound => "Sound",
            Self::Power => "Power",
            Self::Projection => "External display",
            Self::Displays => "Displays",
            Self::Notifications => "Notifications",
            Self::Calendar => "Calendar",
            Self::Session => "Session",
        }
    }
}

/// The name of a cell. It does not change when the state changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Back,
    Open(Page),
    /// Shows or hides the other actions of a network or a device.
    More(String),
    Wifi,
    Network(String),
    Disconnect,
    Autoconnect(String),
    Forget(String),
    Identity,
    Password,
    Domain,
    Join,
    Bluetooth,
    BluetoothDevice(String),
    DisconnectDevice(String),
    ForgetDevice(String),
    ConfirmPairing(bool),
    Volume(Target),
    Mute(Target),
    DefaultOutput(String),
    DefaultInput(String),
    Player(String, PlayerButton),
    SelectPlayer(String),
    Brightness,
    Profile(String),
    Tailscale,
    Dark,
    DoNotDisturb,
    LidSleep,
    Mode(Mode),
    Region,
    Freeze,
    Black,
    Presentation,
    ProjectorSound,
    Resolution(u16, u16, u32),
    Scale(u32),
    LaptopScale(u32),
    Side(Side),
    /// The picture of the screens.
    Arrangement,
    /// Runs the default action, or shows all of the text.
    Notification(u32),
    CloseNotification(u32),
    NotificationButton(u32, String),
    MuteApp(String),
    /// Removes the notifications of one app, or of all apps.
    Clear(Option<String>),
    /// Moves the calendar by this number of months.
    Month(i32),
    Today,
    Session(SessionAction),
    /// A text without an action.
    Label(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerButton {
    Previous,
    PlayPause,
    Next,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub key: Key,
    pub label: String,
    pub detail: Option<String>,
    pub icon: Option<Icon>,
    /// An image file. The cell shows it in place of the icon.
    pub picture: Option<PathBuf>,
    pub kind: Kind,
    /// Whether the setting is on, or the item is the selected one.
    pub on: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A large button for a setting.
    Tile,
    /// A line of a list.
    Item,
    Button,
    /// A small button that has only an icon.
    Small,
    /// A text that the user cannot select.
    Label,
    Slider(u8),
    Input {
        text: String,
        secure: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Cells(Vec<Cell>),
    Heading(String),
    Text(String),
    Error(String),
    Player(Player),
    Month(clock::Month),
    Arrangement(Arrangement),
}

impl Cell {
    fn new(key: Key, kind: Kind, label: impl Into<String>) -> Self {
        Self {
            key,
            label: label.into(),
            detail: None,
            icon: None,
            picture: None,
            kind,
            on: false,
            enabled: true,
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Key(key::Key, Modifiers),
    /// A click.
    Activate(Key),
    Slide(Key, u8),
    Edit(Key, String),
    /// The user moved the display in the picture.
    Place(Position),
    /// The answer of the core to a control.
    Reply(Key, Result<(), String>),
    /// One second passed.
    Tick,
    ClickOutside,
}

/// What the shell must do after a message.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub controls: Vec<(Option<Key>, Control)>,
    pub close: bool,
    /// The cell that the keyboard selected.
    pub focus: Option<Key>,
}

#[derive(Default)]
struct Form {
    ssid: String,
    is_account: bool,
    identity: String,
    password: String,
    domain: String,
}

pub struct Panel {
    pub window: Id,
    pub page: Page,
    /// The page that the user opened. The panel closes when the user goes back from it.
    pub first: Page,
    /// The pages between the first one and this one.
    before: Vec<Page>,
    pub focus: Option<Key>,
    /// The controls that the system did not confirm until now.
    pending: HashSet<Key>,
    errors: HashMap<Key, String>,
    /// The positions of the sliders that the user moves, and whether the core does not know them.
    sliders: HashMap<Key, (u8, bool)>,
    more: Option<String>,
    form: Option<Form>,
    /// The bus name of the player that the user selected.
    player: Option<String>,
    /// The covers of the players, for each URL.
    covers: HashMap<String, Option<image::Handle>>,
    seconds: u64,
    /// The distance from the current month.
    month: i32,
    /// The action that the user must confirm with a second press.
    confirm: Option<SessionAction>,
    /// The new place of the display, until the core confirms it.
    position: Option<Position>,
}

impl Panel {
    pub fn new(window: Id, first: Page) -> Self {
        Self {
            window,
            page: first,
            first,
            before: Vec::new(),
            focus: None,
            pending: HashSet::new(),
            errors: HashMap::new(),
            sliders: HashMap::new(),
            more: None,
            form: None,
            player: None,
            covers: HashMap::new(),
            seconds: 0,
            month: 0,
            confirm: None,
            position: None,
        }
    }

    pub fn is_pending(&self, key: &Key) -> bool {
        self.pending.contains(key)
    }

    /// The text input that must have the keyboard.
    pub fn focused_input(&self) -> Option<&Key> {
        self.focus
            .as_ref()
            .filter(|key| matches!(key, Key::Identity | Key::Password | Key::Domain))
    }

    /// Reads the new covers and forgets the old ones.
    pub fn load_covers(&mut self, system: &System) {
        let urls = system
            .players
            .iter()
            .filter_map(|player| player.art.as_ref());
        let mut old = std::mem::take(&mut self.covers);
        for url in urls {
            let cover = old.remove(url).unwrap_or_else(|| read_cover(url));
            self.covers.insert(url.clone(), cover);
        }
    }

    pub fn cover(&self, player: &Player) -> Option<image::Handle> {
        self.covers.get(player.art.as_ref()?)?.clone()
    }

    /// The controls that are necessary when the panel closes.
    pub fn closing(&self) -> Option<Control> {
        match self.page {
            Page::Bluetooth => Some(Control::BluetoothScan(false)),
            Page::Notifications => Some(Control::Notification(NotificationControl::ReadAll)),
            _ => None,
        }
    }

    pub fn update(&mut self, message: Message, system: &System) -> Outcome {
        match message {
            Message::Key(key, modifiers) => self.press(&key, modifiers, system),
            Message::Activate(key) => {
                self.focus = None;
                self.activate(key, system)
            }
            Message::Slide(key, percent) => self.slide(key, percent, system),
            Message::Edit(key, text) => {
                self.edit(&key, text);
                self.focus = Some(key);
                Outcome::default()
            }
            Message::Place(position) => {
                if !self.pending.insert(Key::Arrangement) {
                    return Outcome::default();
                }
                self.position = Some(position);
                self.errors.remove(&Key::Arrangement);
                let control = Control::Projection(ProjectionControl::Position(position));
                Outcome {
                    controls: vec![(Some(Key::Arrangement), control)],
                    ..Outcome::default()
                }
            }
            Message::Reply(key, result) => self.reply(key, result, system),
            Message::Tick => {
                self.seconds += 1;
                let mut outcome = Outcome::default();
                if self.seconds.is_multiple_of(SCAN_INTERVAL) {
                    outcome.controls.extend(self.scan(system));
                }
                outcome
            }
            Message::ClickOutside => self.close(),
        }
    }

    fn close(&self) -> Outcome {
        Outcome {
            close: true,
            ..Outcome::default()
        }
    }

    fn scan(&self, system: &System) -> Option<(Option<Key>, Control)> {
        let is_on = match self.page {
            Page::Wifi => system.wifi.as_ref().is_some_and(|wifi| wifi.enabled),
            Page::Bluetooth => {
                // A scan makes a new connection slow.
                let is_connecting = self
                    .pending
                    .iter()
                    .any(|key| matches!(key, Key::BluetoothDevice(_)));
                let bluetooth = system.bluetooth.as_ref();
                !is_connecting && bluetooth.is_some_and(|bluetooth| bluetooth.enabled)
            }
            _ => false,
        };
        let control = match self.page {
            Page::Wifi => Control::WifiScan,
            _ => Control::BluetoothScan(true),
        };
        is_on.then_some((None, control))
    }

    fn open(&mut self, page: Page, system: &System) -> Outcome {
        self.before.push(self.page);
        self.show(page, Key::Back, system)
    }

    /// `focus` is the cell for the keyboard, if the user uses it.
    fn show(&mut self, page: Page, focus: Key, system: &System) -> Outcome {
        let mut outcome = Outcome::default();
        outcome
            .controls
            .extend(self.closing().map(|control| (None, control)));
        self.focus = self.focus.take().map(|_| focus);
        self.page = page;
        self.more = None;
        // This also removes the password.
        self.form = None;
        self.errors.clear();
        self.seconds = 0;
        self.month = 0;
        self.confirm = None;
        outcome.controls.extend(self.scan(system));
        outcome
    }

    fn back(&mut self, system: &System) -> Outcome {
        if self.form.take().is_some() {
            self.focus = None;
            return Outcome::default();
        }
        if self.more.take().is_some() {
            return Outcome::default();
        }
        match self.before.pop() {
            Some(page) => {
                self.focus.get_or_insert(Key::Back);
                // The keyboard goes to the cell that opened the page.
                self.show(page, Key::Open(self.page), system)
            }
            None => self.close(),
        }
    }

    fn press(&mut self, key: &key::Key, modifiers: Modifiers, system: &System) -> Outcome {
        use key::Named;
        let key::Key::Named(named) = key else {
            return Outcome::default();
        };
        let is_input = self.focused_input().is_some();
        match named {
            Named::Escape => self.back(system),
            Named::Tab if modifiers.shift() => self.move_focus(-1, system),
            Named::Tab => self.move_focus(1, system),
            Named::ArrowUp => self.move_row(-1, system),
            Named::ArrowDown => self.move_row(1, system),
            Named::Enter if is_input => self.activate(Key::Join, system),
            _ if is_input => Outcome::default(),
            Named::ArrowLeft | Named::ArrowRight => {
                let is_right = *named == Named::ArrowRight;
                let slider = self.focus.as_ref().and_then(|focus| {
                    let mut cells = self.cells(system).into_iter().flatten();
                    let cell = cells.find(|cell| cell.key == *focus)?;
                    match cell.kind {
                        Kind::Slider(percent) => Some((cell.key, percent)),
                        _ => None,
                    }
                });
                match slider {
                    Some((key, percent)) => {
                        let percent = if is_right {
                            percent.saturating_add(STEP).min(100)
                        } else {
                            percent.saturating_sub(STEP)
                        };
                        self.slide(key, percent, system)
                    }
                    None => self.move_focus(if is_right { 1 } else { -1 }, system),
                }
            }
            Named::Enter | Named::Space => match self.focus.clone() {
                Some(key) => self.activate(key, system),
                None => Outcome::default(),
            },
            _ => Outcome::default(),
        }
    }

    /// The cells that the user can select, for each row.
    fn cells(&self, system: &System) -> Vec<Vec<Cell>> {
        self.rows(system)
            .into_iter()
            .filter_map(|row| match row {
                Row::Cells(cells) => {
                    let cells: Vec<_> = cells.into_iter().filter(|cell| cell.enabled).collect();
                    (!cells.is_empty()).then_some(cells)
                }
                _ => None,
            })
            .collect()
    }

    fn move_focus(&mut self, step: isize, system: &System) -> Outcome {
        let cells: Vec<_> = self.cells(system).into_iter().flatten().collect();
        let old = cells
            .iter()
            .position(|cell| Some(&cell.key) == self.focus.as_ref());
        self.select(next(old, step, cells.len()).map(|new| cells[new].key.clone()))
    }

    fn move_row(&mut self, step: isize, system: &System) -> Outcome {
        let rows = self.cells(system);
        let old = rows.iter().enumerate().find_map(|(index, row)| {
            let mut cells = row.iter();
            let column = cells.position(|cell| Some(&cell.key) == self.focus.as_ref())?;
            Some((index, column))
        });
        let new = next(old.map(|(row, _)| row), step, rows.len()).map(|row| {
            let column = old.map_or(0, |(_, column)| column);
            rows[row][column.min(rows[row].len() - 1)].key.clone()
        });
        self.select(new)
    }

    /// The position of the selected row: 0 is the top, 1 is the bottom.
    pub fn scroll_position(&self, system: &System) -> Option<f32> {
        let rows = self.rows(system);
        let row = rows.iter().position(|row| match row {
            Row::Cells(cells) => cells
                .iter()
                .any(|cell| Some(&cell.key) == self.focus.as_ref()),
            _ => false,
        })?;
        Some(row as f32 / rows.len().saturating_sub(1).max(1) as f32)
    }

    fn select(&mut self, key: Option<Key>) -> Outcome {
        self.focus.clone_from(&key);
        Outcome {
            focus: key,
            ..Outcome::default()
        }
    }

    fn slide(&mut self, key: Key, percent: u8, system: &System) -> Outcome {
        let percent = match key {
            Key::Brightness => percent.max(MIN_BRIGHTNESS),
            _ => percent,
        };
        // Send only one control at a time. The last position is the important one.
        let must_wait = self.pending.contains(&key);
        self.sliders.insert(key.clone(), (percent, must_wait));
        if must_wait {
            return Outcome::default();
        }
        self.send(key, system)
    }

    fn edit(&mut self, key: &Key, text: String) {
        let Some(form) = &mut self.form else {
            return;
        };
        match key {
            Key::Identity => form.identity = text,
            Key::Password => form.password = text,
            Key::Domain => form.domain = text,
            _ => {}
        }
    }

    fn reply(&mut self, key: Key, result: Result<(), String>, system: &System) -> Outcome {
        self.pending.remove(&key);
        if key == Key::Arrangement {
            self.position = None;
        }
        if let Some((percent, true)) = self.sliders.remove(&key) {
            return self.slide(key, percent, system);
        }
        let is_done = result.is_ok();
        match result {
            Ok(()) => drop(self.errors.remove(&key)),
            Err(error) => {
                // Ask for the password again if the network refused it.
                if let Key::Network(ssid) = &key
                    && self.page == Page::Wifi
                    && self.form.is_none()
                    && error.contains("password")
                    && let Some(network) = find_network(system, ssid)
                {
                    self.form = Some(new_form(network));
                    self.focus = Some(self.first_field());
                }
                self.errors.insert(key.clone(), error);
            }
        }
        let laptop_only = Key::Mode(Mode::LaptopOnly);
        Outcome {
            close: self.first == Page::Projection && is_done && key == laptop_only,
            focus: self.focus.clone().filter(|_| self.form.is_some()),
            ..Outcome::default()
        }
    }

    fn first_field(&self) -> Key {
        match &self.form {
            Some(form) if form.is_account && form.identity.is_empty() => Key::Identity,
            _ => Key::Password,
        }
    }

    fn activate(&mut self, key: Key, system: &System) -> Outcome {
        let confirmed = self.confirm.take();
        match &key {
            Key::Month(step) => {
                self.month = self.month.saturating_add(*step);
                Outcome::default()
            }
            Key::Today => {
                self.month = 0;
                Outcome::default()
            }
            // A click on the wrong line must not end the session.
            Key::Session(action)
                if *action != SessionAction::Lock && confirmed != Some(*action) =>
            {
                self.confirm = Some(*action);
                Outcome::default()
            }
            Key::Notification(id) => {
                let item = system.notifications.get(*id);
                if item.is_some_and(Notification::has_default) {
                    let mut outcome = self.send(key, system);
                    outcome.close = true;
                    return outcome;
                }
                self.activate(Key::More(id.to_string()), system)
            }
            Key::Session(_) | Key::NotificationButton(..) => {
                let mut outcome = self.send(key, system);
                outcome.close = true;
                outcome
            }
            Key::Back => self.back(system),
            Key::Open(page) => {
                let page = *page;
                self.open(page, system)
            }
            Key::More(name) => {
                let is_open = self.more.as_ref() == Some(name);
                self.more = (!is_open).then(|| name.clone());
                Outcome::default()
            }
            Key::SelectPlayer(bus) => {
                self.player = Some(bus.clone());
                Outcome::default()
            }
            Key::Network(ssid) => {
                let Some(network) = find_network(system, ssid) else {
                    return Outcome::default();
                };
                if network.link != Link::None {
                    return self.activate(Key::More(ssid.clone()), system);
                }
                let has_login =
                    matches!(network.security, Security::Open | Security::EncryptedOpen);
                if !has_login && network.autoconnect.is_none() {
                    self.form = Some(new_form(network));
                    self.errors.remove(&key);
                    self.focus = Some(self.first_field());
                    return Outcome {
                        focus: self.focus.clone(),
                        ..Outcome::default()
                    };
                }
                self.send(key, system)
            }
            Key::BluetoothDevice(path) => {
                let bluetooth = system.bluetooth.iter();
                let is_connected = bluetooth
                    .flat_map(|bluetooth| &bluetooth.devices)
                    .any(|device| device.path == *path && device.connected);
                if is_connected {
                    return self.activate(Key::More(path.clone()), system);
                }
                self.send(key, system)
            }
            Key::Join => {
                let Some(form) = &self.form else {
                    return Outcome::default();
                };
                let key = Key::Network(form.ssid.clone());
                let is_incomplete =
                    form.password.is_empty() || (form.is_account && form.identity.is_empty());
                if is_incomplete {
                    let error = if form.is_account {
                        "Enter the account and the password"
                    } else {
                        "Enter the password"
                    };
                    self.errors.insert(key, error.into());
                    return Outcome::default();
                }
                let outcome = self.send(key, system);
                // The password must not stay in the memory of the shell.
                self.form = None;
                self.focus = None;
                outcome
            }
            Key::Volume(target) => self.activate(Key::Mute(target.clone()), system),
            Key::Brightness | Key::Identity | Key::Password | Key::Domain => Outcome::default(),
            // The user cannot see the screen below the panel.
            Key::Region => {
                let mut outcome = self.send(key, system);
                outcome.close = !system.projection.region;
                outcome
            }
            _ => self.send(key, system),
        }
    }

    fn send(&mut self, key: Key, system: &System) -> Outcome {
        if self.pending.contains(&key) {
            return Outcome::default();
        }
        let Some(control) = self.control(&key, system) else {
            return Outcome::default();
        };
        self.errors.remove(&key);
        self.pending.insert(key.clone());
        Outcome {
            controls: vec![(Some(key), control)],
            ..Outcome::default()
        }
    }

    /// The control for a cell. A setting changes to the opposite of its current state.
    fn control(&self, key: &Key, system: &System) -> Option<Control> {
        let projection = &system.projection;
        Some(match key {
            Key::Wifi => Control::Wifi(!system.wifi.as_ref()?.enabled),
            Key::Network(ssid) => Control::WifiConnect {
                ssid: ssid.clone(),
                // The form can be for a different network.
                login: self
                    .form
                    .as_ref()
                    .filter(|form| form.ssid == *ssid)
                    .map(login),
            },
            Key::Disconnect => Control::WifiDisconnect,
            Key::Autoconnect(ssid) => Control::WifiAutoconnect {
                ssid: ssid.clone(),
                on: !find_network(system, ssid)?.autoconnect?,
            },
            Key::Forget(ssid) => Control::WifiForget(ssid.clone()),
            Key::Bluetooth => Control::Bluetooth(!system.bluetooth.as_ref()?.enabled),
            Key::BluetoothDevice(path) => Control::BluetoothConnect(path.clone()),
            Key::DisconnectDevice(path) => Control::BluetoothDisconnect(path.clone()),
            Key::ForgetDevice(path) => Control::BluetoothForget(path.clone()),
            Key::ConfirmPairing(yes) => Control::BluetoothConfirm(*yes),
            Key::Volume(target) => Control::Volume {
                target: target.clone(),
                percent: self.sliders.get(key)?.0,
            },
            Key::Mute(target) => Control::Mute {
                target: target.clone(),
                muted: !level(system, target)?.muted,
            },
            Key::DefaultOutput(id) => Control::DefaultOutput(id.clone()),
            Key::DefaultInput(id) => Control::DefaultInput(id.clone()),
            Key::Player(bus, button) => Control::Player {
                bus: bus.clone(),
                command: match button {
                    PlayerButton::Previous => PlayerCommand::Previous,
                    PlayerButton::PlayPause => PlayerCommand::PlayPause,
                    PlayerButton::Next => PlayerCommand::Next,
                },
            },
            Key::Brightness => Control::Brightness(self.sliders.get(key)?.0),
            Key::Profile(name) => Control::PowerProfile(name.clone()),
            Key::Tailscale => {
                let status = system.tailscale.as_ref()?.status;
                Control::Tailscale(!matches!(status, Status::On | Status::Starting))
            }
            Key::Dark => Control::Dark(!system.dark?),
            Key::DoNotDisturb => Control::DoNotDisturb(!system.do_not_disturb?),
            Key::LidSleep => Control::LidSleep(!system.lid_sleep?),
            Key::Mode(mode) => Control::Projection(ProjectionControl::Mode(*mode)),
            Key::Region => Control::Projection(ProjectionControl::Region(!projection.region)),
            Key::Freeze => Control::Projection(ProjectionControl::Freeze(!projection.frozen)),
            Key::Black => Control::Projection(ProjectionControl::Black(!projection.black)),
            Key::Presentation => {
                Control::Projection(ProjectionControl::Presentation(!projection.presentation))
            }
            Key::ProjectorSound => {
                let is_default = system.audio.as_ref()?.display()?.default;
                Control::Projection(ProjectionControl::Sound(!is_default))
            }
            Key::Resolution(width, height, refresh) => {
                Control::Projection(ProjectionControl::Resolution(Resolution {
                    width: *width,
                    height: *height,
                    refresh: *refresh,
                }))
            }
            Key::Scale(scale) => Control::Projection(ProjectionControl::Scale(*scale)),
            Key::LaptopScale(scale) => Control::Projection(ProjectionControl::LaptopScale(*scale)),
            Key::Side(side) => Control::Projection(ProjectionControl::Position(Position {
                side: *side,
                offset: 0,
            })),
            Key::Notification(id) => Control::Notification(NotificationControl::Invoke {
                id: *id,
                key: "default".into(),
            }),
            Key::NotificationButton(id, button) => {
                Control::Notification(NotificationControl::Invoke {
                    id: *id,
                    key: button.clone(),
                })
            }
            Key::CloseNotification(id) => Control::Notification(NotificationControl::Close(*id)),
            Key::Clear(app) => Control::Notification(NotificationControl::Clear(app.clone())),
            Key::MuteApp(app) => Control::Notification(NotificationControl::Mute {
                app: app.clone(),
                muted: !system.notifications.muted.contains(app),
            }),
            Key::Session(action) => Control::Session(*action),
            Key::Back
            | Key::Arrangement
            | Key::Month(_)
            | Key::Today
            | Key::Label(_)
            | Key::Open(_)
            | Key::More(_)
            | Key::SelectPlayer(_)
            | Key::Identity
            | Key::Password
            | Key::Domain
            | Key::Join => return None,
        })
    }

    /// The content of the page, from the top to the bottom.
    pub fn rows(&self, system: &System) -> Vec<Row> {
        let mut rows = Vec::new();
        if self.page != self.first {
            rows.push(Row::Cells(vec![
                Cell::new(Key::Back, Kind::Small, "Back").icon(Icon::Back),
            ]));
        }
        match self.page {
            Page::Home => self.home(system, &mut rows),
            Page::Wifi => self.wifi(system, &mut rows),
            Page::Bluetooth => self.bluetooth(system, &mut rows),
            Page::Sound => self.sound(system, &mut rows),
            Page::Power => power(system, &mut rows),
            Page::Projection => projection(system, &mut rows),
            Page::Displays => self.displays(system, &mut rows),
            Page::Notifications => self.notifications(system, &mut rows),
            Page::Calendar => self.calendar(&mut rows),
            Page::Session => self.session(system, &mut rows),
        }
        self.with_errors(rows)
    }

    /// Adds each error below the row that has its cell.
    fn with_errors(&self, rows: Vec<Row>) -> Vec<Row> {
        let mut result = Vec::new();
        for row in rows {
            let errors: Vec<_> = match &row {
                Row::Cells(cells) => cells
                    .iter()
                    .filter_map(|cell| self.errors.get(&cell.key))
                    .map(|error| Row::Error(error.clone()))
                    .collect(),
                Row::Arrangement(_) => {
                    let error = self.errors.get(&Key::Arrangement);
                    error
                        .map(|error| Row::Error(error.clone()))
                        .into_iter()
                        .collect()
                }
                _ => Vec::new(),
            };
            result.push(row);
            result.extend(errors);
        }
        result
    }

    fn home(&self, system: &System, rows: &mut Vec<Row>) {
        let mut tiles = Vec::new();
        let tile = |key, icon, label: &str, on, detail: String| {
            Cell::new(key, Kind::Tile, label)
                .icon(icon)
                .on(on)
                .detail(detail)
        };
        let on_off = |on: bool| if on { "On" } else { "Off" }.to_owned();
        if let Some(wifi) = &system.wifi {
            let detail = match wifi.current() {
                Some(network) if network.link == Link::Connecting => "Connecting…".into(),
                Some(network) => network.ssid.clone(),
                None if wifi.enabled => "Not connected".into(),
                None => "Off".into(),
            };
            tiles.push(vec![
                tile(Key::Wifi, Icon::Wifi, "Wi-Fi", wifi.enabled, detail),
                open(Page::Wifi),
            ]);
        }
        if let Some(bluetooth) = &system.bluetooth {
            let mut devices = bluetooth.devices.iter().filter(|device| device.connected);
            let detail = match devices.next() {
                Some(device) => device.name.clone(),
                None => on_off(bluetooth.enabled),
            };
            tiles.push(vec![
                tile(
                    Key::Bluetooth,
                    Icon::Bluetooth,
                    "Bluetooth",
                    bluetooth.enabled,
                    detail,
                ),
                open(Page::Bluetooth),
            ]);
        }
        if let Some(on) = system.do_not_disturb {
            let label = "Do not disturb";
            tiles.push(vec![tile(
                Key::DoNotDisturb,
                Icon::BellOff,
                label,
                on,
                on_off(on),
            )]);
        }
        if let Some(on) = system.dark {
            tiles.push(vec![tile(
                Key::Dark,
                Icon::Moon,
                "Dark style",
                on,
                on_off(on),
            )]);
        }
        if let Some(tailscale) = &system.tailscale {
            let detail = match tailscale.status {
                Status::On => match &tailscale.address {
                    Some(address) => address.clone(),
                    None => "On".into(),
                },
                Status::Starting => "Starting…".into(),
                Status::Off => "Off".into(),
                Status::NeedsLogin => "Not logged in".into(),
            };
            let on = matches!(tailscale.status, Status::On | Status::Starting);
            tiles.push(vec![tile(
                Key::Tailscale,
                Icon::Network,
                "Tailscale",
                on,
                detail,
            )]);
        }
        if let Some(on) = system.lid_sleep {
            let detail = if on { "Sleep" } else { "Stay on" };
            tiles.push(vec![tile(
                Key::LidSleep,
                Icon::Laptop,
                "Closed laptop",
                on,
                detail.into(),
            )]);
        }
        let mut tiles = tiles.into_iter();
        while let Some(mut row) = tiles.next() {
            row.extend(tiles.next().into_iter().flatten());
            rows.push(Row::Cells(row));
        }

        if let Some(device) = system.audio.as_ref().and_then(|audio| audio.output()) {
            let mut cells = self.volume(Target::Output(device.id.clone()), device.level, "Volume");
            cells.push(open(Page::Sound));
            rows.push(Row::Cells(cells));
        }
        if let Some(percent) = system.brightness {
            rows.push(Row::Cells(vec![
                self.slider(Key::Brightness, percent, "Brightness")
                    .icon(Icon::Sun),
            ]));
        }
        self.media(system, rows);

        let count = system.notifications.list.len();
        let detail = match (count, system.notifications.unread()) {
            (0, _) => "No notifications".to_owned(),
            (_, 0) => count.to_string(),
            (_, unread) => format!("{unread} new, {count} in total"),
        };
        rows.push(Row::Cells(vec![
            Cell::new(Key::Open(Page::Notifications), Kind::Item, "Notifications")
                .icon(Icon::Bell)
                .detail(detail),
        ]));
        if let Some(battery) = &system.battery {
            let item = Cell::new(Key::Open(Page::Power), Kind::Item, "Power")
                .icon(Icon::Battery)
                .detail(battery_text(battery));
            rows.push(Row::Cells(vec![item]));
        }
        if let Some(display) = &system.projection.display {
            let mode = system.projection.mode.map_or("Select a mode", Mode::name);
            let item = Cell::new(Key::Open(Page::Projection), Kind::Item, &*display.name)
                .icon(Icon::Display)
                .detail(mode);
            rows.push(Row::Cells(vec![item]));
        }
        if let Some(laptop) = &system.projection.laptop {
            let scale = laptop
                .scale
                .map(|scale| format!("Laptop screen: {scale} %"));
            let item = Cell::new(Key::Open(Page::Displays), Kind::Item, "Displays")
                .icon(Icon::Laptop)
                .detail(scale.unwrap_or_default());
            rows.push(Row::Cells(vec![item]));
        }
        rows.push(Row::Cells(vec![
            Cell::new(Key::Open(Page::Session), Kind::Item, "Session")
                .icon(Icon::Shutdown)
                .detail("Lock, restart, shut down"),
        ]));
    }

    fn displays(&self, system: &System, rows: &mut Vec<Row>) {
        let Projection {
            laptop,
            display,
            mode,
            ..
        } = &system.projection;
        let area = |display: &Option<Display>| display.as_ref()?.area;
        if let (Some(place), Some(other)) = (area(laptop), area(display))
            && *mode == Some(Mode::Extend)
        {
            let (laptop, external) = ((place.width, place.height), (other.width, other.height));
            let corner = (other.x - place.x, other.y - place.y);
            let position = self.position;
            let position = position.unwrap_or_else(|| Position::nearest(laptop, external, corner));
            rows.push(Row::Arrangement(Arrangement {
                laptop,
                external,
                position,
                name: display
                    .as_ref()
                    .map(|one| one.name.clone())
                    .unwrap_or_default(),
            }));
            let sides = Side::ALL.map(|side| {
                Cell::new(Key::Side(side), Kind::Button, side.name()).on(position.side == side)
            });
            rows.push(Row::Cells(sides.to_vec()));
        }
        if let Some(laptop) = laptop.as_ref().filter(|laptop| laptop.area.is_some()) {
            rows.push(Row::Heading("Scale of the laptop screen".into()));
            rows.push(scales(laptop.scale, Key::LaptopScale));
        }
        let Some(display) = display.as_ref().filter(|display| display.area.is_some()) else {
            return;
        };
        rows.push(Row::Heading(format!("Scale of {}", display.name)));
        rows.push(scales(display.scale, Key::Scale));
        rows.push(Row::Heading(format!("Resolution of {}", display.name)));
        for resolution in best_resolutions(&display.resolutions, display.resolution) {
            let Resolution {
                width,
                height,
                refresh,
            } = resolution;
            rows.push(Row::Cells(vec![
                Cell::new(
                    Key::Resolution(width, height, refresh),
                    Kind::Item,
                    size(resolution),
                )
                .detail(format!("{} Hz", (refresh + 500) / 1000))
                .on(display.resolution == Some(resolution)),
            ]));
        }
    }

    /// The notifications of each app. The app with the newest notification is first.
    fn notifications(&self, system: &System, rows: &mut Vec<Row>) {
        let notifications = &system.notifications;
        if let Some(on) = system.do_not_disturb {
            rows.push(switch(Key::DoNotDisturb, "Do not disturb", on));
        }
        let mut apps: Vec<&String> = Vec::new();
        for item in &notifications.list {
            if !apps.contains(&&item.app) {
                apps.push(&item.app);
            }
        }
        if apps.is_empty() {
            rows.push(Row::Text("There are no notifications.".into()));
        } else {
            rows.push(Row::Cells(vec![
                Cell::new(Key::Clear(None), Kind::Button, "Clear all").icon(Icon::Clear),
            ]));
        }
        let muted = notifications.muted.iter();
        let without_items: Vec<_> = muted.filter(|app| !apps.contains(app)).collect();
        for app in &apps {
            let mut header = self.app_header(app, system);
            header.push(
                Cell::new(Key::Clear(Some((*app).clone())), Kind::Small, "Clear").icon(Icon::Clear),
            );
            rows.push(Row::Cells(header));
            for item in notifications.list.iter().filter(|item| item.app == **app) {
                self.notification(item, rows);
            }
        }
        if !without_items.is_empty() {
            rows.push(Row::Heading("Muted apps".into()));
        }
        for app in without_items {
            rows.push(Row::Cells(self.app_header(app, system)));
        }
    }

    fn app_header(&self, app: &str, system: &System) -> Vec<Cell> {
        let is_muted = system.notifications.muted.iter().any(|name| name == app);
        let icon = if is_muted { Icon::BellOff } else { Icon::Bell };
        vec![
            Cell::new(Key::Label(app.into()), Kind::Label, app).enabled(false),
            Cell::new(Key::MuteApp(app.into()), Kind::Small, "Mute")
                .icon(icon)
                .on(is_muted),
        ]
    }

    fn notification(&self, item: &Notification, rows: &mut Vec<Row>) {
        let name = item.id.to_string();
        let first_line = item.body.lines().next().unwrap_or_default();
        let detail = match first_line {
            "" => clock::moment(item.time),
            line => format!("{} · {line}", clock::moment(item.time)),
        };
        let mut cell = Cell::new(Key::Notification(item.id), Kind::Item, &*item.summary)
            .detail(detail)
            .on(item.unread);
        cell.picture = item.image.clone().or_else(|| item.icon.clone());
        let mut cells = vec![cell];
        let mut buttons = item.actions.iter().filter(|button| button.key != "default");
        if !item.body.is_empty() || buttons.clone().next().is_some() {
            cells.push(more(&name));
        }
        let close = Cell::new(Key::CloseNotification(item.id), Kind::Small, "Close");
        cells.push(close.icon(Icon::Close));
        rows.push(Row::Cells(cells));
        if self.more.as_ref() != Some(&name) {
            return;
        }
        if !item.body.is_empty() {
            rows.push(Row::Text(item.body.clone()));
        }
        loop {
            let row: Vec<_> = buttons
                .by_ref()
                .take(3)
                .map(|button| {
                    let key = Key::NotificationButton(item.id, button.key.clone());
                    Cell::new(key, Kind::Button, &*button.label)
                })
                .collect();
            if row.is_empty() {
                return;
            }
            rows.push(Row::Cells(row));
        }
    }

    fn calendar(&self, rows: &mut Vec<Row>) {
        let Some(month) = clock::month(self.month) else {
            return;
        };
        rows.push(Row::Cells(vec![
            Cell::new(Key::Month(-1), Kind::Small, "Previous month").icon(Icon::Back),
            Cell::new(Key::Today, Kind::Button, &*month.title).on(self.month == 0),
            Cell::new(Key::Month(1), Kind::Small, "Next month").icon(Icon::Open),
        ]));
        rows.push(Row::Month(month));
    }

    fn session(&self, system: &System, rows: &mut Vec<Row>) {
        for (action, icon, label, is_possible) in [
            (SessionAction::Lock, Icon::Lock, "Lock", system.can_lock),
            (SessionAction::LogOut, Icon::LogOut, "Log out", true),
            (
                SessionAction::Hibernate,
                Icon::Moon,
                "Hibernate",
                system.can_hibernate,
            ),
            (SessionAction::Restart, Icon::Restart, "Restart", true),
            (SessionAction::ShutDown, Icon::Shutdown, "Shut down", true),
        ] {
            if !is_possible {
                continue;
            }
            let must_confirm = self.confirm == Some(action);
            let mut cell = Cell::new(Key::Session(action), Kind::Item, label)
                .icon(icon)
                .on(must_confirm);
            if must_confirm {
                cell = cell.detail("Press again to confirm");
            }
            rows.push(Row::Cells(vec![cell]));
        }
    }

    fn slider(&self, key: Key, percent: u8, label: &str) -> Cell {
        let percent = self.sliders.get(&key).map_or(percent, |(new, _)| *new);
        Cell::new(key, Kind::Slider(percent.min(100)), label)
    }

    fn volume(&self, target: Target, level: Level, label: &str) -> Vec<Cell> {
        let icon = match (&target, level.muted) {
            (Target::Input(_), false) => Icon::Microphone,
            (Target::Input(_), true) => Icon::MicrophoneOff,
            (_, false) => Icon::Speaker,
            (_, true) => Icon::SpeakerOff,
        };
        vec![
            Cell::new(Key::Mute(target.clone()), Kind::Small, "Mute")
                .icon(icon)
                .on(level.muted),
            self.slider(Key::Volume(target), level.percent, label),
        ]
    }

    fn media(&self, system: &System, rows: &mut Vec<Row>) {
        let selected = system
            .players
            .iter()
            .find(|player| Some(&player.bus) == self.player.as_ref());
        let Some(player) = selected.or(system.players.first()) else {
            return;
        };
        rows.push(Row::Player(player.clone()));
        let button = |button, icon, label, enabled| {
            Cell::new(Key::Player(player.bus.clone(), button), Kind::Button, label)
                .icon(icon)
                .enabled(enabled)
        };
        let (icon, label) = if player.playing {
            (Icon::Pause, "Pause")
        } else {
            (Icon::Play, "Play")
        };
        rows.push(Row::Cells(vec![
            button(
                PlayerButton::Previous,
                Icon::Previous,
                "",
                player.can_go_previous,
            ),
            button(PlayerButton::PlayPause, icon, label, true),
            button(PlayerButton::Next, Icon::Next, "", player.can_go_next),
        ]));
        if system.players.len() > 1 {
            let players = system.players.iter();
            rows.push(Row::Cells(
                players
                    .map(|other| {
                        let key = Key::SelectPlayer(other.bus.clone());
                        Cell::new(key, Kind::Button, &*other.name).on(other.bus == player.bus)
                    })
                    .collect(),
            ));
        }
    }

    fn wifi(&self, system: &System, rows: &mut Vec<Row>) {
        let Some(wifi) = &system.wifi else {
            rows.push(Row::Text("There is no Wi-Fi device.".into()));
            return;
        };
        rows.push(switch(Key::Wifi, "Wi-Fi", wifi.enabled));
        if !wifi.enabled {
            return;
        }
        if wifi.networks.is_empty() {
            rows.push(Row::Text("Looking for networks…".into()));
        }
        for network in &wifi.networks {
            self.network(network, rows);
        }
    }

    fn network(&self, network: &Network, rows: &mut Vec<Row>) {
        let ssid = &network.ssid;
        let key = Key::Network(ssid.clone());
        let state = match (network.link, network.security, network.autoconnect) {
            _ if self.pending.contains(&key) => "Connecting…",
            (Link::Connected, ..) => "Connected",
            (Link::Connecting, ..) => "Connecting…",
            (_, Security::Unsupported, _) => "This security type is not supported",
            (_, _, Some(_)) if network.signal.is_none() => "Saved, not in range",
            (_, _, Some(_)) => "Saved",
            (_, Security::Open | Security::EncryptedOpen, _) => "No password",
            (_, Security::Account, _) => "Needs an account",
            _ => "Needs a password",
        };
        let detail = match network.signal {
            Some(signal) => format!("{state} · {signal} %"),
            None => state.into(),
        };
        let can_connect = network.signal.is_some() && network.security != Security::Unsupported;
        let mut cells = vec![
            Cell::new(key, Kind::Item, &**ssid)
                .icon(Icon::Wifi)
                .detail(detail)
                .on(network.link == Link::Connected)
                .enabled(can_connect),
        ];
        if network.autoconnect.is_some() {
            cells.push(more(ssid));
        }
        rows.push(Row::Cells(cells));

        if let Some(form) = self.form.as_ref().filter(|form| form.ssid == *ssid) {
            self.form(form, rows);
        }
        if self.more.as_ref() == Some(ssid)
            && let Some(autoconnect) = network.autoconnect
        {
            let mut cells = Vec::new();
            if network.link != Link::None {
                cells.push(Cell::new(Key::Disconnect, Kind::Button, "Disconnect"));
            }
            cells.push(
                Cell::new(Key::Autoconnect(ssid.clone()), Kind::Button, "Automatic")
                    .on(autoconnect),
            );
            cells.push(Cell::new(Key::Forget(ssid.clone()), Kind::Button, "Forget"));
            rows.push(Row::Cells(cells));
        }
    }

    fn form(&self, form: &Form, rows: &mut Vec<Row>) {
        let input = |key, label, text: &String, secure| {
            let kind = Kind::Input {
                text: text.clone(),
                secure,
            };
            Row::Cells(vec![Cell::new(key, kind, label)])
        };
        if form.is_account {
            rows.push(input(
                Key::Identity,
                "Account, for example me@example.edu",
                &form.identity,
                false,
            ));
        }
        rows.push(input(Key::Password, "Password", &form.password, true));
        if form.is_account {
            rows.push(input(
                Key::Domain,
                "Server domain, for example example.edu",
                &form.domain,
                false,
            ));
            if form.domain.is_empty() {
                rows.push(Row::Text(
                    "Without a server domain, Tatami cannot check the network. A false network \
                     can then read the login."
                        .into(),
                ));
            }
        }
        rows.push(Row::Cells(vec![
            Cell::new(Key::Join, Kind::Button, "Connect").on(true),
        ]));
    }

    fn bluetooth(&self, system: &System, rows: &mut Vec<Row>) {
        let Some(bluetooth) = &system.bluetooth else {
            rows.push(Row::Text("There is no Bluetooth adapter.".into()));
            return;
        };
        rows.push(switch(Key::Bluetooth, "Bluetooth", bluetooth.enabled));
        if !bluetooth.enabled {
            return;
        }
        if let Some(pairing) = &bluetooth.pairing {
            let device = &pairing.device;
            rows.push(Row::Heading(format!("{device}: {}", pairing.code)));
            if pairing.confirm {
                rows.push(Row::Text("Is this code also on the device?".into()));
                rows.push(Row::Cells(vec![
                    Cell::new(Key::ConfirmPairing(true), Kind::Button, "Yes, pair").on(true),
                    Cell::new(Key::ConfirmPairing(false), Kind::Button, "No"),
                ]));
            } else {
                rows.push(Row::Text("Type this code on the device.".into()));
            }
        }
        let mut was_paired = true;
        for (index, device) in bluetooth.devices.iter().enumerate() {
            if !device.paired && (was_paired || index == 0) {
                rows.push(Row::Heading("New devices".into()));
            }
            was_paired = device.paired;
            let key = Key::BluetoothDevice(device.path.clone());
            let state = match (self.pending.contains(&key), device.connected, device.paired) {
                (true, _, true) => "Connecting…",
                (true, _, false) => "Pairing…",
                (_, true, _) => "Connected",
                (_, false, true) => "Paired",
                (_, false, false) => "Pair",
            };
            let detail = match device.battery {
                Some(percent) => format!("{state} · Battery {percent} %"),
                None => state.into(),
            };
            let mut cells = vec![
                Cell::new(key, Kind::Item, &*device.name)
                    .icon(Icon::Bluetooth)
                    .detail(detail)
                    .on(device.connected),
            ];
            if device.paired {
                cells.push(more(&device.path));
            }
            rows.push(Row::Cells(cells));
            if self.more.as_ref() == Some(&device.path) && device.paired {
                let mut cells = Vec::new();
                if device.connected {
                    let key = Key::DisconnectDevice(device.path.clone());
                    cells.push(Cell::new(key, Kind::Button, "Disconnect"));
                }
                let key = Key::ForgetDevice(device.path.clone());
                cells.push(Cell::new(key, Kind::Button, "Forget"));
                rows.push(Row::Cells(cells));
            }
        }
        if bluetooth.scanning {
            rows.push(Row::Text("Looking for devices…".into()));
        }
    }

    fn sound(&self, system: &System, rows: &mut Vec<Row>) {
        let Some(audio) = &system.audio else {
            rows.push(Row::Text("There is no sound server.".into()));
            return;
        };
        let device = |device: &Device, key: fn(String) -> Key, icon| {
            Row::Cells(vec![
                Cell::new(key(device.id.clone()), Kind::Item, &*device.name)
                    .icon(icon)
                    .on(device.default),
            ])
        };
        rows.push(Row::Heading("Output".into()));
        if let Some(output) = audio.output() {
            let target = Target::Output(output.id.clone());
            rows.push(Row::Cells(self.volume(target, output.level, "Volume")));
        }
        let icon = |device: &Device| match device.display {
            true => Icon::Display,
            false => Icon::Speaker,
        };
        let outputs = audio.outputs.iter();
        rows.extend(outputs.map(|output| device(output, Key::DefaultOutput, icon(output))));
        rows.push(Row::Heading("Input".into()));
        if let Some(input) = audio.input() {
            let target = Target::Input(input.id.clone());
            rows.push(Row::Cells(self.volume(target, input.level, "Microphone")));
        }
        let inputs = audio.inputs.iter();
        rows.extend(inputs.map(|input| device(input, Key::DefaultInput, Icon::Microphone)));
        if audio.inputs.is_empty() {
            rows.push(Row::Text("There is no microphone.".into()));
        }
        if !audio.streams.is_empty() {
            rows.push(Row::Heading("Apps".into()));
        }
        for stream in &audio.streams {
            let target = Target::Stream(stream.id);
            let label = if stream.title.is_empty() || stream.title == stream.app {
                stream.app.clone()
            } else {
                format!("{} · {}", stream.app, stream.title)
            };
            rows.push(Row::Cells(self.volume(target, stream.level, &label)));
        }
    }
}

/// The file name often has no extension, so `image::Handle::from_path` cannot find the format.
fn read_cover(url: &str) -> Option<image::Handle> {
    let path = images::local_file(url)?;
    let file = fs::metadata(&path).ok()?;
    let is_usable = file.is_file() && file.len() <= MAX_COVER;
    let content = is_usable.then(|| fs::read(path).ok()).flatten()?;
    Some(image::Handle::from_bytes(content))
}

/// The next index. It starts again at the other end.
pub fn next(old: Option<usize>, step: isize, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match old {
        Some(old) => (old as isize + step).rem_euclid(count as isize) as usize,
        None if step > 0 => 0,
        None => count - 1,
    })
}

fn open(page: Page) -> Cell {
    Cell::new(Key::Open(page), Kind::Small, page.title()).icon(Icon::Open)
}

fn more(name: &str) -> Cell {
    Cell::new(Key::More(name.into()), Kind::Small, "More").icon(Icon::More)
}

fn switch(key: Key, label: &str, on: bool) -> Row {
    let detail = if on { "On" } else { "Off" };
    Row::Cells(vec![
        Cell::new(key, Kind::Item, label).detail(detail).on(on),
    ])
}

/// The name of a power mode for the user.
pub fn profile_name(profile: &str) -> &str {
    match profile {
        "power-saver" => "Power saver",
        "balanced" => "Balanced",
        "performance" => "Performance",
        name => name,
    }
}

fn power(system: &System, rows: &mut Vec<Row>) {
    if let Some(battery) = &system.battery {
        rows.push(Row::Heading(battery_text(battery)));
    }
    let Some(profiles) = &system.profiles else {
        rows.push(Row::Text(
            "There is no service for the power mode. With TLP, turn on tlp-pd.".into(),
        ));
        return;
    };
    for name in &profiles.choices {
        let label = profile_name(name);
        rows.push(Row::Cells(vec![
            Cell::new(Key::Profile(name.clone()), Kind::Item, label)
                .icon(Icon::Battery)
                .on(*name == profiles.active),
        ]));
    }
}

fn projection(system: &System, rows: &mut Vec<Row>) {
    let projection = &system.projection;
    let presentation = Cell::new(Key::Presentation, Kind::Item, "Presentation mode")
        .icon(Icon::Bell)
        .detail("No notifications, no lock, no sleep")
        .on(projection.presentation);
    let Some(display) = &projection.display else {
        rows.push(Row::Text("There is no external display.".into()));
        rows.push(Row::Cells(vec![presentation]));
        return;
    };
    rows.push(Row::Heading(display.name.clone()));
    let mode = |mode: Mode| {
        Cell::new(Key::Mode(mode), Kind::Tile, mode.name())
            .icon(match mode {
                Mode::LaptopOnly => Icon::Laptop,
                Mode::Mirror => Icon::Mirror,
                Mode::Extend => Icon::Extend,
                Mode::ExternalOnly => Icon::Display,
            })
            .on(projection.mode == Some(mode))
    };
    for pair in Mode::ALL.chunks(2) {
        rows.push(Row::Cells(pair.iter().copied().map(mode).collect()));
    }

    let is_mirror = projection.mode == Some(Mode::Mirror);
    if is_mirror || projection.mode == Some(Mode::Extend) {
        rows.push(Row::Cells(vec![presentation]));
        let mut cells =
            vec![Cell::new(Key::Black, Kind::Button, "Black screen").on(projection.black)];
        if is_mirror {
            cells.push(Cell::new(Key::Freeze, Kind::Button, "Freeze").on(projection.frozen));
            let label = if projection.region {
                "Show all"
            } else {
                "Show a part"
            };
            cells.push(Cell::new(Key::Region, Kind::Button, label).on(projection.region));
        }
        rows.push(Row::Cells(cells));
    }
    let is_on = projection.mode.is_some_and(|mode| mode != Mode::LaptopOnly);
    if !is_on {
        return;
    }
    if let Some(device) = system.audio.as_ref().and_then(|audio| audio.display()) {
        rows.push(Row::Cells(vec![
            Cell::new(
                Key::ProjectorSound,
                Kind::Item,
                "Play the sound on the display",
            )
            .icon(Icon::Speaker)
            .detail(&*device.name)
            .on(device.default),
        ]));
    }
    let mut cell = Cell::new(
        Key::Open(Page::Displays),
        Kind::Item,
        "Position, scale, and resolution",
    )
    .icon(Icon::Display);
    if let (Some(resolution), Some(scale)) = (display.resolution, display.scale) {
        cell = cell.detail(format!("{} · {scale} %", size(resolution)));
    }
    rows.push(Row::Cells(vec![cell]));
}

/// The buttons for the scale. The current scale also has one if it is an unusual value.
fn scales(current: Option<u32>, key: fn(u32) -> Key) -> Row {
    let mut scales = SCALES.to_vec();
    scales.extend(current);
    scales.sort_unstable();
    scales.dedup();
    let cells = scales.into_iter().map(|scale| {
        Cell::new(key(scale), Kind::Button, format!("{scale} %")).on(current == Some(scale))
    });
    Row::Cells(cells.collect())
}

/// One entry for each size: the current one, or the one with the highest refresh rate.
fn best_resolutions(all: &[Resolution], current: Option<Resolution>) -> Vec<Resolution> {
    let mut best: Vec<Resolution> = Vec::new();
    for new in all {
        let same = |old: &&mut Resolution| (old.width, old.height) == (new.width, new.height);
        match best.iter_mut().find(same) {
            Some(old) if Some(*old) == current => {}
            Some(old) if Some(*new) == current || new.refresh > old.refresh => *old = *new,
            Some(_) => {}
            None => best.push(*new),
        }
    }
    best.sort_by_key(|resolution| {
        std::cmp::Reverse(u32::from(resolution.width) * u32::from(resolution.height))
    });
    best
}

fn size(resolution: Resolution) -> String {
    format!("{} × {}", resolution.width, resolution.height)
}

fn battery_text(battery: &crate::system::power::Battery) -> String {
    let mut text = format!("Battery {} %", battery.percent);
    if let Some(seconds) = battery.remaining {
        let time = duration(Duration::from_secs(seconds));
        let end = if battery.charging { "full" } else { "empty" };
        text += &format!(" · {time} until {end}");
    } else if battery.charging {
        text += " · Charging";
    }
    text
}

fn duration(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

fn level(system: &System, target: &Target) -> Option<Level> {
    let audio = system.audio.as_ref()?;
    let find = |devices: &[Device], id: &String| {
        let mut devices = devices.iter();
        Some(devices.find(|device| device.id == *id)?.level)
    };
    match target {
        Target::Output(id) => find(&audio.outputs, id),
        Target::Input(id) => find(&audio.inputs, id),
        Target::Stream(id) => {
            let mut streams = audio.streams.iter();
            Some(streams.find(|stream| stream.id == *id)?.level)
        }
    }
}

fn find_network<'a>(system: &'a System, ssid: &str) -> Option<&'a Network> {
    let mut networks = system.wifi.as_ref()?.networks.iter();
    networks.find(|network| network.ssid == ssid)
}

fn new_form(network: &Network) -> Form {
    Form {
        ssid: network.ssid.clone(),
        is_account: network.security == Security::Account,
        ..Form::default()
    }
}

fn login(form: &Form) -> Login {
    let password = Secret(form.password.clone());
    if !form.is_account {
        return Login::Password(password);
    }
    let domain = form.domain.trim();
    Login::Account {
        identity: form.identity.trim().into(),
        password,
        domain: (!domain.is_empty()).then(|| domain.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::Region;
    use crate::projection::{Display, Projection};
    use crate::system::audio::Audio;
    use crate::system::bluetooth::{self, Bluetooth};
    use crate::system::network::Wifi;
    use crate::system::notifications::{Button, Urgency};

    fn network(ssid: &str, security: Security, saved: bool) -> Network {
        Network {
            ssid: ssid.into(),
            signal: Some(80),
            security,
            autoconnect: saved.then_some(true),
            link: Link::None,
        }
    }

    fn system() -> System {
        let level = Level {
            percent: 40,
            muted: false,
        };
        System {
            wifi: Some(Wifi {
                enabled: true,
                networks: vec![
                    network("home", Security::Password, true),
                    network("cafe", Security::Password, false),
                    network("eduroam", Security::Account, false),
                ],
            }),
            bluetooth: Some(Bluetooth {
                enabled: true,
                devices: vec![bluetooth::Device {
                    path: "/headphones".into(),
                    name: "Headphones".into(),
                    paired: false,
                    connected: false,
                    battery: None,
                }],
                ..Bluetooth::default()
            }),
            audio: Some(Audio {
                outputs: vec![Device {
                    id: "speaker".into(),
                    name: "Speaker".into(),
                    level,
                    default: true,
                    display: false,
                }],
                ..Audio::default()
            }),
            ..System::default()
        }
    }

    fn panel(page: Page) -> Panel {
        let mut panel = Panel::new(Id::unique(), Page::Home);
        if page != Page::Home {
            panel.open(page, &system());
        }
        panel
    }

    fn press(panel: &mut Panel, key: key::Named, system: &System) -> Outcome {
        let key = key::Key::Named(key);
        panel.update(Message::Key(key, Modifiers::empty()), system)
    }

    fn controls(outcome: Outcome) -> Vec<Control> {
        let controls = outcome.controls.into_iter();
        controls.map(|(_, control)| control).collect()
    }

    fn errors(panel: &Panel, system: &System) -> Vec<String> {
        let rows = panel.rows(system).into_iter();
        rows.filter_map(|row| match row {
            Row::Error(error) => Some(error),
            _ => None,
        })
        .collect()
    }

    #[test]
    fn a_new_network_asks_for_the_password_once() {
        let system = system();
        let mut panel = panel(Page::Wifi);
        let cafe = Key::Network("cafe".into());
        let outcome = panel.update(Message::Activate(cafe.clone()), &system);
        assert_eq!(outcome.focus, Some(Key::Password));
        assert!(outcome.controls.is_empty());

        // A different network must not get this password.
        panel.update(Message::Edit(Key::Password, "hunter22".into()), &system);
        let home = Key::Network("home".into());
        let outcome = panel.update(Message::Activate(home), &system);
        assert_eq!(
            controls(outcome),
            [Control::WifiConnect {
                ssid: "home".into(),
                login: None,
            }]
        );

        panel.focus = Some(Key::Password);
        let outcome = press(&mut panel, key::Named::Enter, &system);
        assert_eq!(
            controls(outcome),
            [Control::WifiConnect {
                ssid: "cafe".into(),
                login: Some(Login::Password(Secret("hunter22".into()))),
            }]
        );
        assert!(panel.form.is_none(), "the shell must forget the password");
        assert!(panel.is_pending(&cafe));

        let error = "The password is not correct";
        panel.update(Message::Reply(cafe, Err(error.into())), &system);
        assert_eq!(errors(&panel, &system), [error]);
        assert!(panel.form.as_ref().unwrap().password.is_empty());
        // The first Esc closes only the form.
        assert!(!press(&mut panel, key::Named::Escape, &system).close);
        assert_eq!(panel.page, Page::Wifi);
    }

    #[test]
    fn an_account_needs_a_name() {
        let system = system();
        let mut panel = panel(Page::Wifi);
        let eduroam = Key::Network("eduroam".into());
        let outcome = panel.update(Message::Activate(eduroam), &system);
        assert_eq!(outcome.focus, Some(Key::Identity));
        panel.update(Message::Edit(Key::Password, "pw".into()), &system);
        let outcome = panel.update(Message::Activate(Key::Join), &system);
        assert!(outcome.controls.is_empty());
        assert_eq!(errors(&panel, &system).len(), 1);

        panel.update(
            Message::Edit(Key::Identity, " me@example.edu ".into()),
            &system,
        );
        let outcome = panel.update(Message::Activate(Key::Join), &system);
        let login = Login::Account {
            identity: "me@example.edu".into(),
            password: Secret("pw".into()),
            domain: None,
        };
        assert_eq!(
            controls(outcome),
            [Control::WifiConnect {
                ssid: "eduroam".into(),
                login: Some(login),
            }]
        );
    }

    #[test]
    fn a_slider_sends_only_its_last_position() {
        let system = system();
        let mut panel = panel(Page::Home);
        let target = Target::Output("speaker".into());
        let key = Key::Volume(target.clone());
        let volume = |percent| Control::Volume {
            target: target.clone(),
            percent,
        };
        let outcome = panel.update(Message::Slide(key.clone(), 50), &system);
        assert_eq!(controls(outcome), [volume(50)]);
        for percent in [60, 70] {
            let outcome = panel.update(Message::Slide(key.clone(), percent), &system);
            assert!(outcome.controls.is_empty());
        }
        let outcome = panel.update(Message::Reply(key.clone(), Ok(())), &system);
        assert_eq!(controls(outcome), [volume(70)]);
        let outcome = panel.update(Message::Reply(key.clone(), Ok(())), &system);
        assert!(outcome.controls.is_empty());

        // The keyboard uses the position from the system.
        panel.focus = Some(key);
        let outcome = press(&mut panel, key::Named::ArrowRight, &system);
        assert_eq!(controls(outcome), [volume(45)]);
    }

    #[test]
    fn the_keyboard_can_open_a_page_and_come_back() {
        let system = system();
        let mut panel = panel(Page::Home);
        press(&mut panel, key::Named::ArrowDown, &system);
        assert_eq!(panel.focus, Some(Key::Wifi));
        for _ in 0..3 {
            press(&mut panel, key::Named::ArrowRight, &system);
        }
        assert_eq!(panel.focus, Some(Key::Open(Page::Bluetooth)));
        let outcome = press(&mut panel, key::Named::Enter, &system);
        assert_eq!(controls(outcome), [Control::BluetoothScan(true)]);
        assert_eq!(panel.page, Page::Bluetooth);

        let outcome = press(&mut panel, key::Named::Escape, &system);
        assert_eq!(controls(outcome), [Control::BluetoothScan(false)]);
        assert_eq!(panel.focus, Some(Key::Open(Page::Bluetooth)));
        assert!(press(&mut panel, key::Named::Escape, &system).close);
    }

    #[test]
    fn a_control_in_progress_starts_only_once() {
        let system = system();
        let mut panel = panel(Page::Bluetooth);
        let key = Key::BluetoothDevice("/headphones".into());
        let connect = Control::BluetoothConnect("/headphones".into());
        let outcome = panel.update(Message::Activate(key.clone()), &system);
        assert_eq!(controls(outcome), [connect]);
        let outcome = panel.update(Message::Activate(key), &system);
        assert!(outcome.controls.is_empty());
        // A scan makes the pairing slow.
        for _ in 0..SCAN_INTERVAL {
            assert!(panel.update(Message::Tick, &system).controls.is_empty());
        }
    }

    #[test]
    fn the_menu_shows_the_tools_of_the_mode() {
        let mut system = system();
        let has = |system: &System, key: &Key| {
            let panel = Panel::new(Id::unique(), Page::Projection);
            let mut cells = panel.cells(system).into_iter().flatten();
            cells.any(|cell| cell.key == *key)
        };
        assert!(!has(&system, &Key::Mode(Mode::Mirror)));
        system.projection = Projection {
            display: Some(Display {
                output: "HDMI-A-1".into(),
                name: "EPSON".into(),
                resolutions: Vec::new(),
                resolution: None,
                scale: None,
                area: None,
            }),
            ..Projection::default()
        };
        assert!(has(&system, &Key::Mode(Mode::Mirror)));
        assert!(!has(&system, &Key::Freeze));
        system.projection.mode = Some(Mode::Extend);
        assert!(has(&system, &Key::Black) && !has(&system, &Key::Freeze));
        system.projection.mode = Some(Mode::Mirror);
        assert!(has(&system, &Key::Freeze) && has(&system, &Key::Region));

        // `slurp` needs the screen below the menu.
        let mut panel = Panel::new(Id::unique(), Page::Projection);
        assert!(panel.update(Message::Activate(Key::Region), &system).close);
        assert!(press(&mut panel, key::Named::Escape, &system).close);
    }

    #[test]
    fn the_page_for_the_displays_has_the_connected_ones() {
        let display = |x, scale| Display {
            output: "x".into(),
            name: "Projector".into(),
            resolutions: Vec::new(),
            resolution: None,
            scale: Some(scale),
            area: Some(Region {
                x,
                y: 0,
                width: 1000,
                height: 800,
            }),
        };
        let mut system = System::default();
        system.projection.laptop = Some(display(1000, 140));
        let mut panel = Panel::new(Id::unique(), Page::Home);
        panel.update(Message::Activate(Key::Open(Page::Displays)), &system);
        let scales = panel.cells(&system)[1].clone();
        let scale = scales.iter().find(|cell| cell.on).unwrap();
        assert_eq!(
            (scale.key.clone(), scales.len()),
            (Key::LaptopScale(140), 6)
        );

        system.projection.display = Some(display(0, 100));
        system.projection.mode = Some(Mode::Extend);
        let place = |panel: &Panel| {
            let rows = panel.rows(&system).into_iter();
            let mut rows = rows.filter_map(|row| match row {
                Row::Arrangement(arrangement) => Some(arrangement.position.side),
                _ => None,
            });
            rows.next()
        };
        assert_eq!(place(&panel), Some(Side::Left));
        let below = Position {
            side: Side::Below,
            offset: 0,
        };
        let outcome = panel.update(Message::Place(below), &system);
        assert_eq!(outcome.controls.len(), 1);
        assert_eq!(place(&panel), Some(Side::Below));
        let reply = Message::Reply(Key::Arrangement, Err("no".into()));
        panel.update(reply, &system);
        assert_eq!(place(&panel), Some(Side::Left));
        let error = Row::Error("no".into());
        assert!(panel.rows(&system).contains(&error));

        // Each page goes back to the page that opened it.
        let mut panel = Panel::new(Id::unique(), Page::Projection);
        panel.update(Message::Activate(Key::Open(Page::Displays)), &system);
        press(&mut panel, key::Named::Escape, &system);
        assert_eq!(panel.page, Page::Projection);
        assert_eq!(panel.focus, Some(Key::Open(Page::Displays)));
    }

    #[test]
    fn shows_one_resolution_for_each_size() {
        let resolution = |width, height, refresh| Resolution {
            width,
            height,
            refresh,
        };
        let all = [
            resolution(1280, 720, 60_000),
            resolution(1920, 1080, 50_000),
            resolution(1920, 1080, 60_000),
        ];
        assert_eq!(best_resolutions(&all, None), [all[2], all[0]]);
        assert_eq!(best_resolutions(&all, Some(all[1])), [all[1], all[0]]);
    }

    fn notification(id: u32, app: &str, actions: &[&str]) -> Notification {
        Notification {
            id,
            app: app.into(),
            icon: None,
            image: None,
            summary: format!("summary {id}"),
            body: "text".into(),
            actions: actions
                .iter()
                .map(|key| Button {
                    key: (*key).into(),
                    label: (*key).into(),
                })
                .collect(),
            urgency: Urgency::Normal,
            time: 0,
            unread: true,
        }
    }

    #[test]
    fn groups_the_notifications_by_app() {
        let mut system = system();
        system.notifications.list = vec![
            notification(3, "chat", &["default"]),
            notification(2, "mail", &[]),
            notification(1, "chat", &["reply"]),
        ];
        system.notifications.muted = vec!["mail".into(), "games".into()];
        let mut panel = panel(Page::Notifications);
        let keys = |panel: &Panel| -> Vec<Key> {
            let cells = panel.cells(&system).into_iter();
            cells.map(|row| row[0].key.clone()).collect()
        };
        let mute = |app: &str| Key::MuteApp(app.into());
        let expected = [
            Key::Back,
            Key::Clear(None),
            mute("chat"),
            Key::Notification(3),
            Key::Notification(1),
            mute("mail"),
            Key::Notification(2),
            mute("games"),
        ];
        assert_eq!(keys(&panel), expected);

        let outcome = panel.update(Message::Activate(mute("mail")), &system);
        let unmute = NotificationControl::Mute {
            app: "mail".into(),
            muted: false,
        };
        assert_eq!(controls(outcome), [Control::Notification(unmute)]);
        // Without a default action, a click shows all of the text and the buttons.
        let outcome = panel.update(Message::Activate(Key::Notification(1)), &system);
        assert_eq!(outcome, Outcome::default());
        let button = Key::NotificationButton(1, "reply".into());
        assert!(keys(&panel).contains(&button));
        let outcome = panel.update(Message::Activate(Key::Notification(3)), &system);
        assert!(outcome.close && outcome.controls.len() == 1);
    }

    #[test]
    fn the_end_of_the_session_needs_two_presses() {
        let mut system = system();
        let restart = || Message::Activate(Key::Session(SessionAction::Restart));
        let mut panel = Panel::new(Id::unique(), Page::Session);
        assert_eq!(panel.update(restart(), &system), Outcome::default());
        let shut_down = Message::Activate(Key::Session(SessionAction::ShutDown));
        assert_eq!(panel.update(shut_down, &system), Outcome::default());
        assert_eq!(panel.update(restart(), &system), Outcome::default());
        let outcome = panel.update(restart(), &system);
        assert_eq!(
            controls(outcome),
            [Control::Session(SessionAction::Restart)]
        );

        let has_lock = |system: &System| {
            let cells = panel.cells(system).into_iter().flatten();
            cells.into_iter().any(|cell| cell.label == "Lock")
        };
        assert!(!has_lock(&system));
        system.can_lock = true;
        assert!(has_lock(&system));
    }

    #[test]
    fn the_calendar_changes_the_month() {
        let system = system();
        let mut panel = Panel::new(Id::unique(), Page::Calendar);
        panel.update(Message::Activate(Key::Month(-1)), &system);
        assert_eq!(panel.month, -1);
        let rows = panel.rows(&system);
        assert!(matches!(&rows[1], Row::Month(month) if month.today.is_none()));
        panel.update(Message::Activate(Key::Today), &system);
        assert_eq!(panel.month, 0);
        // This page is the first one, so Escape closes the panel.
        assert!(press(&mut panel, key::Named::Escape, &system).close);
    }
}
