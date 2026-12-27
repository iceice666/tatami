//! Opens and closes the workspace of a worktree.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use tokio::process::Command as Process;

use super::{Context, envrc, lazygit_app_id, open_terminal, output, program};
use crate::compositor::{Command, Compositor};
use crate::git::{self, Repo};
use crate::ipc::{AskEnvrc, Event};
use crate::place::workspace_name;

/// After this time, an open window probably asks the user something.
const CLOSE_DELAY: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Goes to the workspace of a worktree. Creates the workspace if it does not exist.
pub async fn open(path: &Path, context: &Context, compositor: &impl Compositor) -> Result<()> {
    let repo = find(path)?;
    if let Some(workspace) = context.workspace_of(&repo.root) {
        return compositor.run(Command::FocusWorkspace(workspace.id)).await;
    }

    let snapshot = &context.snapshot;
    let output = context.output();
    let workspace = snapshot
        .workspaces
        .iter()
        .filter(|workspace| {
            workspace.name.is_none()
                && workspace.output == output
                && !snapshot
                    .windows
                    .iter()
                    .any(|window| window.workspace == Some(workspace.id))
        })
        // Prefer the current workspace, and then the one at the end, which niri always keeps.
        .max_by_key(|workspace| (workspace.focused, workspace.index))
        .context("There is no empty workspace")?
        .id;

    // Set the name first, so that the message after the switch shows the project.
    compositor
        .run(Command::NameWorkspace {
            workspace,
            name: workspace_name(&repo.root, &context.home),
        })
        .await?;
    compositor.run(Command::FocusWorkspace(workspace)).await?;
    open_terminal(Some(&repo.root), compositor).await
}

/// Creates a worktree for a branch, and opens it. Creates the branch if it does not exist.
pub async fn create(
    repo: &Path,
    branch: &str,
    context: &Context,
    compositor: &impl Compositor,
) -> Result<()> {
    let main = find(repo)?.main_root;
    // Git also replaces a name such as `@{-1}` with the name of the branch.
    let branch = git(&main, &["check-ref-format", "--branch", branch.trim()]).await?;
    let branch = branch.trim();

    let existing = git::worktrees(&main)
        .into_iter()
        .chain(git::open(&main))
        .find(|worktree| worktree.branch == branch);
    if let Some(worktree) = existing {
        return open(&worktree.root, context, compositor).await;
    }

    let root = main.join(".worktrees").join(branch);
    let root_text = root.to_str().context("the path is not valid UTF-8")?;
    // The patterns also match the branches below this name, such as `feat/x` for `feat`.
    let known = git(
        &main,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/heads/{branch}"),
            &format!("refs/remotes/*/{branch}"),
        ],
    )
    .await?
    .lines()
    .any(|name| name.ends_with(&format!("/{branch}")));
    if known {
        // If only a remote has this branch, Git creates a local branch that follows it.
        git(&main, &["worktree", "add", root_text, branch]).await?;
    } else {
        git(&main, &["worktree", "add", "-b", branch, root_text]).await?;
    }

    let question = trust_envrc(&main, &root).await?;
    open(&root, context, compositor).await?;
    if let Some(content) = question {
        context.send(Event::AskEnvrc(AskEnvrc {
            path: root.join(".envrc"),
            content,
            output: context.output(),
        }))?;
    }
    Ok(())
}

/// Allows the `.envrc` file of a new worktree if it is the same as the allowed file of the main
/// worktree. If not, returns the content, because the user must decide.
async fn trust_envrc(main: &Path, root: &Path) -> Result<Option<String>> {
    let path = root.join(".envrc");
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let main_path = main.join(".envrc");
    let main_is_allowed = envrc(main)
        .await?
        .is_some_and(|envrc| envrc.is_allowed() && envrc.path == main_path);
    if main_is_allowed && std::fs::read_to_string(main_path)? == content {
        allow_envrc(&path, &content).await?;
        return Ok(None);
    }
    Ok(Some(content))
}

/// Allows an `.envrc` file, but only with the content that the user saw.
pub async fn allow_envrc(path: &Path, content: &str) -> Result<()> {
    ensure!(
        std::fs::read_to_string(path)? == content,
        "{} changed. It is not allowed.",
        path.display()
    );
    output(Process::new(program("direnv")?).arg("allow").arg(path)).await?;
    Ok(())
}

/// Closes the windows of a worktree, and removes the worktree. The branch stays.
pub async fn close(path: &Path, context: &Context, compositor: &impl Compositor) -> Result<()> {
    let repo = find(path)?;
    let title = format!("{} · {}", repo.name, repo.branch);
    ensure!(
        repo.root != repo.main_root,
        "{title} is the main worktree. Tatami does not remove it."
    );
    if repo.branch.starts_with('@') {
        // A branch, or a copy of a remote branch, can have the same commits.
        let args = [
            "for-each-ref",
            "--count=1",
            "--contains=HEAD",
            "refs/heads",
            "refs/remotes",
        ];
        ensure!(
            !git(&repo.root, &args).await?.is_empty(),
            "{title} has commits that are not in a branch. They could be lost."
        );
    }
    let changes = git(&repo.root, &["status", "--porcelain"]).await?;
    ensure!(
        changes.is_empty(),
        "{title} has {} uncommitted changes",
        changes.lines().count()
    );

    let workspace = context
        .workspace_of(&repo.root)
        .map(|workspace| workspace.id);
    let lazygit = lazygit_app_id(&repo.root);
    let windows: HashSet<_> = context
        .snapshot
        .windows
        .iter()
        .filter(|window| {
            workspace.is_some_and(|id| window.workspace == Some(id))
                || window.app_id.as_deref() == Some(&*lazygit)
        })
        .map(|window| window.id)
        .collect();
    for window in &windows {
        compositor.run(Command::CloseWindow(*window)).await?;
    }
    if !wait_until_closed(&windows, context, CLOSE_DELAY).await {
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
        ensure!(
            wait_until_closed(&windows, context, CLOSE_TIMEOUT).await,
            "{title} still has open windows. The worktree is not removed."
        );
    }

    // Git checks again that there are no changes.
    let root = repo.root.to_str().context("the path is not valid UTF-8")?;
    git(&repo.main_root, &["worktree", "remove", root]).await?;
    remove_empty_parents(&repo);

    if let Some(workspace) = workspace {
        compositor.run(Command::UnnameWorkspace(workspace)).await?;
    }
    Ok(())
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

/// The branch `feat/a` is in the directory `.worktrees/feat/a`. Git does not remove `feat`.
fn remove_empty_parents(repo: &Repo) {
    let worktrees = repo.main_root.join(".worktrees");
    repo.root
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(&worktrees) && *dir != worktrees)
        // This fails if the directory is not empty.
        .take_while(|dir| std::fs::remove_dir(dir).is_ok())
        .for_each(drop);
}

fn find(path: &Path) -> Result<Repo> {
    path.canonicalize()
        .ok()
        .and_then(|path| git::find(&path))
        .with_context(|| format!("{} is not a Git repository", path.display()))
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    output(Process::new(program("git")?).arg("-C").arg(dir).args(args)).await
}
