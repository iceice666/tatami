//! The socket for the core: it tells the core about the windows, and does its commands.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use smithay::desktop::Window;
use smithay::output::{Mode, Output, Scale};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Event, Sender};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use super::agent::{self, Task};
use super::{Backend, State};
use crate::compositor::remote::{Reply, Request, line};
use crate::compositor::{self, Command, Region, Resolution, Snapshot};
use crate::theme::Theme;

/// The socket file. It goes away together with this value.
pub struct Socket {
    pub path: PathBuf,
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Something that the thread of a client asks the compositor to do, and the way back to the client.
pub enum Call {
    Request(Request, mpsc::Sender<String>),
    /// The ID of the agent comes first.
    Agent(u64, Task, mpsc::Sender<String>),
}

/// The clients that want to know each change.
#[derive(Default)]
pub struct Watchers {
    clients: Vec<mpsc::Sender<String>>,
    last: Snapshot,
}

/// The data that the core needs about a window.
struct About {
    id: u64,
    focused_at: Cell<Option<Duration>>,
    /// The time when the window asked for the attention of the user.
    urgent_since: Cell<Option<Duration>>,
}

fn about(window: &Window) -> &About {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    window.user_data().get_or_insert(|| About {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        focused_at: Cell::new(None),
        urgent_since: Cell::new(None),
    })
}

pub fn window_id(window: &Window) -> u64 {
    about(window).id
}

pub fn set_focus_time(window: &Window, now: Duration) {
    about(window).focused_at.set(Some(now));
    about(window).urgent_since.set(None);
}

pub fn set_urgent(window: &Window, now: Duration) {
    let since = &about(window).urgent_since;
    since.set(since.get().or(Some(now)));
}

pub fn urgent_since(window: &Window) -> Option<Duration> {
    about(window).urgent_since.get()
}

/// `name` is the name of the Wayland socket, so each compositor has its own path.
pub fn listen(events: &LoopHandle<'static, State>, name: &str) -> Result<Socket> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let path = Path::new(&dir).join(format!("tatami-compositor-{name}.sock"));
    // The socket file of a stopped compositor stays on the disk. The Wayland socket has the same
    // name, so no other compositor uses this file.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path);
    let listener = listener.with_context(|| format!("cannot create {}", path.display()))?;

    let (sender, calls) = channel::channel::<Call>();
    let source = events.insert_source(calls, |event, (), state| match event {
        Event::Msg(Call::Request(request, client)) => state.answer(request, client),
        Event::Msg(Call::Agent(id, task, client)) => state.run_task(id, task, client),
        Event::Closed => {}
    });
    source.map_err(|error| anyhow!("{error}"))?;
    let accept = move || {
        for stream in listener.incoming().filter_map(Result::ok) {
            let sender = sender.clone();
            std::thread::spawn(move || {
                if let Err(error) = serve(stream, &sender) {
                    tracing::debug!("a client of the socket disconnected: {error:#}");
                }
            });
        }
    };
    std::thread::Builder::new()
        .name("socket".into())
        .spawn(accept)?;
    Ok(Socket { path })
}

/// Sends all answers for one request. A slow client stops only its own thread.
fn serve(stream: UnixStream, calls: &Sender<Call>) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line)?;
    let request = match serde_json::from_str(&line)? {
        Request::Agent { name } => return agent::serve(stream, calls, name),
        request => request,
    };
    let (sender, answers) = mpsc::channel();
    calls
        .send(Call::Request(request, sender))
        .map_err(|_| anyhow!("the compositor stops"))?;
    for answer in answers {
        stream.get_mut().write_all(answer.as_bytes())?;
    }
    Ok(())
}

pub fn send(client: &mpsc::Sender<String>, value: &impl Serialize) -> bool {
    match line(value) {
        Ok(line) => client.send(line).is_ok(),
        Err(error) => {
            tracing::warn!("cannot send data to the core: {error}");
            false
        }
    }
}

impl State {
    fn answer(&mut self, request: Request, client: mpsc::Sender<String>) {
        match request {
            Request::Watch => {
                self.watchers.last = self.snapshot();
                if send(&client, &self.watchers.last) {
                    self.watchers.clients.push(client);
                }
            }
            Request::Outputs => {
                send(&client, &Reply::Ok(self.outputs()));
            }
            // The thread of the client does this one.
            Request::Agent { .. } => {}
            Request::Run(command) => {
                let result = self.run_command(command);
                send(&client, &result.map_err(|error| format!("{error:#}")));
            }
        }
    }

    /// Tells the core about the changes since the last time.
    pub fn send_snapshot(&mut self) {
        if self.watchers.clients.is_empty() {
            return;
        }
        let snapshot = self.snapshot();
        if snapshot != self.watchers.last {
            let clients = &mut self.watchers.clients;
            clients.retain(|client| send(client, &snapshot));
            self.watchers.last = snapshot;
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (index, screen) in self.screens.iter().enumerate() {
            let has_user = self.people[0].screen == index;
            let active = screen.monitor.active_id();
            for (place, row) in screen.monitor.workspaces().iter().enumerate() {
                let is_focused = has_user && row.id == active;
                let mut add = |window: &Window, column: Option<usize>| {
                    let about = about(window);
                    let (app_id, title) = names(window);
                    snapshot.windows.push(compositor::Window {
                        id: about.id,
                        app_id,
                        title: title.unwrap_or_default(),
                        workspace: Some(row.id),
                        focused: is_focused && row.focused() == Some(window),
                        floating: column.is_none(),
                        urgent: about.urgent_since.get().is_some(),
                        column: column.map(|column| (column + 1, 1)),
                        focused_at: about.focused_at.get(),
                    });
                };
                for (column, tile) in row.tiles.iter().enumerate() {
                    add(&tile.window, Some(column));
                }
                for float in &row.floats {
                    add(&float.window, None);
                }
                snapshot.workspaces.push(compositor::Workspace {
                    id: row.id,
                    index: u8::try_from(place + 1).unwrap_or(u8::MAX),
                    name: row.name.clone(),
                    output: screen.is_connected.then(|| screen.output.name()),
                    active: row.id == active,
                    focused: is_focused,
                });
                let mut agents = self.agents.iter();
                if let Some(agent) = agents.find(|agent| Some(agent.id) == row.agent) {
                    snapshot.agents.push(compositor::Agent {
                        id: agent.id,
                        name: row.name.clone().unwrap_or_default(),
                        workspace: row.id,
                        state: agent.state.clone(),
                    });
                }
            }
        }
        snapshot.shares = self.casts.shares();
        snapshot.agents.sort_by_key(|agent| agent.id);
        snapshot.workspaces.sort_by_key(|workspace| workspace.id);
        snapshot.windows.sort_by_key(|window| window.id);
        snapshot
    }

    pub fn outputs(&self) -> Vec<compositor::Output> {
        let screens = self.screens.iter().filter(|screen| screen.is_connected);
        let outputs = screens.map(|screen| {
            let (position, size) = (screen.position.to_i32_round(), screen.size());
            compositor::Output {
                area: Some(Region {
                    x: position.x,
                    y: position.y,
                    width: size.w.ceil() as i32,
                    height: size.h.ceil() as i32,
                }),
                ..describe(&screen.output, true)
            }
        });
        let mut outputs: Vec<_> = outputs.collect();
        if let Backend::Tty(tty) = &self.backend {
            outputs.extend(tty.disabled().map(|(output, on)| describe(output, on)));
        }
        outputs.sort_by(|a, b| a.name.cmp(&b.name));
        outputs
    }

    fn find_window(&self, id: u64) -> Result<Window> {
        let mut windows = self.screens.iter().flat_map(|screen| {
            let windows = screen.monitor.windows();
            windows.map(|(window, _)| window)
        });
        let window = windows.find(|window| about(window).id == id);
        window.cloned().context("The window does not exist")
    }

    /// The index of the screen with this workspace.
    fn find_workspace(&self, id: u64) -> Result<usize> {
        let mut screens = self.screens.iter();
        let has_it = |row: &super::workspace::Workspace<Window>| row.id == id;
        let screen = screens.position(|screen| screen.monitor.workspaces().iter().any(has_it));
        screen.context("The workspace does not exist")
    }

    fn run_command(&mut self, command: Command) -> Result<()> {
        let now = self.now();
        match command {
            Command::NameWorkspace { workspace, name } => {
                let screen = self.find_workspace(workspace)?;
                let monitor = &mut self.screens[screen].monitor;
                monitor.set_name(workspace, Some(name), now);
            }
            Command::UnnameWorkspace(id) => {
                let screen = self.find_workspace(id)?;
                self.screens[screen].monitor.set_name(id, None, now);
            }
            Command::FocusWorkspace(id) => {
                let screen = self.find_workspace(id)?;
                self.screens[screen].monitor.show_workspace(id, now);
                self.go_to_screen(screen);
            }
            Command::MoveWindow { window, workspace } => {
                let window = self.find_window(window)?;
                let target = self.find_workspace(workspace)?;
                let monitors = self.screens.iter_mut().map(|screen| &mut screen.monitor);
                let item = monitors
                    .into_iter()
                    .find_map(|monitor| monitor.take(&window, now));
                let item = item.context("The user holds the window now")?;
                self.screens[target].monitor.give(workspace, item, now);
            }
            Command::FocusWindow(id) => {
                let window = self.find_window(id)?;
                let mut screens = self.screens.iter_mut();
                let screen = screens.position(|screen| screen.monitor.show_window(&window, now));
                self.go_to_screen(screen.context("The user holds the window now")?);
            }
            Command::CloseWindow(id) => {
                let window = self.find_window(id)?;
                if let Some(toplevel) = window.toplevel() {
                    toplevel.send_close();
                }
            }
            // The height of a tile is always the full height.
            Command::ResizeWindow {
                window,
                width,
                height,
            } => {
                let window = self.find_window(window)?;
                let size = (width / 100.0, height / 100.0);
                for screen in &mut self.screens {
                    screen.monitor.set_size(&window, size, now);
                }
            }
            // Only floating windows have a free position.
            Command::CenterWindow(id) => {
                let window = self.find_window(id)?;
                for screen in &mut self.screens {
                    screen.monitor.center(&window, now);
                }
            }
            Command::TurnOffScreens => self.turn_off_screens(),
            Command::ReloadTheme => {
                self.theme = Theme::load();
                self.backend.request_redraw(None);
            }
            Command::Wallpaper(path) => self.set_wallpaper(path)?,
            Command::Quit => self.signal.stop(),
            Command::Spawn(command) => self.start(&command)?,
            Command::SetScale { output, scale } => {
                let mut screens = self.screens.iter();
                let screen = screens.find(|screen| screen.output.name() == output);
                let screen = screen.context("The display is not connected")?;
                let scale = Scale::Fractional(f64::from(scale) / 100.0);
                let output = screen.output.clone();
                output.change_current_state(None, None, Some(scale), None);
                self.arrange_screens();
            }
            Command::EnableOutput { output, on } => self.enable_output(&output, on)?,
            Command::SetResolution { output, resolution } => {
                self.set_resolution(&output, resolution)?;
            }
            Command::SetPosition { output, x, y } => {
                let mut screens = self.screens.iter_mut();
                let screen = screens.find(|screen| screen.output.name() == output);
                let screen = screen.context("The display is not connected")?;
                screen.wanted = Some((x, y).into());
                self.arrange_screens();
            }
            Command::Mirror(mirror) => self.show_mirror(mirror)?,
            Command::Agent { agent, action } => self.control_agent(agent, action)?,
            Command::StopShare(session) => self.stop_cast(session),
        }
        self.update_windows();
        Ok(())
    }
}

fn describe(output: &Output, enabled: bool) -> compositor::Output {
    let about = output.physical_properties();
    let scale = output.current_scale().fractional_scale();
    compositor::Output {
        name: output.name(),
        make: about.make,
        model: about.model,
        serial: Some(about.serial_number).filter(|serial| !serial.is_empty()),
        enabled,
        resolutions: output.modes().into_iter().map(resolution_of).collect(),
        resolution: output.current_mode().map(resolution_of),
        scale: Some((scale * 100.0).round() as u32),
        area: None,
    }
}

pub fn resolution_of(mode: Mode) -> Resolution {
    Resolution {
        width: mode.size.w as u16,
        height: mode.size.h as u16,
        refresh: mode.refresh as u32,
    }
}

/// The ID of the app, and the title of the window.
pub fn names(window: &Window) -> (Option<String>, Option<String>) {
    let Some(toplevel) = window.toplevel() else {
        return (None, None);
    };
    with_states(toplevel.wl_surface(), |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>();
        let data = data.and_then(|data| data.lock().ok());
        data.map_or((None, None), |data| {
            (data.app_id.clone(), data.title.clone())
        })
    })
}
