//! The process that holds the state. The other processes connect to its socket.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::action::{self, Action};
use crate::apps;
use crate::compositor::niri::Niri;
use crate::compositor::{Compositor, Snapshot, Workspace};
use crate::config::{Config, state_dir};
use crate::ipc::{self, Event, Osd, OsdKind, Reply, Request};
use crate::layout::Layout;
use crate::place::Place;
use crate::projection;
use crate::system::{Control, Services, State, System};

/// A request that has one reply.
type Call = (Request, oneshot::Sender<Reply>);

#[tokio::main]
pub async fn run() -> Result<()> {
    let home = std::env::home_dir()
        .context("the home directory is not known")?
        .canonicalize()?;
    let compositor = Niri::from_env()?;
    let listener = listen(&ipc::socket_path()?)?;
    serve(listener, home, compositor).await
}

fn listen(path: &Path) -> Result<UnixListener> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        bail!("another core is running at {}", path.display());
    }
    // The socket file of a stopped core stays on the disk.
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path).with_context(|| format!("cannot create {}", path.display()))
}

async fn serve(listener: UnixListener, home: PathBuf, compositor: impl Compositor) -> Result<()> {
    let (events, _) = broadcast::channel(16);
    let (calls, mut requests) = mpsc::channel(16);
    let mut snapshots = compositor.watch()?;
    // Fill the icon cache, so that the Launchpad opens quickly the first time.
    tokio::task::spawn_blocking(apps::list);

    let compositor = Arc::new(compositor);
    let live = watch::Sender::default();
    let services = Services::start(State::default());
    let projection = projection::start(
        compositor.clone(),
        services.clone(),
        events.clone(),
        live.subscribe(),
        state_dir(&home).join("displays.json"),
    );
    let mut core = Core {
        home,
        compositor,
        events: events.clone(),
        snapshot: Snapshot::default(),
        live,
        shown: None,
    };

    loop {
        tokio::select! {
            snapshot = snapshots.recv() => match snapshot {
                Some(snapshot) => core.update(snapshot),
                None => bail!("the compositor closed the connection"),
            },
            Some((request, reply)) = requests.recv() => match request {
                Request::Action(action) => core.start(action, reply),
                Request::SaveLayout(layout) => {
                    let _ = reply.send(core.save(&layout));
                }
                Request::Control(control) => {
                    let (services, projection) = (services.clone(), projection.clone());
                    // A control can wait for a device or for the user.
                    tokio::spawn(async move {
                        let _ = reply.send(run_control(control, &services, &projection).await);
                    });
                }
                Request::Subscribe => unreachable!("serve_client handles this request"),
            },
            client = listener.accept() => {
                let (stream, _) = client?;
                let (calls, events) = (calls.clone(), events.clone());
                let system = services.state.subscribe();
                tokio::spawn(async move {
                    if let Err(error) = serve_client(stream, calls, events, system).await {
                        tracing::debug!("a client disconnected: {error:#}");
                    }
                });
            }
        }
    }
}

async fn serve_client(
    stream: UnixStream,
    calls: mpsc::Sender<Call>,
    events: broadcast::Sender<Event>,
    mut system: watch::Receiver<System>,
) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    match serde_json::from_str(&line)? {
        Request::Subscribe => {
            let mut events = events.subscribe();
            // Send the current state first.
            system.mark_changed();
            loop {
                let event = tokio::select! {
                    // The menus need the newest state, so this has the priority.
                    biased;
                    changed = system.changed() => {
                        changed?;
                        Event::System(Box::new(system.borrow_and_update().clone()))
                    }
                    event = events.recv() => match event {
                        Ok(event) => event,
                        // The client is slow. It continues with the next event.
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    },
                };
                write_line(&mut stream, &event).await?;
            }
        }
        request => {
            let (sender, reply) = oneshot::channel();
            calls.send((request, sender)).await?;
            write_line(&mut stream, &reply.await?).await
        }
    }
}

async fn run_control(
    control: Control,
    services: &Services,
    projection: &projection::Handle,
) -> Reply {
    let name = format!("{control:?}");
    let result = match control {
        Control::Projection(control) => projection.run(control).await,
        control => services.run(control).await,
    };
    result.map_err(|error| {
        let message = format!("{error:#}");
        tracing::info!("{name} failed: {message}");
        message
    })
}

async fn write_line(
    stream: &mut BufReader<UnixStream>,
    value: &impl serde::Serialize,
) -> Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(stream.write_all(line.as_bytes()).await?)
}

struct Core<C> {
    home: PathBuf,
    compositor: Arc<C>,
    events: broadcast::Sender<Event>,
    snapshot: Snapshot,
    /// The same data as `snapshot`, for the running actions.
    live: watch::Sender<Snapshot>,
    /// The ID and the name of the workspace that had the focus in the last snapshot.
    shown: Option<(u64, Option<String>)>,
}

impl<C: Compositor> Core<C> {
    fn update(&mut self, snapshot: Snapshot) {
        self.live.send_replace(snapshot.clone());
        self.snapshot = snapshot;
        let Some(workspace) = self.snapshot.focused_workspace() else {
            return;
        };
        let current = Some((workspace.id, workspace.name.clone()));
        if self.shown == current {
            return;
        }
        // Do not show a message when the core starts.
        if self.shown.is_some() {
            let _ = self
                .events
                .send(Event::Osd(workspace_osd(workspace, &self.home)));
        }
        self.shown = current;
    }

    fn save(&self, layout: &Layout) -> Reply {
        layout
            .save(&state_dir(&self.home).join("launchpad.json"))
            .map_err(|error| format!("{error:#}"))
    }

    /// Runs the action in its own task, because an action can wait for the user.
    fn start(&self, action: Action, reply: oneshot::Sender<Reply>) {
        let context = action::Context {
            home: self.home.clone(),
            config: Config::load(&self.home),
            snapshot: self.snapshot.clone(),
            live: self.live.subscribe(),
            events: self.events.clone(),
        };
        let compositor = self.compositor.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = action::run(action.clone(), &context, &*compositor).await;
            let result = result.map_err(|error| {
                let message = format!("{error:#}");
                tracing::warn!("{action:?} failed: {message}");
                // The user did not start `Cwd` directly, so its errors are only in the log.
                if !matches!(action, Action::Cwd { .. }) {
                    let _ = events.send(Event::Osd(Osd {
                        kind: OsdKind::Error,
                        title: message.clone(),
                        detail: None,
                        output: context.output(),
                    }));
                }
                message
            });
            let _ = reply.send(result);
        });
    }
}

fn workspace_osd(workspace: &Workspace, home: &Path) -> Osd {
    let (title, detail) = match Place::from_workspace_name(workspace.name.as_deref(), home) {
        Place::Checkout(checkout) => (checkout.repo, Some(checkout.branch)),
        Place::Named { name, .. } => (name, None),
        Place::Unbound => (format!("Workspace {}", workspace.index), None),
    };
    Osd {
        kind: OsdKind::Info,
        title,
        detail,
        output: workspace.output.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::{Command, Output};
    use crate::git::tests::golem;

    struct Nothing;

    impl Compositor for Nothing {
        fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
            unreachable!()
        }

        async fn run(&self, _: Command) -> Result<()> {
            unreachable!()
        }

        async fn outputs(&self) -> Result<Vec<Output>> {
            unreachable!()
        }
    }

    fn snapshot(focused: u64, names: &[Option<&str>]) -> Snapshot {
        let workspaces = (1..)
            .zip(names)
            .map(|(id, name)| Workspace {
                id,
                index: id as u8,
                name: name.map(Into::into),
                output: Some("eDP-1".into()),
                focused: id == focused,
            })
            .collect();
        Snapshot {
            workspaces,
            windows: Vec::new(),
        }
    }

    #[test]
    fn osd_shows_the_project_after_a_switch() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        golem(&home.join("code"));
        let (events, mut received) = broadcast::channel(16);
        let mut core = Core {
            home,
            compositor: Arc::new(Nothing),
            events,
            snapshot: Snapshot::default(),
            live: watch::Sender::default(),
            shown: None,
        };
        let mut osd_after = |snapshot| {
            core.update(snapshot);
            let Ok(Event::Osd(osd)) = received.try_recv() else {
                return None;
            };
            Some((osd.title, osd.detail))
        };

        let names = [None, Some("home"), Some("code/golem/.worktrees/fix-auth")];
        let golem = |branch: &str| Some(("golem".into(), Some(branch.into())));
        assert_eq!(osd_after(snapshot(1, &names)), None, "the core starts");
        assert_eq!(osd_after(snapshot(3, &names)), golem("fix-auth"));
        assert_eq!(osd_after(snapshot(3, &names)), None, "no change");
        assert_eq!(osd_after(snapshot(2, &names)), Some(("home".into(), None)));
        assert_eq!(
            osd_after(snapshot(1, &names)),
            Some(("Workspace 1".into(), None))
        );
        // The focused workspace gets a name.
        let names = [Some("code/golem"), Some("home")];
        assert_eq!(osd_after(snapshot(1, &names)), golem("main"));
    }
}
