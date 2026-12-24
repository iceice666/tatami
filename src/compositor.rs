//! The interface between the core and the compositor.

pub mod niri;

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: u64,
    /// The position on the output. It starts at 1.
    pub index: u8,
    pub name: Option<String>,
    pub output: Option<String>,
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: u64,
    pub app_id: Option<String>,
    pub workspace: Option<u64>,
    pub focused: bool,
    pub floating: bool,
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

#[derive(Debug, Clone, PartialEq)]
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
    CenterWindow(u64),
    /// Starts a program. The compositor is its parent process, so the program continues to run
    /// when the core stops.
    Spawn(Vec<String>),
}

pub trait Compositor: Send + Sync + 'static {
    /// Sends a snapshot now, and one after each change. The channel closes when the compositor
    /// stops.
    fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>>;

    fn run(&self, command: Command) -> impl Future<Output = Result<()>> + Send;
}
