//! The windows and the workspaces that the bar shows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::apps;
use crate::compositor::{Snapshot, Window, Workspace};
use crate::place::Place;

/// One bar for each output that is on.
pub type Bars = Vec<Bar>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bar {
    pub output: String,
    pub workspaces: Vec<Group>,
}

/// A workspace and its windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: u64,
    /// The name of the project, or of the workspace.
    pub title: String,
    pub branch: Option<String>,
    /// Whether the output shows this workspace.
    pub active: bool,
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
    let bar = |output: &String| {
        let mut workspaces: Vec<_> = snapshot
            .workspaces
            .iter()
            .filter(|workspace| workspace.output.as_ref() == Some(output))
            .collect();
        workspaces.sort_by_key(|workspace| workspace.index);
        let groups = workspaces.into_iter().filter_map(|workspace| {
            let mut windows: Vec<_> = snapshot
                .windows
                .iter()
                .filter(|window| window.workspace == Some(workspace.id))
                .collect();
            // The floating windows have no column, and they are the last ones.
            windows.sort_by_key(|window| (window.column.is_none(), window.column, window.id));
            (workspace.active || !windows.is_empty())
                .then(|| group(workspace, &windows, home, &icon))
        });
        Bar {
            output: output.clone(),
            workspaces: groups.collect(),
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
        active: workspace.active,
        windows: windows.iter().map(item).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::golem;

    #[test]
    fn each_output_has_its_own_workspaces() {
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
        };
        let bars = bars(&snapshot, &home, |id| Some(id.into()));
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].output, "HDMI-A-1");
        assert_eq!(bars[0].workspaces[0].title, "1");

        let laptop = &bars[1].workspaces;
        // The empty workspace `scratch` is not in the bar.
        let titles: Vec<_> = laptop.iter().map(|group| &*group.title).collect();
        assert_eq!(titles, ["home", "golem"]);
        assert_eq!(laptop[1].branch.as_deref(), Some("main"));
        let ids: Vec<_> = laptop[1].windows.iter().map(|item| item.id).collect();
        assert_eq!(ids, [3, 2, 1]);
        assert_eq!(laptop[1].windows[1].title.as_deref(), Some("window 2"));
        assert_eq!(laptop[1].windows[0].title, None);
    }
}
