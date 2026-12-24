# Tatami

Tatami is a personal desktop environment in one Rust binary. It runs on
[niri](https://github.com/niri-wm/niri). The design is in the
[specification](https://claude.ai/artifact/GyoDgKmC2bCAUSHrdbHNU9).

Stages 1 and 2 of the specification are implemented: the core, the message that shows the project
after each workspace switch, and the Launchpad.

## Processes

| Command | Function |
|---|---|
| `tatami core` | Holds the state. It reads the niri event stream and runs the actions. |
| `tatami shell` | Draws. It can restart at any time. |
| `tatami ctl <action>` | Sends one action to the core. The niri keys use this command. |
| `tatami niri-config` | Prints the keys and the window rule for niri. |

The processes communicate on `$XDG_RUNTIME_DIR/tatami.sock`, with one JSON value in each line.
Set `TATAMI_SOCKET` to use a different path. Set `TATAMI_LOG=tatami=debug` to get more log messages.

## Workspaces and projects

The name of a workspace is a path relative to `$HOME`, for example
`code/golem/.worktrees/fix-auth`. On the screen, this workspace is `golem · fix-auth`.

A workspace without a name gets one when you use `cd` in a terminal to go into a repository in
`~/code`. After that, `cd` does not change the name. If a different workspace already has the same
worktree, the name does not change either.

The fish hook in `nix/cwd-hook.fish` reports each `cd` to the core. The core uses the focused window,
because all Ghostty windows are in one process.

| Key | Action |
|---|---|
| Mod+Space | Opens or closes the Launchpad. |
| Mod+T | Opens a terminal in the project directory. |
| Alt+G | Shows or hides lazygit. Hidden windows are on the workspace `scratch`. |
| Alt+J | Shows the `just` recipes in fuzzel, and runs the selected recipe. |

lazygit and `just` start with `direnv exec`. If an action is not possible, Tatami shows the reason.

## Launchpad

Page 0 has the repositories in `~/code` and their worktrees. The other pages have the apps. The
Launchpad opens on the first page of apps.

| Input | Function |
|---|---|
| Type a text | Searches the apps and the projects. |
| Arrow keys, Enter | Selects and opens an item. |
| Shift+Enter | Opens a new window of the app. |
| PageUp, PageDown, wheel, swipe | Changes the page. |
| Drag an icon | Changes the order. Drop it on a different app to create a folder. |
| Drag an icon out of the folder panel | Removes the app from the folder. |
| Click the name of an open folder | Changes the name. |
| Ctrl+N on a project | Asks for a branch name, and creates a worktree. |
| Delete, two times, on a worktree | Closes the worktree. |
| Esc, or a click on an empty area | Clears the search. If there is no search, closes the Launchpad. |

If an app already has a window, the Launchpad goes to this window. Development tools are different:
they always open a new window, in the project directory of the workspace, with `direnv exec`. The
default development tools are Ghostty and med. To change them, write their desktop IDs to
`~/.config/tatami/config.json`, or use `programs.tatami.settings` in Home Manager:

```json
{ "dev_tools": ["com.mitchellh.ghostty", "med"] }
```

The order of the apps is in `~/.local/state/tatami/launchpad.json`. The file has only desktop IDs, so
the order does not change after a system update. New apps are at the end. An app that you remove stays
in the file, and returns to its position when you install it again.

### Worktrees

A new worktree is in `<repository>/.worktrees/<branch>`. Tatami creates the branch if it does not
exist, names an empty workspace, and opens a terminal there. If the branch already has a worktree,
Tatami goes to its workspace.

Tatami allows the `.envrc` file of the new worktree only if the main worktree has the same file and
direnv already allows that file. If not, a dialog shows the content and asks you.

Tatami does not close a worktree that has uncommitted changes, or that has no branch. If a window asks
a question before it closes, Tatami waits 30 seconds for your answer. Git also deletes the ignored
files in the worktree, for example `target/` or `.env`. The branch stays.

## Installation

Add this repository to the flake inputs, and import `homeModules.default`:

```nix
programs.tatami.enable = true;
```

The module installs two systemd user services, the fish hook, a global Git ignore rule for
`.worktrees/`, and `~/.config/niri/tatami.kdl`. The niri configuration must have these lines. The
`include` line must come after the `binds` section, because the later keys replace the earlier keys:

```kdl
workspace "scratch"
include "tatami.kdl"
```

`ghostty`, `lazygit`, `just`, `direnv`, and `fuzzel` must be in the `PATH` of the systemd user
session.

## Colors

The shell reads `~/.config/tatami/theme.json` each time it shows a message. A theme change therefore
does not need a restart. If the file does not exist, the shell uses default dark colors.

```json
{
  "surface": "#191c20",
  "outline": "#8d9199",
  "text": "#e1e2e8",
  "primary": "#a1cafd",
  "error": "#ffb4ab"
}
```

## Development

```sh
nix develop
cargo test
cargo clippy --all-targets -- -D warnings
```

## License

GPL-3.0-or-later. See `LICENSE`.
