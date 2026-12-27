//! The Launchpad, and the rules that open an app.

use std::path::Path;

use anyhow::{Context as _, Result};
use freedesktop_desktop_entry::DesktopEntry;

use super::{Context, TERMINAL_APP_ID, check_envrc, program, terminal};
use crate::apps;
use crate::compositor::{Command, Compositor};
use crate::config::state_dir;
use crate::ipc::{self, Event};
use crate::layout::Layout;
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
