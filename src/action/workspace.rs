//! Closes a workspace. The files of the project stay.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};

use super::{Context, HOME_WORKSPACE, SCRATCH_WORKSPACE, lazygit_app_id};
use crate::compositor::{Command, Compositor, Snapshot, Workspace};
use crate::place::Place;

/// After this time, an open window probably asks the user something.
const CLOSE_DELAY: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Closes the windows of the focused workspace, and removes its name. The compositor removes an
/// empty workspace without a name when the user leaves it.
pub async fn close(context: &Context, compositor: &impl Compositor) -> Result<()> {
    let snapshot = &context.snapshot;
    let workspace = snapshot
        .focused_workspace()
        .context("No workspace has the focus")?;
    ensure!(
        workspace.name.as_deref() != Some(HOME_WORKSPACE),
        "Tatami does not close the workspace \"{HOME_WORKSPACE}\""
    );
    ensure!(
        !has_agent(snapshot, workspace.id),
        "An AI agent uses this workspace. To close it, stop the agent in the bar."
    );

    let lazygit = match context.place() {
        Place::Checkout(checkout) => Some(lazygit_app_id(&checkout.path)),
        _ => None,
    };
    let windows = windows_of(snapshot, Some(workspace.id), lazygit.as_deref());
    ensure!(
        close_windows(&windows, context, compositor).await?,
        "The workspace still has open windows. It is not closed."
    );

    // The user can do other things while a window asks a question.
    let live = context.live.borrow().clone();
    let mut workspaces = live.workspaces.iter();
    let Some(workspace) = workspaces.find(|other| other.id == workspace.id) else {
        return Ok(());
    };
    if workspace.name.is_some() {
        compositor
            .run(Command::UnnameWorkspace(workspace.id))
            .await?;
    }
    match neighbor(&live, workspace) {
        Some(neighbor) if workspace.focused => {
            compositor.run(Command::FocusWorkspace(neighbor)).await
        }
        _ => Ok(()),
    }
}

/// The nearest workspace on the same output that the user works with.
fn neighbor(snapshot: &Snapshot, closed: &Workspace) -> Option<u64> {
    let workspaces = snapshot.workspaces.iter().filter(|workspace| {
        workspace.id != closed.id
            && workspace.output == closed.output
            && workspace.name.as_deref() != Some(SCRATCH_WORKSPACE)
            && !has_agent(snapshot, workspace.id)
            && (workspace.name.is_some() || !snapshot.is_empty(workspace.id))
    });
    // If two have the same distance, prefer the one above.
    let nearest = workspaces.min_by_key(|workspace| {
        let is_below = workspace.index > closed.index;
        (workspace.index.abs_diff(closed.index), is_below)
    });
    nearest.map(|workspace| workspace.id)
}

fn has_agent(snapshot: &Snapshot, workspace: u64) -> bool {
    let mut agents = snapshot.agents.iter();
    agents.any(|agent| agent.workspace == workspace)
}

/// The windows on a workspace, and the lazygit window of its project, which can be hidden.
pub fn windows_of(
    snapshot: &Snapshot,
    workspace: Option<u64>,
    lazygit: Option<&str>,
) -> HashSet<u64> {
    let windows = snapshot.windows.iter().filter(|window| {
        (workspace.is_some() && window.workspace == workspace)
            || (lazygit.is_some() && window.app_id.as_deref() == lazygit)
    });
    windows.map(|window| window.id).collect()
}

/// Asks the windows to close, and waits. Returns whether all of them closed.
pub async fn close_windows(
    windows: &HashSet<u64>,
    context: &Context,
    compositor: &impl Compositor,
) -> Result<bool> {
    for window in windows {
        compositor.run(Command::CloseWindow(*window)).await?;
    }
    if wait_until_closed(windows, context, CLOSE_DELAY).await {
        return Ok(true);
    }
    // For example, a terminal asks before it stops a program. Show the question to the user.
    let open = context
        .live
        .borrow()
        .windows
        .iter()
        .map(|window| window.id)
        .find(|id| windows.contains(id));
    if let Some(window) = open {
        compositor.run(Command::FocusWindow(window)).await?;
    }
    Ok(wait_until_closed(windows, context, CLOSE_TIMEOUT).await)
}

async fn wait_until_closed(windows: &HashSet<u64>, context: &Context, limit: Duration) -> bool {
    let mut live = context.live.clone();
    let closed = live.wait_for(|snapshot| {
        !snapshot
            .windows
            .iter()
            .any(|window| windows.contains(&window.id))
    });
    tokio::time::timeout(limit, closed).await.is_ok()
}
