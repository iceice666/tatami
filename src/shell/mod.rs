//! The process that draws. It holds no state that the user can lose, so it can restart at any time.

mod arrangement;
mod authentication;
mod bar;
mod blur;
mod center;
pub mod chooser;
mod clipboard;
mod clock;
mod envrc;
mod files;
mod geometry;
mod icons;
mod launcher;
mod launchpad;
mod menu;
mod panel;
mod panel_view;
mod popups;
mod search;
mod view;

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Result, bail};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::widget::{Space, column, container, progress_bar, row, text};
use iced::window::Id;
use iced::{
    Border, Color, Element, Font, Length, Point, Subscription, Task, font, keyboard, mouse,
};
use iced_exwlshell::actions::IcedXdgWindowSettings;
use iced_exwlshell::reexport::{
    Anchor, BlurOption, ForeignToplevelHandle, KeyboardInteractivity, Layer, LayerSize, Margin,
    NewLayerShellSettings, OutputOption, PixelSize,
};
use iced_exwlshell::settings::{LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use self::authentication::Dialog;
use self::chooser::Chooser;
use self::clipboard::Clipboard;
use self::envrc::Question;
use self::launcher::Launcher;
use self::launchpad::Launchpad;
use self::menu::Menu;
use self::panel::{Page, Panel};
use self::popups::Popups;
use self::view::BOLD;
use crate::bar::Bars;
use crate::config::Config;
use crate::ipc::{self, Event, Osd, OsdKind, Request};
use crate::projection::Projection;
use crate::system::audio::Level;
use crate::system::notifications::{NotificationControl, Urgency};
use crate::system::portal::FileControl;
use crate::system::tray::TrayControl;
use crate::system::{Control, System};
use crate::theme::Theme;

const OSD_WIDTH: u32 = 720;
const OSD_HEIGHT: u32 = 160;
const POPUP_TIME: Duration = Duration::from_secs(7);
/// The time until the shell knows the name of an output that the compositor added.
const OUTPUT_DELAY: Duration = Duration::from_millis(300);

/// The last position of the mouse. A tray menu opens at this position. This is not in `Shell`,
/// because a message for each movement draws all windows again.
static CURSOR: Mutex<Point> = Mutex::new(Point::ORIGIN);

pub fn run() -> Result<()> {
    iced_exwlshell::daemon(Shell::new, "tatami", Shell::update, Shell::view)
        .layer_settings(LayerShellSettings {
            start_mode: StartMode::Background,
            ..Default::default()
        })
        .subscription(|shell| {
            let tick = match shell.panel {
                Some(_) => iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick),
                None => Subscription::none(),
            };
            Subscription::batch([
                Subscription::run(events).map(Message::Core),
                iced::window::close_events().map(Message::Closed),
                iced::event::listen_with(launchpad_input),
                iced::event::listen_with(launcher_input),
                iced::event::listen_with(panel_input),
                iced::event::listen_with(menu_input),
                iced::event::listen_with(clipboard_input),
                iced::event::listen_with(dialog_input),
                iced::event::listen_with(chooser_input),
                iced::event::listen_with(cursor),
                Subscription::run(clock::minutes).map(|()| Message::Minute),
                tick,
            ])
        })
        .title(|shell: &Shell, window| {
            let mut choosers = shell.choosers.iter();
            let chooser = choosers.find(|chooser| chooser.window == window);
            // A window is still visible for a short time after its end.
            Some(chooser.map_or("Tatami", Chooser::title).to_owned())
        })
        .style(|shell, _| {
            let ground = shell.theme.ground;
            iced::theme::Style {
                // The runtime uses this color for the text of an input method on a light background.
                // This text is invisible if the color is transparent.
                background_color: match shell.launchpad {
                    // iced does not multiply this color with its alpha.
                    Some(_) => {
                        let [red, green, blue] =
                            [ground.r, ground.g, ground.b].map(|part| part * 0.7);
                        Color::from_rgba(red, green, blue, 0.7)
                    }
                    None => Color::TRANSPARENT,
                },
                text_color: shell.theme.label,
            }
        })
        .run()?;
    Ok(())
}

#[derive(Default)]
struct Shell {
    osd: Option<OpenOsd>,
    /// The number of messages until now. An old timer must not close a newer message.
    count: u64,
    theme: Theme,
    /// Whether the compositor blurs the things behind the glass.
    has_blur: bool,
    warm_up: Option<OpenOsd>,
    launchpad: Option<Launchpad>,
    launcher: Option<Launcher>,
    question: Option<Question>,
    clipboard: Option<Clipboard>,
    dialog: Option<Dialog>,
    /// Each app that wants files has its own window.
    choosers: Vec<Chooser>,
    /// The IDs of the questions whose window the user closed. The core possibly still has them.
    closed_choosers: Vec<u64>,
    chooser_settings: chooser::Settings,
    system: Box<System>,
    /// The control center, or the menu for an external display.
    panel: Option<Panel>,
    /// The black surface on an external display, and the name of its output.
    black: Option<(Id, String)>,
    bars: Bars,
    /// The surface of each bar, and the name of its output.
    bar_windows: Vec<(Id, String)>,
    tray_pinned: Vec<String>,
    bar_font: Font,
    /// The part of a bar that has the mouse, and the surface of this bar.
    hovered: Option<(Id, bar::Part)>,
    /// The parts of a wheel step that are not complete, horizontal and vertical.
    scrolled: (f32, f32),
    /// The output and the position of the tray icon that the user clicked.
    menu_place: Option<(String, f32)>,
    /// The bar with the icon that the user clicked. Its tray stays open while the menu is open.
    menu_bar: Option<Id>,
    menu: Option<Menu>,
    popups: Popups,
    /// The window with the popups, and its height.
    popup_window: Option<(Id, u32)>,
}

struct OpenOsd {
    window: Id,
    content: Osd,
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
enum Message {
    Core(Event),
    Expired(u64),
    WarmedUp,
    Closed(Id),
    Launchpad(Id, launchpad::Message),
    Launcher(Id, launcher::Message),
    Panel(Id, panel::Message),
    Clipboard(Id, clipboard::Message),
    ClipboardOpened(Id),
    Dialog(Id, authentication::Message),
    DialogOpened(Id),
    Chooser(Id, chooser::Message),
    ChooserOpened(Id),
    Bar(Id, bar::Message),
    /// Opens the bars of new outputs.
    OpenBars,
    Menu(Id, menu::Message),
    Popup(popups::Message),
    PopupExpired(u64),
    /// A new minute started.
    Minute,
    /// One second passed.
    Tick,
    /// Whether direnv can load the file in the question.
    Answer(bool),
    Sent,
}

impl Shell {
    /// Reads the colors again. The user can change them at all times.
    fn load_theme(&mut self) {
        let theme = Theme::load();
        self.theme = if self.has_blur {
            theme
        } else {
            theme.without_blur()
        };
    }

    /// Opens an invisible OSD for a short time. The first surface takes up to 2 seconds, because
    /// it starts the GPU and loads the fonts. Without this step, the user does not see the first
    /// OSD.
    fn new() -> (Self, Task<Message>) {
        let window = Id::unique();
        let content = Osd {
            kind: OsdKind::Info,
            title: "Tatami".into(),
            // This also loads the font for Chinese characters.
            detail: Some("專案".into()),
            output: None,
        };
        let mut shell = Self {
            warm_up: Some(OpenOsd { window, content }),
            has_blur: blur::is_available(),
            ..Default::default()
        };
        shell.load_theme();
        shell.load_config();
        let open = Task::done(Message::NewLayerShell {
            settings: layer(None),
            id: window,
        });
        let timer = Task::perform(tokio::time::sleep(Duration::from_secs(3)), |()| {
            Message::WarmedUp
        });
        (shell, Task::batch([open, timer]))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        // Many messages can change the visible popups, so check them each time.
        Task::batch([task, self.update_popups()])
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Core(Event::Bars(bars)) => {
                self.bars = bars;
                self.update_bars()
            }
            Message::OpenBars => self.open_bars(),
            Message::Core(Event::Theme) => {
                self.load_theme();
                self.load_config();
                Task::none()
            }
            Message::Core(Event::Popup(id)) => {
                let Some(item) = self.system.notifications.get(id) else {
                    return Task::none();
                };
                let must_stay = item.urgency == Urgency::Critical;
                let count = self.popups.add(id);
                if must_stay {
                    return Task::none();
                }
                Task::perform(tokio::time::sleep(POPUP_TIME), move |()| {
                    Message::PopupExpired(count)
                })
            }
            Message::PopupExpired(count) => {
                self.popups.expire(count);
                Task::none()
            }
            Message::Popup(message) => self.update_popup(message),
            Message::Bar(window, message) => self.update_bar(window, message),
            Message::Menu(window, message) => self.update_menu(window, message),
            Message::Core(Event::Osd(osd)) => self.show(osd),
            Message::Core(Event::Launchpad(data)) => match self.launchpad.take() {
                Some(launchpad) => iced::window::close(launchpad.window),
                None => {
                    let close = self.close_all();
                    Task::batch([close, self.open_launchpad(data)])
                }
            },
            Message::Core(Event::System(system)) => {
                let new_display = system.projection.ask_on.clone();
                let was_asked = self.system.projection.ask_on == new_display;
                self.system = system;
                self.popups.update(&self.system.notifications);
                if let Some(panel) = &mut self.panel {
                    panel.load_covers(&self.system);
                }
                let has_menu = self
                    .panel
                    .as_ref()
                    .is_some_and(|panel| panel.first == Page::Projection);
                let menu = if new_display.is_some() && !was_asked && !has_menu {
                    self.toggle_panel(new_display, Page::Projection)
                } else {
                    Task::none()
                };
                Task::batch([
                    self.keep_focus(),
                    self.update_black(),
                    self.update_bars(),
                    self.show_menu(),
                    menu,
                    self.show_dialog(),
                    self.show_choosers(),
                ])
            }
            Message::Core(Event::ControlCenter(output)) => self.toggle_panel(output, Page::Home),
            Message::Core(Event::Clipboard(data)) => match self.clipboard.take() {
                Some(clipboard) => iced::window::close(clipboard.window),
                None => self.open_clipboard(data),
            },
            Message::Core(Event::Launcher(data)) => {
                let output = data.output.clone();
                let launcher = Launcher::search(Id::unique(), data, &self.system);
                self.open_launcher(launcher, output)
            }
            Message::Core(Event::Recipes(data)) => {
                let output = data.output.clone();
                self.open_launcher(Launcher::recipes(Id::unique(), data), output)
            }
            Message::Core(Event::Rename(data)) => {
                let output = data.output.clone();
                self.open_launcher(Launcher::rename(Id::unique(), data), output)
            }
            Message::Launcher(window, message) => self.update_launcher(window, message),
            Message::DialogOpened(window)
                if self.dialog.as_ref().is_some_and(|one| one.window == window) =>
            {
                iced::widget::operation::focus(authentication::INPUT)
            }
            Message::Dialog(window, message) => {
                let dialog = self.dialog.as_mut().filter(|one| one.window == window);
                match dialog.and_then(|dialog| dialog.update(message)) {
                    Some(answer) => send(Request::Control(Control::Authentication(answer))),
                    None => Task::none(),
                }
            }
            Message::ChooserOpened(window) => {
                let mut choosers = self.choosers.iter();
                let chooser = choosers.find(|chooser| chooser.window == window);
                chooser.map_or_else(Task::none, |chooser| run_chooser(chooser, chooser.opened()))
            }
            Message::Chooser(window, message) => {
                let mut choosers = self.choosers.iter_mut();
                let Some(chooser) = choosers.find(|chooser| chooser.window == window) else {
                    return Task::none();
                };
                let outcome = chooser.update(message);
                if let Some(FileControl::Answer { .. }) = &outcome.control {
                    self.chooser_settings = chooser.settings();
                }
                run_chooser(chooser, outcome)
            }
            // The search field exists only after the window opened.
            Message::ClipboardOpened(window)
                if self
                    .clipboard
                    .as_ref()
                    .is_some_and(|one| one.window == window) =>
            {
                iced::widget::operation::focus(clipboard::SEARCH)
            }
            Message::Clipboard(window, message) => self.update_clipboard(window, message),
            Message::Core(Event::Projection(output)) => self.toggle_panel(output, Page::Projection),
            Message::Panel(window, message) => self.update_panel(window, message),
            Message::Tick => match &self.panel {
                Some(panel) => self.update_panel(panel.window, panel::Message::Tick),
                None => Task::none(),
            },
            Message::Core(Event::AskEnvrc(ask)) => {
                let old = self.question.take();
                let window = Id::unique();
                let question = self.question.insert(Question { window, ask });
                Task::batch([
                    old.map_or_else(Task::none, |old| iced::window::close(old.window)),
                    Task::done(Message::NewLayerShell {
                        settings: question.layer(),
                        id: window,
                    }),
                ])
            }
            Message::Answer(allow) => {
                let Some(question) = self.question.take() else {
                    return Task::none();
                };
                let close = iced::window::close(question.window);
                if allow {
                    Task::batch([close, send(question.allow())])
                } else {
                    close
                }
            }
            Message::Launchpad(window, message) => self.update_launchpad(window, message),
            Message::Expired(count) if count == self.count => match self.osd.take() {
                Some(osd) => iced::window::close(osd.window),
                None => Task::none(),
            },
            Message::WarmedUp => self
                .warm_up
                .take()
                .map_or_else(Task::none, |osd| iced::window::close(osd.window)),
            // The compositor closes the surface if its output disappears.
            Message::Closed(id) => {
                self.osd.take_if(|osd| osd.window == id);
                self.launchpad.take_if(|launchpad| launchpad.window == id);
                self.question.take_if(|question| question.window == id);
                self.dialog.take_if(|dialog| dialog.window == id);
                self.clipboard.take_if(|clipboard| clipboard.window == id);
                self.launcher.take_if(|launcher| launcher.window == id);
                self.black.take_if(|(window, _)| *window == id);
                self.popup_window.take_if(|(window, _)| *window == id);
                self.bar_windows.retain(|(window, _)| *window != id);
                let mut closed = self.choosers.extract_if(.., |chooser| chooser.window == id);
                if let Some(chooser) = closed.next() {
                    self.closed_choosers.push(chooser.id());
                    let cancel = FileControl::Cancel { id: chooser.id() };
                    return send(Request::Control(Control::Files(cancel)));
                }
                drop(closed);
                let bars = self.update_bars();
                if self.menu.take_if(|menu| menu.window == id).is_some() {
                    return Task::batch([bars, control(Control::Tray(TrayControl::CloseMenu))]);
                }
                match self.panel.take_if(|panel| panel.window == id) {
                    Some(panel) => Task::batch([bars, stop(&panel)]),
                    None => bars,
                }
            }
            _ => Task::none(),
        }
    }

    /// Closes everything that uses the keyboard, except the question for the password.
    fn close_all(&mut self) -> Task<Message> {
        let launchpad = self.launchpad.take().map(|launchpad| launchpad.window);
        let clipboard = self.clipboard.take().map(|clipboard| clipboard.window);
        let launcher = self.launcher.take().map(|launcher| launcher.window);
        let windows = launchpad.into_iter().chain(clipboard).chain(launcher);
        let close = Task::batch(windows.map(iced::window::close));
        Task::batch([self.close_panel(), self.close_menu(), close])
    }

    /// Shows the question of polkit, and closes the dialog after the answer.
    fn show_dialog(&mut self) -> Task<Message> {
        match (&self.system.authentication, &mut self.dialog) {
            (Some(question), Some(dialog)) => {
                dialog.set_question(question.id);
                Task::none()
            }
            (Some(question), None) => {
                let window = Id::unique();
                self.dialog = Some(Dialog::new(window, question.id));
                self.load_theme();
                let open = Task::done(Message::NewLayerShell {
                    settings: full_layer(None, "tatami-authentication"),
                    id: window,
                });
                Task::batch([self.close_all(), open])
            }
            (None, Some(dialog)) => {
                let window = dialog.window;
                self.dialog = None;
                iced::window::close(window)
            }
            (None, None) => Task::none(),
        }
    }

    /// Opens a window for each app that wants files, and closes the windows of the others.
    fn show_choosers(&mut self) -> Task<Message> {
        let questions = &self.system.files;
        let is_open = |id: u64| questions.iter().any(|question| question.id == id);
        self.closed_choosers.retain(|id| is_open(*id));
        let old = self
            .choosers
            .extract_if(.., |chooser| !is_open(chooser.id()));
        let mut tasks: Vec<_> = old
            .map(|chooser| iced::window::close(chooser.window))
            .collect();
        let new: Vec<_> = questions
            .iter()
            .filter(|question| {
                let mut choosers = self.choosers.iter();
                !choosers.any(|chooser| chooser.id() == question.id)
                    && !self.closed_choosers.contains(&question.id)
            })
            .cloned()
            .collect();
        if !new.is_empty() {
            self.load_theme();
        }
        for question in new {
            let window = Id::unique();
            let settings = self.chooser_settings.clone();
            let (chooser, outcome) = Chooser::new(window, question, settings);
            let parent = ForeignToplevelHandle::from_portal_parent_window(chooser.parent());
            tasks.push(Task::done(Message::NewBaseWindow {
                settings: IcedXdgWindowSettings {
                    size: Some(PixelSize::px(chooser::SIZE.0, chooser::SIZE.1)),
                    app_id: Some(chooser::APP_ID.into()),
                    foreign_parent: parent,
                    ..Default::default()
                },
                id: window,
            }));
            tasks.push(run_chooser(&chooser, outcome));
            self.choosers.push(chooser);
        }
        Task::batch(tasks)
    }

    /// Opens this launcher, or closes the open one if it has the same content.
    fn open_launcher(&mut self, launcher: Launcher, output: Option<String>) -> Task<Message> {
        let old = self.launcher.as_ref().map(|launcher| &launcher.content);
        let is_open = old == Some(&launcher.content);
        let close = self.close_all();
        if is_open {
            return close;
        }
        self.load_theme();
        let open = Task::done(Message::NewLayerShell {
            settings: full_layer(output, "tatami-launcher"),
            id: launcher.window,
        });
        self.launcher = Some(launcher);
        Task::batch([close, open])
    }

    fn update_launcher(&mut self, window: Id, message: launcher::Message) -> Task<Message> {
        let launcher = self.launcher.as_mut();
        let Some(launcher) = launcher.filter(|launcher| launcher.window == window) else {
            return Task::none();
        };
        let outcome = launcher.update(message);
        let requests = Task::batch(outcome.requests.into_iter().map(send));
        if outcome.close {
            self.launcher = None;
            return Task::batch([iced::window::close(window), requests]);
        }
        let focus = match outcome.focus {
            // A new text replaces the old name of a workspace.
            true => iced::widget::operation::focus(launcher::SEARCH)
                .chain(iced::widget::operation::select_all(launcher::SEARCH)),
            false => Task::none(),
        };
        let scroll = outcome.scroll.map_or_else(Task::none, |y| {
            let offset = iced::widget::operation::AbsoluteOffset { x: 0.0, y };
            iced::widget::operation::scroll_to(launcher::LIST, offset)
        });
        Task::batch([focus, scroll])
    }

    fn open_clipboard(&mut self, data: ipc::Clipboard) -> Task<Message> {
        let close = self.close_all();
        self.load_theme();
        let window = Id::unique();
        let mut clipboard = Clipboard::new(window, data.clips);
        let previews = load_previews(window, clipboard.missing_previews());
        self.clipboard = Some(clipboard);
        let open = Task::done(Message::NewLayerShell {
            settings: full_layer(data.output, "tatami-clipboard"),
            id: window,
        });
        Task::batch([close, open, previews])
    }

    fn update_clipboard(&mut self, window: Id, message: clipboard::Message) -> Task<Message> {
        let clipboard = self.clipboard.as_mut();
        let Some(clipboard) = clipboard.filter(|clipboard| clipboard.window == window) else {
            return Task::none();
        };
        let outcome = clipboard.update(message);
        let request = outcome.request.map_or_else(Task::none, send);
        if outcome.close {
            self.clipboard = None;
            return Task::batch([iced::window::close(window), request]);
        }
        let scroll = outcome.scroll.map_or_else(Task::none, |y| {
            let offset = iced::widget::operation::AbsoluteOffset { x: 0.0, y };
            iced::widget::operation::scroll_to(clipboard::LIST, offset)
        });
        Task::batch([request, scroll, load_previews(window, outcome.load)])
    }

    fn open_launchpad(&mut self, data: ipc::Launchpad) -> Task<Message> {
        self.load_theme();
        let window = Id::unique();
        let settings = NewLayerShellSettings {
            size: LayerSize::FILL,
            layer: Layer::Overlay,
            anchor: Anchor::all(),
            // Cover the bar.
            exclusive_zone: Some(-1),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            output_option: data
                .output
                .clone()
                .map_or(OutputOption::Active, OutputOption::OutputName),
            namespace: Some("tatami-launchpad".into()),
            blur_option: BlurOption::FullRegion,
            ..Default::default()
        };
        self.launchpad = Some(Launchpad::new(window, data));
        let close = self
            .osd
            .take()
            .map_or_else(Task::none, |osd| iced::window::close(osd.window));
        let open = Task::done(Message::NewLayerShell {
            settings,
            id: window,
        });
        Task::batch([close, open])
    }

    fn update_launchpad(&mut self, window: Id, message: launchpad::Message) -> Task<Message> {
        let Some(launchpad) = self
            .launchpad
            .as_mut()
            .filter(|launchpad| launchpad.window == window)
        else {
            return Task::none();
        };
        let outcome = launchpad.update(message);
        let request = outcome.request.map_or_else(Task::none, send);
        if outcome.close {
            self.launchpad = None;
            return Task::batch([iced::window::close(window), request]);
        }
        let focus = outcome
            .focus
            .map_or_else(Task::none, iced::widget::operation::focus);
        let timer = outcome.edge_timer.map_or_else(Task::none, |count| {
            Task::perform(tokio::time::sleep(launchpad::EDGE_DELAY), move |()| {
                Message::Launchpad(window, launchpad::Message::Edge(count))
            })
        });
        Task::batch([request, focus, timer])
    }

    /// Closes the panel if it shows this first page. If not, opens a panel with the page.
    fn toggle_panel(&mut self, output: Option<String>, first: Page) -> Task<Message> {
        let was_open = self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.first == first);
        let close = self.close_all();
        if was_open {
            return close;
        }
        self.load_theme();
        let window = Id::unique();
        let mut panel = Panel::new(window, first);
        panel.load_covers(&self.system);
        self.panel = Some(panel);
        let open = Task::done(Message::NewLayerShell {
            settings: full_layer(output, "tatami-panel"),
            id: window,
        });
        Task::batch([close, open])
    }

    fn close_panel(&mut self) -> Task<Message> {
        self.panel.take().map_or_else(Task::none, |panel| {
            Task::batch([iced::window::close(panel.window), stop(&panel)])
        })
    }

    fn update_panel(&mut self, window: Id, message: panel::Message) -> Task<Message> {
        let panel = self.panel.as_mut().filter(|panel| panel.window == window);
        let Some(panel) = panel else {
            // The user closed the panel before the system answered.
            return match message {
                panel::Message::Reply(_, Err(error)) => self.show(Osd {
                    kind: OsdKind::Error,
                    title: error,
                    detail: None,
                    output: None,
                }),
                _ => Task::none(),
            };
        };
        let old = panel.page;
        let outcome = panel.update(message, &self.system);
        let mut tasks = Vec::new();
        if panel.page != old {
            let top = iced::widget::operation::RelativeOffset { x: 0.0, y: 0.0 };
            tasks.push(iced::widget::operation::snap_to(panel_view::LIST, top));
        }
        if let Some(key) = &outcome.focus {
            let id = panel_view::input_id(key);
            tasks.push(iced::widget::operation::focus(id));
            if let Some(y) = panel.scroll_position(&self.system) {
                let offset = iced::widget::operation::RelativeOffset { x: 0.0, y };
                tasks.push(iced::widget::operation::snap_to(panel_view::LIST, offset));
            }
        }
        // Close the panel first. A control can need the screen below it.
        if outcome.close {
            tasks.push(self.close_panel());
        }
        let controls = outcome.controls.into_iter();
        tasks.extend(controls.map(|(key, control)| run_control(window, key, control)));
        Task::batch(tasks)
    }

    /// The outputs that must have a bar.
    fn bar_outputs(&self) -> Vec<String> {
        bar_outputs(&self.bars, &self.system.projection)
    }

    /// Closes the bars that are not necessary, and plans to open the new ones.
    fn update_bars(&mut self) -> Task<Message> {
        let outputs = self.bar_outputs();
        let mut tasks = Vec::new();
        self.bar_windows.retain(|(window, output)| {
            let is_necessary = outputs.contains(output);
            if !is_necessary {
                tasks.push(iced::window::close(*window));
            }
            is_necessary
        });
        if self.bar_windows.len() < outputs.len() {
            // The surface goes to a wrong output if the shell does not know the name yet.
            tasks.push(Task::perform(tokio::time::sleep(OUTPUT_DELAY), |()| {
                Message::OpenBars
            }));
        }
        Task::batch(tasks)
    }

    fn load_config(&mut self) {
        let config = std::env::home_dir().map(|home| Config::load(&home));
        let config = config.unwrap_or_default();
        self.tray_pinned = config.tray_pinned;
        self.bar_font = font(config.bar_font, self.bar_font);
    }

    fn open_bars(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        for output in self.bar_outputs() {
            if self.bar_windows.iter().any(|(_, name)| *name == output) {
                continue;
            }
            let window = Id::unique();
            let settings = NewLayerShellSettings {
                size: LayerSize::fill_width(bar::HEIGHT),
                layer: Layer::Top,
                anchor: Anchor::Top | Anchor::Left | Anchor::Right,
                exclusive_zone: Some(bar::HEIGHT as i32),
                keyboard_interactivity: KeyboardInteractivity::None,
                output_option: OutputOption::OutputName(output.clone()),
                namespace: Some("tatami-bar".into()),
                blur_option: BlurOption::FullRegion,
                ..Default::default()
            };
            self.bar_windows.push((window, output));
            tasks.push(Task::done(Message::NewLayerShell {
                settings,
                id: window,
            }));
        }
        Task::batch(tasks)
    }

    fn update_bar(&mut self, window: Id, message: bar::Message) -> Task<Message> {
        let mut bars = self.bar_windows.iter();
        let output = bars.find(|(id, _)| *id == window);
        let Some(output) = output.map(|(_, output)| output.clone()) else {
            return Task::none();
        };
        match message {
            bar::Message::Open(page) => self.toggle_panel(Some(output), page),
            bar::Message::Enter(part) => {
                self.hovered = Some((window, part));
                Task::none()
            }
            bar::Message::Leave(part) => {
                // The mouse can enter the next part before it leaves this part.
                self.hovered.take_if(|hovered| *hovered == (window, part));
                Task::none()
            }
            bar::Message::Focus(id) => {
                let close = self.close_all();
                Task::batch([close, send(Request::FocusWindow(id))])
            }
            bar::Message::Agent(agent, action) => {
                let close = self.close_all();
                Task::batch([close, send(Request::Agent { agent, action })])
            }
            bar::Message::StopShare(session) => send(Request::StopShare(session)),
            bar::Message::StopRecording => send(Request::Control(Control::StopRecording)),
            bar::Message::Press => self.close_all(),
            bar::Message::Tray(click, item) => {
                let close = self.close_panel();
                // A second click on the icon closes its menu.
                let menu = self.system.tray.menu.as_ref();
                let is_open = menu.is_some_and(|menu| menu.item == item);
                self.menu_place = Some((output, CURSOR.lock().unwrap().x));
                self.menu_bar = Some(window);
                let action = match click {
                    bar::Click::Middle => TrayControl::Secondary(item),
                    _ if is_open => TrayControl::CloseMenu,
                    bar::Click::Left => TrayControl::Activate(item),
                    bar::Click::Right => TrayControl::OpenMenu(item),
                };
                Task::batch([close, control(Control::Tray(action))])
            }
            bar::Message::Scroll(item, delta) => {
                // Some apps expect 120 for each step of the wheel.
                let (x, y) = match delta {
                    mouse::ScrollDelta::Lines { x, y } => (x * 120.0, y * 120.0),
                    mouse::ScrollDelta::Pixels { x, y } => (x * 8.0, y * 8.0),
                };
                let mut tasks = Vec::new();
                for (sum, new, horizontal) in [
                    (&mut self.scrolled.0, x, true),
                    (&mut self.scrolled.1, y, false),
                ] {
                    *sum += new;
                    let steps = (*sum / 120.0).trunc();
                    *sum -= steps * 120.0;
                    if steps != 0.0 {
                        tasks.push(control(Control::Tray(TrayControl::Scroll {
                            item: item.clone(),
                            delta: steps as i32 * 120,
                            horizontal,
                        })));
                    }
                }
                Task::batch(tasks)
            }
        }
    }

    /// Opens or closes the window of the tray menu. The core decides whether a menu is open.
    fn show_menu(&mut self) -> Task<Message> {
        match (&self.system.tray.menu, &self.menu) {
            (None, Some(menu)) => {
                let close = iced::window::close(menu.window);
                self.menu = None;
                close
            }
            (Some(_), None) => {
                let Some((output, x)) = self.menu_place.take() else {
                    // The menu is from a shell that does not run now.
                    return control(Control::Tray(TrayControl::CloseMenu));
                };
                let window = Id::unique();
                self.menu = Some(Menu::new(window, x));
                Task::done(Message::NewLayerShell {
                    settings: full_layer(Some(output), "tatami-menu"),
                    id: window,
                })
            }
            _ => Task::none(),
        }
    }

    fn close_menu(&mut self) -> Task<Message> {
        self.menu_place = None;
        self.menu.take().map_or_else(Task::none, |menu| {
            Task::batch([
                iced::window::close(menu.window),
                control(Control::Tray(TrayControl::CloseMenu)),
            ])
        })
    }

    fn update_menu(&mut self, window: Id, message: menu::Message) -> Task<Message> {
        let menu = self.menu.as_mut().filter(|menu| menu.window == window);
        let Some((menu, content)) = menu.zip(self.system.tray.menu.as_ref()) else {
            return Task::none();
        };
        let outcome = menu.update(message, content);
        let scroll = outcome.scroll.map_or_else(Task::none, |(level, y)| {
            let offset = iced::widget::operation::RelativeOffset { x: 0.0, y };
            iced::widget::operation::snap_to(menu::list_id(level), offset)
        });
        match outcome.control {
            Some(TrayControl::CloseMenu) => self.close_menu(),
            Some(action) => Task::batch([scroll, control(Control::Tray(action))]),
            None => scroll,
        }
    }

    fn update_popup(&mut self, message: popups::Message) -> Task<Message> {
        let action = match message {
            popups::Message::Click(id) => {
                self.popups.hide(id);
                let item = self.system.notifications.get(id);
                match item.is_some_and(|item| item.has_default()) {
                    true => NotificationControl::Invoke {
                        id,
                        key: "default".into(),
                    },
                    false => NotificationControl::Read(id),
                }
            }
            popups::Message::Close(id) => NotificationControl::Close(id),
            popups::Message::Invoke(id, key) => NotificationControl::Invoke { id, key },
        };
        control(Control::Notification(action))
    }

    /// Opens, resizes, or closes the window with the popups.
    fn update_popups(&mut self) -> Task<Message> {
        let page = self.panel.as_ref().map(|panel| panel.page);
        if page == Some(Page::Notifications) {
            // The list already shows them.
            self.popups.clear();
        }
        // The Launchpad covers the screen. Its background is also the background of the popups.
        let height = match self.launchpad {
            Some(_) => None,
            None => self.popups.height(&self.system.notifications),
        };
        match (self.popup_window, height) {
            (Some((_, old)), Some(new)) if old == new => Task::none(),
            (Some((window, _)), Some(new)) => {
                self.popup_window = Some((window, new));
                Task::done(Message::LayoutChange {
                    id: window,
                    anchor: Anchor::Top | Anchor::Right,
                    size: LayerSize::px(popups::WIDTH, new),
                })
            }
            (Some((window, _)), None) => {
                self.popup_window = None;
                iced::window::close(window)
            }
            (None, Some(height)) => {
                let window = Id::unique();
                self.popup_window = Some((window, height));
                let settings = NewLayerShellSettings {
                    size: LayerSize::px(popups::WIDTH, height),
                    layer: Layer::Overlay,
                    anchor: Anchor::Top | Anchor::Right,
                    exclusive_zone: Some(0),
                    margin: Some(Margin {
                        top: 8,
                        right: 8,
                        ..Default::default()
                    }),
                    keyboard_interactivity: KeyboardInteractivity::None,
                    output_option: OutputOption::Active,
                    namespace: Some("tatami-notifications".into()),
                    blur_option: BlurOption::FullRegion,
                    ..Default::default()
                };
                Task::done(Message::NewLayerShell {
                    settings,
                    id: window,
                })
            }
            (None, None) => Task::none(),
        }
    }

    /// A list with a new order loses the state of its text inputs, and so also the keyboard.
    fn keep_focus(&self) -> Task<Message> {
        let input = self.panel.as_ref().and_then(Panel::focused_input);
        let Some(id) = input.map(panel_view::input_id) else {
            return Task::none();
        };
        iced::widget::operation::is_focused(id).then(move |is_focused| match is_focused {
            true => Task::none(),
            false => iced::widget::operation::focus(id),
        })
    }

    /// Shows or removes the black surface.
    fn update_black(&mut self) -> Task<Message> {
        let projection = &self.system.projection;
        let output = projection.display.as_ref().map(|display| &display.output);
        let output = output.filter(|_| projection.black);
        if self.black.as_ref().map(|(_, output)| output) == output {
            return Task::none();
        }
        let output = output.cloned();
        let close = self
            .black
            .take()
            .map_or_else(Task::none, |(window, _)| iced::window::close(window));
        let Some(output) = output else {
            return close;
        };
        let window = Id::unique();
        let settings = NewLayerShellSettings {
            size: LayerSize::FILL,
            layer: Layer::Overlay,
            anchor: Anchor::all(),
            exclusive_zone: Some(-1),
            keyboard_interactivity: KeyboardInteractivity::None,
            output_option: OutputOption::OutputName(output.clone()),
            events_transparent: true,
            namespace: Some("tatami-black".into()),
            ..Default::default()
        };
        self.black = Some((window, output));
        let open = Task::done(Message::NewLayerShell {
            settings,
            id: window,
        });
        Task::batch([close, open])
    }

    fn show(&mut self, content: Osd) -> Task<Message> {
        self.load_theme();
        self.count += 1;
        let count = self.count;
        let duration = match content.kind {
            OsdKind::Info => Duration::from_millis(1200),
            OsdKind::Level(_) => Duration::from_millis(1500),
            OsdKind::Error => Duration::from_secs(4),
        };
        let timer = Task::perform(tokio::time::sleep(duration), move |()| {
            Message::Expired(count)
        });

        match &mut self.osd {
            Some(osd) if osd.content.output == content.output => {
                osd.content = content;
                timer
            }
            osd => {
                let close = osd
                    .take()
                    .map_or_else(Task::none, |osd| iced::window::close(osd.window));
                let window = Id::unique();
                let open = Task::done(Message::NewLayerShell {
                    settings: layer(content.output.clone()),
                    id: window,
                });
                *osd = Some(OpenOsd { window, content });
                Task::batch([close, open, timer])
            }
        }
    }

    fn view(&self, window: Id) -> Element<'_, Message> {
        if let Some(launchpad) = &self.launchpad
            && launchpad.window == window
        {
            return view::view(launchpad, self.theme)
                .map(move |message| Message::Launchpad(window, message));
        }
        if let Some(question) = &self.question
            && question.window == window
        {
            return question.view(self.theme, Message::Answer);
        }
        if let Some(dialog) = &self.dialog
            && dialog.window == window
        {
            let Some(question) = &self.system.authentication else {
                return column![].into();
            };
            return dialog
                .view(question, self.theme)
                .map(move |message| Message::Dialog(window, message));
        }
        let mut choosers = self.choosers.iter();
        if let Some(chooser) = choosers.find(|chooser| chooser.window == window) {
            return chooser
                .view(self.theme)
                .map(move |message| Message::Chooser(window, message));
        }
        if let Some(launcher) = &self.launcher
            && launcher.window == window
        {
            return launcher
                .view(self.theme)
                .map(move |message| Message::Launcher(window, message));
        }
        if let Some(clipboard) = &self.clipboard
            && clipboard.window == window
        {
            return clipboard
                .view(self.theme)
                .map(move |message| Message::Clipboard(window, message));
        }
        if let Some(panel) = &self.panel
            && panel.window == window
        {
            return panel_view::view(panel, &self.system, self.theme)
                .map(move |message| Message::Panel(window, message));
        }
        if self
            .black
            .as_ref()
            .is_some_and(|(black, _)| *black == window)
        {
            return container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_| Color::BLACK.into())
                .into();
        }
        if let Some((_, output)) = self.bar_windows.iter().find(|(id, _)| *id == window) {
            let Some(bar) = self.bars.iter().find(|bar| bar.output == *output) else {
                return column![].into();
            };
            let options = bar::Options {
                pinned: &self.tray_pinned,
                battery_open: self.hovered == Some((window, bar::Part::Battery)),
                tray_open: self.hovered == Some((window, bar::Part::Tray))
                    || self.menu.is_some() && self.menu_bar == Some(window),
            };
            let look = bar::Look {
                theme: self.theme,
                font: self.bar_font,
            };
            return bar::view(bar, &self.system, options, look)
                .map(move |message| Message::Bar(window, message));
        }
        if let Some(menu) = &self.menu
            && menu.window == window
            && let Some(content) = &self.system.tray.menu
        {
            return menu
                .view(content, self.theme)
                .map(move |message| Message::Menu(window, message));
        }
        if self.popup_window.is_some_and(|(id, _)| id == window) {
            let popups = self.popups.view(&self.system.notifications, self.theme);
            return popups.map(Message::Popup);
        }
        match (&self.osd, &self.warm_up) {
            (Some(osd), _) if osd.window == window => view_osd(&osd.content, self.theme),
            (_, Some(osd)) if osd.window == window => view_osd(&osd.content, Theme::INVISIBLE),
            _ => column![].into(),
        }
    }
}

/// A new display shows only the wallpaper, until the user selects a mode.
fn bar_outputs(bars: &Bars, projection: &Projection) -> Vec<String> {
    let new_display = projection.display.as_ref();
    let new_display = new_display.filter(|_| projection.mode.is_none());
    let outputs = bars.iter().map(|bar| &bar.output);
    outputs
        .filter(|output| new_display.is_none_or(|display| display.output != **output))
        .cloned()
        .collect()
}

fn view_level<'a>(level: Level, theme: Theme) -> Element<'a, Message> {
    let percent = level.percent.min(100);
    let color = if level.muted {
        theme.label.scale_alpha(0.4)
    } else {
        theme.accent
    };
    let rail = progress_bar(0.0..=100.0, f32::from(percent))
        .length(220)
        .girth(6)
        .style(move |_| progress_bar::Style {
            background: theme.label.scale_alpha(0.16).into(),
            bar: color.into(),
            border: Border {
                radius: 3.0.into(),
                ..Default::default()
            },
        });
    let label = if level.muted {
        "Muted".to_owned()
    } else {
        format!("{} %", level.percent)
    };
    row![rail, text(label).size(16).width(56)]
        .spacing(12)
        .align_y(iced::Alignment::Center)
        .into()
}

/// Gets the font with this name. Each name uses memory until the shell stops, so the function
/// keeps the font that already has this name.
fn font(name: Option<String>, old: Font) -> Font {
    match (name, old.family) {
        (None, _) => Font::DEFAULT,
        (Some(name), font::Family::Name(old_name)) if name == old_name => old,
        (Some(name), _) => Font::with_name(name.leak()),
    }
}

/// Sends a control to the core, and shows an error in the OSD.
fn control(control: Control) -> Task<Message> {
    let call = tokio::task::spawn_blocking(move || ipc::call(&Request::Control(control)));
    Task::perform(call, |result| match result {
        Ok(Err(error)) => Message::Core(Event::Osd(Osd {
            kind: OsdKind::Error,
            title: format!("{error:#}"),
            detail: None,
            output: None,
        })),
        _ => Message::Sent,
    })
}

/// Sends a request to the core. The core shows its errors in the OSD.
fn send(request: Request) -> Task<Message> {
    let call = tokio::task::spawn_blocking(move || ipc::call(&request));
    Task::perform(call, |result| {
        if let Ok(Err(error)) = result {
            tracing::warn!("{error:#}");
        }
        Message::Sent
    })
}

/// Sends a control to the core. With a key, the panel gets the answer.
fn run_control(window: Id, key: Option<panel::Key>, control: Control) -> Task<Message> {
    let call = tokio::task::spawn_blocking(move || ipc::call(&Request::Control(control)));
    Task::perform(call, move |result| {
        let result = match result {
            Ok(result) => result.map_err(|error| format!("{error:#}")),
            Err(error) => Err(error.to_string()),
        };
        match (&key, result) {
            (Some(key), result) => {
                Message::Panel(window, panel::Message::Reply(key.clone(), result))
            }
            (None, Err(error)) => {
                tracing::debug!("{error}");
                Message::Sent
            }
            (None, Ok(())) => Message::Sent,
        }
    })
}

/// Ends the work that is only necessary for an open panel.
fn stop(panel: &Panel) -> Task<Message> {
    panel.closing().map_or_else(Task::none, |control| {
        run_control(panel.window, None, control)
    })
}

/// The panel handles the keys directly. The text inputs also get these events.
fn panel_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            Some(Message::Panel(window, panel::Message::Key(key, modifiers)))
        }
        _ => None,
    }
}

fn menu_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => {
            Some(Message::Menu(window, menu::Message::Key(key)))
        }
        _ => None,
    }
}

/// The launcher handles the keys and the movement of the mouse directly. The search field also gets
/// these events.
fn launcher_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    use launcher::Message as Input;
    let input = match event {
        iced::Event::Window(
            iced::window::Event::Opened { size, .. } | iced::window::Event::Resized(size),
        ) => Input::Opened(size),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            Input::Key(key, modifiers)
        }
        iced::Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => Input::KeyReleased(key),
        iced::Event::Mouse(mouse::Event::CursorMoved { position }) => Input::Moved(position),
        _ => return None,
    };
    Some(Message::Launcher(window, input))
}

/// The clipboard handles the keys directly. The search field also gets these events.
fn clipboard_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::Opened { .. }) => {
            Some(Message::ClipboardOpened(window))
        }
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            let key = clipboard::Message::Key(key, modifiers);
            Some(Message::Clipboard(window, key))
        }
        _ => None,
    }
}

fn dialog_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::Opened { .. }) => {
            Some(Message::DialogOpened(window))
        }
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(key),
            ..
        }) => Some(Message::Dialog(window, authentication::Message::Key(key))),
        _ => None,
    }
}

/// The file chooser handles the keys directly. Its text inputs also get these events.
fn chooser_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    use chooser::Message as Input;
    let input = match event {
        iced::Event::Window(iced::window::Event::Opened { .. }) => {
            return Some(Message::ChooserOpened(window));
        }
        iced::Event::Window(iced::window::Event::Resized(size)) => Input::Resized(size),
        iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
            Input::Modifiers(modifiers)
        }
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat,
            ..
        }) => Input::Key {
            key,
            modifiers,
            repeat,
        },
        _ => return None,
    };
    Some(Message::Chooser(window, input))
}

/// Does the work that the file chooser wants.
fn run_chooser(chooser: &Chooser, outcome: chooser::Outcome) -> Task<Message> {
    use iced::widget::operation;
    let window = chooser.window;
    let load = outcome.load.map(|(number, folder)| {
        let list = tokio::task::spawn_blocking(move || files::list(&folder));
        Task::perform(list, move |result| {
            let result = match result {
                Ok(result) => result.map_err(|error| format!("{error:#}")),
                Err(error) => Err(error.to_string()),
            };
            Message::Chooser(window, chooser::Message::Loaded(number, result))
        })
    });
    let previews = outcome.previews.into_iter().map(|path| {
        let file = path.clone();
        let preview = tokio::task::spawn_blocking(move || chooser::preview(&file));
        Task::perform(preview, move |preview| {
            let preview = preview.ok().flatten();
            Message::Chooser(window, chooser::Message::Preview(path.clone(), preview))
        })
    });
    let previews = Task::batch(previews);
    let scroll = outcome.scroll.map(|y| {
        let offset = operation::AbsoluteOffset { x: 0.0, y };
        operation::scroll_to(chooser.list_id(), offset)
    });
    let focus = outcome.focus.map(operation::focus);
    let select = outcome
        .select
        .map(|end| operation::select_range(chooser.input_id(), 0, end));
    let control = outcome
        .control
        .map(|control| send(Request::Control(Control::Files(control))));
    let tasks = [load, scroll, control].into_iter().flatten();
    // A text input must have the keys before a part of its text can be selected.
    let input = focus
        .into_iter()
        .chain(select)
        .fold(Task::none(), Task::chain);
    Task::batch(tasks.chain([previews, input]))
}

fn load_previews(window: Id, clips: Vec<u64>) -> Task<Message> {
    Task::batch(clips.into_iter().map(|id| {
        let preview = tokio::task::spawn_blocking(move || clipboard::preview(id));
        Task::perform(preview, move |preview| {
            let preview = preview.ok().and_then(Result::ok);
            Message::Clipboard(window, clipboard::Message::Preview(id, preview))
        })
    }))
}

/// Saves the position of the mouse.
fn cursor(event: iced::Event, _: iced::event::Status, _: Id) -> Option<Message> {
    if let iced::Event::Mouse(mouse::Event::CursorMoved { position }) = event {
        *CURSOR.lock().unwrap() = position;
    }
    None
}

/// The Launchpad handles the keys and the mouse directly. The text input also gets these events.
fn launchpad_input(event: iced::Event, _: iced::event::Status, window: Id) -> Option<Message> {
    use launchpad::Message as Input;
    let input = match event {
        iced::Event::Window(
            iced::window::Event::Opened { size, .. } | iced::window::Event::Resized(size),
        ) => Input::Opened(size),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            Input::Key(key, modifiers)
        }
        iced::Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => Input::KeyReleased(key),
        iced::Event::Mouse(mouse::Event::CursorMoved { position }) => Input::Moved(position),
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => Input::Pressed,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Input::Released,
        iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => Input::Scrolled(delta),
        _ => return None,
    };
    Some(Message::Launchpad(window, input))
}

/// A window with the full size, so that a click outside its content closes it.
fn full_layer(output: Option<String>, name: &str) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::FILL,
        layer: Layer::Overlay,
        anchor: Anchor::all(),
        exclusive_zone: Some(0),
        keyboard_interactivity: KeyboardInteractivity::Exclusive,
        output_option: output.map_or(OutputOption::Active, OutputOption::OutputName),
        namespace: Some(name.into()),
        blur_option: BlurOption::FullRegion,
        ..Default::default()
    }
}

fn layer(output: Option<String>) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::px(OSD_WIDTH, OSD_HEIGHT),
        layer: Layer::Overlay,
        anchor: Anchor::Top,
        // Stay below the bar.
        exclusive_zone: Some(0),
        margin: Some(Margin {
            top: 24,
            ..Default::default()
        }),
        keyboard_interactivity: KeyboardInteractivity::None,
        output_option: output.map_or(OutputOption::Active, OutputOption::OutputName),
        events_transparent: true,
        namespace: Some("tatami-osd".into()),
        blur_option: BlurOption::FullRegion,
    }
}

fn view_osd(osd: &Osd, theme: Theme) -> Element<'_, Message> {
    let (size, accent) = match osd.kind {
        OsdKind::Info => (26, theme.accent),
        OsdKind::Level(_) => (18, theme.accent),
        OsdKind::Error => (16, theme.red),
    };
    let title = text(&osd.title).size(size).font(BOLD).color(accent);
    let detail = osd
        .detail
        .as_ref()
        .map(|detail| row![text("·").size(size), text(detail).size(size)].spacing(12));

    let level = match osd.kind {
        OsdKind::Level(level) => Some(view_level(level, theme)),
        _ => None,
    };

    let card = container(
        row![title]
            .push(detail)
            .push(level)
            .spacing(12)
            .align_y(iced::Alignment::Center),
    )
    .padding([16, 28])
    .style(move |_| container::Style {
        text_color: Some(theme.label),
        background: Some(theme.glass.into()),
        border: Border {
            color: theme.rim,
            width: 1.0,
            radius: 20.0.into(),
        },
        ..Default::default()
    });
    container(card).center_x(Length::Fill).into()
}

/// The events of the core. Connects again if the core restarts.
fn events() -> impl Stream<Item = Event> {
    iced::stream::channel(16, async |mut sender: Sender<Event>| {
        loop {
            if let Err(error) = forward_events(&mut sender).await {
                tracing::debug!("no connection to the core: {error:#}");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}

async fn forward_events(sender: &mut Sender<Event>) -> Result<()> {
    let mut stream = BufReader::new(UnixStream::connect(ipc::socket_path()?).await?);
    let mut line = serde_json::to_string(&Request::Subscribe)?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await?;
    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 {
            bail!("the core closed the connection");
        }
        sender.send(serde_json::from_str(&line)?).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::Bar;
    use crate::projection::{Display, Mode};

    #[test]
    fn a_new_display_has_no_bar() {
        let bar = |output: &str| Bar {
            output: output.into(),
            workspace: None,
            agents: Vec::new(),
            waiting: Vec::new(),
            shares: Vec::new(),
        };
        let bars = vec![bar("HDMI-A-1"), bar("eDP-1")];
        let mut projection = Projection::default();
        assert_eq!(bar_outputs(&bars, &projection).len(), 2);
        projection.display = Some(Display {
            output: "HDMI-A-1".into(),
            name: "Projector".into(),
            resolutions: Vec::new(),
            resolution: None,
            scale: None,
            area: None,
        });
        // The menu is on the laptop screen.
        projection.ask_on = Some("eDP-1".into());
        assert_eq!(bar_outputs(&bars, &projection), ["eDP-1"]);
        projection.mode = Some(Mode::Extend);
        assert_eq!(bar_outputs(&bars, &projection).len(), 2);
    }
}
