//! The process that draws. It holds no state that the user can lose, so it can restart at any time.

mod envrc;
mod geometry;
mod icons;
mod launchpad;
mod panel;
mod panel_view;
mod search;
mod view;

use std::time::Duration;

use anyhow::{Result, bail};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::widget::{Space, column, container, row, text};
use iced::window::Id;
use iced::{Border, Color, Element, Length, Subscription, Task, keyboard, mouse};
use iced_exwlshell::reexport::{
    Anchor, BlurOption, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings,
    OutputOption,
};
use iced_exwlshell::settings::{LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use self::envrc::Question;
use self::launchpad::Launchpad;
use self::panel::Panel;
use self::view::BOLD;
use crate::ipc::{self, Event, Osd, OsdKind, Request};
use crate::system::{Control, System};
use crate::theme::Theme;

const OSD_WIDTH: u32 = 720;
const OSD_HEIGHT: u32 = 160;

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
                iced::event::listen_with(panel_input),
                tick,
            ])
        })
        .style(|shell, _| iced::theme::Style {
            // The runtime uses this color for the text of an input method on a light background.
            // This text is invisible if the color is transparent.
            background_color: match shell.launchpad {
                Some(_) => shell.theme.surface.scale_alpha(0.7),
                None => Color::TRANSPARENT,
            },
            text_color: shell.theme.text,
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
    warm_up: Option<OpenOsd>,
    launchpad: Option<Launchpad>,
    question: Option<Question>,
    system: Box<System>,
    /// The control center, or the menu for an external display.
    panel: Option<Panel>,
    /// The black surface on an external display, and the name of its output.
    black: Option<(Id, String)>,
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
    Panel(Id, panel::Message),
    /// One second passed.
    Tick,
    /// Whether direnv can load the file in the question.
    Answer(bool),
    Sent,
}

impl Shell {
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
        let shell = Self {
            warm_up: Some(OpenOsd { window, content }),
            ..Default::default()
        };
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
        match message {
            Message::Core(Event::Osd(osd)) => self.show(osd),
            Message::Core(Event::Launchpad(data)) => match self.launchpad.take() {
                Some(launchpad) => iced::window::close(launchpad.window),
                None => {
                    let close = self.close_panel();
                    Task::batch([close, self.open_launchpad(data)])
                }
            },
            Message::Core(Event::System(system)) => {
                let new_display = system.projection.ask_on.clone();
                let was_asked = self.system.projection.ask_on == new_display;
                self.system = system;
                if let Some(panel) = &mut self.panel {
                    panel.load_covers(&self.system);
                }
                let has_menu = self.panel.as_ref().is_some_and(|panel| panel.is_menu);
                let menu = if new_display.is_some() && !was_asked && !has_menu {
                    self.toggle_panel(new_display, true)
                } else {
                    Task::none()
                };
                Task::batch([self.keep_focus(), self.update_black(), menu])
            }
            Message::Core(Event::ControlCenter(output)) => self.toggle_panel(output, false),
            Message::Core(Event::Projection(output)) => self.toggle_panel(output, true),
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
                self.black.take_if(|(window, _)| *window == id);
                match self.panel.take_if(|panel| panel.window == id) {
                    Some(panel) => stop(&panel),
                    None => Task::none(),
                }
            }
            _ => Task::none(),
        }
    }

    fn open_launchpad(&mut self, data: ipc::Launchpad) -> Task<Message> {
        self.theme = Theme::load();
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

    /// Closes the panel if it is open. If not, opens the control center or the projection menu.
    fn toggle_panel(&mut self, output: Option<String>, is_menu: bool) -> Task<Message> {
        let was_open = self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.is_menu == is_menu);
        let close = self.close_panel();
        if was_open {
            return close;
        }
        self.theme = Theme::load();
        let launchpad = self.launchpad.take().map_or_else(Task::none, |launchpad| {
            iced::window::close(launchpad.window)
        });
        let window = Id::unique();
        let mut panel = Panel::new(window, is_menu);
        panel.load_covers(&self.system);
        self.panel = Some(panel);
        let settings = NewLayerShellSettings {
            // The surface has the full size, so that a click outside the panel closes it.
            size: LayerSize::FILL,
            layer: Layer::Overlay,
            anchor: Anchor::all(),
            exclusive_zone: Some(0),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            output_option: output.map_or(OutputOption::Active, OutputOption::OutputName),
            namespace: Some("tatami-panel".into()),
            ..Default::default()
        };
        let open = Task::done(Message::NewLayerShell {
            settings,
            id: window,
        });
        Task::batch([close, launchpad, open])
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
        let outcome = panel.update(message, &self.system);
        let mut tasks = Vec::new();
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
        self.theme = Theme::load();
        self.count += 1;
        let count = self.count;
        let duration = match content.kind {
            OsdKind::Info => Duration::from_millis(1200),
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
        match (&self.osd, &self.warm_up) {
            (Some(osd), _) if osd.window == window => view_osd(&osd.content, self.theme),
            (_, Some(osd)) if osd.window == window => view_osd(&osd.content, Theme::INVISIBLE),
            _ => column![].into(),
        }
    }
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
        iced::Event::Mouse(mouse::Event::CursorMoved { position }) => Input::Moved(position),
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => Input::Pressed,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Input::Released,
        iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => Input::Scrolled(delta),
        _ => return None,
    };
    Some(Message::Launchpad(window, input))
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
        ..Default::default()
    }
}

fn view_osd(osd: &Osd, theme: Theme) -> Element<'_, Message> {
    let (size, accent) = match osd.kind {
        OsdKind::Info => (26, theme.primary),
        OsdKind::Error => (16, theme.error),
    };
    let title = text(&osd.title).size(size).font(BOLD).color(accent);
    let detail = osd
        .detail
        .as_ref()
        .map(|detail| row![text("·").size(size), text(detail).size(size)].spacing(12));

    let card = container(
        row![title]
            .push(detail)
            .spacing(12)
            .align_y(iced::Alignment::Center),
    )
    .padding([16, 28])
    .style(move |_| container::Style {
        text_color: Some(theme.text),
        background: Some(theme.surface.scale_alpha(0.94).into()),
        border: Border {
            color: theme.outline.scale_alpha(0.34),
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
