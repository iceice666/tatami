//! The interface between the core and the compositor.

pub mod niri;
pub mod remote;
pub mod tatami;
mod wl_mirror;

use std::future::Future;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
    pub agents: Vec<Agent>,
    pub shares: Vec<Share>,
}

/// An app that gets a stream of the screen or of a window, for example a video call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    /// The ID of the session. A session can have more than one stream.
    pub session: u64,
    /// `None` if the app gets a screen.
    pub window: Option<u64>,
}

/// An AI agent that uses apps on its own workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: u64,
    pub name: String,
    pub workspace: u64,
    pub state: AgentState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentState {
    #[default]
    Running,
    /// The user has the control.
    Paused,
    /// The agent asked the user to do this.
    Waiting(String),
    /// The agent asked for a picture of a window of the user, for this reason.
    WantsWindow(String),
}

impl AgentState {
    /// Whether the input of the user goes to the screen of the agent.
    pub fn user_has_control(&self) -> bool {
        matches!(self, Self::Paused | Self::Waiting(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentAction {
    /// Goes to the workspace of the agent.
    Show,
    /// Gives the control to the user.
    TakeControl,
    /// Gives the control back to the agent.
    Continue,
    /// Closes the apps of the agent.
    Stop,
    /// Gives the agent a picture of the focused window of the user.
    ShareWindow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: u64,
    /// The position on the output. It starts at 1.
    pub index: u8,
    pub name: Option<String>,
    pub output: Option<String>,
    /// Whether the output shows this workspace.
    pub active: bool,
    pub focused: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: u64,
    pub app_id: Option<String>,
    pub title: String,
    pub workspace: Option<u64>,
    pub focused: bool,
    pub floating: bool,
    /// Whether the window asks for attention.
    pub urgent: bool,
    /// The column, and the position in the column. Floating windows have none.
    pub column: Option<(usize, usize)>,
    /// The time of the last focus, on the monotonic clock.
    pub focused_at: Option<Duration>,
}

impl Snapshot {
    pub fn focused_workspace(&self) -> Option<&Workspace> {
        self.workspaces.iter().find(|workspace| workspace.focused)
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.windows.iter().find(|window| window.focused)
    }

    pub fn workspace_named(&self, name: &str) -> Option<&Workspace> {
        self.workspaces
            .iter()
            .find(|workspace| workspace.name.as_deref() == Some(name))
    }

    /// Whether the workspace has no windows.
    pub fn is_empty(&self, workspace: u64) -> bool {
        let mut windows = self.windows.iter();
        !windows.any(|window| window.workspace == Some(workspace))
    }
}

/// A connected screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    /// The name of the connector, for example `HDMI-A-1`.
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: Option<String>,
    pub enabled: bool,
    pub resolutions: Vec<Resolution>,
    pub resolution: Option<Resolution>,
    /// In percent.
    pub scale: Option<u32>,
    /// The place of an enabled output. A higher scale makes it smaller.
    pub area: Option<Region>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u16,
    pub height: u16,
    /// In millihertz.
    pub refresh: u32,
}

impl Output {
    /// Whether this is the screen of the laptop.
    pub fn is_laptop(&self) -> bool {
        is_laptop(&self.name)
    }
}

/// Whether the screen on this connector belongs to the laptop.
fn is_laptop(connector: &str) -> bool {
    let kinds = ["eDP", "LVDS", "DSI"];
    kinds.iter().any(|kind| connector.starts_with(kind))
}

/// The output `target` shows the picture of the output `source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub source: String,
    pub target: String,
    /// The part of the source that is visible. `None` means everything.
    pub region: Option<Region>,
    /// Whether the picture stays the same.
    pub frozen: bool,
}

/// A part of the screens, in the same coordinates as the positions of the outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl FromStr for Region {
    type Err = anyhow::Error;

    /// Reads the text that `slurp` prints, for example `10,20 300x400`.
    fn from_str(text: &str) -> Result<Self> {
        let parse = || {
            let (corner, size) = text.split_once(' ')?;
            let (x, y) = corner.split_once(',')?;
            let (width, height) = size.split_once('x')?;
            Some(Self {
                x: x.parse().ok()?,
                y: y.parse().ok()?,
                width: width.parse().ok().filter(|width| *width > 0)?,
                height: height.parse().ok().filter(|height| *height > 0)?,
            })
        };
        parse().with_context(|| format!("not a region: {text}"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    NameWorkspace {
        workspace: u64,
        name: String,
    },
    UnnameWorkspace(u64),
    FocusWorkspace(u64),
    /// Moves a window. The focus stays on the current workspace.
    MoveWindow {
        window: u64,
        workspace: u64,
    },
    FocusWindow(u64),
    /// Asks the window to close. The app can refuse, or ask the user.
    CloseWindow(u64),
    /// Sets the size of a floating window, as percentages of the output.
    ResizeWindow {
        window: u64,
        width: f64,
        height: f64,
    },
    /// Ends the session.
    Quit,
    CenterWindow(u64),
    /// Turns off all screens until the next input.
    TurnOffScreens,
    /// Reads the colors again.
    ReloadTheme,
    /// Shows this picture behind the windows.
    Wallpaper(PathBuf),
    /// Starts a program. The compositor is its parent process, so the program continues to run
    /// when the core stops.
    Spawn(Vec<String>),
    EnableOutput {
        output: String,
        on: bool,
    },
    SetResolution {
        output: String,
        resolution: Resolution,
    },
    /// Sets the scale, in percent.
    SetScale {
        output: String,
        scale: u32,
    },
    /// Puts the corner of an output at this position. The compositor selects the positions if two
    /// outputs overlap, or if one of them did not get a position.
    SetPosition {
        output: String,
        x: i32,
        y: i32,
    },
    /// Starts, changes, or stops the mirror.
    Mirror(Option<Mirror>),
    Agent {
        agent: u64,
        action: AgentAction,
    },
    /// Ends all streams of a session.
    StopShare(u64),
}

pub trait Compositor: Send + Sync + 'static {
    /// Sends a snapshot now, and one after each change. The channel closes when the compositor
    /// stops.
    fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>>;

    fn run(&self, command: Command) -> impl Future<Output = Result<()>> + Send;

    /// The connected screens, also the disabled ones.
    fn outputs(&self) -> impl Future<Output = Result<Vec<Output>>> + Send;

    /// Waits until the mirror stops without a command.
    fn mirror_stopped(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}
