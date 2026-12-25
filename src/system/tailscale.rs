//! Tailscale, through the local HTTP API of its daemon.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::State;

const SOCKET: &str = "/run/tailscale/tailscaled.sock";
/// Replaces the path of the socket, for tests.
const SOCKET_ENV: &str = "TATAMI_TAILSCALE_SOCKET";
/// Send the current state first, and do not send the network map.
const WATCH_OPTIONS: u32 = 1 << 1 | 1 << 13;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tailscale {
    pub status: Status,
    /// The name of the network.
    pub network: Option<String>,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    On,
    Starting,
    Off,
    /// The user must log in with the `tailscale` command.
    NeedsLogin,
}

pub async fn watch(state: State) -> Result<()> {
    let path = format!("/localapi/v0/watch-ipn-bus?mask={WATCH_OPTIONS}");
    let mut events = request("GET", &path, "").await?;
    let mut line = String::new();
    loop {
        let mut body = String::new();
        let mut status = request("GET", "/localapi/v0/status?peers=false", "").await?;
        status.read_to_string(&mut body).await?;
        let tailscale = parse(&body)?;
        state.update(|system| system.tailscale = Some(tailscale));

        // The content of the event is not important, and it can change between versions.
        line.clear();
        if events.read_line(&mut line).await? == 0 {
            bail!("the Tailscale daemon closed the connection");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn parse(body: &str) -> Result<Tailscale> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Body {
        backend_state: String,
        #[serde(rename = "TailscaleIPs")]
        addresses: Option<Vec<String>>,
        current_tailnet: Option<Tailnet>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Tailnet {
        name: String,
    }
    let body: Body = serde_json::from_str(body)?;
    Ok(Tailscale {
        status: match &*body.backend_state {
            "Running" => Status::On,
            "Starting" => Status::Starting,
            "NeedsLogin" | "NeedsMachineAuth" => Status::NeedsLogin,
            _ => Status::Off,
        },
        network: body.current_tailnet.map(|network| network.name),
        address: body
            .addresses
            .and_then(|addresses| addresses.into_iter().next()),
    })
}

/// Sends a request, and returns the stream of the body.
async fn request(method: &str, path: &str, body: &str) -> Result<BufReader<UnixStream>> {
    let socket = std::env::var(SOCKET_ENV).unwrap_or_else(|_| SOCKET.into());
    let mut stream = BufReader::new(UnixStream::connect(socket).await?);
    // With version 1.0, the daemon does not divide the body into parts.
    let head = format!(
        "{method} {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;

    let mut line = String::new();
    stream.read_line(&mut line).await?;
    let status: u16 = line
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .context("the Tailscale daemon sent an unexpected response")?;
    while line != "\r\n" && !line.is_empty() {
        line.clear();
        stream.read_line(&mut line).await?;
    }
    match status {
        200 => Ok(stream),
        403 => bail!(
            "Tailscale does not allow this user to change the state. \
             Run: sudo tailscale set --operator=$USER"
        ),
        status => {
            let mut message = String::new();
            stream.read_to_string(&mut message).await?;
            bail!("Tailscale error {status}: {}", message.trim())
        }
    }
}

pub async fn enable(state: &State, on: bool) -> Result<()> {
    let body = format!(r#"{{"WantRunning":{on},"WantRunningSet":true}}"#);
    request("PATCH", "/localapi/v0/prefs", &body).await?;
    let is_done = state
        .wait(Duration::from_secs(15), |system| {
            let status = system.tailscale.as_ref().map(|tailscale| tailscale.status);
            match status {
                Some(Status::On) => on,
                Some(Status::Off) => !on,
                Some(Status::NeedsLogin) => true,
                _ => false,
            }
        })
        .await;
    match state.get().tailscale.map(|tailscale| tailscale.status) {
        Some(Status::NeedsLogin) if on => bail!("Log in first. Run: tailscale login"),
        _ if !is_done => bail!("Tailscale did not change its state"),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_status() {
        let body = r#"{"BackendState":"Running","TailscaleIPs":["100.64.0.1","fd7a::1"],
            "CurrentTailnet":{"Name":"example.ts.net"},"Health":[]}"#;
        let status = parse(body).unwrap();
        assert_eq!(status.status, Status::On);
        assert_eq!(status.address.unwrap(), "100.64.0.1");
        let status = parse(r#"{"BackendState":"Stopped","TailscaleIPs":null}"#).unwrap();
        assert_eq!((status.status, status.network), (Status::Off, None));
    }
}
