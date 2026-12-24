//! The process that draws. It holds no state that the user can lose, so it can restart at any time.

use std::time::Duration;

use anyhow::{Result, bail};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::widget::{column, container, row, text};
use iced::window::Id;
use iced::{Border, Color, Element, Font, Length, Subscription, Task, font};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption,
};
use iced_exwlshell::settings::{LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::ipc::{self, Event, Osd, OsdKind, Request};
use crate::theme::Theme;

const OSD_WIDTH: u32 = 720;
const OSD_HEIGHT: u32 = 160;

pub fn run() -> Result<()> {
    // The shell has no text input, so it does not need the clipboard thread.
    iced_exwlshell::disable_clipboard();
    iced_exwlshell::daemon(Shell::new, "tatami", Shell::update, Shell::view)
        .layer_settings(LayerShellSettings {
            start_mode: StartMode::Background,
            ..Default::default()
        })
        .subscription(|_| {
            Subscription::batch([
                Subscription::run(events).map(Message::Core),
                iced::window::close_events().map(Message::Closed),
            ])
        })
        .style(|shell, _| iced::theme::Style {
            background_color: Color::TRANSPARENT,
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
                Task::none()
            }
            _ => Task::none(),
        }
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
        match (&self.osd, &self.warm_up) {
            (Some(osd), _) if osd.window == window => view_osd(&osd.content, self.theme),
            (_, Some(osd)) if osd.window == window => view_osd(&osd.content, Theme::INVISIBLE),
            _ => column![].into(),
        }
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
        ..Default::default()
    }
}

fn view_osd(osd: &Osd, theme: Theme) -> Element<'_, Message> {
    let bold = Font {
        weight: font::Weight::Bold,
        ..Font::DEFAULT
    };
    let (size, accent) = match osd.kind {
        OsdKind::Workspace => (26, theme.primary),
        OsdKind::Error => (16, theme.error),
    };
    let title = text(&osd.title).size(size).font(bold).color(accent);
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
