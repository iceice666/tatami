//! The actions that `tatami ctl` can start.

pub mod launch;
mod workspace;
mod worktree;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command as Process;
use tokio::sync::{broadcast, watch};

use crate::compositor::{Command, Compositor, Snapshot, Workspace};
use crate::config::Config;
use crate::git;
use crate::ipc::{self, Clip, Event};
use crate::keys::HardwareKey;
use crate::place::{Checkout, Place, workspace_name};

/// Repositories in this directory (relative to `$HOME`) are bound automatically.
const CODE_DIR: &str = "code";
pub const TERMINAL_APP_ID: &str = "com.mitchellh.ghostty";
/// The first workspace. It has no project.
pub const HOME_WORKSPACE: &str = "home";
/// Hidden lazygit windows are on this workspace. The core creates it when it hides the first one.
pub const SCRATCH_WORKSPACE: &str = "scratch";
pub const LAZYGIT_APP_ID_PREFIX: &str = "dev.iceice666.lazygit.";
pub const LAZYGIT_WIDTH: f64 = 90.0;
pub const LAZYGIT_HEIGHT: f64 = 89.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, clap::Subcommand)]
pub enum Action {
    /// Open a terminal in the project directory
    Terminal,
    /// Show or hide lazygit for the project
    Lazygit,
    /// Select a just recipe of the project and run it
    Just,
    /// Run a recipe. Only the shell uses this action.
    #[command(skip)]
    RunRecipe { justfile: PathBuf, recipe: String },
    /// Change the name of the workspace
    Rename,
    /// Close the windows of the workspace, and remove the workspace. The files stay.
    CloseWorkspace,
    /// Give a workspace this name. An empty name removes the old one. Only the shell uses this
    /// action.
    #[command(skip)]
    SetName { workspace: u64, name: String },
    /// Open or close the history of the clipboard
    Clipboard,
    /// Copy an old entry of the clipboard again. Only the shell uses this action and the next two.
    #[command(skip)]
    CopyClip { id: u64 },
    #[command(skip)]
    RemoveClip { id: u64 },
    #[command(skip)]
    ClearClipboard,
    /// Report that the shell in the focused terminal changed its directory
    Cwd {
        #[arg(value_parser = absolute)]
        path: PathBuf,
    },
    /// Open or close the Launchpad
    Launchpad,
    /// Open or close the launcher: a search for apps, windows, projects, and commands
    Launcher,
    /// Open an app, or go to its window
    Launch {
        /// The desktop ID, for example org.gnome.Nautilus
        id: String,
        /// Open a new window, even if the app already has one
        #[arg(long)]
        new_window: bool,
    },
    /// Go to the workspace of a worktree, or create the workspace
    Open {
        #[arg(value_parser = absolute)]
        path: PathBuf,
    },
    /// Create a worktree for a branch, and open it
    NewWorktree {
        #[arg(value_parser = absolute)]
        repo: PathBuf,
        branch: String,
    },
    /// Close the windows of a worktree, and remove the worktree
    CloseWorktree {
        #[arg(value_parser = absolute)]
        path: PathBuf,
    },
    /// Open or close the control center
    ControlCenter,
    /// Go to a window that needs you, for example a terminal that rang the bell
    Attention,
    /// Open or close the menu for an external display
    Projection,
    /// Do the action of a hardware key
    Key { key: HardwareKey },
    /// Record a part of the screen to a file, or stop the recording
    Record,
    /// Turn off the screens until the next input
    ScreensOff,
    /// Read the colors again
    ReloadTheme,
    /// Show a picture behind the windows
    Wallpaper {
        #[arg(value_parser = absolute)]
        path: PathBuf,
    },
    /// Let direnv load an `.envrc` file with this content. Only the shell uses this action.
    #[command(skip)]
    AllowEnvrc { path: PathBuf, content: String },
}

/// The core has a different working directory from the client.
fn absolute(path: &str) -> std::io::Result<PathBuf> {
    std::path::absolute(path)
}

/// The state at the moment when the user started the action.
pub struct Context {
    pub home: PathBuf,
    pub config: Config,
    pub snapshot: Snapshot,
    /// The current state, for the actions that wait for a change.
    pub live: watch::Receiver<Snapshot>,
    pub events: broadcast::Sender<Event>,
}

impl Context {
    fn place(&self) -> Place {
        let name = self
            .snapshot
            .focused_workspace()
            .and_then(|workspace| workspace.name.as_deref());
        Place::from_workspace_name(name, &self.home)
    }

    fn code_dir(&self) -> PathBuf {
        self.home.join(CODE_DIR)
    }

    /// The output that has the focus.
    pub fn output(&self) -> Option<String> {
        self.snapshot.focused_workspace()?.output.clone()
    }

    /// The workspace of a worktree. One worktree has only one workspace.
    fn workspace_of(&self, root: &Path) -> Option<&Workspace> {
        self.snapshot.workspaces.iter().find(|workspace| {
            matches!(
                Place::from_workspace_name(workspace.name.as_deref(), &self.home),
                Place::Checkout(checkout) if checkout.path == root
            )
        })
    }

    /// An empty workspace without a name, on the output that has the focus.
    fn free_workspace(&self) -> Result<u64> {
        let output = self.output();
        self.snapshot
            .workspaces
            .iter()
            .filter(|workspace| {
                workspace.name.is_none()
                    && workspace.output == output
                    && self.snapshot.is_empty(workspace.id)
            })
            // Prefer the current workspace, and then the one at the end, which niri always keeps.
            .max_by_key(|workspace| (workspace.focused, workspace.index))
            .map(|workspace| workspace.id)
            .context("There is no empty workspace")
    }

    fn send(&self, event: Event) -> Result<()> {
        self.events
            .send(event)
            .map(drop)
            .map_err(|_| anyhow!("`tatami shell` is not running"))
    }
}

pub async fn run(action: Action, context: &Context, compositor: &impl Compositor) -> Result<()> {
    match action {
        Action::Terminal => terminal(context, compositor).await,
        Action::ScreensOff => compositor.run(Command::TurnOffScreens).await,
        Action::Lazygit => lazygit(context, compositor).await,
        Action::Just => just(context).await,
        Action::RunRecipe { justfile, recipe } => run_recipe(&justfile, recipe, compositor).await,
        Action::Rename => rename(context),
        Action::CloseWorkspace => workspace::close(context, compositor).await,
        Action::SetName { workspace, name } => {
            let name = name.trim().to_owned();
            let command = match name.is_empty() {
                true => Command::UnnameWorkspace(workspace),
                false => Command::NameWorkspace { workspace, name },
            };
            compositor.run(command).await
        }
        Action::Clipboard => clipboard(context).await,
        Action::CopyClip { id } => copy_clip(id, compositor).await,
        Action::RemoveClip { id } => remove_clip(id).await,
        Action::ClearClipboard => {
            output(Process::new(program("cliphist")?).arg("wipe")).await?;
            Ok(())
        }
        Action::Cwd { path } => bind(&path, context, compositor).await,
        Action::Launchpad => launch::launchpad(context),
        Action::Launcher => launch::launcher(context),
        Action::Launch { id, new_window } => {
            launch::launch(&id, new_window, context, compositor).await
        }
        Action::Open { path } => worktree::open(&path, context, compositor).await,
        Action::NewWorktree { repo, branch } => {
            worktree::create(&repo, &branch, context, compositor).await
        }
        Action::CloseWorktree { path } => worktree::close(&path, context, compositor).await,
        Action::ControlCenter => context.send(Event::ControlCenter(context.output())),
        Action::Projection => context.send(Event::Projection(context.output())),
        Action::Attention => {
            let mut windows = context.snapshot.windows.iter();
            match windows.find(|window| window.urgent) {
                Some(window) => compositor.run(Command::FocusWindow(window.id)).await,
                None => bail!("No window needs you"),
            }
        }
        Action::ReloadTheme => {
            context.send(Event::Theme)?;
            compositor.run(Command::ReloadTheme).await
        }
        Action::Wallpaper { path } => compositor.run(Command::Wallpaper(path)).await,
        Action::Key { .. } | Action::Record => {
            unreachable!("the core handles this action")
        }
        Action::AllowEnvrc { path, content } => worktree::allow_envrc(&path, &content).await,
    }
}

async fn terminal(context: &Context, compositor: &impl Compositor) -> Result<()> {
    open_terminal(context.place().dir(), compositor).await
}

async fn open_terminal(dir: Option<&Path>, compositor: &impl Compositor) -> Result<()> {
    compositor.run(Command::Spawn(terminal_command(dir)?)).await
}

/// The command that opens a terminal. Without a directory, the terminal selects one.
pub fn terminal_command(dir: Option<&Path>) -> Result<Vec<String>> {
    let mut command = vec![program("ghostty")?];
    if let Some(dir) = dir {
        command.push(format!("--working-directory={}", dir.display()));
    }
    Ok(command)
}

async fn lazygit(context: &Context, compositor: &impl Compositor) -> Result<()> {
    let checkout = match context.place() {
        Place::Checkout(checkout) => checkout,
        Place::Named { name, .. } => bail!("Workspace \"{name}\" is not a Git repository"),
        Place::Unbound => bail!(UNBOUND),
    };
    let app_id = lazygit_app_id(&checkout.path);
    let snapshot = &context.snapshot;
    let workspace = snapshot
        .focused_workspace()
        .context("No workspace has the focus")?;

    let window = snapshot
        .windows
        .iter()
        .find(|window| window.app_id.as_deref() == Some(&*app_id));
    let Some(window) = window else {
        return spawn_lazygit(&checkout, &app_id, compositor).await;
    };

    if window.workspace == Some(workspace.id) {
        let scratch = scratch(context, compositor).await?;
        return compositor
            .run(Command::MoveWindow {
                window: window.id,
                workspace: scratch,
            })
            .await;
    }

    compositor
        .run(Command::MoveWindow {
            window: window.id,
            workspace: workspace.id,
        })
        .await?;
    compositor.run(Command::FocusWindow(window.id)).await?;
    // The window can come from an output with a different size.
    compositor
        .run(Command::ResizeWindow {
            window: window.id,
            width: LAZYGIT_WIDTH,
            height: LAZYGIT_HEIGHT,
        })
        .await?;
    // The compositor can center the window only after the window has its new size.
    tokio::time::sleep(Duration::from_millis(100)).await;
    compositor.run(Command::CenterWindow(window.id)).await
}

/// The workspace for hidden windows. This creates it if it does not exist.
async fn scratch(context: &Context, compositor: &impl Compositor) -> Result<u64> {
    if let Some(workspace) = context.snapshot.workspace_named(SCRATCH_WORKSPACE) {
        return Ok(workspace.id);
    }
    let workspace = context.free_workspace()?;
    compositor
        .run(Command::NameWorkspace {
            workspace,
            name: SCRATCH_WORKSPACE.into(),
        })
        .await?;
    Ok(workspace)
}

async fn spawn_lazygit(
    checkout: &Checkout,
    app_id: &str,
    compositor: &impl Compositor,
) -> Result<()> {
    check_envrc(&checkout.path).await?;
    let path = checkout.path.display();
    let command = vec![
        program("ghostty")?,
        "--gtk-single-instance=false".into(),
        format!("--class={app_id}"),
        "--confirm-close-surface=false".into(),
        format!("--title=lazygit: {} · {}", checkout.repo, checkout.branch),
        format!("--working-directory={path}"),
        "-e".into(),
        program("direnv")?,
        "exec".into(),
        path.to_string(),
        program("lazygit")?,
    ];
    compositor.run(Command::Spawn(command)).await
}

/// Each worktree has its own app ID, so each worktree has its own lazygit window.
fn lazygit_app_id(root: &Path) -> String {
    // FNV-1a. The result must stay the same after an update of Tatami or Rust, because the core
    // must find the windows that it opened before.
    let hash = root
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{LAZYGIT_APP_ID_PREFIX}repo{hash:016x}")
}

/// Shows the recipes of the project in the launcher.
async fn just(context: &Context) -> Result<()> {
    let place = context.place();
    let Some(dir) = place.dir() else {
        match place {
            Place::Named { name, .. } => bail!("Workspace \"{name}\" has no directory"),
            _ => bail!(UNBOUND),
        }
    };

    let just = program("just")?;
    let dump = output(
        Process::new(&just)
            .args(["--dump", "--dump-format", "json"])
            .current_dir(dir),
    )
    .await?;
    let dump: Dump = serde_json::from_str(&dump).context("cannot read the output of just")?;
    let justfile = dump.source.canonicalize()?;
    // just also searches the parent directories. In a linked worktree without a justfile, it
    // finds the justfile of the main worktree, and the recipe would run there.
    if !justfile.starts_with(dir) {
        bail!(
            "The justfile is outside this worktree: {}",
            justfile.display()
        );
    }

    // The JSON object is sorted by name. The summary has the order of the file.
    let order = output(
        Process::new(&just)
            .arg("--justfile")
            .arg(&justfile)
            .args(["--summary", "--unsorted"]),
    )
    .await?;
    let recipes = dump.public(&order);
    ensure!(!recipes.is_empty(), "The justfile has no public recipes");
    context.send(Event::Recipes(ipc::Recipes {
        justfile,
        recipes,
        output: context.output(),
    }))
}

async fn run_recipe(justfile: &Path, recipe: String, compositor: &impl Compositor) -> Result<()> {
    let just_dir = justfile
        .parent()
        .context("the justfile has no parent directory")?;
    check_envrc(just_dir).await?;
    let command = vec![
        program("ghostty")?,
        "--gtk-single-instance=false".into(),
        format!("--title=just {recipe}: {}", just_dir.display()),
        format!("--working-directory={}", just_dir.display()),
        "-e".into(),
        program("direnv")?,
        "exec".into(),
        just_dir.display().to_string(),
        program("just")?,
        "--justfile".into(),
        justfile.display().to_string(),
        "--working-directory".into(),
        just_dir.display().to_string(),
        recipe,
    ];
    compositor.run(Command::Spawn(command)).await
}

/// The part of `just --dump --dump-format json` that Tatami uses.
#[derive(Deserialize)]
struct Dump {
    source: PathBuf,
    recipes: std::collections::HashMap<String, Recipe>,
}

#[derive(Deserialize)]
struct Recipe {
    doc: Option<String>,
    private: bool,
}

impl Dump {
    /// The name and the description of each public recipe.
    fn public(&self, order: &str) -> Vec<(String, String)> {
        let recipes = order.split_whitespace();
        let recipes = recipes.filter_map(|name| Some((name, self.recipes.get(name)?)));
        recipes
            .filter(|(_, recipe)| !recipe.private)
            .map(|(name, recipe)| (name.to_owned(), recipe.doc.clone().unwrap_or_default()))
            .collect()
    }
}

/// Asks for a new name in the launcher.
fn rename(context: &Context) -> Result<()> {
    let workspace = context.snapshot.focused_workspace();
    let workspace = workspace.context("No workspace has the focus")?;
    context.send(Event::Rename(ipc::Rename {
        workspace: workspace.id,
        name: workspace.name.clone().unwrap_or_default(),
        output: context.output(),
    }))
}

/// Shows the history of the clipboard. `cliphist` records it.
async fn clipboard(context: &Context) -> Result<()> {
    let mut list = Process::new(program("cliphist")?);
    // The search uses this text, so it is longer than one line on the screen.
    let lines = list
        .args(["-preview-width", "400", "list"])
        .output()
        .await?;
    // `cliphist` stops with an error if it did not record anything until now.
    let lines = String::from_utf8_lossy(&lines.stdout);
    context.send(Event::Clipboard(ipc::Clipboard {
        clips: lines.lines().filter_map(clip).collect(),
        output: context.output(),
    }))
}

/// Each line has the ID of an entry and the start of its text. The line of a picture is, for example,
/// `12\t[[ binary data 3 KiB png 640x480 ]]`.
fn clip(line: &str) -> Option<Clip> {
    let (id, text) = line.split_once('\t')?;
    let binary = text.strip_prefix("[[ binary data ");
    let binary = binary.and_then(|text| text.strip_suffix(" ]]"));
    let is_image = binary.is_some_and(|about| about.split(' ').count() == 4);
    Some(Clip {
        id: id.parse().ok()?,
        text: binary.unwrap_or(text).trim().to_owned(),
        is_image,
    })
}

async fn copy_clip(id: u64, compositor: &impl Compositor) -> Result<()> {
    // `wl-copy` runs until a different app copies something.
    let command = [
        &program("sh")?,
        "-c",
        r#""$1" decode "$2" | "$3""#,
        "sh",
        &program("cliphist")?,
        &id.to_string(),
        &program("wl-copy")?,
    ];
    compositor
        .run(Command::Spawn(command.map(str::to_owned).to_vec()))
        .await
}

async fn remove_clip(id: u64) -> Result<()> {
    let mut child = Process::new(program("cliphist")?)
        .arg("delete")
        .stdin(Stdio::piped())
        .spawn()
        .context("cannot start cliphist")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    stdin.write_all(format!("{id}\t\n").as_bytes()).await?;
    drop(stdin);
    let status = child.wait().await?;
    ensure!(status.success(), "Cannot remove the entry");
    Ok(())
}

/// Gives the focused workspace the name of the repository that contains `path`.
///
/// This does nothing if the workspace already has a name.
async fn bind(path: &Path, context: &Context, compositor: &impl Compositor) -> Result<()> {
    let snapshot = &context.snapshot;
    let Some(workspace) = snapshot.focused_workspace() else {
        return Ok(());
    };
    // All Ghostty windows have the same process, so the core cannot find the window of the shell.
    // It uses the focused window, because the user normally types `cd` in that window.
    let in_terminal = snapshot
        .focused_window()
        .is_some_and(|window| window.app_id.as_deref() == Some(TERMINAL_APP_ID));
    if workspace.name.is_some() || !in_terminal {
        return Ok(());
    }

    let code = context.code_dir().canonicalize()?;
    let Some(repo) = git::find(&path.canonicalize()?) else {
        return Ok(());
    };
    if repo.root == code || !repo.root.starts_with(&code) {
        return Ok(());
    }

    if context.workspace_of(&repo.root).is_some() {
        return Ok(());
    }
    compositor
        .run(Command::NameWorkspace {
            workspace: workspace.id,
            name: workspace_name(&repo.root, &context.home),
        })
        .await
}

const UNBOUND: &str =
    "This workspace has no project. To bind it, use cd to open a repository in ~/code.";

/// `direnv exec` stops immediately if the user did not allow the `.envrc` file. The terminal would
/// close before the user can read the reason.
async fn check_envrc(dir: &Path) -> Result<()> {
    match envrc(dir).await? {
        Some(envrc) if !envrc.is_allowed() => bail!(
            "direnv is not allowed to load {}. Run `direnv allow` first.",
            envrc.path.display()
        ),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
struct Envrc {
    allowed: u8,
    path: PathBuf,
}

impl Envrc {
    fn is_allowed(&self) -> bool {
        self.allowed == 0
    }
}

/// The `.envrc` file that direnv uses in this directory.
async fn envrc(dir: &Path) -> Result<Option<Envrc>> {
    #[derive(Deserialize)]
    struct Status {
        state: State,
    }
    #[derive(Deserialize)]
    struct State {
        #[serde(rename = "foundRC")]
        found_rc: Option<Envrc>,
    }

    let status = output(
        Process::new(program("direnv")?)
            .args(["status", "--json"])
            .current_dir(dir),
    )
    .await?;
    let status: Status =
        serde_json::from_str(&status).context("cannot read the output of direnv")?;
    Ok(status.state.found_rc)
}

/// Runs a program and returns its standard output. If it fails, the error has the first line of
/// its standard error.
async fn output(command: &mut Process) -> Result<String> {
    let output = command.stdin(Stdio::null()).output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Git shows its progress before the error.
        let error = stderr
            .lines()
            .find_map(|line| line.strip_prefix("fatal: "))
            .or_else(|| stderr.lines().next())
            .unwrap_or("The command failed");
        bail!("{error}");
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// Finds the absolute path of a program. The compositor can have a different `PATH`.
fn program(name: &str) -> Result<String> {
    if name.starts_with('/') {
        return Ok(name.to_owned());
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .map(|path| path.display().to_string())
        .with_context(|| format!("The program {name} is not installed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_different_from_a_text() {
        let picture = clip("12\t[[ binary data 3 KiB png 640x480 ]]").unwrap();
        assert_eq!((picture.id, &*picture.text), (12, "3 KiB png 640x480"));
        assert!(picture.is_image);
        // The type of this data is not known.
        assert!(!clip("3\t[[ binary data 3 KiB ]]").unwrap().is_image);
        let text = clip("4\ta\tb ").unwrap();
        assert_eq!((&*text.text, text.is_image), ("a\tb", false));
        assert_eq!(clip("no ID"), None);
    }
    use crate::compositor::{Window, Workspace};
    use crate::git::tests::golem;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Command>>);

    impl Compositor for Recorder {
        fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
            unreachable!()
        }

        async fn run(&self, command: Command) -> Result<()> {
            self.0.lock().unwrap().push(command);
            Ok(())
        }

        async fn outputs(&self) -> Result<Vec<crate::compositor::Output>> {
            unreachable!()
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        context: Context,
    }

    /// The home directory has `code/golem`. Workspace 1 has the focus and `name`. Workspace 2 is
    /// `scratch`. A focused terminal is on workspace 1.
    fn fixture(name: Option<&str>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        golem(&home.join("code"));
        let workspace = |id, name: Option<&str>| Workspace {
            id,
            index: id as u8,
            name: name.map(Into::into),
            output: Some("eDP-1".into()),
            focused: id == 1,
            ..Workspace::default()
        };
        let snapshot = Snapshot {
            workspaces: vec![workspace(1, name), workspace(2, Some(SCRATCH_WORKSPACE))],
            windows: vec![Window {
                id: 10,
                app_id: Some(TERMINAL_APP_ID.into()),
                workspace: Some(1),
                focused: true,
                floating: false,
                ..Window::default()
            }],
            agents: Vec::new(),
            shares: Vec::new(),
        };
        Fixture {
            _dir: dir,
            context: Context {
                home,
                config: Config::default(),
                live: watch::channel(snapshot.clone()).1,
                snapshot,
                events: broadcast::channel(16).0,
            },
        }
    }

    async fn commands(action: Action, context: &Context) -> Vec<Command> {
        let recorder = Recorder::default();
        run(action, context, &recorder).await.unwrap();
        recorder.0.into_inner().unwrap()
    }

    fn cd(context: &Context, path: &str) -> Action {
        Action::Cwd {
            path: context.home.join(path),
        }
    }

    #[tokio::test]
    async fn shows_the_error_of_git_and_not_its_progress() {
        let script = "echo Preparing >&2; echo 'fatal: no space' >&2; exit 1";
        let error = output(Process::new("sh").args(["-c", script]))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "no space");
    }

    #[tokio::test]
    async fn cd_binds_a_workspace_without_a_name() {
        let Fixture { context, _dir } = fixture(None);
        for (path, name) in [
            ("code/golem/src", "code/golem"),
            (
                "code/golem/.worktrees/fix-auth",
                "code/golem/.worktrees/fix-auth",
            ),
        ] {
            assert_eq!(
                commands(cd(&context, path), &context).await,
                [Command::NameWorkspace {
                    workspace: 1,
                    name: name.into()
                }]
            );
        }
    }

    #[tokio::test]
    async fn cd_does_not_bind() {
        // The workspace already has a name.
        let Fixture { context, _dir } = fixture(Some("home"));
        assert_eq!(commands(cd(&context, "code/golem"), &context).await, []);

        // The directory is not a repository in ~/code.
        let Fixture { mut context, _dir } = fixture(None);
        golem(&context.home.join("other"));
        assert_eq!(commands(cd(&context, "code"), &context).await, []);
        assert_eq!(commands(cd(&context, "other/golem"), &context).await, []);

        // A different workspace already has this worktree.
        context.snapshot.workspaces[1].name = Some("code/golem".into());
        assert_eq!(commands(cd(&context, "code/golem"), &context).await, []);

        // The focused window is not a terminal.
        let Fixture { mut context, _dir } = fixture(None);
        context.snapshot.windows[0].app_id = Some("helium".into());
        assert_eq!(commands(cd(&context, "code/golem"), &context).await, []);
    }

    #[tokio::test]
    async fn lazygit_hides_and_shows_its_window() {
        let Fixture { mut context, _dir } = fixture(Some("code/golem"));
        let Place::Checkout(checkout) = context.place() else {
            panic!("the workspace must have a checkout");
        };
        context.snapshot.windows.push(Window {
            id: 11,
            app_id: Some(lazygit_app_id(&checkout.path)),
            workspace: Some(1),
            focused: false,
            floating: true,
            ..Window::default()
        });
        let hide = Command::MoveWindow {
            window: 11,
            workspace: 2,
        };
        let hidden = commands(Action::Lazygit, &context).await;
        assert_eq!(hidden, std::slice::from_ref(&hide));

        // Without `scratch`, an empty workspace gets the name.
        context.snapshot.workspaces[1].name = None;
        let name = Command::NameWorkspace {
            workspace: 2,
            name: SCRATCH_WORKSPACE.into(),
        };
        assert_eq!(commands(Action::Lazygit, &context).await, [name, hide]);

        context.snapshot.windows[1].workspace = Some(2);
        let show = commands(Action::Lazygit, &context).await;
        assert_eq!(
            show[..2],
            [
                Command::MoveWindow {
                    window: 11,
                    workspace: 1
                },
                Command::FocusWindow(11)
            ]
        );
        assert_eq!(show.last(), Some(&Command::CenterWindow(11)));
    }

    #[tokio::test]
    async fn actions_give_the_reason_when_there_is_no_project() {
        let Fixture { context, _dir } = fixture(None);
        for action in [Action::Lazygit, Action::Just] {
            let error = run(action, &context, &Recorder::default())
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), UNBOUND);
        }
        let Fixture { context, _dir } = fixture(Some("home"));
        for action in [Action::Lazygit, Action::Just] {
            let error = run(action, &context, &Recorder::default())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("\"home\""), "{error}");
        }
    }

    #[tokio::test]
    async fn an_empty_text_removes_the_name() {
        let Fixture { context, _dir } = fixture(None);
        let action = |name: &str| Action::SetName {
            workspace: 1,
            name: name.into(),
        };
        let name = Command::NameWorkspace {
            workspace: 1,
            name: "chat".into(),
        };
        assert_eq!(commands(action(" chat "), &context).await, [name]);
        let remove = Command::UnnameWorkspace(1);
        assert_eq!(commands(action(" "), &context).await, [remove]);
    }

    /// The state after the windows of workspace 1 closed.
    fn close_windows(context: &mut Context) {
        let mut after = context.snapshot.clone();
        after.windows.retain(|window| window.workspace != Some(1));
        context.live = watch::channel(after).1;
    }

    #[tokio::test]
    async fn closes_a_workspace_and_goes_to_the_nearest_one() {
        let Fixture { mut context, _dir } = fixture(Some("code/golem"));
        let other = |id, index, name: Option<&str>| Workspace {
            id,
            index,
            name: name.map(Into::into),
            output: Some("eDP-1".into()),
            ..Workspace::default()
        };
        let workspaces = &mut context.snapshot.workspaces;
        workspaces.extend([other(3, 3, None), other(4, 4, Some("chat"))]);
        close_windows(&mut context);
        // The nearest ones are `scratch` and an empty workspace.
        assert_eq!(
            commands(Action::CloseWorkspace, &context).await,
            [
                Command::CloseWindow(10),
                Command::UnnameWorkspace(1),
                Command::FocusWorkspace(4)
            ]
        );
    }

    #[tokio::test]
    async fn closes_scratch_but_not_home() {
        let Fixture { mut context, _dir } = fixture(Some(SCRATCH_WORKSPACE));
        context.snapshot.workspaces[1].name = Some(HOME_WORKSPACE.into());
        close_windows(&mut context);
        assert_eq!(
            commands(Action::CloseWorkspace, &context).await,
            [
                Command::CloseWindow(10),
                Command::UnnameWorkspace(1),
                Command::FocusWorkspace(2)
            ]
        );

        let Fixture { context, _dir } = fixture(Some(HOME_WORKSPACE));
        let recorder = Recorder::default();
        let result = run(Action::CloseWorkspace, &context, &recorder).await;
        assert!(result.is_err());
        assert_eq!(*recorder.0.lock().unwrap(), []);
    }

    #[test]
    fn recipes_have_the_order_of_the_file_and_are_public() {
        let dump: Dump = serde_json::from_str(
            r#"{"source": "/x/justfile", "recipes": {
                "build": {"doc": "Build all", "private": false},
                "_help": {"doc": null, "private": true},
                "test": {"doc": null, "private": false}}}"#,
        )
        .unwrap();
        assert_eq!(
            dump.public("test _help build mod::other\n"),
            [("test", ""), ("build", "Build all")].map(|(name, doc)| (name.into(), doc.into()))
        );
    }
}
