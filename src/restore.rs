//! The workspaces of the last session.
//!
//! The core writes the workspaces that have a name to a file. After the next start of the session,
//! it gives these names to empty workspaces. The apps of such a workspace start when the user goes
//! to the workspace for the first time, because the start of all apps at the same time is slow.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::action::{
    self, HOME_WORKSPACE, LAZYGIT_APP_ID_PREFIX, SCRATCH_WORKSPACE, TERMINAL_APP_ID, launch,
};
use crate::apps;
use crate::compositor::{Command, Compositor, Snapshot, Window, Workspace};
use crate::config::{Config, save_json, state_dir};
use crate::ipc::{Event, Osd, OsdKind};
use crate::place::Place;
use crate::system::session;

/// The path of the file. With an empty text, the core does not read or write the file.
pub const FILE_ENV: &str = "TATAMI_SESSION";

/// The user must stay on a workspace for this time before its apps start. The user can also only
/// go past the workspace.
const STAY: Duration = Duration::from_millis(500);
/// The shortest time between two writes of the file.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// The compositor needs less than this time to send the result of a command.
const ANSWER: Duration = Duration::from_secs(2);
/// An app needs less than this time to show its window. `direnv` can be slow.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(15);

/// The apps of the workspaces that came back and that are still empty, by the name of the workspace.
type Waiting = HashMap<String, Vec<String>>;

/// The content of the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    /// The workspaces that have a name, in their order on each output.
    workspaces: Vec<Entry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    name: String,
    output: Option<String>,
    focused: bool,
    /// The app IDs of the windows that are not floating, from left to right.
    apps: Vec<String>,
    /// Whether the workspace came back, and its apps did not start yet.
    waiting: bool,
}

impl Session {
    fn load(path: &Path) -> Self {
        let Ok(json) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&json).unwrap_or_else(|error| {
            tracing::warn!("cannot read {}: {error}", path.display());
            Self::default()
        })
    }

    fn of(snapshot: &Snapshot, waiting: &Waiting) -> Self {
        let workspaces = snapshot.workspaces.iter();
        let mut workspaces: Vec<_> = workspaces
            .filter(|workspace| comes_back(snapshot, workspace))
            .collect();
        workspaces.sort_by_key(|workspace| (&workspace.output, workspace.index));
        let entry = |workspace: &Workspace| {
            let name = workspace.name.clone().unwrap_or_default();
            // A workspace that waits has no windows, but the apps must stay in the file.
            let old = waiting.get(&name);
            Entry {
                output: workspace.output.clone(),
                focused: workspace.focused,
                apps: old.map_or_else(|| apps_on(snapshot, workspace.id), Clone::clone),
                waiting: old.is_some(),
                name,
            }
        };
        Self {
            workspaces: workspaces.into_iter().map(entry).collect(),
        }
    }
}

/// Whether the name of a workspace goes to the file. The compositor and the core create the other
/// workspaces again without the file.
fn comes_back(snapshot: &Snapshot, workspace: &Workspace) -> bool {
    let is_fixed = |name: &str| matches!(name, HOME_WORKSPACE | SCRATCH_WORKSPACE);
    workspace
        .name
        .as_deref()
        .is_some_and(|name| !is_fixed(name))
        && !has_agent(snapshot, workspace.id)
}

fn has_agent(snapshot: &Snapshot, workspace: u64) -> bool {
    let mut agents = snapshot.agents.iter();
    agents.any(|agent| agent.workspace == workspace)
}

/// The apps that can open again on a workspace. Floating windows are normally dialogs, or lazygit,
/// which the user opens with a key.
fn apps_on(snapshot: &Snapshot, workspace: u64) -> Vec<String> {
    let is_lazygit = |app_id: &str| app_id.starts_with(LAZYGIT_APP_ID_PREFIX);
    let windows = snapshot.windows.iter().filter(|window| {
        window.workspace == Some(workspace)
            && !window.floating
            && window.app_id.as_deref().is_some_and(|id| !is_lazygit(id))
    });
    let mut windows: Vec<_> = windows.collect();
    windows.sort_by_key(|window| window.column);
    let apps = windows
        .into_iter()
        .filter_map(|window| window.app_id.clone());
    apps.collect()
}

/// An empty workspace without a name: on this output if it has one, and if not, on the output that
/// has the focus. The compositor always keeps such a workspace at the end of each output.
fn free_workspace(snapshot: &Snapshot, output: Option<&str>) -> Option<u64> {
    let on = |output: Option<&str>| {
        let workspaces = snapshot.workspaces.iter().filter(|workspace| {
            workspace.name.is_none()
                && workspace.output.as_deref() == output
                && snapshot.is_empty(workspace.id)
                && !has_agent(snapshot, workspace.id)
        });
        let last = workspaces.max_by_key(|workspace| workspace.index);
        last.map(|workspace| workspace.id)
    };
    let focused = snapshot.focused_workspace();
    let focused = focused.and_then(|workspace| workspace.output.as_deref());
    output
        .and_then(|output| on(Some(output)))
        .or_else(|| on(focused))
}

/// The file of the session. `None` if the core must not use a file.
pub fn file(home: &Path, name: &str) -> Option<PathBuf> {
    match std::env::var_os(FILE_ENV) {
        Some(path) if path.is_empty() => None,
        Some(path) => Some(path.into()),
        None => Some(state_dir(home).join(name)),
    }
}

/// Stops the writes to the file. While a session ends, its windows close one after the other, and
/// the file must not lose them.
#[derive(Clone, Default)]
pub struct Handle(Arc<AtomicBool>);

impl Handle {
    pub fn set_ending(&self, is_ending: bool) {
        self.0.store(is_ending, Ordering::Relaxed);
    }

    fn is_ending(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Starts the task. Without a file, it does nothing.
pub fn start(
    compositor: Arc<impl Compositor>,
    events: broadcast::Sender<Event>,
    live: watch::Receiver<Snapshot>,
    home: PathBuf,
    path: Option<PathBuf>,
) -> Handle {
    let handle = Handle::default();
    let Some(path) = path else {
        return handle;
    };
    let ending = handle.clone();
    tokio::spawn(async move {
        let result = session::watch_shutdown(|starts| ending.set_ending(starts)).await;
        if let Err(error) = result {
            tracing::info!("cannot know when the computer shuts down: {error:#}");
        }
    });
    let restore = Restore {
        compositor,
        events,
        live,
        home,
        path,
        waiting: Waiting::new(),
        ending: handle.clone(),
    };
    tokio::spawn(restore.run());
    handle
}

struct Restore<C> {
    compositor: Arc<C>,
    events: broadcast::Sender<Event>,
    live: watch::Receiver<Snapshot>,
    home: PathBuf,
    path: PathBuf,
    waiting: Waiting,
    ending: Handle,
}

impl<C: Compositor> Restore<C> {
    async fn run(mut self) {
        let mut written = Session::load(&self.path);
        // The first value in the channel is empty.
        let has_focus = |snapshot: &Snapshot| snapshot.focused_workspace().is_some();
        if self.live.wait_for(has_focus).await.is_err() {
            return;
        }
        // This must be complete before the first write, because the write removes the old names.
        self.bring_back(&written).await;

        // The workspace that the user is on, if it waits, and the time when its apps start.
        let mut stay: Option<(String, Instant)> = None;
        let mut save_at = None;
        loop {
            let snapshot = self.live.borrow_and_update().clone();
            // The user closed the workspace, or moved a window to it.
            self.waiting.retain(|name, _| {
                let workspace = snapshot.workspace_named(name);
                workspace.is_some_and(|workspace| snapshot.is_empty(workspace.id))
            });
            let focused = snapshot.focused_workspace();
            let name = focused.and_then(|workspace| workspace.name.as_ref());
            match name.filter(|name| self.waiting.contains_key(*name)) {
                None => stay = None,
                Some(name) if stay.as_ref().is_some_and(|(old, _)| old == name) => {}
                Some(name) => stay = Some((name.clone(), Instant::now() + STAY)),
            }
            let session = Session::of(&snapshot, &self.waiting);
            if session == written {
                save_at = None;
            } else if save_at.is_none() {
                save_at = Some(Instant::now() + SAVE_DELAY);
            }

            tokio::select! {
                changed = self.live.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = at(stay.as_ref().map(|(_, time)| *time)) => {
                    if let Some((name, _)) = stay.take() {
                        self.open(&name).await;
                    }
                }
                () = at(save_at) => {
                    save_at = None;
                    if self.ending.is_ending() {
                        continue;
                    }
                    if let Err(error) = save_json(&self.path, &session) {
                        tracing::warn!("cannot save the session: {error:#}");
                    }
                    // After an error, the next change of the session writes the file again.
                    written = session;
                }
            }
        }
    }

    /// Gives the names from the file to empty workspaces. A workspace that still has its name does
    /// not change. Thus nothing happens when only the core starts again.
    async fn bring_back(&mut self, saved: &Session) {
        let mut focus = None;
        for entry in &saved.workspaces {
            let snapshot = self.live.borrow().clone();
            if let Some(workspace) = snapshot.workspace_named(&entry.name) {
                // The core stopped before the user went to this workspace.
                if entry.waiting && snapshot.is_empty(workspace.id) {
                    self.waiting.insert(entry.name.clone(), entry.apps.clone());
                }
                continue;
            }
            if !self.still_exists(&entry.name) {
                continue;
            }
            match self.name_workspace(entry).await {
                Ok(workspace) => {
                    if !entry.apps.is_empty() {
                        self.waiting.insert(entry.name.clone(), entry.apps.clone());
                    }
                    if entry.focused {
                        focus = Some(workspace);
                    }
                }
                Err(error) => {
                    let name = &entry.name;
                    tracing::warn!("cannot bring back the workspace {name}: {error:#}");
                }
            }
        }
        if let Some(workspace) = focus
            && let Err(error) = self.run_command(Command::FocusWorkspace(workspace)).await
        {
            tracing::warn!("cannot go to the last workspace: {error:#}");
        }
    }

    /// Whether the name can come back. A worktree that the user removed must not. A name without
    /// `/` can be a text from the user, and needs no directory.
    fn still_exists(&self, name: &str) -> bool {
        let is_fixed = matches!(name, "" | HOME_WORKSPACE | SCRATCH_WORKSPACE);
        let place = Place::from_workspace_name(Some(name), &self.home);
        !is_fixed && (place.dir().is_some() || !name.contains('/'))
    }

    /// Returns the ID of the workspace that has the name now.
    async fn name_workspace(&mut self, entry: &Entry) -> Result<u64> {
        let free = |snapshot: &Snapshot| free_workspace(snapshot, entry.output.as_deref());
        // The compositor adds an empty workspace after the last one got a name.
        let workspace = {
            let has_free = self.live.wait_for(|snapshot| free(snapshot).is_some());
            let snapshot = timeout(ANSWER, has_free).await;
            let snapshot = snapshot.context("there is no empty workspace")??;
            free(&snapshot).context("there is no empty workspace")?
        };
        let name = entry.name.clone();
        self.run_command(Command::NameWorkspace { workspace, name })
            .await?;
        let has_name = |snapshot: &Snapshot| snapshot.workspace_named(&entry.name).is_some();
        let named = timeout(ANSWER, self.live.wait_for(has_name)).await;
        named.context("the workspace did not get the name")??;
        Ok(workspace)
    }

    async fn run_command(&self, command: Command) -> Result<()> {
        self.compositor.run(command).await
    }

    /// Starts the apps of a workspace that came back, from left to right.
    async fn open(&mut self, name: &str) {
        let Some(apps) = self.waiting.remove(name) else {
            return;
        };
        let place = Place::from_workspace_name(Some(name), &self.home);
        let config = Config::load(&self.home);
        for app in apps {
            let result = async {
                match command(&app, place.dir(), &config).await? {
                    Some(command) => self.open_window(name, &app, command).await,
                    None => Ok(()),
                }
            };
            if let Err(error) = result.await {
                self.report(&error);
            }
        }
    }

    /// Starts one app, and waits for its window, so that the windows have the old order. The
    /// compositor puts a new window on the workspace that the user sees. If the user went to a
    /// different workspace during the start, this moves the window.
    async fn open_window(&mut self, name: &str, app: &str, command: Vec<String>) -> Result<()> {
        let old: HashSet<u64> = {
            let snapshot = self.live.borrow();
            snapshot.windows.iter().map(|window| window.id).collect()
        };
        self.run_command(Command::Spawn(command)).await?;
        let is_new =
            |window: &Window| !old.contains(&window.id) && window.app_id.as_deref() == Some(app);
        let (window, target) = {
            let has_new = |snapshot: &Snapshot| snapshot.windows.iter().any(is_new);
            let Ok(snapshot) = timeout(WINDOW_TIMEOUT, self.live.wait_for(has_new)).await else {
                // The window can still come. Then it stays where it opens.
                tracing::info!("{app} did not open a window in {WINDOW_TIMEOUT:?}");
                return Ok(());
            };
            let snapshot = snapshot?;
            let window = snapshot.windows.iter().find(|window| is_new(window));
            let window = window.context("the new window is not there")?;
            let target = snapshot.workspace_named(name);
            let target = target.filter(|target| window.workspace != Some(target.id));
            (window.id, target.map(|target| target.id))
        };
        match target {
            Some(workspace) => {
                self.run_command(Command::MoveWindow { window, workspace })
                    .await
            }
            None => Ok(()),
        }
    }

    /// Shows an error to the user.
    fn report(&self, error: &anyhow::Error) {
        let message = format!("{error:#}");
        tracing::warn!("cannot open an app of the last session: {message}");
        let snapshot = self.live.borrow();
        let workspace = snapshot.focused_workspace();
        let _ = self.events.send(Event::Osd(Osd {
            kind: OsdKind::Error,
            title: message,
            detail: None,
            output: workspace.and_then(|workspace| workspace.output.clone()),
        }));
    }
}

/// Waits until this time. Without a time, this waits forever.
async fn at(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => std::future::pending().await,
    }
}

/// The command that opens a window of an app again, in the directory of the project. `None` if the
/// app is not a terminal or a development tool. Tatami does not know which file such an app showed.
async fn command(app: &str, dir: Option<&Path>, config: &Config) -> Result<Option<Vec<String>>> {
    if app == TERMINAL_APP_ID {
        return action::terminal_command(dir).map(Some);
    }
    for tool in &config.dev_tools {
        let Ok(entry) = apps::find(tool) else {
            continue;
        };
        if apps::has_window(&entry, app) {
            return launch::command(&entry, dir, &[]).await.map(Some);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::sync::mpsc;

    use super::*;
    use crate::compositor::{Agent, AgentState, Output};

    const GOLEM: &str = "code/golem";
    const FIX: &str = "code/golem/.worktrees/fix-auth";

    /// A compositor that does the commands in a snapshot. It keeps an empty workspace at the end of
    /// the output, and a new window opens on the focused workspace.
    struct Fake {
        state: watch::Sender<Snapshot>,
        commands: Mutex<Vec<Command>>,
    }

    impl Fake {
        fn new(names: &[Option<&str>]) -> Arc<Self> {
            let workspaces = (1..).zip(names).map(|(id, name)| Workspace {
                id,
                index: id as u8,
                name: name.map(Into::into),
                output: Some("eDP-1".into()),
                active: id == 1,
                focused: id == 1,
            });
            let snapshot = Snapshot {
                workspaces: workspaces.collect(),
                windows: Vec::new(),
                agents: Vec::new(),
                shares: Vec::new(),
            };
            Arc::new(Self {
                state: watch::Sender::new(snapshot),
                commands: Mutex::default(),
            })
        }

        fn names(&self) -> Vec<Option<String>> {
            let snapshot = self.state.borrow();
            let workspaces = snapshot.workspaces.iter();
            workspaces.map(|workspace| workspace.name.clone()).collect()
        }

        fn focused(&self) -> Option<String> {
            self.state.borrow().focused_workspace()?.name.clone()
        }

        fn take_commands(&self) -> Vec<Command> {
            std::mem::take(&mut self.commands.lock().unwrap())
        }
    }

    impl Compositor for Fake {
        fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
            unreachable!()
        }

        async fn run(&self, command: Command) -> Result<()> {
            self.commands.lock().unwrap().push(command.clone());
            self.state.send_modify(|snapshot| match command {
                Command::NameWorkspace { workspace, name } => {
                    let last = snapshot.workspaces.len() as u64;
                    snapshot.workspaces[workspace as usize - 1].name = Some(name);
                    if workspace == last {
                        snapshot.workspaces.push(Workspace {
                            id: last + 1,
                            index: last as u8 + 1,
                            output: Some("eDP-1".into()),
                            ..Workspace::default()
                        });
                    }
                }
                Command::FocusWorkspace(id) => {
                    for workspace in &mut snapshot.workspaces {
                        workspace.focused = workspace.id == id;
                        workspace.active = workspace.id == id;
                    }
                }
                Command::Spawn(command) => {
                    let workspace = snapshot.focused_workspace().map(|workspace| workspace.id);
                    snapshot.windows.push(Window {
                        id: snapshot.windows.len() as u64 + 1,
                        app_id: command.first().cloned(),
                        workspace,
                        ..Window::default()
                    });
                }
                Command::MoveWindow { window, workspace } => {
                    snapshot.windows[window as usize - 1].workspace = Some(workspace);
                }
                command => unreachable!("{command:?}"),
            });
            Ok(())
        }

        async fn outputs(&self) -> Result<Vec<Output>> {
            unreachable!()
        }
    }

    fn restore(compositor: &Arc<Fake>, home: &Path) -> Restore<Fake> {
        Restore {
            compositor: compositor.clone(),
            events: broadcast::channel(16).0,
            live: compositor.state.subscribe(),
            home: home.to_owned(),
            path: home.join("session.json"),
            waiting: Waiting::new(),
            ending: Handle::default(),
        }
    }

    fn entry(name: &str, apps: &[&str]) -> Entry {
        Entry {
            name: name.into(),
            output: Some("eDP-1".into()),
            apps: apps.iter().map(|app| (*app).to_owned()).collect(),
            ..Entry::default()
        }
    }

    fn window(id: u64, app_id: &str, workspace: u64, column: Option<usize>) -> Window {
        Window {
            id,
            app_id: Some(app_id.into()),
            workspace: Some(workspace),
            floating: column.is_none(),
            column: column.map(|column| (column, 1)),
            ..Window::default()
        }
    }

    #[test]
    fn the_file_has_the_workspaces_with_a_name_and_their_apps() {
        let names = [
            Some(HOME_WORKSPACE),
            Some(FIX),
            None,
            Some("agent"),
            Some(GOLEM),
            Some(SCRATCH_WORKSPACE),
        ];
        let mut snapshot = Fake::new(&names).state.borrow().clone();
        // The order in the file is the order on the output, not the order of the IDs.
        snapshot.workspaces[1].index = 9;
        snapshot.workspaces[4].focused = true;
        snapshot.workspaces[0].focused = false;
        snapshot.agents.push(Agent {
            id: 1,
            name: "agent".into(),
            workspace: 4,
            state: AgentState::Running,
        });
        snapshot.windows = vec![
            window(1, "helium", 1, Some(1)),
            window(2, "med", 5, Some(2)),
            window(3, TERMINAL_APP_ID, 5, Some(1)),
            window(4, "dev.iceice666.lazygit.golem", 5, None),
            window(5, "org.gnome.Calculator", 5, None),
            window(6, TERMINAL_APP_ID, 3, Some(1)),
        ];
        let waiting = Waiting::from([(FIX.to_owned(), vec!["med".to_owned()])]);

        let session = Session::of(&snapshot, &waiting);
        let golem = Entry {
            focused: true,
            ..entry(GOLEM, &[TERMINAL_APP_ID, "med"])
        };
        let fix = Entry {
            waiting: true,
            ..entry(FIX, &["med"])
        };
        assert_eq!(session.workspaces, [golem, fix]);

        let json = serde_json::to_string(&session).unwrap();
        assert_eq!(serde_json::from_str::<Session>(&json).unwrap(), session);
        // A later version can add fields, and an older version can read the file.
        let old: Session = serde_json::from_str(r#"{"workspaces":[{"name":"music"}]}"#).unwrap();
        assert_eq!(old.workspaces[0].apps, Vec::<String>::new());
    }

    #[test]
    fn a_workspace_comes_back_on_its_output_if_possible() {
        let mut snapshot = Fake::new(&[Some(HOME_WORKSPACE), None, None, None])
            .state
            .borrow()
            .clone();
        snapshot.workspaces[2].output = Some("HDMI-A-1".into());
        snapshot.workspaces[3].output = Some("HDMI-A-1".into());
        snapshot.windows = vec![window(1, "med", 4, Some(1))];

        assert_eq!(free_workspace(&snapshot, Some("HDMI-A-1")), Some(3));
        assert_eq!(free_workspace(&snapshot, Some("eDP-1")), Some(2));
        // This display is not connected now.
        assert_eq!(free_workspace(&snapshot, Some("DP-2")), Some(2));
        assert_eq!(free_workspace(&snapshot, None), Some(2));
        snapshot.workspaces[1].name = Some("music".into());
        assert_eq!(free_workspace(&snapshot, None), None);
    }

    #[tokio::test]
    async fn the_names_come_back_only_one_time() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(FIX)).unwrap();
        let compositor = Fake::new(&[Some(HOME_WORKSPACE), None]);
        let mut restore = restore(&compositor, &home);
        let saved = Session {
            workspaces: vec![
                entry(GOLEM, &[TERMINAL_APP_ID]),
                Entry {
                    focused: true,
                    ..entry(FIX, &[])
                },
                // The user removed this worktree.
                entry("code/golem/.worktrees/old", &["med"]),
                entry("music", &["med"]),
                entry(HOME_WORKSPACE, &["helium"]),
            ],
        };

        restore.bring_back(&saved).await;
        let names = [
            Some(HOME_WORKSPACE),
            Some(GOLEM),
            Some(FIX),
            Some("music"),
            None,
        ];
        let names = names.map(|name| name.map(str::to_owned));
        assert_eq!(compositor.names(), names);
        assert_eq!(compositor.focused().as_deref(), Some(FIX));
        let mut waiting: Vec<_> = restore.waiting.keys().cloned().collect();
        waiting.sort();
        assert_eq!(waiting, [GOLEM, "music"]);

        // The core starts again in the same session. The user did not go to `music`.
        compositor.take_commands();
        let saved = Session::of(&compositor.state.borrow(), &restore.waiting);
        let mut restore = self::restore(&compositor, &home);
        compositor
            .run(Command::Spawn(vec![TERMINAL_APP_ID.into()]))
            .await
            .unwrap();
        compositor
            .run(Command::MoveWindow {
                window: 1,
                workspace: 2,
            })
            .await
            .unwrap();
        compositor.take_commands();
        restore.bring_back(&saved).await;
        assert_eq!(compositor.take_commands(), []);
        assert_eq!(compositor.names(), names);
        // The workspace of `golem` has a window now, so only `music` still waits.
        assert_eq!(restore.waiting.keys().collect::<Vec<_>>(), ["music"]);
    }

    #[tokio::test]
    async fn a_window_goes_to_its_workspace_if_the_user_left() {
        let home = tempfile::tempdir().unwrap();
        let compositor = Fake::new(&[Some(HOME_WORKSPACE), Some(GOLEM), None]);
        let mut restore = restore(&compositor, home.path());
        let workspace_of = |window: usize| compositor.state.borrow().windows[window].workspace;

        compositor.run(Command::FocusWorkspace(2)).await.unwrap();
        restore
            .open_window(GOLEM, "med", vec!["med".into()])
            .await
            .unwrap();
        assert_eq!(workspace_of(0), Some(2));
        let moved = |command: &Command| matches!(command, Command::MoveWindow { .. });
        assert!(!compositor.take_commands().iter().any(moved));

        // The user goes back to `home` before the second window opens.
        compositor.run(Command::FocusWorkspace(1)).await.unwrap();
        restore
            .open_window(GOLEM, "med", vec!["med".into()])
            .await
            .unwrap();
        assert_eq!(workspace_of(1), Some(2));
        assert!(compositor.take_commands().iter().any(moved));
    }

    #[tokio::test]
    async fn only_terminals_and_development_tools_open_again() {
        let config = Config {
            dev_tools: Vec::new(),
            ..Config::default()
        };
        let command = command("org.gnome.Nautilus", None, &config).await.unwrap();
        assert_eq!(command, None);
    }
}
