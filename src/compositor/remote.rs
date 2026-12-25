//! The connection from the core to the compositor of Tatami: one JSON value in each line, on a Unix
//! socket.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::{Command, Compositor, Output, Snapshot};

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
