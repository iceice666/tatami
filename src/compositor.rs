//! The interface between the core and the compositor.

pub mod niri;
pub mod remote;
pub mod tatami;

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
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
        ["eDP", "LVDS", "DSI"]
            .iter()
            .any(|kind| self.name.starts_with(kind))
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
}

pub trait Compositor: Send + Sync + 'static {
    /// Sends a snapshot now, and one after each change. The channel closes when the compositor
    /// stops.
    fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>>;

    fn run(&self, command: Command) -> impl Future<Output = Result<()>> + Send;

    /// The connected screens, also the disabled ones.
    fn outputs(&self) -> impl Future<Output = Result<Vec<Output>>> + Send;
}
