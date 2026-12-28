//! The process that holds the state. The other processes connect to its socket.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::action::{self, Action, launch};
use crate::apps;
use crate::bar::{self, Bars};
use crate::compositor::niri::Niri;
use crate::compositor::remote::Remote;
use crate::compositor::{Command, Compositor, Snapshot, Workspace};
use crate::config::{Config, state_dir};
use crate::idle::{self, Step};
use crate::ipc::{self, Event, Osd, OsdKind, Reply, Request};
use crate::keys::{self, HardwareKey};
use crate::layout::Layout;
use crate::place::Place;
use crate::projection;
use crate::restore;
use crate::system::session::{self, SessionAction};
use crate::system::{Control, Services, State, System};

/// The shortest time between two changes of the bars.
const BARS_INTERVAL: Duration = Duration::from_millis(100);

/// A request that has one reply.
type Call = (Request, oneshot::Sender<Reply>);

#[tokio::main]
pub async fn run() -> Result<()> {
    let home = std::env::home_dir()
        .context("the home directory is not known")?
        .canonicalize()?;
    if let Some(tatami) = Remote::from_env() {
        let session = restore::file(&home, "session.json");
        return serve(listen(&ipc::socket_path()?)?, home, tatami, session).await;
    }
    let niri = Niri::from_env()?;
    // The core in niri and the core in Tatami can run at the same time.
    let session = restore::file(&home, "session-niri.json");
    serve(listen(&ipc::socket_path()?)?, home, niri, session).await
}

fn listen(path: &Path) -> Result<UnixListener> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        bail!("another core is running at {}", path.display());
    }
    // The socket file of a stopped core stays on the disk.
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path).with_context(|| format!("cannot create {}", path.display()))
}

async fn serve(
    listener: UnixListener,
    home: PathBuf,
    compositor: impl Compositor,
    session: Option<PathBuf>,
) -> Result<()> {
    let (events, _) = broadcast::channel(16);
    let (calls, mut requests) = mpsc::channel::<Call>(16);
    let mut snapshots = compositor.watch()?;
    // Fill the icon cache, so that the Launchpad opens quickly the first time.
    tokio::task::spawn_blocking(apps::list);

    let compositor = Arc::new(compositor);
    let live = watch::Sender::default();
    let state = State::default();
    let config = Config::load(&home);
    let can_lock = config.lock().is_some();
    state.update(|system| system.can_lock = can_lock);
    let mut idle = idle::watch(&config.idle);
    if config.lock_before_sleep {
        let home = home.clone();
        tokio::spawn(async move {
            let watch = session::watch_sleep(|| idle::lock_for_sleep(&home));
            if let Err(error) = watch.await {
                tracing::warn!("cannot lock the session before the sleep: {error:#}");
            }
        });
    }
    let services = Services::start(state, events.clone(), &state_dir(&home));
    let bars = bar::start(live.subscribe(), home.clone());
    let projection = projection::start(
        compositor.clone(),
        services.clone(),
        events.clone(),
        live.subscribe(),
        state_dir(&home).join("displays.json"),
    );
    let session = restore::start(
        compositor.clone(),
        events.clone(),
        live.subscribe(),
        home.clone(),
        session,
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
            Some(rule) = idle.recv() => core.run_step(&config.idle[rule].run),
            Some((request, reply)) = requests.recv() => match request {
                Request::Action(Action::Key { key }) => {
                    let (services, events) = (services.clone(), events.clone());
                    let output = core.snapshot.focused_workspace();
                    let output = output.and_then(|workspace| workspace.output.clone());
                    tokio::spawn(async move {
                        let _ = reply.send(press(key, &services, &events, output).await);
                    });
                }
                Request::Action(Action::Record) => {
                    let (services, events) = (services.clone(), events.clone());
                    // This waits until the user selected an area.
                    tokio::spawn(async move {
                        let result = services.recorder.toggle().await;
                        let _ = reply.send(show_error(result, &events));
                    });
                }
                Request::Action(action) => core.start(action, reply),
                Request::SaveLayout(layout) => {
                    let _ = reply.send(core.save(&layout));
                }
                Request::CountUse(item) => {
                    let result = launch::count_use(&core.home, item);
                    let _ = reply.send(result.map_err(|error| format!("{error:#}")));
                }
                Request::Control(Control::Session(SessionAction::Lock)) => {
                    let command = Command::Spawn(Config::load(&core.home).lock().unwrap_or_default());
                    core.tell_compositor(command, reply);
                }
                Request::Control(Control::Session(SessionAction::LogOut)) => {
                    session.set_ending(true);
                    core.tell_compositor(Command::Quit, reply);
                }
                Request::FocusWindow(id) => {
                    core.tell_compositor(Command::FocusWindow(id), reply);
                }
                Request::StopShare(session) => {
                    core.tell_compositor(Command::StopShare(session), reply);
                }
                Request::Agent { agent, action } => {
                    core.tell_compositor(Command::Agent { agent, action }, reply);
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
                let bars = bars.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve_client(stream, calls, events, system, bars).await {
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
    mut bars: watch::Receiver<Bars>,
) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    match serde_json::from_str(&line)? {
        Request::Subscribe => {
            let mut events = events.subscribe();
            // Send the current state first.
            system.mark_changed();
            bars.mark_changed();
            let mut next_bars = Instant::now();
            loop {
                let event = tokio::select! {
                    // The menus need the newest state, so this has the priority.
                    biased;
                    changed = system.changed() => {
                        changed?;
                        Event::System(Box::new(system.borrow_and_update().clone()))
                    }
                    changed = async {
                        // Some programs change the title of their window many times each second.
                        tokio::time::sleep_until(next_bars).await;
                        bars.changed().await
                    } => {
                        changed?;
                        next_bars = Instant::now() + BARS_INTERVAL;
                        Event::Bars(bars.borrow_and_update().clone())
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

/// Runs the action of a hardware key, and shows the result.
async fn press(
    key: HardwareKey,
    services: &Services,
    events: &broadcast::Sender<Event>,
    output: Option<String>,
) -> Reply {
    let result = keys::press(key, services).await;
    let result = result.map_err(|error| format!("{error:#}"));
    let osd = match &result {
        Ok(osd) => osd.clone(),
        Err(error) => Some(Osd {
            kind: OsdKind::Error,
            title: error.clone(),
            detail: None,
            output: None,
        }),
    };
    if let Some(osd) = osd {
        let _ = events.send(Event::Osd(Osd { output, ..osd }));
    }
    result.map(drop)
}

/// Shows the error of an action to the user.
fn show_error(result: Result<()>, events: &broadcast::Sender<Event>) -> Reply {
    result.map_err(|error| {
        let title = format!("{error:#}");
        let _ = events.send(Event::Osd(Osd {
            kind: OsdKind::Error,
            title: title.clone(),
            detail: None,
            output: None,
        }));
        title
    })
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

    fn tell_compositor(&self, command: Command, reply: oneshot::Sender<Reply>) {
        let compositor = self.compositor.clone();
        tokio::spawn(async move {
            let result = compositor.run(command).await;
            let _ = reply.send(result.map_err(|error| format!("{error:#}")));
        });
    }

    /// Does a step after a time without input. Nobody is there to read an error message.
    fn run_step(&self, step: &Step) {
        let command = match step {
            Step::Lock => Command::Spawn(Config::load(&self.home).lock().unwrap_or_default()),
            Step::ScreensOff => Command::TurnOffScreens,
            Step::Command(command) => Command::Spawn(command.clone()),
        };
        let (compositor, step) = (self.compositor.clone(), step.clone());
        tokio::spawn(async move {
            if let Err(error) = compositor.run(command).await {
                tracing::warn!("{step:?} failed: {error:#}");
            }
        });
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
    use crate::compositor::Output;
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
                ..Workspace::default()
            })
            .collect();
        Snapshot {
            workspaces,
            windows: Vec::new(),
            agents: Vec::new(),
            shares: Vec::new(),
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
