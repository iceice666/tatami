//! The protocol between the core and its clients: one JSON value in each line, on a Unix socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::action::Action;

pub const SOCKET_ENV: &str = "TATAMI_SOCKET";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// Runs an action. The core sends one `Reply` when the action is finished.
    Action(Action),
    /// Sends each `Event` to this client until the client disconnects.
    Subscribe,
}

pub type Reply = Result<(), String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Osd(Osd),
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
    Workspace,
    Error,
}

pub fn socket_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(SOCKET_ENV) {
        return Ok(path.into());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(dir).join("tatami.sock"))
}

/// Sends an action to the core, and waits until it is finished.
pub fn call(action: Action) -> Result<()> {
    let path = socket_path()?;
    let mut stream = UnixStream::connect(&path).with_context(|| {
        format!(
            "cannot connect to the core at {}. Is `tatami core` running?",
            path.display()
        )
    })?;
    let mut line = serde_json::to_string(&Request::Action(action))?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;

    line.clear();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str::<Reply>(&line)
        .context("the core closed the connection")?
        .map_err(|message| anyhow!(message))
}
