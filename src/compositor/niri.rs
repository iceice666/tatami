use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use niri_ipc::socket::{SOCKET_PATH_ENV, Socket};
use niri_ipc::state::{EventStreamState, EventStreamStatePart};
use niri_ipc::{
    Action, CastKind, CastTarget, ConfiguredMode, ConfiguredPosition, ModeToSet, OutputAction,
    PositionToSet, Reply, Request, Response, ScaleToSet, SizeChange, WorkspaceReferenceArg,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::wl_mirror::WlMirror;
use super::{Command, Compositor, Output, Region, Resolution, Share, Snapshot, Window, Workspace};

pub struct Niri {
    socket: PathBuf,
    mirror: WlMirror,
}

impl Niri {
    pub fn from_env() -> Result<Self> {
        let socket = std::env::var_os(SOCKET_PATH_ENV)
            .with_context(|| format!("{SOCKET_PATH_ENV} is not set. Is niri running?"))?;
        Ok(Self {
            socket: socket.into(),
            mirror: WlMirror::default(),
        })
    }

    async fn request(&self, request: Request) -> Result<Response> {
        let mut stream = BufReader::new(UnixStream::connect(&self.socket).await?);
        let mut line = serde_json::to_string(&request)?;
        line.push('\n');
        stream.write_all(line.as_bytes()).await?;
        line.clear();
        stream.read_line(&mut line).await?;
        serde_json::from_str::<Reply>(&line)?
            .map_err(|message| anyhow!("niri refused the action: {message}"))
    }
}

impl Compositor for Niri {
    fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
        let mut socket = Socket::connect_to(&self.socket)
            .with_context(|| format!("cannot connect to niri at {}", self.socket.display()))?;
        match socket.send(Request::EventStream)? {
            Ok(Response::Handled) => {}
            Ok(other) => bail!("niri sent an unexpected response: {other:?}"),
            Err(message) => bail!("niri refused the event stream: {message}"),
        }

        let (sender, receiver) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("niri-events".into())
            .spawn(move || {
                let mut next_event = socket.read_events();
                let mut state = EventStreamState::default();
                let mut last = None;
                // niri sends all workspaces first, and then all windows. Wait for both, so that
                // the first snapshot is complete.
                let mut complete = false;
                loop {
                    let event = match next_event() {
                        Ok(event) => event,
                        Err(error) => {
                            tracing::info!("the niri event stream ended: {error}");
                            return;
                        }
                    };
                    complete |= matches!(event, niri_ipc::Event::WindowsChanged { .. });
                    state.apply(event);
                    let snapshot = snapshot(&state);
                    // Many events change only data that is not in the snapshot, such as titles.
                    if complete && last.as_ref() != Some(&snapshot) {
                        last = Some(snapshot.clone());
                        if sender.send(snapshot).is_err() {
                            return;
                        }
                    }
                }
            })?;
        Ok(receiver)
    }

    async fn run(&self, command: Command) -> Result<()> {
        let command = match command {
            Command::Mirror(mirror) => return self.mirror.show(mirror).await,
            // niri does not use the colors of Tatami.
            Command::ReloadTheme => return Ok(()),
            Command::Agent { .. } => bail!("There are no agents in niri"),
            Command::Wallpaper(_) => {
                bail!(
                    "Only the compositor of Tatami shows a wallpaper. In niri, use a different program"
                )
            }
            command => command,
        };
        for request in requests(command) {
            self.request(request).await?;
        }
        Ok(())
    }

    async fn outputs(&self) -> Result<Vec<Output>> {
        let Response::Outputs(outputs) = self.request(Request::Outputs).await? else {
            bail!("niri sent an unexpected response");
        };
        let mut outputs: Vec<_> = outputs.into_values().map(output).collect();
        outputs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(outputs)
    }

    async fn mirror_stopped(&self) {
        self.mirror.stopped.notified().await;
    }
}

fn output(output: niri_ipc::Output) -> Output {
    let resolutions: Vec<_> = output
        .modes
        .iter()
        .map(|mode| Resolution {
            width: mode.width,
            height: mode.height,
            refresh: mode.refresh_rate,
        })
        .collect();
    Output {
        resolution: output
            .current_mode
            .and_then(|mode| resolutions.get(mode).copied()),
        enabled: output.logical.is_some(),
        area: output.logical.map(|logical| Region {
            x: logical.x,
            y: logical.y,
            width: logical.width as i32,
            height: logical.height as i32,
        }),
        scale: output
            .logical
            .map(|logical| (logical.scale * 100.0).round() as u32),
        name: output.name,
        make: output.make,
        model: output.model,
        serial: output.serial,
        resolutions,
    }
}

fn requests(command: Command) -> Vec<Request> {
    let (output, action) = match command {
        Command::EnableOutput { output, on: true } => (output, OutputAction::On),
        Command::EnableOutput { output, on: false } => (output, OutputAction::Off),
        Command::SetResolution { output, resolution } => {
            let mode = ModeToSet::Specific(ConfiguredMode {
                width: resolution.width,
                height: resolution.height,
                refresh: Some(f64::from(resolution.refresh) / 1000.0),
            });
            (output, OutputAction::Mode { mode })
        }
        Command::SetScale { output, scale } => {
            let scale = ScaleToSet::Specific(f64::from(scale) / 100.0);
            (output, OutputAction::Scale { scale })
        }
        Command::SetPosition { output, x, y } => {
            let position = PositionToSet::Specific(ConfiguredPosition { x, y });
            (output, OutputAction::Position { position })
        }
        command => return actions(command).into_iter().map(Request::Action).collect(),
    };
    vec![Request::Output { output, action }]
}

fn snapshot(state: &EventStreamState) -> Snapshot {
    let mut workspaces: Vec<_> = state
        .workspaces
        .workspaces
        .values()
        .map(|workspace| Workspace {
            id: workspace.id,
            index: workspace.idx,
            name: workspace.name.clone(),
            output: workspace.output.clone(),
            active: workspace.is_active,
            focused: workspace.is_focused,
        })
        .collect();
    workspaces.sort_by_key(|workspace| workspace.id);

    let mut windows: Vec<_> = state
        .windows
        .windows
        .values()
        .map(|window| Window {
            id: window.id,
            app_id: window.app_id.clone(),
            title: window.title.clone().unwrap_or_default(),
            workspace: window.workspace_id,
            focused: window.is_focused,
            floating: window.is_floating,
            urgent: window.is_urgent,
            column: window.layout.pos_in_scrolling_layout,
            focused_at: window
                .focus_timestamp
                .map(|time| Duration::new(time.secs, time.nanos)),
        })
        .collect();
    windows.sort_by_key(|window| window.id);

    // A recording of Tatami also uses `WlrScreencopy`, and niri cannot stop these streams.
    let casts = state.casts.casts.values();
    let casts = casts.filter(|cast| cast.kind == CastKind::PipeWire);
    let mut shares: Vec<_> = casts
        .map(|cast| Share {
            session: cast.session_id,
            window: match cast.target {
                CastTarget::Window { id } => Some(id),
                CastTarget::Output { .. } | CastTarget::Nothing {} => None,
            },
        })
        .collect();
    shares.sort_by_key(|share| (share.session, share.window));
    shares.dedup_by_key(|share| share.session);

    Snapshot {
        workspaces,
        windows,
        agents: Vec::new(),
        shares,
    }
}

fn actions(command: Command) -> Vec<Action> {
    match command {
        Command::NameWorkspace { workspace, name } => vec![Action::SetWorkspaceName {
            name,
            workspace: Some(WorkspaceReferenceArg::Id(workspace)),
        }],
        Command::MoveWindow { window, workspace } => vec![Action::MoveWindowToWorkspace {
            window_id: Some(window),
            reference: WorkspaceReferenceArg::Id(workspace),
            focus: false,
        }],
        Command::UnnameWorkspace(id) => vec![Action::UnsetWorkspaceName {
            reference: Some(WorkspaceReferenceArg::Id(id)),
        }],
        Command::FocusWorkspace(id) => vec![Action::FocusWorkspace {
            reference: WorkspaceReferenceArg::Id(id),
        }],
        Command::FocusWindow(id) => vec![Action::FocusWindow { id }],
        Command::CloseWindow(id) => vec![Action::CloseWindow { id: Some(id) }],
        Command::ResizeWindow {
            window,
            width,
            height,
        } => vec![
            Action::SetWindowWidth {
                id: Some(window),
                change: SizeChange::SetProportion(width),
            },
            Action::SetWindowHeight {
                id: Some(window),
                change: SizeChange::SetProportion(height),
            },
        ],
        Command::Quit => vec![Action::Quit {
            skip_confirmation: true,
        }],
        Command::TurnOffScreens => vec![Action::PowerOffMonitors {}],
        Command::CenterWindow(id) => vec![Action::CenterWindow { id: Some(id) }],
        Command::Spawn(command) => vec![Action::Spawn { command }],
        Command::StopShare(session_id) => vec![Action::StopCast { session_id }],
        Command::EnableOutput { .. }
        | Command::SetResolution { .. }
        | Command::SetScale { .. }
        | Command::SetPosition { .. }
        | Command::Mirror(_)
        | Command::ReloadTheme
        | Command::Wallpaper(_)
        | Command::Agent { .. } => {
            unreachable!("these commands are not actions")
        }
    }
}
