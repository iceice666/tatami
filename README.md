# Tatami

Tatami is a personal desktop environment in one Rust binary. It runs on
[niri](https://github.com/niri-wm/niri). The design is in the
[specification](https://claude.ai/artifact/GyoDgKmC2bCAUSHrdbHNU9).

Stage 1 of the specification is implemented: the core, and the message that shows the project after
each workspace switch.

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
| Mod+T | Opens a terminal in the project directory. |
| Alt+G | Shows or hides lazygit. Hidden windows are on the workspace `scratch`. |
| Alt+J | Shows the `just` recipes in fuzzel, and runs the selected recipe. |

lazygit and `just` start with `direnv exec`. If an action is not possible, Tatami shows the reason.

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
