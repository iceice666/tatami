//! The connection from the core to the compositor of Tatami: one JSON value in each line, on a Unix
//! socket.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::{AgentState, Command, Compositor, Output, Snapshot};

/// The compositor gives the path of its socket to all programs that it starts.
pub const SOCKET_ENV: &str = "TATAMI_COMPOSITOR";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// The compositor sends a `Snapshot` now, and one after each change.
    Watch,
    /// The compositor sends one `Reply<Vec<Output>>`.
    Outputs,
    /// The compositor sends one `Reply<()>`.
    Run(Command),
    /// Opens a screen for an agent. The compositor sends one `Reply<AgentScreen>`. Then the client
    /// can send any number of values of the type `AgentRequest`. The screen and its apps go away when
    /// the client closes the connection.
    Agent { name: String },
}

/// The screen of an agent. The positions on it are the same as in its screenshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentScreen {
    pub width: u16,
    pub height: u16,
    /// The name of the Wayland socket for the apps of the agent.
    pub socket: String,
    /// The address of the D-Bus session bus for these apps.
    pub bus: Option<String>,
}

/// What an agent does on its screen. The user has a different pointer and a different keyboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentRequest {
    /// The compositor sends one `Reply<()>`.
    Spawn {
        command: Vec<String>,
        directory: Option<PathBuf>,
    },
    /// The compositor sends one `Reply<()>`.
    Input(AgentInput),
    /// The compositor sends one `Reply<String>`: a PNG file as Base64. With an area, the picture has
    /// only this part of the screen, as large as possible.
    Screenshot { area: Option<Area> },
    /// The compositor sends one `Reply<(f64, f64)>`: the position of the pointer.
    Pointer,
    /// The compositor sends one `Reply<Vec<AgentWindow>>`.
    Windows,
    /// The compositor sends one `Reply<AgentStatus>`.
    Status,
    /// Asks the user to do something on this screen, or stops to ask. The compositor sends one
    /// `Reply<()>` immediately. The state changes when the user is ready.
    AskUser(Option<String>),
    /// Asks the user for a picture of one of their windows, for this reason. The compositor sends one
    /// `Reply<()>` immediately. The state changes when the user is ready.
    AskWindow(String),
    /// The compositor sends one `Reply<Option<String>>`: the picture from the user as a PNG file in
    /// Base64, or `None` if the user refused.
    TakeWindow,
    /// Shows this window, and gives it the focus. The compositor sends one `Reply<()>`.
    Focus(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub state: AgentState,
    /// How many times the user took the control. After that, the screen can be different.
    pub user_turns: u64,
}

/// A part of the screen of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentWindow {
    pub id: u64,
    pub title: Option<String>,
    pub app_id: Option<String>,
    /// `None` if other windows are in its place. An agent normally sees one large window.
    pub area: Option<Area>,
    /// The width of the shadow at the left edge and at the top edge. It is not a part of the area.
    pub shadow: (i32, i32),
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentInput {
    /// Moves the pointer to this position.
    Move {
        x: f64,
        y: f64,
    },
    Button {
        button: Button,
        pressed: bool,
    },
    /// Turns the wheel. The numbers are steps to the right and down.
    Scroll {
        x: f64,
        y: f64,
    },
    /// Presses these keys in this order, or releases them. The names are from XKB, for example `a`,
    /// `Return`, or `Control_L`.
    Keys {
        names: Vec<String>,
        pressed: bool,
    },
    /// Types this text. It can have characters that are not on the keyboard. It must be short,
    /// because an app has a limit for the number of events that wait.
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Middle,
    Right,
}

pub type Reply<T> = Result<T, String>;

pub struct Remote {
    socket: PathBuf,
}

impl Remote {
    /// `None` if this process runs in a different compositor.
    pub fn from_env() -> Option<Self> {
        let socket = std::env::var_os(SOCKET_ENV).filter(|path| !path.is_empty())?;
        Some(Self {
            socket: socket.into(),
        })
    }

    async fn request<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let mut stream = BufReader::new(UnixStream::connect(&self.socket).await?);
        stream.write_all(line(&request)?.as_bytes()).await?;
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let reply: Reply<T> = serde_json::from_str(&line)
            .context("the compositor closed the connection without an answer")?;
        reply.map_err(|message| anyhow!(message))
    }
}

/// The text of a value on the socket.
pub fn line(value: &impl Serialize) -> serde_json::Result<String> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(line)
}

impl Compositor for Remote {
    fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
        let stream = std::os::unix::net::UnixStream::connect(&self.socket);
        let stream = stream.with_context(|| {
            let path = self.socket.display();
            format!("cannot connect to the compositor at {path}")
        })?;
        stream.set_nonblocking(true)?;
        let mut stream = BufReader::new(UnixStream::from_std(stream)?);
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let result: Result<()> = async {
                stream.write_all(line(&Request::Watch)?.as_bytes()).await?;
                let mut lines = stream.lines();
                while let Some(line) = lines.next_line().await? {
                    if sender.send(serde_json::from_str(&line)?).is_err() {
                        break;
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                tracing::warn!("the connection to the compositor failed: {error:#}");
            }
        });
        Ok(receiver)
    }

    async fn run(&self, command: Command) -> Result<()> {
        self.request(Request::Run(command)).await
    }

    async fn outputs(&self) -> Result<Vec<Output>> {
        self.request(Request::Outputs).await
    }
}
