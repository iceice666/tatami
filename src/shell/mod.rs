//! The process that draws. It holds no state that the user can lose, so it can restart at any time.

mod envrc;
mod geometry;
mod launchpad;
mod search;
mod view;

use std::time::Duration;

use anyhow::{Result, bail};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::widget::{column, container, row, text};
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
use self::view::BOLD;
use crate::ipc::{self, Event, Osd, OsdKind, Request};
use crate::theme::Theme;

const OSD_WIDTH: u32 = 720;
const OSD_HEIGHT: u32 = 160;

pub fn run() -> Result<()> {
    iced_exwlshell::daemon(Shell::new, "tatami", Shell::update, Shell::view)
        .layer_settings(LayerShellSettings {
            start_mode: StartMode::Background,
            ..Default::default()
        })
        .subscription(|_| {
            Subscription::batch([
                Subscription::run(events).map(Message::Core),
                iced::window::close_events().map(Message::Closed),
                iced::event::listen_with(launchpad_input),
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
            kind: OsdKind::Workspace,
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
                None => self.open_launchpad(data),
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
                Task::none()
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

    fn show(&mut self, content: Osd) -> Task<Message> {
        self.theme = Theme::load();
        self.count += 1;
        let count = self.count;
        let duration = match content.kind {
            OsdKind::Workspace => Duration::from_millis(1200),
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
        OsdKind::Workspace => (26, theme.primary),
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
