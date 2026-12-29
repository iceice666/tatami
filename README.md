# Tatami

Tatami is a personal desktop environment in one Rust binary. It has its own Wayland compositor. The
bar, the launcher, and most other parts also run on [niri](https://github.com/niri-wm/niri).

These parts are implemented: the bar with the system tray, the notifications, the core, the message
that shows the project after each workspace switch, the launcher, the Launchpad, the control center,
the control of the displays, the history of the clipboard, the question for the password, the lock
screen, the login screen, and a screen for AI agents.

## Processes

| Command | Function |
|---|---|
| `tatami core` | Holds the state. It reads the events of the compositor (Tatami or niri) and runs the actions. |
| `tatami shell` | Draws. It can restart at any time. |
| `tatami ctl <action>` | Sends one action to the core. The keys in niri use this command. |
| `tatami compositor` | Runs the compositor of Tatami, on a console or in a window. It is not complete. |
| `tatami lock` | Locks the session. It also works in niri. |
| `tatami login` | The login screen for greetd. |
| `tatami mcp` | Gives an AI agent its own screen in the compositor of Tatami. |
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
| Mod+Space | Opens or closes the launcher. |
| Mod+A | Opens or closes the control center. |
| Mod+P | Opens or closes the menu for an external display. |
| Mod+T | Opens a terminal in the project directory. |
| Alt+N | Asks for a new name of the workspace. An empty text removes the name. |
| Mod+Shift+Q | Closes the workspace and its windows. |
| Mod+Enter | Goes to a window that needs you. |
| Mod+Shift+V | Opens or closes the history of the clipboard. |
| Mod+Print | Records a part of the screen, or stops the recording. |
| Alt+G | Shows or hides lazygit. Hidden windows are on the workspace `scratch`, which Tatami creates when it is necessary. |
| Alt+J | Shows the `just` recipes of the project in the launcher, and runs the selected recipe. |
| The keys for volume, microphone, media, and brightness | Change the setting, and show the new level. They also work when the screen is locked. |

`Mod+Shift+Q` also closes the lazygit window of the project, but the files and the worktree stay. If a
window asks a question before it closes, Tatami waits 30 seconds for your answer. The workspace `home`
and the workspace of an AI agent do not close.

lazygit and `just` start with `direnv exec`. If an action is not possible, Tatami shows the reason.

### The workspaces of the last session

Tatami remembers the workspaces that have a name. When you log in again, these workspaces are back in
the same order, and Tatami goes to the workspace that you used last. The workspaces `home` and
`scratch` and the workspaces of AI agents are not in this list. A worktree that you removed does not
come back.

A workspace that comes back is empty. Its terminals and development tools start when you go to the
workspace and stay there for half a second. Each terminal starts a new shell in the project
directory, and each window gets the default width. Other apps and floating windows do not open
again. If the workspace gets a window before that time, Tatami starts nothing there.

To remove a workspace from the list, close it with `Mod+Shift+Q`.

The list is in `~/.local/state/tatami/session.json`. In niri, the file is `session-niri.json`. The
compositor in a window does not use a list, because it is for tests. To use one there, set
`TATAMI_SESSION` to the path of a file.

## Bar

Each output has a bar. The left part shows the workspace that is visible on this output, and its
windows. A click on a window gives it the focus. The current media is in the center. The right part
has the load of the computer, the battery, the tray, the clock, and the control center. A click on
the battery opens the power modes, and a click on the clock opens a calendar. The number on the
control center is the number of new notifications, and a click on it opens them. The setting
`bar_font` selects the font.

A window that needs you is red in the bar. If it is on a different workspace, the bar shows the name
of this workspace on the right. Click it or press `Mod+Enter` to go there. A terminal gets this mark
when a program in it rings the bell, for example an AI agent that waits for an answer. Ghostty does
this by default. This setting in `~/.claude/settings.json` turns on the bell of Claude Code. The bell
rings some seconds after a question, and approximately one minute after the end of the work:

```json
{ "preferredNotifChannel": "terminal_bell" }
```

While an app shares the screen or a window, for example in a video call, the bar shows this in red.
The bar also shows a recording of Tatami. Click the red part to stop the sharing or the recording.
The bar does not show other programs that copy the screen without the desktop portal, for example
`wf-recorder` in a terminal.

The tray shows the apps that use `StatusNotifierItem`. Older apps that use only XEmbed have no icon.
A click opens the app, and a middle click runs its second action. A right click opens the menu. The
keyboard also works in the menu. If an app does not answer in one second, Tatami shows an error.

The icons are visible while the mouse is on the tray. The bar always shows the icons in `tray_pinned`,
and the icons of apps that need attention. The list has the IDs of the tray items. This command shows
the ID of an item:

```sh
busctl --user get-property <name> <path> org.kde.StatusNotifierItem Id
```

## Notifications

A new notification is visible for 7 seconds. A critical notification stays until you close it. A
click runs the default action of the notification, and a right click closes it. The page
"Notifications" in the control center has the last 50 notifications, for each app. On this page, you
can mute an app. A muted app has no windows, but its notifications are in the list. "Do not disturb"
does the same for all apps.

Tatami warns you when the battery has 20 %, 10 %, and 5 % left. The warnings at 10 % and 5 % stay
until you close them, and they are visible also with "Do not disturb". A warning disappears when you
connect the charger.

The core holds the notifications and the tray, so a restart of the shell does not remove them. The
notifications are also in `~/.local/state/tatami/notifications.json`, for a restart of the core. Only
your user can read this file.

Tatami can show notifications only if no other notification service runs.

## Launcher

`Mod+Space` opens a list with a search field. It finds apps, open windows, the projects in `~/code`,
and commands of Tatami, for example "Lock" or "Clipboard history". The items that you use most are at
the top.

| Input | Function |
|---|---|
| Type a text | Searches all items. |
| Up, Down, Tab, Shift+Tab, Ctrl+N, Ctrl+P, PageUp, PageDown | Selects an item. |
| Enter, or a click | Opens the item. If an app already has a window, this goes to the window. |
| Shift+Enter | Opens a new window of the app. |
| Esc, or a click outside the list | Closes the launcher. |

"Log out", "Hibernate", "Restart", and "Shut down" need a second press of `Enter`. The number of uses
is in `~/.local/state/tatami/launcher.json`.

## Launchpad

Bring four fingers together on the touchpad to open the Launchpad. You can also select it in the
launcher, or run `tatami ctl launchpad`.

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

Tatami does not close a worktree that has uncommitted changes, or that has commits without a branch.
It also does not remove the project itself. If a window asks a question before it closes, Tatami
waits 30 seconds for your answer. Git also deletes the ignored files in the worktree, for example
`target/` or `.env`. The branch stays.

## Clipboard

`Mod+Shift+V` shows the old entries of the clipboard, with small pictures of the images. Type a text
to search. `Enter` or a click copies the entry again. `Delete` removes the entry. If there is a text
in the search field, use `Shift+Delete`. "Clear all" removes the full history.

This needs `cliphist`, `wl-copy`, and a service that runs `wl-paste --watch cliphist store`.

## Recording the screen

`Mod+Print` starts a recording. Drag to select an area, or click to record the full display. `Esc`
cancels. Press `Mod+Print` again, or click "Recording" in the bar, to stop. The launcher also has
this command.

The videos are in `~/Videos/Recordings`. They are MP4 files with 60 pictures in each second, and they
have no sound. If the core stops, the recording also stops, and the video stays.

This needs `slurp` and `wf-recorder`. It also works in niri.

## Control center

The first page has the switches and the sliders. The arrow next to an item opens a page with more
settings. The control center shows only the parts that the computer has.

| Part | Source |
|---|---|
| Wi-Fi | NetworkManager |
| Bluetooth | BlueZ |
| Sound, and the volume of each app | PipeWire or PulseAudio |
| Media | The players with MPRIS |
| Battery | UPower |
| Power mode | `org.freedesktop.UPower.PowerProfiles`, for example from tlp-pd |
| Tailscale | The local API of `tailscaled` |
| Dark style | darkman |
| Hibernate, restart, shut down | logind |

Tab and the arrow keys select an item. Left and Right change a slider. Enter activates the item. Esc
goes back or closes the panel. A click outside the panel also closes it.

The page "Session" locks, hibernates, restarts, or shuts down the computer, or ends the session. All
actions except the lock need a second press. The setting `lock_command` replaces the lock screen of
Tatami. Without this setting, the page shows "Lock" only if `/etc/pam.d/limes` exists:

```json
{ "lock_command": ["swaylock"], "tray_pinned": ["Fcitx"] }
```

An item is less visible until the system confirms the change. If a change is not possible, the reason
is below the item. Tatami keeps a password only until it sends the password to NetworkManager.

For a Wi-Fi network with an account, such as eduroam, write the domain of the login server. Without
the domain, a false network with the same name can read your login. Tatami supports only PEAP with
MSCHAPv2.

`tailscaled` allows only root and one selected user to change its state. To select your user, run
`sudo tailscale set --operator=$USER`.

The page "Displays" has the scale of the laptop screen, and the position, the scale, and the
resolution of the external display. Drag the display in the picture to the correct side of the laptop
screen, or use the buttons below it.

## Question for the password

When a program needs more rights, for example to mount a disk, polkit asks for your password. Tatami
shows this question. Enter the password, or press `Esc` to refuse. If your computer asks for a
fingerprint first, you can type the password at the same time. polkit gets the password when the
fingerprint reader stops.

This needs polkit 127 or later, because Tatami uses the socket `/run/polkit/agent-helper.socket`.
Only one program can ask these questions in a session. If a different one runs, for example
`polkit-gnome`, turn it off. Tatami starts a few seconds after the other program stops.

## Files for an app

When an app opens or saves a file through the desktop portal, Tatami shows the window for this. The
window stays in front of the app. The apps with an own window for files do not use it.

| Operation | Keys |
|---|---|
| Search in the open folder | Type a part of the name |
| Go to a different folder | Type a path, for example `~/`, `../`, or `/tmp/` |
| Move in the list | `Up`, `Down`, `PageUp`, `PageDown` |
| Open the folder, or give the file to the app | `Enter` |
| Give the selected folder to the app, and do not open it | `Ctrl+Enter` |
| Select more files, if the app permits it | `Shift+Up`, `Shift+Down`, `Ctrl+A`, or a click with `Shift` or `Ctrl` |
| Go to the folder above | `Alt+Up` |
| Go back or forward | `Alt+Left`, `Alt+Right` |
| Show or hide the hidden files | `Ctrl+H` |
| Make a new folder | `Ctrl+Shift+N` |
| Read the folder again | `Ctrl+R` |
| Cancel | `Esc` |

If a file with the same name exists, Tatami asks before the app replaces it. The sidebar has the
folders of the user, the bookmarks of GTK, and the disks.

This needs `xdg-desktop-portal` and the portal setting in [Compositor](#compositor). The apps of an AI
agent do not use this window, because they have their own D-Bus session.

## External display

When you connect a display for the first time, it shows only the wallpaper, and a menu opens. Tatami
remembers the mode, the position, the resolution, and the scale of each display. It uses them again
the next time.

| Mode | Function |
|---|---|
| Laptop only | The external display is off. |
| Mirror | The external display shows the laptop screen. |
| Extend | The external display has its own workspaces. |
| External only | The laptop screen is off. |

In the modes "Mirror" and "Extend", the menu has more tools:

- "Presentation mode" turns on "Do not disturb", and prevents the lock and the sleep of an idle
  computer.
- "Black screen" makes the external display black. The laptop screen does not change.
- "Freeze" keeps the current picture on the external display. It needs the mode "Mirror".
- "Show a part" shows only the area that you select. It needs the mode "Mirror".
- "Play the sound on the display" changes the sound output.

When you disconnect the display, Tatami turns on the laptop screen. It also restores the sound output
and "Do not disturb".

## Compositor

Tatami has its own compositor. It is not complete. To use it as your session, select Tatami on the
login screen (see [Login screen and session](#login-screen-and-session)).

You can also try it next to niri. You do not need to log out of niri:

1. Press `Ctrl+Alt+F3` to go to a different console, and log in.
2. Start the compositor together with the core and the shell:

   ```sh
   exec dbus-run-session tatami compositor --shell 2> /tmp/tatami-compositor.log
   ```

   `dbus-run-session` gives the compositor its own D-Bus session. Without it, some apps open their
   windows in niri, and the notifications go to the core in niri. With `exec`, the console shows
   the login prompt when the compositor stops. Without it, a person who is at the locked computer
   gets a shell if the compositor stops.

3. Press `Mod+Shift+E` to stop it. Then press `Ctrl+Alt+F1` to go back to niri. The number of the
   console can be different.

`Ctrl+Alt+F1` also works while the compositor runs, and both continue. Mod is the Super key.

| Operation | Touchpad | Keys |
|---|---|---|
| Go to the window on the left or right | Three fingers, left or right | `Mod+H`, `Mod+L` |
| Go to the workspace below or above | Three fingers, up or down | `Mod+J`, `Mod+K` |
| Open or close the overview | Four fingers, up or down | `Mod+O` |
| Move the window in its workspace | Drag it in the overview, or drag it with Mod | `Mod+Ctrl+H`, `Mod+Ctrl+L` |
| Move the window to a different workspace | The same | `Mod+Ctrl+J`, `Mod+Ctrl+K` |
| Change the width of the window | Mod and a pinch with two fingers | `Mod+-`, `Mod+=` |
| Give the window the full width, or its old width | | `Mod+M` |
| Make the window floating, or put it back | | `Mod+F` |
| Switch between the floating windows and the others | | `Mod+Shift+F` |
| Make the window fill the screen, or put it back | | `Mod+Shift+M` |
| Lock the session | | `Mod+Alt+L` |
| Turn off the screens until the next input | | `Mod+Alt+P` |
| Open the Launchpad | Four fingers that come together | |
| Open the launcher | | `Mod+Space` |
| Take a screenshot of an area | | `Print` |
| Take a screenshot of the screen | | `Ctrl+Print` |
| Take a screenshot of the window | | `Alt+Print` |
| Select an area, and draw on the picture | | `Shift+Print` |

To drag on the touchpad, tap, and then move the finger immediately. A mark shows where the window
will go: between two windows, or between two workspaces, which makes a new workspace. Near an edge of
the screen, the view scrolls. `Esc` cancels.

The overview stays open after a drag. Tap a window or press `Esc` to close it. When you drag with Mod
outside the overview, the view is small only during the drag, and then goes back to the same
workspace. In the overview, two fingers also scroll.

A floating window has a free position in front of the other windows. Dialogs, lazygit, and
picture-in-picture windows open floating. The same operations move a floating window and change its
size. A drag with Mod moves it without the overview, and a drag with Mod and the right button changes
its size.

An app can hold the pointer in its window, for example a game that turns the camera with the mouse.
The hold ends when the pointer goes to a different window, for example after `Mod+H`.

A window that fills the screen hides the bar and the floating windows behind it. Dialogs that open
later, the Launchpad, and the notifications are still in front of it. An app can also ask for the full
screen, for example with `F11`.

`Mod+Alt+L` runs `tatami lock`, or `lock_command` from the settings. The program must use the protocol
`ext-session-lock-v1`. While the session is locked, only this program gets the input, and only the
keys for the volume, the brightness, the media players, the screens, and the consoles work. If the
program crashes, the session stays locked, and the screen is dark red. Press `Mod+Alt+L` to start the
program again.

The section [Time without input](#time-without-input) tells how to lock the session and to turn off
the screens after some time.

While the lid of the laptop is closed and a different display is on, the display of the laptop is off.

The other keys of Tatami are the same as in niri, and `Mod+Q` closes the window. When you remove a
display, its windows go to a different display. If the core or the shell stops, the compositor starts
it again, and the windows stay.

You can also start one program without the shell: `tatami compositor -- ghostty`. `Mod+T` starts it
again.

To use an input method while Tatami runs next to niri, connect the Fcitx 5 that already runs in niri.
Do not start a second one, because both would use the same dictionary files. Run this command in a
terminal in Tatami:

```sh
DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus busctl --user call org.fcitx.Fcitx5 \
  /controller org.fcitx.Fcitx.Controller1 OpenWaylandConnection s "$WAYLAND_DISPLAY"
```

Fcitx 5 continues to run in niri, also after Tatami stops.

A screenshot goes to the clipboard and to `~/Pictures/Screenshots`. The program for the selection is
`slurp`, `grim` copies the screen, and `swappy` opens the picture after `Shift+Print`. The selection
closes an open menu, so use `Ctrl+Print` for a picture with a menu.

Programs like `grim` and `wf-recorder` can capture the screen. Apps that use the desktop portal, for
example OBS and browsers, can record a screen or one window, and take screenshots. This needs PipeWire,
`xdg-desktop-portal`, and `xdg-desktop-portal-gnome`, and it works only on a console, not in a window
of niri. This portal setting selects the correct portal for Tatami:

```nix
xdg.portal.config.tatami = {
  default = [ "gtk" ];
  "org.freedesktop.impl.portal.FileChooser" = "tatami";
  "org.freedesktop.impl.portal.ScreenCast" = "gnome";
  "org.freedesktop.impl.portal.Screenshot" = "gnome";
};
xdg.portal.extraPortals = [ config.programs.tatami.package ];
```

While the session is locked, a recording of a screen shows the lock screen, and a recording of a
window does not change.

X11 apps need `xwayland-satellite`, version 0.7 or later. The compositor starts it for the first X11
app. If the program is not there, only the Wayland apps work.

`Mod+E` opens the file manager Nautilus. The windows of Helium and Equibop always open on the workspace
`home`.

The compositor also works in a window of niri. niri uses the swipes with three fingers itself, and
does not send them to a window. In the window, Mod is Alt, and two fingers do the operations: together
with Alt, they go to a window or workspace. With Alt+Shift, they open the overview. With Alt+Ctrl,
they change the width of the window. `Alt+J` goes to a workspace, and does not start `just`.
`Alt+Print` starts a recording, and does not take a screenshot of the window.

## AI agents

An AI agent can use apps on its own screen, while you use yours. The agent has its own workspace,
pointer, and keyboard. It does not see your windows. This works only in the compositor of Tatami, not
in niri.

`tatami mcp` is a server for the Model Context Protocol (MCP). This command adds it to Claude Code:

```sh
claude mcp add --scope user tatami -- tatami mcp
```

The screen opens when the agent uses the first tool. Its workspace has a violet border, and the bar
shows an icon for the agent. Click the icon to go there. The screen closes, together with its apps,
when the agent program ends.

| You want to | Do this |
|---|---|
| Take the control | Press "Take control" in the bar. |
| Give the control back | Press `Mod+Enter`, or "Continue" in the bar. |
| Take the control of all agents | Press `Mod+Shift+Esc`. |
| Go to an agent that needs you | Press `Mod+Enter`, or click "needs you" in the bar. |
| Close the screen of the agent | Press "Stop" in the bar. |

You can look at the screen of an agent and not disturb it: without the control, your mouse and your
keyboard do nothing there. If the agent asks you to do something, you have the control immediately.

While you have the control, the agent gets no pictures, so you can type a password. After that, the
agent must first look at the screen again. An agent can also ask you to do something, for example to
log in. Press "Done" when you are ready.

If the agent needs a picture of one of your windows, a question is in the bar. Select the window, and
press "Share this window". The agent gets one picture, and cannot use the window. It must ask again
for the next picture.

The browser of the agent has a new, empty profile, without your accounts. Tatami deletes this profile
at the end. When you lock the session, the agent continues to work.

`~/.local/state/tatami/agents` has a record of the actions, with a picture of the screen before each
action. Only your user can read it. It also contains the text that the agent types. Tatami deletes
the records after 30 days.

**This is not a security boundary.** The programs of the agent run as your user, so they can read your
files. The agent gets the instruction to ask you before it sends, buys, or deletes something, but
Tatami cannot check this.

These limits are known:

- Only Wayland apps work, not X11 apps.
- There is no input method on this screen. The agent can type Chinese, but some apps do not accept
  emoji.
- An app that finds its open window without D-Bus can open a new window on your screen.
- `ask_user` waits for up to 5 minutes. If your MCP client stops earlier, increase its time limit for
  tools.

## Installation

Add this repository to the flake inputs, and import `homeModules.default`:

```nix
programs.tatami.enable = true;
```

The module installs two systemd user services, a systemd target for the compositor, the D-Bus service
file for notifications, the fish hook, a global Git ignore rule for `.worktrees/`, and
`~/.config/niri/tatami.kdl`. The niri configuration must have this line. It must come after the
`binds` section, because the later keys replace the earlier keys:

```kdl
include "tatami.kdl"
```

`ghostty`, `lazygit`, `just`, `direnv`, `cliphist`, `wl-copy`, `wl-mirror`, `slurp`, and `wf-recorder`
must be in the `PATH` of the systemd user session. Only the mirror in niri needs `wl-mirror`. The
compositor also uses `grim`, `swappy`, and `xwayland-satellite`. The icons come from the icon theme
Papirus.

## Lock screen

`tatami lock` locks the session, and ends after the user unlocks it. Start to type, or press Enter to
use a fingerprint reader. Esc shows the clock again. With `-f`, the command returns as soon as the
session is locked. `tatami lock --preview` shows the screen in a window, and locks nothing.

The lock screen is a separate process. If the shell or the core stops, the session stays locked.

The lock screen checks the password with PAM, the login system of Linux. It uses the rules in
`/etc/pam.d/limes`. Without this file, it does not lock, because nobody could unlock the session. The
NixOS module in the next section creates the file.

## Login screen and session

In NixOS:

```nix
imports = [ tatami.nixosModules.default ];
programs.tatami = {
  enable = true;
  login.enable = true;
};
```

`enable` adds the session of Tatami and the PAM rules for the lock screen. `login.enable` also starts
`tatami login` with [greetd](https://sr.ht/~kennylevinsen/greetd/), a small service that checks the
password and starts the session.

The login screen looks the same as the lock screen. It has buttons for the user, for the session, and
to restart or shut down the computer. F2 changes the user, and F3 changes the session. It remembers
the last login in `/var/lib/tatami-login`. The screens go off after 10 minutes without input.
`tatami login --preview` shows it in a window.

If the login screen crashes, it starts again. If it never works, press `Ctrl+Alt+F2` and log in on
the console.

The session starts the services of `graphical-session.target`, the same as `niri-session`. The
messages of the compositor are in the journal: `journalctl -t tatami`. It does not start while
a different graphical session of the same user runs.

These commands start with the session:

```nix
programs.tatami.settings.startup = [ [ "helium" ] ];
```

## Time without input

The setting `idle` says what Tatami does after some time without input. This example locks the
session after 5 minutes, turns off the screens after 10 minutes, and runs a command after 20
minutes:

```json
{
  "idle": [
    { "after": 300, "run": "lock" },
    { "after": 600, "run": "screens-off" },
    { "after": 1200, "run": { "command": ["systemctl", "suspend"] } }
  ],
  "lock_before_sleep": true
}
```

`after` is a time in seconds. The next input turns on the screens again. A video in a visible window,
or the presentation mode, stops the time.

With `lock_before_sleep`, the session locks before the computer sleeps. The computer waits for the
lock screen, but not longer than 5 seconds.

These settings also work in niri. Tatami reads them when the session starts. If `swayidle` does the
same steps, turn it off.

## Wallpaper

The compositor of Tatami shows a picture behind the windows. This command selects the file:

```sh
tatami ctl wallpaper ~/Pictures/mountain.jpg
```

The picture fills the screen, and the screen cuts off the parts that do not fit. A new picture
replaces the old one in two seconds. Tatami shows the same file in the next session. The file can be
a JPEG, a PNG, or a WebP picture.

A wallpaper program, for example `awww`, is not necessary. If one runs, its picture is in front of
this one. In niri, the command shows an error, and you need such a program.

## Colors

Tatami makes all its colors from one color, the tint. The glass, the text, and the accent get the
hue of the tint. The colors for errors, the battery, and the agents do not change with the tint.

The compositor blurs the things behind the glass of the shell. If the glass is dark, it also makes
bright things behind it darker, so that the text stays easy to read. A different layer surface gets
the same effect if it asks with the protocol `ext-background-effect-v1`. Windows do not get it. If
the compositor cannot blur, the glass of the shell is more opaque.

The tint is in `~/.config/tatami/theme.json`. After a change of this file, run
`tatami ctl reload-theme`. A restart is not necessary. If the file does not exist, the shell uses a
blue tint on dark glass.

```json
{
  "tint": "#a1cafd",
  "dark": true
}
```

The two keys are optional. A file with the old keys also works: Tatami uses `primary` as the tint,
and it uses light glass if `surface` is a light color.

## Development

```sh
nix develop
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests in `src/compositor/tatami/desk.rs` start the complete compositor with real Wayland clients,
and read the pixels of its displays. They need `XDG_RUNTIME_DIR` and OpenGL ES, but no display and no
GPU. `nix build` runs the same tests with Mesa on the processor.

## License

GPL-3.0-or-later. See `LICENSE`.
