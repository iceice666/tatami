//! The Launchpad, the launcher, and the rules that open an app.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use freedesktop_desktop_entry::DesktopEntry;

use super::{Context, LAZYGIT_APP_ID_PREFIX, TERMINAL_APP_ID, check_envrc, program, terminal};
use crate::apps;
use crate::compositor::{Command, Compositor, Window};
use crate::config::{save_json, state_dir};
use crate::ipc::{self, Event, OpenWindow, Uses};
use crate::layout::Layout;
use crate::place::Place;
use crate::projects;

pub fn launchpad(context: &Context) -> Result<()> {
    let apps = apps::list();
    let path = state_dir(&context.home).join("launchpad.json");
    let mut layout = Layout::load(&path);
    if layout.add_new(apps.iter().map(|app| &*app.id)) {
        layout.save(&path)?;
    }
    context.send(Event::Launchpad(ipc::Launchpad {
        apps,
        layout,
        projects: projects::list(&context.code_dir()),
        output: context.output(),
    }))
}

pub fn launcher(context: &Context) -> Result<()> {
    let snapshot = &context.snapshot;
    let apps = apps::list();
    let window = |window: &Window| {
        let app_id = window.app_id.as_deref().unwrap_or_default();
        let app = apps.iter().find(|app| app.id.eq_ignore_ascii_case(app_id));
        let mut workspaces = snapshot.workspaces.iter();
        let workspace = workspaces.find(|workspace| window.workspace == Some(workspace.id));
        let name = workspace.and_then(|workspace| workspace.name.as_deref());
        let place = match Place::from_workspace_name(name, &context.home) {
            Place::Checkout(checkout) => Some(format!("{} · {}", checkout.repo, checkout.branch)),
            Place::Named { name, .. } => Some(name),
            Place::Unbound => workspace.map(|one| format!("Workspace {}", one.index)),
        };
        let app = app.map_or(app_id, |app| &app.name).to_owned();
        OpenWindow {
            id: window.id,
            title: window.title.clone(),
            detail: [Some(app), place]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
            icon: apps::window_icon(app_id),
        }
    };
    // A different action shows the windows of lazygit.
    let is_lazygit = |window: &Window| {
        let app_id = window.app_id.as_deref();
        app_id.is_some_and(|app_id| app_id.starts_with(LAZYGIT_APP_ID_PREFIX))
    };
    let windows = snapshot.windows.iter();
    let windows = windows.filter(|window| !window.focused && !is_lazygit(window));
    let mut windows: Vec<_> = windows.collect();
    windows.sort_by_key(|window| Reverse(window.focused_at));
    let windows = windows.into_iter().map(window).collect();
    context.send(Event::Launcher(ipc::Launcher {
        windows,
        apps,
        projects: projects::list(&context.code_dir()),
        uses: load_uses(&context.home),
        output: context.output(),
    }))
}

fn load_uses(home: &Path) -> Uses {
    let text = std::fs::read(uses_path(home)).unwrap_or_default();
    // Without this file, only the order of the items is different.
    serde_json::from_slice(&text).unwrap_or_default()
}

fn uses_path(home: &Path) -> PathBuf {
    state_dir(home).join("launcher.json")
}

pub fn count_use(home: &Path, item: String) -> Result<()> {
    let mut uses = load_uses(home);
    let count = uses.entry(item).or_default();
    *count = count.saturating_add(1);
    save_json(&uses_path(home), &uses)
}

/// Opens an app. If the app already has a window, this goes to the window instead, unless the app
/// is a development tool or the user asks for a new window.
pub async fn launch(
    id: &str,
    new_window: bool,
    context: &Context,
    compositor: &impl Compositor,
) -> Result<()> {
    if id == TERMINAL_APP_ID {
        return terminal(context, compositor).await;
    }
    let entry = apps::find(id)?;
    let is_dev_tool = context.config.dev_tools.iter().any(|tool| tool == id);

    if !is_dev_tool && !new_window {
        let window = context
            .snapshot
            .windows
            .iter()
            .filter(|window| {
                window
                    .app_id
                    .as_deref()
                    .is_some_and(|app_id| apps::has_window(&entry, app_id))
            })
            // The floating windows are normally dialogs and small video windows.
            .max_by_key(|window| (!window.floating, window.focused_at));
        if let Some(window) = window {
            return compositor.run(Command::FocusWindow(window.id)).await;
        }
    }

    let place = context.place();
    let dir = place.dir().filter(|_| is_dev_tool);
    let command = command(&entry, dir, &[]).await?;
    compositor.run(Command::Spawn(command)).await
}

/// The command that opens an app. With a directory, the app starts there, in the environment of
/// direnv. An app that can open directories also shows this one, unless there is something else to
/// open.
pub async fn command(
    entry: &DesktopEntry,
    dir: Option<&Path>,
    uris: &[&str],
) -> Result<Vec<String>> {
    let dir_text = dir.map(|dir| dir.display().to_string());
    let mut open = uris.to_vec();
    if open.is_empty() {
        open.extend(dir_text.as_deref());
    }
    let mut exec = entry
        .parse_exec_with_uris(&open, &[] as &[&str])
        .with_context(|| format!("The Exec line of {} is not valid", entry.id()))?;
    exec[0] = program(&exec[0])?;

    let mut command = Vec::new();
    if entry.terminal() {
        command.push(program("ghostty")?);
        command.push("--gtk-single-instance=false".into());
        command.push("-e".into());
    }
    if let Some(dir) = dir {
        command.extend(in_directory(dir).await?);
    }
    command.append(&mut exec);
    Ok(command)
}

/// The start of a command that must run in a directory. If direnv is installed, the command gets its
/// environment.
pub async fn in_directory(dir: &Path) -> Result<Vec<String>> {
    let text = dir.display().to_string();
    let mut command = vec![program("env")?, "-C".into(), text.clone()];
    if let Ok(direnv) = program("direnv") {
        check_envrc(dir).await?;
        command.extend([direnv, "exec".into(), text]);
    }
    Ok(command)
}
