//! The protocol between the core and its clients: one JSON value in each line, on a Unix socket.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::action::Action;
use crate::apps::App;
use crate::bar::Bars;
use crate::compositor::AgentAction;
use crate::layout::Layout;
use crate::projects::Project;
use crate::system::audio::Level;
use crate::system::{Control, System};

pub const SOCKET_ENV: &str = "TATAMI_SOCKET";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Runs an action. The core sends one `Reply` when the action is finished.
    Action(Action),
    /// Saves the order of the apps in the Launchpad. The core sends one `Reply`.
    SaveLayout(Layout),
    /// The user selected this item in the launcher. The core counts this, and sends one `Reply`.
    CountUse(String),
    /// Gives the focus to a window. The core sends one `Reply`.
    FocusWindow(u64),
    /// Shows, pauses, continues, or stops an AI agent. The core sends one `Reply`.
    Agent { agent: u64, action: AgentAction },
    /// Ends the sharing of a screen or a window. The core sends one `Reply`.
    StopShare(u64),
    /// Changes a system setting. The core sends one `Reply` when the system confirms the change.
    Control(Control),
    /// Sends the `System` state and each `Event` to this client until the client disconnects.
    Subscribe,
}

pub type Reply = Result<(), String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Osd(Osd),
    /// Opens the Launchpad, or closes it if it is open.
    Launchpad(Launchpad),
    /// Opens the launcher, or closes it if it is open.
    Launcher(Launcher),
    /// Shows the recipes of a justfile in the launcher, or closes them.
    Recipes(Recipes),
    /// Asks for the name of a workspace in the launcher, or closes the question.
    Rename(Rename),
    AskEnvrc(AskEnvrc),
    /// Opens the history of the clipboard, or closes it if it is open.
    Clipboard(Clipboard),
    /// The new state of the system services.
    System(Box<System>),
    /// The new content of the bars.
    Bars(Bars),
    /// Shows the notification with this ID in a window.
    Popup(u32),
    /// The file with the colors changed.
    Theme,
    /// Opens the control center on this output, or closes it if it is open.
    ControlCenter(Option<String>),
    /// Opens the menu for an external display on this output, or closes it if it is open.
    Projection(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launchpad {
    pub apps: Vec<App>,
    pub layout: Layout,
    pub projects: Vec<Project>,
    /// The output that has the focus.
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launcher {
    pub apps: Vec<App>,
    /// The window with the most recent focus is the first one. The focused window is not here.
    pub windows: Vec<OpenWindow>,
    pub projects: Vec<Project>,
    pub uses: Uses,
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipes {
    pub justfile: PathBuf,
    /// The name and the description of each recipe, in the order of the file.
    pub recipes: Vec<(String, String)>,
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rename {
    pub workspace: u64,
    /// The current name, or an empty text.
    pub name: String,
    pub output: Option<String>,
}

/// How often the user selected each item in the launcher.
pub type Uses = BTreeMap<String, u32>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWindow {
    pub id: u64,
    pub title: String,
    /// The name of its app, and of its project.
    pub detail: String,
    pub icon: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clipboard {
    /// The newest entry is the first one.
    pub clips: Vec<Clip>,
    pub output: Option<String>,
}

/// An entry in the history of the clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    pub id: u64,
    /// The start of the text, or the type and the size of a picture.
    pub text: String,
    pub is_image: bool,
}

/// Asks the user whether direnv can load a new `.envrc` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskEnvrc {
    pub path: PathBuf,
    pub content: String,
    pub output: Option<String>,
}

/// A short message on the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Osd {
    pub kind: OsdKind,
    pub title: String,
    pub detail: Option<String>,
    /// The output that has the focus.
    pub output: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OsdKind {
    Info,
    /// The volume or the brightness.
    Level(Level),
    Error,
}

pub fn socket_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(SOCKET_ENV) {
        return Ok(path.into());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(dir).join("tatami.sock"))
}

/// Sends a request to the core, and waits for the reply.
pub fn call(request: &Request) -> Result<()> {
    call_at(&socket_path()?, request)
}

/// `path` is the socket of the core.
pub fn call_at(path: &Path, request: &Request) -> Result<()> {
    let mut stream = UnixStream::connect(path).with_context(|| {
        format!(
            "cannot connect to the core at {}. Is `tatami core` running?",
            path.display()
        )
    })?;
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;

    line.clear();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str::<Reply>(&line)
        .context("the core closed the connection")?
        .map_err(|message| anyhow!(message))
}
