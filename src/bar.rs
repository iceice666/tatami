//! The windows and the workspaces that the bar shows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::apps;
use crate::compositor::{Agent, Snapshot, Window, Workspace};
use crate::place::Place;

/// One bar for each output that is on.
pub type Bars = Vec<Bar>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bar {
    pub output: String,
    /// The workspace that the output shows.
    pub workspace: Option<Group>,
    /// All AI agents that use a screen.
    pub agents: Vec<Agent>,
    /// The windows on hidden workspaces that need the user.
    pub waiting: Vec<Waiting>,
    /// The apps that get a stream of a screen or a window.
    pub shares: Vec<Share>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub session: u64,
    /// The title of the window, or `None` if the app gets a screen.
    pub window: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub window: u64,
    /// The project of its workspace.
    pub place: String,
    pub icon: Option<PathBuf>,
}

/// A workspace and its windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: u64,
    /// The name of the project, or of the workspace.
    pub title: String,
    pub branch: Option<String>,
    pub windows: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    /// Only the focused window has a title.
    pub title: Option<String>,
    pub icon: Option<PathBuf>,
    pub urgent: bool,
}

/// Starts a task that calculates the content of the bars after each change.
pub fn start(mut snapshots: watch::Receiver<Snapshot>, home: PathBuf) -> watch::Receiver<Bars> {
    let (sender, receiver) = watch::channel(Bars::new());
    let home: Arc<Path> = home.into();
    tokio::spawn(async move {
        while snapshots.changed().await.is_ok() {
            let snapshot = snapshots.borrow_and_update().clone();
            let home = home.clone();
            // This reads files: the branch of each project, and the icons.
            let read = move || bars(&snapshot, &home, apps::window_icon);
            if let Ok(new) = tokio::task::spawn_blocking(read).await {
                sender.send_if_modified(|old| {
                    let is_new = *old != new;
                    *old = new;
                    is_new
                });
            }
        }
    });
    receiver
}

fn bars(snapshot: &Snapshot, home: &Path, icon: impl Fn(&str) -> Option<PathBuf>) -> Bars {
    let mut outputs: Vec<&String> = snapshot
        .workspaces
        .iter()
        .filter_map(|workspace| workspace.output.as_ref())
        .collect();
    outputs.sort();
    outputs.dedup();
    let hidden = |workspace: &&Workspace| !workspace.active;
    let waiting = snapshot.windows.iter().filter(|window| window.urgent);
    let waiting = waiting.filter_map(|window| {
        let mut workspaces = snapshot.workspaces.iter().filter(hidden);
        let workspace = workspaces.find(|workspace| window.workspace == Some(workspace.id))?;
        let place = Place::from_workspace_name(workspace.name.as_deref(), home);
        Some(Waiting {
            window: window.id,
            place: match place {
                Place::Checkout(checkout) => format!("{} · {}", checkout.repo, checkout.branch),
                Place::Named { name, .. } => name,
                Place::Unbound => format!("Workspace {}", workspace.index),
            },
            icon: window.app_id.as_deref().and_then(&icon),
        })
    });
    let waiting: Vec<_> = waiting.collect();
    let shares = snapshot.shares.iter().map(|share| Share {
        session: share.session,
        window: share.window.map(|id| {
            let window = snapshot.windows.iter().find(|window| window.id == id);
            window.map_or_else(String::new, |window| window.title.clone())
        }),
    });
    let shares: Vec<_> = shares.collect();
    let bar = |output: &String| {
        let mut workspaces = snapshot.workspaces.iter();
        let active = workspaces
            .find(|workspace| workspace.active && workspace.output.as_ref() == Some(output));
        let workspace = active.map(|workspace| {
            let mut windows: Vec<_> = snapshot
                .windows
                .iter()
                .filter(|window| window.workspace == Some(workspace.id))
                .collect();
            // The floating windows have no column, and they are the last ones.
            windows.sort_by_key(|window| (window.column.is_none(), window.column, window.id));
            group(workspace, &windows, home, &icon)
        });
        Bar {
            output: output.clone(),
            workspace,
            agents: snapshot.agents.clone(),
            waiting: waiting.clone(),
            shares: shares.clone(),
        }
    };
    outputs.into_iter().map(bar).collect()
}

fn group(
    workspace: &Workspace,
    windows: &[&Window],
    home: &Path,
    icon: &impl Fn(&str) -> Option<PathBuf>,
) -> Group {
    let (title, branch) = match Place::from_workspace_name(workspace.name.as_deref(), home) {
        Place::Checkout(checkout) => (checkout.repo, Some(checkout.branch)),
        Place::Named { name, .. } => (name, None),
        Place::Unbound => (workspace.index.to_string(), None),
    };
    let item = |window: &&Window| Item {
        id: window.id,
        title: window.focused.then(|| window.title.clone()),
        icon: window.app_id.as_deref().and_then(icon),
        urgent: window.urgent,
    };
    Group {
        id: workspace.id,
        title,
        branch,
        windows: windows.iter().map(item).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor;
    use crate::git::tests::golem;

    #[test]
    fn each_output_shows_its_active_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        golem(&home.join("code"));
        let workspace = |id, index, name: Option<&str>, output: &str, active| Workspace {
            id,
            index,
            name: name.map(Into::into),
            output: Some(output.into()),
            active,
            ..Workspace::default()
        };
        let window = |id, workspace, column| Window {
            id,
            app_id: Some("app".into()),
            title: format!("window {id}"),
            workspace: Some(workspace),
            focused: id == 2,
            urgent: id == 4 || id == 1,
            column,
            ..Window::default()
        };
        let snapshot = Snapshot {
            workspaces: vec![
                workspace(1, 2, Some("code/golem"), "eDP-1", true),
                workspace(2, 1, Some("home"), "eDP-1", false),
                workspace(3, 3, Some("scratch"), "eDP-1", false),
                workspace(4, 1, None, "HDMI-A-1", true),
            ],
            windows: vec![
                window(1, 1, None),
                window(2, 1, Some((2, 1))),
                window(3, 1, Some((1, 1))),
                window(4, 2, Some((1, 1))),
            ],
            agents: Vec::new(),
            shares: [(7, None), (8, Some(3))]
                .map(|(session, window)| compositor::Share { session, window })
                .into(),
        };
        let bars = bars(&snapshot, &home, |id| Some(id.into()));
        assert_eq!(bars.len(), 2);
        let shares = bars[0].shares.iter();
        let shares = shares.map(|share| (share.session, share.window.as_deref()));
        assert_eq!(
            shares.collect::<Vec<_>>(),
            [(7, None), (8, Some("window 3"))]
        );
        // Window 1 is on the visible workspace, so its own part of the bar shows it.
        for bar in &bars {
            let waiting = bar.waiting.iter().map(|one| (one.window, &*one.place));
            assert_eq!(waiting.collect::<Vec<_>>(), [(4, "home")]);
        }
        assert_eq!(bars[0].output, "HDMI-A-1");
        assert_eq!(bars[0].workspace.as_ref().unwrap().title, "1");

        let laptop = bars[1].workspace.as_ref().unwrap();
        assert_eq!(laptop.title, "golem");
        assert_eq!(laptop.branch.as_deref(), Some("main"));
        let ids: Vec<_> = laptop.windows.iter().map(|item| item.id).collect();
        assert_eq!(ids, [3, 2, 1]);
        assert_eq!(laptop.windows[1].title.as_deref(), Some("window 2"));
        assert_eq!(laptop.windows[0].title, None);
    }
}
