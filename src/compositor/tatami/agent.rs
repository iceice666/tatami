//! The screens of AI agents.
//!
//! Each agent has its own Wayland socket. The apps on this socket see only one output and one seat, and
//! both belong to the agent. So the agent and the user can work at the same time. The screen of the
//! agent has a fixed size, and the user sees it on a workspace.
//!
//! This is not a protection against a dangerous program. The apps have the same rights as the other
//! programs of the user.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::desktop::Window;
use smithay::desktop::space::SpaceElement;
use smithay::desktop::utils::{OutputPresentationFeedback, send_frames_surface_tree};
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, Keysym, XkbConfig, xkb};
use smithay::input::pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::channel::Sender;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::rustix::process::{Pid, Signal, kill_process_group};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::wayland_server::backend::{ClientId, DisconnectReason, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client as WaylandClient, Resource};
use smithay::utils::{
    IsAlive, Logical, Monotonic, Physical, Point, Rectangle, SERIAL_COUNTER, Size, Transform,
};
use smithay::wayland::presentation::Refresh;
use smithay::wayland::socket::ListeningSocketSource;

use super::bus::Notice;
use super::control::{Call, names, window_id};
use super::input::surface_on;
use super::monitor::{Monitor, Placement, Rect};
use super::picture::Pixels;
use super::workspace::GAP;
use super::{Client, State, configure, screenshot, send_scale};
use crate::compositor::remote::{
    AgentInput, AgentRequest, AgentScreen, AgentStatus, AgentWindow, Area, Button, Reply,
    SOCKET_ENV, line,
};
use crate::compositor::{AgentAction, AgentState};
use crate::ipc;
use tempfile::TempDir;

/// The screen has no scale, so a position in a screenshot is also a position for the pointer.
const WIDTH: u16 = 1280;
const HEIGHT: u16 = 800;
/// The time between two pictures of an app.
const FRAME: Duration = Duration::from_millis(16);
/// The time that the apps have to close after the end of the agent.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// The movement of the content for one step of the wheel.
const WHEEL_STEP: f64 = 15.0;
/// Shift, Ctrl, Alt, and Caps Lock, on both sides of the keyboard. The numbers are from XKB.
const MODIFIERS: [u32; 7] = [50, 62, 37, 105, 64, 108, 66];
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// The position of the key for each symbol, and whether Shift is necessary.
type Keys = HashMap<Keysym, (Keycode, bool)>;

pub struct Agent {
    pub id: u64,
    output: Output,
    output_global: GlobalId,
    seat: Seat<State>,
    pub monitor: Monitor<Window>,
    /// The image of the pointer.
    pub cursor: CursorImageStatus,
    keys: Keys,
    listener: RegistrationToken,
    /// The connection of the agent. The compositor closes it if the user stops the agent.
    stream: UnixStream,
    pub state: AgentState,
    user_turns: u64,
    /// The buttons that are down.
    buttons: Vec<u32>,
    /// The window that the user showed to the agent.
    shared: Option<Pixels>,
    clients: Vec<ClientId>,
    /// Whether a timer for the next picture runs.
    waits_for_frame: bool,
}

/// What the thread of a connection asks the compositor to do.
pub enum Task {
    Start(String, UnixStream),
    Do(AgentRequest),
    Stop,
}

/// The screen of an agent on the screen of the user.
pub struct View {
    pub agent: u64,
    pub rect: Rect,
    /// The windows at the places where the user sees them.
    pub placements: Vec<Placement<Window>>,
    pub pointer: Point<f64, Logical>,
    pub cursor: CursorImageStatus,
    pub state: AgentState,
}

/// Whether an app belongs to the user, and not to an agent.
pub fn is_user(client: &WaylandClient) -> bool {
    agent_of_client(client).is_none()
}

fn agent_of_client(client: &WaylandClient) -> Option<u64> {
    client.get_data::<Client>().and_then(|client| client.agent)
}

/// Shows the screen in the center, as large as possible.
fn fit(space: Rect) -> (Rect, f64) {
    let (width, height) = (f64::from(WIDTH), f64::from(HEIGHT));
    let zoom = (space.width / width).min(space.height / height).max(0.01);
    let (width, height) = (width * zoom, height * zoom);
    let rect = Rect {
        x: space.x + (space.width - width) / 2.0,
        y: space.y + (space.height - height) / 2.0,
        width,
        height,
    };
    (rect, zoom)
}

/// The visible agents on a screen of the user.
pub fn views(agents: &[Agent], monitor: &Monitor<Window>, now: Duration) -> Vec<View> {
    let places = places(monitor, now).into_iter();
    let views = places.filter_map(|(id, rect, zoom)| {
        let agent = agents.iter().find(|agent| agent.id == id)?;
        Some(agent.view(rect, zoom, now))
    });
    views.collect()
}

/// The place and the size of each visible agent.
fn places(monitor: &Monitor<Window>, now: Duration) -> Vec<(u64, Rect, f64)> {
    let gap = GAP * monitor.zoom(now);
    let place = |(id, space): (u64, Rect)| {
        let (rect, zoom) = fit(Rect {
            x: space.x + gap,
            y: space.y + gap,
            width: space.width - 2.0 * gap,
            height: space.height - 2.0 * gap,
        });
        (id, rect, zoom)
    };
    monitor.agents(now).into_iter().map(place).collect()
}

/// The positions of the keys on the keyboard of an agent.
fn keys() -> Result<Keys> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap = xkb::Keymap::new_from_names(&context, "", "", "", "", None, flags);
    let keymap = keymap.context("cannot load the keyboard layout")?;
    let mut keys = HashMap::new();
    for (level, needs_shift) in [(0, false), (1, true)] {
        keymap.key_for_each(|keymap, code| {
            for symbol in keymap.key_get_syms_by_level(code, 0, level) {
                keys.entry(*symbol).or_insert((code, needs_shift));
            }
        });
    }
    Ok(keys)
}

/// The part of the text that a client gives to the keyboard map: each character has its own key.
fn keymap_for(characters: &[(char, Keycode)]) -> String {
    let mut codes = String::new();
    let mut symbols = String::new();
    for (index, (character, code)) in characters.iter().enumerate() {
        let symbol = xkb::keysym_get_name(xkb::utf32_to_keysym(*character as u32));
        codes += &format!("<K{index}> = {};", code.raw());
        symbols += &format!("key <K{index}> {{[{symbol}]}};");
    }
    format!(
        "xkb_keymap {{
        xkb_keycodes \"text\" {{ minimum = 8; maximum = 255; {codes} }};
        xkb_types \"text\" {{ include \"complete\" }};
        xkb_compatibility \"text\" {{ include \"complete\" }};
        xkb_symbols \"text\" {{ {symbols} }};
        }};"
    )
}

fn symbol_of(character: char) -> Keysym {
    match character {
        '\n' | '\r' => Keysym::Return,
        character => xkb::utf32_to_keysym(character as u32),
    }
}

impl Agent {
    /// The screen of this agent in this area, which is larger or smaller by this factor.
    fn view(&self, rect: Rect, zoom: f64, now: Duration) -> View {
        let place = |mut place: Placement<Window>| {
            place.rect = Rect {
                x: rect.x + place.rect.x * zoom,
                y: rect.y + place.rect.y * zoom,
                width: place.rect.width * zoom,
                height: place.rect.height * zoom,
            };
            place.zoom *= zoom;
            place
        };
        let pointer = self.pointer();
        View {
            agent: self.id,
            rect,
            placements: self
                .monitor
                .placements(now)
                .into_iter()
                .map(place)
                .collect(),
            pointer: (rect.x + pointer.x * zoom, rect.y + pointer.y * zoom).into(),
            // The user sees their own pointer.
            cursor: match self.state {
                AgentState::Running => self.cursor(),
                _ => CursorImageStatus::Hidden,
            },
            state: self.state.clone(),
        }
    }

    fn windows(&self, now: Duration) -> Vec<AgentWindow> {
        let places = self.monitor.placements(now);
        let window = |(window, _): (&Window, _)| {
            let (app_id, title) = names(window);
            let place = places.iter().find(|place| place.window == *window);
            let area = place.map(|place| Area {
                x: place.rect.x,
                y: place.rect.y,
                width: place.rect.width,
                height: place.rect.height,
            });
            AgentWindow {
                id: window_id(window),
                title,
                app_id,
                area,
                shadow: window.geometry().loc.into(),
                focused: self.monitor.focused() == Some(window),
            }
        };
        self.monitor.windows().map(window).collect()
    }

    /// The keys for this symbol: Shift, if it is necessary, and the key itself.
    fn keys_for(&self, symbol: Keysym) -> Option<Vec<Keycode>> {
        let (code, needs_shift) = *self.keys.get(&symbol)?;
        let shift = self.keys.get(&Keysym::Shift_L).filter(|_| needs_shift);
        let shift = shift.map(|(shift, _)| *shift);
        Some(shift.into_iter().chain([code]).collect())
    }

    fn pointer(&self) -> Point<f64, Logical> {
        let pointer = self.seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        pointer.current_location()
    }

    /// The standard image if the app with the image closed.
    fn cursor(&self) -> CursorImageStatus {
        match &self.cursor {
            CursorImageStatus::Surface(surface) if !surface.alive() => {
                CursorImageStatus::default_named()
            }
            image => image.clone(),
        }
    }

    /// Tells the apps that they can draw the next picture.
    fn send_frames(&self, now: Duration) {
        let output = &self.output;
        let on_screen = |_: &_, _: &_| Some(output.clone());
        let always = Some(Duration::ZERO);
        let all = Rectangle::from_size(size());
        for place in self.monitor.placements(now) {
            place.window.output_enter(output, all);
            place.window.send_frame(output, now, always, on_screen);
        }
        if let CursorImageStatus::Surface(surface) = self.cursor() {
            send_frames_surface_tree(&surface, output, now, always, on_screen);
        }
        self.send_feedback(now);
    }

    /// The screen of an agent is not a real display. The apps get the time of the frame signal.
    fn send_feedback(&self, now: Duration) {
        let mut feedback = OutputPresentationFeedback::new(&self.output);
        let on_screen = |_: &_, _: &_| Some(self.output.clone());
        let kind = |_: &_, _: &_| Kind::empty();
        for place in self.monitor.placements(now) {
            let window = &place.window;
            window.take_presentation_feedback(&mut feedback, on_screen, kind);
        }
        feedback.presented::<_, Monotonic>(now, Refresh::Fixed(FRAME), 0, Kind::empty());
    }

    pub fn send_hidden_frames(&self, now: Duration, interval: Duration) {
        let on_screen = |_: &_, _: &_| Some(self.output.clone());
        for (window, _) in self.monitor.windows() {
            window.send_frame(&self.output, now, Some(interval), on_screen);
        }
    }
}

pub fn size() -> Size<i32, Logical> {
    (i32::from(WIDTH), i32::from(HEIGHT)).into()
}

/// Does the requests of one agent until it closes the connection.
pub fn serve(mut stream: BufReader<UnixStream>, calls: &Sender<Call>, name: String) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut programs = Programs::default();
    let ask = |task: Task| -> Result<String> {
        let (sender, answers) = mpsc::channel();
        let sent = calls.send(Call::Agent(id, task, sender));
        sent.map_err(|_| anyhow!("the compositor stops"))?;
        answers.recv().context("the compositor gave no answer")
    };
    let mut work = || -> Result<()> {
        let answer = ask(Task::Start(name.clone(), stream.get_ref().try_clone()?))?;
        let mut answer: Reply<AgentScreen> = serde_json::from_str(&answer)?;
        if let Ok(screen) = &mut answer {
            programs.start_bus(&screen.socket);
            screen.bus.clone_from(&programs.bus);
        }
        stream.get_mut().write_all(line(&answer)?.as_bytes())?;
        loop {
            let mut text = String::new();
            if stream.read_line(&mut text)? == 0 {
                return Ok(());
            }
            let answer = match serde_json::from_str(&text) {
                Ok(AgentRequest::Spawn { command, directory }) => {
                    let result = programs.start(&command, directory);
                    line(&result.map_err(|error| format!("{error:#}")))?
                }
                Ok(request) => ask(Task::Do(request))?,
                Err(error) => line(&Reply::<()>::Err(error.to_string()))?,
            };
            stream.get_mut().write_all(answer.as_bytes())?;
        }
    };
    let result = work();
    // The compositor answers after the apps had time to close.
    let stopped = ask(Task::Stop);
    programs.stop();
    stopped.and(result)
}

/// The programs of an agent.
#[derive(Default)]
struct Programs {
    socket: String,
    /// The address of the D-Bus session bus.
    bus: Option<String>,
    /// The process groups of the programs that still run.
    running: Arc<Mutex<Vec<Pid>>>,
    /// The runtime directory of the accessibility service.
    runtime: Option<TempDir>,
}

impl Programs {
    /// Many apps look on the session bus for an open window of the same app. The agent has its own
    /// bus, because else a new window can open on the screen of the user.
    fn start_bus(&mut self, socket: &str) {
        self.socket = socket.to_owned();
        let bus = || -> Result<String> {
            let mut process =
                self.process(option_env!("TATAMI_DBUS_DAEMON").unwrap_or("dbus-daemon"));
            process.args(["--session", "--nofork", "--nopidfile", "--print-address"]);
            let output = self.run(process.stdout(Stdio::piped()))?;
            let mut address = String::new();
            BufReader::new(output.context("no output")?).read_line(&mut address)?;
            Ok(address.trim().to_owned())
        };
        match bus() {
            Ok(address) => self.bus = Some(address),
            Err(error) => tracing::warn!("cannot start a session bus for an agent: {error:#}"),
        }
        // The user possibly has no service for accessibility, so the package brings one.
        if let Some(program) = option_env!("TATAMI_AT_SPI")
            && let Err(error) = self.start_accessibility(program)
        {
            tracing::warn!("cannot start the accessibility service of an agent: {error:#}");
        }
    }

    /// The service always uses the same name for its socket, so each agent has its own directory.
    fn start_accessibility(&mut self, program: &str) -> Result<()> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        let mut builder = tempfile::Builder::new();
        let directory = builder.prefix("tatami-agent-").tempdir_in(runtime)?;
        let mut process = self.process(program);
        process.arg("--launch-immediately");
        process.env("XDG_RUNTIME_DIR", directory.path());
        self.run(&mut process)?;
        let sockets = directory.path().join("at-spi");
        self.runtime = Some(directory);
        // An app that starts too early does not find the service.
        let end = Instant::now() + Duration::from_secs(2);
        while std::fs::read_dir(&sockets).map_or(0, Iterator::count) == 0 {
            ensure!(Instant::now() < end, "the service does not answer");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn start(&self, command: &[String], directory: Option<PathBuf>) -> Result<()> {
        let (program, arguments) = command.split_first().context("the command is empty")?;
        let mut process = self.process(program);
        process.args(arguments);
        if let Some(directory) = directory {
            process.current_dir(directory);
        }
        self.run(&mut process)?;
        Ok(())
    }

    fn process(&self, program: &str) -> Command {
        let mut process = Command::new(program);
        process
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", super::bus::DESKTOP)
            .env("XDG_SESSION_DESKTOP", super::bus::DESKTOP)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .process_group(0);
        // These ways lead to the desktop of the user.
        for name in ["DISPLAY", "NIRI_SOCKET", SOCKET_ENV, ipc::SOCKET_ENV] {
            process.env_remove(name);
        }
        // The agent reads the names of the buttons from the apps.
        for name in ["NO_AT_BRIDGE", "GTK_A11Y"] {
            process.env_remove(name);
        }
        process
            // The user already has this file system.
            .env("GVFS_DISABLE_FUSE", "1")
            .env("GNOME_ACCESSIBILITY", "1")
            .env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1");
        // The input method belongs to the user.
        for name in [
            "GTK_IM_MODULE",
            "QT_IM_MODULE",
            "QT_IM_MODULES",
            "XMODIFIERS",
        ] {
            process.env_remove(name);
        }
        if let Some(bus) = &self.bus {
            process.env("DBUS_SESSION_BUS_ADDRESS", bus);
        }
        process
    }

    fn run(&self, process: &mut Command) -> Result<Option<ChildStdout>> {
        let name = process.get_program().to_string_lossy().into_owned();
        let child = process.spawn();
        let mut child = child.with_context(|| format!("cannot start {name}"))?;
        let output = child.stdout.take();
        let group = Pid::from_child(&child);
        let running = self.running.clone();
        lock(&running).push(group);
        std::thread::spawn(move || {
            let _ = child.wait();
            lock(&running).retain(|one| *one != group);
        });
        Ok(output)
    }

    fn stop(&self) {
        for group in lock(&self.running).iter() {
            if let Err(error) = kill_process_group(*group, Signal::TERM) {
                tracing::debug!("cannot stop a program of an agent: {error}");
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    pub fn run_task(&mut self, id: u64, task: Task, client: mpsc::Sender<String>) {
        let answer = |result: Result<()>| {
            let result = result.map_err(|error| format!("{error:#}"));
            super::control::send(&client, &result);
        };
        let index = self.agents.iter().position(|agent| agent.id == id);
        let index = index.context("The screen of the agent is not open");
        // The user can type a password now, so the agent also gets no pictures.
        let needs_control = |request: &AgentRequest| {
            !matches!(
                request,
                AgentRequest::Status | AgentRequest::AskUser(_) | AgentRequest::AskWindow(_)
            )
        };
        let index = index.and_then(|index| {
            let is_running = self.agents[index].state == AgentState::Running;
            let is_refused = matches!(&task, Task::Do(request) if needs_control(request));
            ensure!(is_running || !is_refused, "The user has the control now");
            Ok(index)
        });
        match task {
            Task::Start(name, stream) => {
                let result = self.start_agent(id, &name, stream);
                let result = result.map_err(|error| format!("{error:#}"));
                super::control::send(&client, &result);
            }
            Task::Stop => {
                if let Ok(index) = index {
                    self.stop_agent(index, client);
                }
            }
            // The thread of the agent does this one.
            Task::Do(AgentRequest::Spawn { .. }) => {}
            Task::Do(AgentRequest::Pointer) => {
                let position = index.map(|index| self.agents[index].pointer());
                let position = position.map(|position| (position.x, position.y));
                let position = position.map_err(|error| format!("{error:#}"));
                super::control::send(&client, &position);
            }
            Task::Do(AgentRequest::Status) => {
                let status = index.map(|index| AgentStatus {
                    state: self.agents[index].state.clone(),
                    user_turns: self.agents[index].user_turns,
                });
                let status = status.map_err(|error| format!("{error:#}"));
                super::control::send(&client, &status);
            }
            Task::Do(AgentRequest::AskUser(text)) => {
                answer(index.map(|index| self.ask_user(index, text)));
            }
            Task::Do(AgentRequest::AskWindow(text)) => {
                answer(index.map(|index| {
                    self.agents[index].shared = None;
                    self.ask(index, AgentState::WantsWindow(text));
                }));
            }
            Task::Do(AgentRequest::TakeWindow) => {
                let pixels = index.map(|index| self.agents[index].shared.take());
                std::thread::spawn(move || {
                    let png = pixels.and_then(|pixels| pixels.map(screenshot::small).transpose());
                    let result: Reply<Option<String>> = png
                        .map(|png| png.map(|png| BASE64_STANDARD.encode(png)))
                        .map_err(|error| format!("{error:#}"));
                    super::control::send(&client, &result);
                });
            }
            Task::Do(AgentRequest::Windows) => {
                let windows = index.map(|index| self.agents[index].windows(self.now()));
                let windows = windows.map_err(|error| format!("{error:#}"));
                super::control::send(&client, &windows);
            }
            Task::Do(AgentRequest::Focus(window)) => {
                answer(index.and_then(|index| self.focus_agent_window(index, window)));
            }
            Task::Do(AgentRequest::Input(input)) => {
                answer(index.and_then(|index| self.agent_input(index, input)));
            }
            Task::Do(AgentRequest::Screenshot { area }) => {
                let pixels = index.and_then(|index| self.agent_pixels(index, area));
                std::thread::spawn(move || {
                    let png = pixels.and_then(|pixels| {
                        let (width, height) = pixels.size;
                        screenshot::encode(pixels.data, width, height)
                    });
                    let result: Reply<String> = png
                        .map(|png| BASE64_STANDARD.encode(png))
                        .map_err(|error| format!("{error:#}"));
                    super::control::send(&client, &result);
                });
            }
        }
    }

    fn start_agent(&mut self, id: u64, name: &str, stream: UnixStream) -> Result<AgentScreen> {
        ensure!(self.login.is_none(), "The session is not open");
        let keys = keys()?;
        let is_own = move |client: &WaylandClient| agent_of_client(client) == Some(id);
        let mut seat = self.protocols.seats.new_wl_seat_with_filter(
            &self.display,
            format!("agent-{id}"),
            is_own,
        );
        let keyboard = seat.add_keyboard(XkbConfig::default(), 600, 25);
        keyboard.context("cannot load the keyboard layout")?;
        let pointer = seat.add_pointer();
        pointer.set_location(size().to_f64().downscale(2.0).to_point());

        let output = Output::new(
            format!("agent-{id}"),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Tatami".into(),
                model: "Agent".into(),
                serial_number: String::new(),
            },
        );
        let mode = Mode {
            size: size().to_physical(1),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);

        let socket = ListeningSocketSource::new_auto()?;
        let socket_name = socket.socket_name().to_string_lossy().into_owned();
        let listener = self.events.insert_source(socket, move |stream, (), state| {
            let client = Arc::new(Client {
                agent: Some(id),
                ..Client::default()
            });
            match state.display.insert_client(stream, client) {
                Ok(client) => {
                    let mut agents = state.agents.iter_mut();
                    if let Some(agent) = agents.find(|agent| agent.id == id) {
                        agent.clients.push(client.id());
                    }
                }
                Err(error) => tracing::warn!("cannot accept an app: {error}"),
            }
        });
        let now = self.now();
        self.agents.push(Agent {
            id,
            output_global: output.create_global_with_filter::<Self, _>(&self.display, is_own),
            output,
            seat,
            monitor: Monitor::new(f64::from(WIDTH), f64::from(HEIGHT)),
            cursor: CursorImageStatus::default_named(),
            keys,
            listener: listener.map_err(|error| error.error)?,
            stream,
            state: AgentState::Running,
            user_turns: 0,
            buttons: Vec::new(),
            shared: None,
            clients: Vec::new(),
            waits_for_frame: false,
        });
        let screen = self.people[0].screen;
        let name = self.free_name(name);
        self.screens[screen].monitor.add_agent(id, &name, now);
        self.update_windows();
        tracing::info!("the agent \"{name}\" started on {socket_name}");
        Ok(AgentScreen {
            width: WIDTH,
            height: HEIGHT,
            socket: socket_name,
            bus: None,
        })
    }

    /// Two workspaces must not have the same name.
    fn free_name(&self, name: &str) -> String {
        let is_free = |name: &String| {
            let mut screens = self.screens.iter();
            screens.all(|screen| screen.monitor.find_name(name).is_none())
        };
        let more = (2..).map(|number| format!("{name} {number}"));
        let mut names = std::iter::once(name.to_owned()).chain(more);
        names.find(is_free).expect("there are enough numbers")
    }

    /// Asks the apps to close, and ends them after some time. Then the client gets an answer.
    fn stop_agent(&mut self, index: usize, client: mpsc::Sender<String>) {
        let agent = &self.agents[index];
        for (window, _) in agent.monitor.windows() {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
            }
        }
        let id = agent.id;
        let timer = Timer::from_duration(CLOSE_TIMEOUT);
        let timer = self.events.insert_source(timer, move |_, (), state| {
            state.remove_agent(id);
            super::control::send(&client, &Reply::<()>::Ok(()));
            TimeoutAction::Drop
        });
        if let Err(error) = timer {
            tracing::warn!("cannot wait for the apps of an agent: {error}");
            self.remove_agent(id);
        }
    }

    fn remove_agent(&mut self, id: u64) {
        let Some(index) = self.agents.iter().position(|agent| agent.id == id) else {
            return;
        };
        let agent = self.agents.remove(index);
        self.events.remove(agent.listener);
        for client in agent.clients {
            let backend = self.display.backend_handle();
            backend.kill_client(client, DisconnectReason::ConnectionClosed);
        }
        self.new_windows.retain(|window| window.alive());
        self.display.remove_global::<Self>(agent.output_global);
        if let Some(global) = agent.seat.global() {
            self.display.remove_global::<Self>(global);
        }
        let now = self.now();
        for screen in &mut self.screens {
            screen.monitor.remove_agent(id, now);
        }
        self.update_windows();
        tracing::info!("the agent {id} stopped");
    }

    fn focus_agent_window(&mut self, index: usize, id: u64) -> Result<()> {
        let now = self.now();
        let monitor = &mut self.agents[index].monitor;
        let window = monitor
            .windows()
            .find(|(window, _)| window_id(window) == id);
        let window = window.map(|(window, _)| window.clone());
        let window = window.with_context(|| format!("There is no window with the ID {id}"))?;
        monitor.focus_window(&window, now);
        self.update_agent(index);
        Ok(())
    }

    fn agent_input(&mut self, index: usize, input: AgentInput) -> Result<()> {
        let seat = self.agents[index].seat.clone();
        let pointer = seat.get_pointer().expect("each seat has a pointer");
        let keyboard = seat.get_keyboard().expect("each seat has a keyboard");
        let time = self.now().as_millis() as u32;
        match input {
            AgentInput::Move { x, y } => {
                let (width, height) = (f64::from(WIDTH), f64::from(HEIGHT));
                let is_inside = (0.0..width).contains(&x) && (0.0..height).contains(&y);
                ensure!(is_inside, "The position {x}, {y} is not on the screen");
                self.move_agent_pointer(index, (x, y).into());
            }
            AgentInput::Button { button, pressed } => {
                // A window can be new or closed since the last movement.
                if !pointer.is_grabbed() {
                    self.move_agent_pointer(index, pointer.current_location());
                }
                let button = match button {
                    Button::Left => BTN_LEFT,
                    Button::Middle => BTN_MIDDLE,
                    Button::Right => BTN_RIGHT,
                };
                self.agent_button(index, button, pressed);
            }
            AgentInput::Scroll { x, y } => {
                if !pointer.is_grabbed() {
                    self.move_agent_pointer(index, pointer.current_location());
                }
                let mut frame = AxisFrame::new(time).source(AxisSource::Wheel);
                for (axis, steps) in [(Axis::Horizontal, x), (Axis::Vertical, y)] {
                    if steps != 0.0 {
                        frame = frame.value(axis, steps * WHEEL_STEP);
                        frame = frame.v120(axis, (steps * 120.0) as i32);
                    }
                }
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            AgentInput::Keys { names, pressed } => {
                let mut codes = Vec::new();
                for name in &names {
                    let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
                    let keys = self.agents[index].keys_for(symbol);
                    let keys = keys.with_context(|| format!("There is no key \"{name}\""))?;
                    for code in keys {
                        if !codes.contains(&code) {
                            codes.push(code);
                        }
                    }
                }
                if !pressed {
                    codes.reverse();
                }
                for code in codes {
                    self.press_agent_key(&keyboard, code, pressed);
                }
            }
            AgentInput::Text(text) => self.type_text(index, &keyboard, &text)?,
        }
        Ok(())
    }

    fn press_agent_key(&mut self, keyboard: &KeyboardHandle<Self>, code: Keycode, pressed: bool) {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.now().as_millis() as u32;
        // The keys of Tatami do nothing here.
        keyboard.input::<(), _>(self, code, state, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }

    /// If a character is not on the keyboard, the apps get a different keyboard for this text.
    fn type_text(
        &mut self,
        index: usize,
        keyboard: &KeyboardHandle<Self>,
        text: &str,
    ) -> Result<()> {
        let agent = &self.agents[index];
        let keys = text.chars().map(|one| agent.keys_for(symbol_of(one)));
        if let Some(keys) = keys.collect::<Option<Vec<_>>>() {
            for codes in keys {
                for code in &codes {
                    self.press_agent_key(keyboard, *code, true);
                }
                for code in codes.iter().rev() {
                    self.press_agent_key(keyboard, *code, false);
                }
            }
            return Ok(());
        }
        // Some apps ignore the characters of keys like Escape, so only the keys of letters are good.
        let letters = ('a'..='z').chain('0'..='9');
        let letters = letters.filter_map(|one| Some(agent.keys.get(&symbol_of(one))?.0));
        let mut characters: Vec<char> = text.chars().collect();
        characters.sort_unstable();
        characters.dedup();
        ensure!(
            characters.len() <= letters.clone().count(),
            "The text is too long"
        );
        let characters: Vec<_> = characters.into_iter().zip(letters).collect();
        let keymap = keyboard.set_keymap_from_string(self, keymap_for(&characters));
        keymap.context("cannot type this text")?;
        for one in text.chars() {
            let mut keys = characters.iter();
            if let Some((_, code)) = keys.find(|(character, _)| *character == one) {
                self.press_agent_key(keyboard, *code, true);
                self.press_agent_key(keyboard, *code, false);
            }
        }
        let normal = keyboard.set_xkb_config(self, XkbConfig::default());
        normal.context("cannot load the keyboard layout")
    }

    fn agent_button(&mut self, index: usize, button: u32, pressed: bool) {
        let now = self.now();
        let agent = &mut self.agents[index];
        let pointer = agent.seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        agent.buttons.retain(|one| *one != button);
        if pressed {
            agent.buttons.push(button);
        }
        if pressed && !pointer.is_grabbed() {
            let location = pointer.current_location();
            let mut places = agent.monitor.placements(now).into_iter();
            let place = places.find(|place| place.rect.contains(location.x, location.y));
            if let Some(place) = place {
                agent.monitor.focus_window(&place.window, now);
                self.update_agent(index);
            }
        }
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: now.as_millis() as u32,
            button,
            state,
        };
        pointer.button(self, &event);
        pointer.frame(self);
    }

    fn move_agent_pointer(&mut self, index: usize, location: Point<f64, Logical>) {
        let now = self.now();
        let agent = &self.agents[index];
        let pointer = agent.seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let under = surface_on(&agent.monitor.placements(now), location);
        let motion = MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: now.as_millis() as u32,
        };
        pointer.motion(self, under, &motion);
        pointer.frame(self);
        self.redraw_agent(index);
    }

    /// The agent that the user looks at.
    pub fn watched_agent(&self, person: usize) -> Option<usize> {
        if self.is_locked() || self.is_overview() || self.people[person].gesture.is_some() {
            return None;
        }
        let monitor = &self.screens[self.people[person].screen].monitor;
        let id = monitor.active_agent()?;
        self.agents.iter().position(|agent| agent.id == id)
    }

    /// The agent under the pointer of the user, and the position on its screen.
    fn agent_at(
        &self,
        person: usize,
        position: Point<f64, Logical>,
    ) -> Option<(usize, Point<f64, Logical>)> {
        let index = self.watched_agent(person)?;
        if self.is_on_front_layer(position) || self.people[person].press.is_some() {
            return None;
        }
        let agent = &self.agents[index];
        let screen = &self.screens[self.people[person].screen];
        let mut places = places(&screen.monitor, self.now()).into_iter();
        let (_, rect, zoom) = places.find(|(id, ..)| *id == agent.id)?;
        let position = position - screen.position;
        // A drag can go outside, and then it continues at the edge.
        let is_drag = agent.state.user_has_control() && !agent.buttons.is_empty();
        if !is_drag && !rect.contains(position.x, position.y) {
            return None;
        }
        let x = ((position.x - rect.x) / zoom).clamp(0.0, f64::from(WIDTH) - 1.0);
        let y = ((position.y - rect.y) / zoom).clamp(0.0, f64::from(HEIGHT) - 1.0);
        Some((index, (x, y).into()))
    }

    /// The agent stops, and the user can use its screen. If the agent asked the user something, the
    /// question stays.
    fn take_control(&mut self, index: usize) {
        if self.agents[index].state == AgentState::Running {
            self.agents[index].user_turns += 1;
            self.set_agent_state(index, AgentState::Paused);
        }
    }

    /// The user moves the pointer, possibly on the screen of an agent.
    pub fn user_moves(&mut self, person: usize, position: Point<f64, Logical>) {
        if let Some((index, position)) = self.agent_at(person, position)
            && self.agents[index].state.user_has_control()
        {
            self.move_agent_pointer(index, position);
        }
    }

    /// The user presses or releases a button. Returns whether this is on the screen of an agent. If
    /// the user does not have the control, nothing happens there.
    pub fn user_clicks(
        &mut self,
        person: usize,
        position: Point<f64, Logical>,
        button: u32,
        pressed: bool,
    ) -> bool {
        let Some((index, position)) = self.agent_at(person, position) else {
            return false;
        };
        if !self.agents[index].state.user_has_control() {
            return true;
        }
        if pressed {
            self.move_agent_pointer(index, position);
            self.agent_button(index, button, true);
        } else if self.agents[index].buttons.contains(&button) {
            self.agent_button(index, button, false);
        }
        true
    }

    pub fn user_scrolls(
        &mut self,
        person: usize,
        position: Point<f64, Logical>,
        frame: AxisFrame,
    ) -> bool {
        let Some((index, position)) = self.agent_at(person, position) else {
            return false;
        };
        if !self.agents[index].state.user_has_control() {
            return true;
        }
        self.move_agent_pointer(index, position);
        let pointer = self.agents[index].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        pointer.axis(self, frame);
        pointer.frame(self);
        true
    }

    /// The user presses or releases a key that is not a key of Tatami.
    pub fn user_types(&mut self, person: usize, code: Keycode, pressed: bool) {
        let keyboard_of = |agent: &Agent| {
            let keyboard = agent.seat.get_keyboard();
            keyboard.expect("each seat has a keyboard")
        };
        if !pressed {
            // The user can already look at a different workspace.
            let is_down = |agent: &Agent| {
                let is_user = agent.state.user_has_control();
                is_user && keyboard_of(agent).pressed_keys().contains(&code)
            };
            if let Some(index) = self.agents.iter().position(is_down) {
                let keyboard = keyboard_of(&self.agents[index]);
                self.press_agent_key(&keyboard, code, false);
            }
            return;
        }
        let Some(index) = self.watched_agent(person) else {
            return;
        };
        let user = self.people[person].seat.get_keyboard();
        let user = user.expect("each seat has a keyboard");
        // A key together with Super is for Tatami. In a window, this is Alt.
        let modifiers = user.modifier_state();
        let is_for_tatami = modifiers.logo || (self.backend.is_nested() && modifiers.alt);
        if is_for_tatami
            || !self.agents[index].state.user_has_control()
            || self.layer_with_keyboard(person).is_some()
        {
            return;
        }
        let keyboard = keyboard_of(&self.agents[index]);
        // The user can hold Shift since before.
        let held = user.pressed_keys().into_iter();
        let held = held.filter(|held| *held != code && MODIFIERS.contains(&held.raw()));
        let down = keyboard.pressed_keys();
        for held in held.filter(|held| !down.contains(held)) {
            self.press_agent_key(&keyboard, held, true);
        }
        self.press_agent_key(&keyboard, code, true);
    }

    fn set_agent_state(&mut self, index: usize, state: AgentState) {
        // The next one starts with no keys and no buttons down.
        let keyboard = self.agents[index].seat.get_keyboard();
        let keyboard = keyboard.expect("each seat has a keyboard");
        for code in keyboard.pressed_keys() {
            self.press_agent_key(&keyboard, code, false);
        }
        for button in self.agents[index].buttons.clone() {
            self.agent_button(index, button, false);
        }
        self.agents[index].state = state;
        self.redraw_agent(index);
    }

    pub fn pause_agents(&mut self) {
        for index in 0..self.agents.len() {
            self.take_control(index);
        }
    }

    /// Gives the control back to the agent on this screen. If there is none, goes to the agent or to
    /// the window that needs the user.
    pub fn continue_agent(&mut self, person: usize) {
        if let Some(index) = self.watched_agent(person) {
            self.set_agent_state(index, AgentState::Running);
            return;
        }
        let find = |agents: &[Agent], is_wanted: fn(&AgentState) -> bool| {
            let agent = agents.iter().find(|agent| is_wanted(&agent.state));
            agent.map(|agent| agent.id)
        };
        let waiting = find(&self.agents, |state| {
            matches!(state, AgentState::Waiting(_))
        });
        if waiting.is_none() && self.focus_urgent() {
            return;
        }
        let paused = || find(&self.agents, |state| *state == AgentState::Paused);
        if let Some(id) = waiting.or_else(paused)
            && let Err(error) = self.control_agent(id, AgentAction::Show)
        {
            tracing::warn!("{error:#}");
        }
    }

    pub fn control_agent(&mut self, id: u64, action: AgentAction) -> Result<()> {
        let index = self.agents.iter().position(|agent| agent.id == id);
        let index = index.context("The agent does not exist")?;
        match action {
            AgentAction::Show => {
                let now = self.now();
                let mut screens = self.screens.iter_mut();
                let screen = screens.position(|screen| screen.monitor.show_agent(id, now));
                self.go_to_screen(screen.context("The agent has no workspace")?);
            }
            AgentAction::TakeControl => self.take_control(index),
            AgentAction::Continue => self.set_agent_state(index, AgentState::Running),
            AgentAction::ShareWindow => self.share_window(index)?,
            // The end of the connection closes the apps.
            AgentAction::Stop => self.agents[index].stream.shutdown(Shutdown::Both)?,
        }
        Ok(())
    }

    fn ask_user(&mut self, index: usize, text: Option<String>) {
        if let Some(text) = text {
            self.ask(index, AgentState::Waiting(text));
        } else if self.agents[index].state != AgentState::Paused {
            self.set_agent_state(index, AgentState::Running);
        }
    }

    /// The agent waits for the user in this state. The user gets a notification.
    fn ask(&mut self, index: usize, state: AgentState) {
        let (AgentState::Waiting(text) | AgentState::WantsWindow(text)) = &state else {
            return;
        };
        let text = text.clone();
        let old = &self.agents[index].state;
        let is_new = std::mem::discriminant(old) != std::mem::discriminant(&state);
        self.set_agent_state(index, state.clone());
        if !is_new {
            return;
        }
        let id = self.agents[index].id;
        let mut screens = self.screens.iter();
        let name = screens.find_map(|screen| screen.monitor.agent_name(id));
        let name = name.unwrap_or("agent");
        let title = match state {
            AgentState::WantsWindow(_) => format!("{name} wants to see a window"),
            _ => format!("{name} needs you"),
        };
        // The bus can be gone.
        let _ = self.casts.to_bus.send(Notice::AgentAsks { title, text });
    }

    /// Gives the agent a picture of the window that the user selected.
    fn share_window(&mut self, index: usize) -> Result<()> {
        let is_wanted = matches!(self.agents[index].state, AgentState::WantsWindow(_));
        ensure!(is_wanted, "The agent did not ask for a window");
        let screen = self.people[0].screen;
        let window = self.screens[screen].monitor.focused().cloned();
        let window = window.context("Select a window first")?;
        self.agents[index].shared = Some(self.window_pixels(screen, &window)?);
        self.set_agent_state(index, AgentState::Running);
        Ok(())
    }

    /// The agent that this app belongs to.
    pub fn agent_of(&self, surface: &WlSurface) -> Option<usize> {
        let id = agent_of_client(&surface.client()?)?;
        self.agents.iter().position(|agent| agent.id == id)
    }

    pub fn agent_with_seat(&self, seat: &Seat<Self>) -> Option<usize> {
        self.agents.iter().position(|agent| agent.seat == *seat)
    }

    /// The output that the surface of an agent is on.
    pub fn agent_output(&self, surface: &WlSurface) -> Option<&Output> {
        Some(&self.agents[self.agent_of(surface)?].output)
    }

    /// Sends the sizes and the focus to the windows of an agent.
    pub fn update_agent(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        // Nothing moves slowly here, so each screenshot shows the end of a change.
        agent.monitor.settle(Duration::MAX);
        let focused = agent.monitor.focused().cloned();
        for (window, request) in agent.monitor.windows() {
            window.with_surfaces(|surface, data| send_scale(&agent.output, surface, data));
            window.set_activated(focused.as_ref() == Some(window));
            configure(window, Some(request.size), request.fullscreen);
        }
        let toplevel = focused.as_ref().and_then(Window::toplevel);
        let surface = toplevel.map(|toplevel| toplevel.wl_surface().clone());
        let keyboard = agent.seat.get_keyboard();
        let keyboard = keyboard.expect("each seat has a keyboard");
        if keyboard.current_focus() != surface {
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
        self.redraw_agent(index);
    }

    /// Draws the screens of the user that show this agent.
    pub fn redraw_agent(&mut self, index: usize) {
        let now = self.now();
        let id = self.agents[index].id;
        for screen in &self.screens {
            let mut agents = screen.monitor.agents(now).into_iter();
            if agents.any(|(agent, _)| agent == id) {
                self.backend.request_redraw(Some(&screen.output));
            }
        }
    }

    /// An app of an agent drew something, or it asks for the time of the next picture. The user does
    /// not have to look at the agent.
    pub fn agent_drew(&mut self, index: usize) {
        self.redraw_agent(index);
        let agent = &mut self.agents[index];
        if std::mem::replace(&mut agent.waits_for_frame, true) {
            return;
        }
        let id = agent.id;
        let timer = Timer::from_duration(FRAME);
        let timer = self.events.insert_source(timer, move |_, (), state| {
            let now = state.now();
            let mut agents = state.agents.iter_mut();
            if let Some(agent) = agents.find(|agent| agent.id == id) {
                agent.waits_for_frame = false;
                agent.send_frames(now);
            }
            TimeoutAction::Drop
        });
        if let Err(error) = timer {
            tracing::warn!("cannot wait for the next picture: {error}");
        }
    }

    /// The screen of an agent, or a part of it, for a screenshot.
    fn agent_pixels(&mut self, index: usize, area: Option<Area>) -> Result<Pixels> {
        let (width, height) = (f64::from(WIDTH), f64::from(HEIGHT));
        let all = Area {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let area = area.unwrap_or(all);
        let is_inside = area.x >= 0.0
            && area.y >= 0.0
            && area.width >= 1.0
            && area.height >= 1.0
            && area.x + area.width <= width
            && area.y + area.height <= height;
        ensure!(is_inside, "The area is not on the screen");
        let zoom = (width / area.width).min(height / area.height);
        let rect = Rect {
            x: -area.x * zoom,
            y: -area.y * zoom,
            width: width * zoom,
            height: height * zoom,
        };
        let view = self.agents[index].view(rect, zoom, self.now());
        let size = Size::<f64, Physical>::from((area.width * zoom, area.height * zoom));
        self.view_pixels(&view, size.to_i32_round())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
    use smithay::reexports::wayland_server::{
        DataInit, Display, DisplayHandle, GlobalDispatch, New,
    };

    use super::*;
    use crate::compositor::remote::Request;

    struct Server;

    /// A global that only the apps of one agent see, like its output and its seat.
    impl GlobalDispatch<WlOutput, u64> for Server {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &WaylandClient,
            _: New<WlOutput>,
            _: &u64,
            _: &mut DataInit<'_, Self>,
        ) {
            unreachable!("no app uses the global");
        }

        fn can_view(client: WaylandClient, agent: &u64) -> bool {
            agent_of_client(&client) == Some(*agent)
        }
    }

    /// The IDs of the display and of the first object that an app makes.
    const DISPLAY: u32 = 1;
    const REGISTRY: u32 = 2;
    /// The requests of the display.
    const SYNC: u32 = 0;
    const GET_REGISTRY: u32 = 1;

    /// An app that writes the bytes of the protocol itself. The client library needs the Wayland
    /// library of the system, and the tests in the Nix build do not have it.
    struct App {
        stream: UnixStream,
        last_id: u32,
        /// The names of the globals that the app got, and of the globals that it lost.
        added: Vec<u32>,
        removed: Vec<u32>,
    }

    impl App {
        /// Sends a request to the display. Each of them makes one object. Returns its ID.
        fn request(&mut self, opcode: u32) -> u32 {
            self.last_id += 1;
            let words = [DISPLAY, (12 << 16) | opcode, self.last_id];
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
            self.stream.write_all(&bytes).unwrap();
            self.last_id
        }

        /// Reads the events, up to the answer to `SYNC`.
        fn read_until(&mut self, callback: u32) {
            let word = |bytes: &[u8]| u32::from_ne_bytes(bytes[..4].try_into().unwrap());
            loop {
                let mut head = [0; 8];
                self.stream.read_exact(&mut head).unwrap();
                let (object, size_and_opcode) = (word(&head), word(&head[4..]));
                let mut body = vec![0; (size_and_opcode >> 16) as usize - head.len()];
                self.stream.read_exact(&mut body).unwrap();
                match (object, size_and_opcode & 0xffff) {
                    (REGISTRY, 0) => self.added.push(word(&body)),
                    (REGISTRY, 1) => self.removed.push(word(&body)),
                    (object, _) if object == callback => return,
                    _ => {}
                }
            }
        }
    }

    /// Each app gets all events that the server has for it.
    fn exchange(display: &mut Display<Server>, apps: &mut [App]) {
        for app in apps {
            let callback = app.request(SYNC);
            display.dispatch_clients(&mut Server).unwrap();
            display.flush_clients().unwrap();
            app.read_until(callback);
        }
    }

    // `xwayland-satellite` 0.8.3 stops if it learns that a global that it never got is gone.
    #[test]
    fn only_the_apps_of_an_agent_learn_that_its_global_is_gone() {
        let mut display = Display::<Server>::new().unwrap();
        let handle = display.handle();
        let connect = |agent| {
            let (server, stream) = UnixStream::pair().unwrap();
            let client = Client {
                agent,
                ..Client::default()
            };
            handle
                .clone()
                .insert_client(server, Arc::new(client))
                .unwrap();
            let mut app = App {
                stream,
                last_id: DISPLAY,
                added: Vec::new(),
                removed: Vec::new(),
            };
            assert_eq!(app.request(GET_REGISTRY), REGISTRY);
            app
        };
        let mut apps = [connect(Some(7)), connect(None)];
        let global = handle.create_global::<Server, WlOutput, u64>(4, 7);
        exchange(&mut display, &mut apps);
        handle.remove_global::<Server>(global);
        exchange(&mut display, &mut apps);

        let [of_agent, other] = &apps;
        assert_eq!(of_agent.added.len(), 1);
        assert_eq!(of_agent.removed, of_agent.added);
        assert!(other.added.is_empty());
        assert!(other.removed.is_empty());
    }

    #[test]
    fn the_screen_of_an_agent_is_in_the_center() {
        let space = |width, height| Rect {
            x: 10.0,
            y: 20.0,
            width,
            height,
        };
        let (rect, zoom) = fit(space(1280.0, 1000.0));
        assert_eq!((rect.x, rect.y, zoom), (10.0, 120.0, 1.0));
        assert_eq!((rect.width, rect.height), (1280.0, 800.0));
        let (rect, zoom) = fit(space(1000.0, 400.0));
        assert_eq!((rect.x, rect.y, zoom), (190.0, 20.0, 0.5));
        assert_eq!((rect.width, rect.height), (640.0, 400.0));
    }

    #[test]
    fn the_keys_have_the_names_of_xkb() {
        let keys = keys().unwrap();
        let has = |name| keys.contains_key(&xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS));
        for name in [
            "a",
            "1",
            "Return",
            "Escape",
            "Control_L",
            "Shift_L",
            "F5",
            "Left",
            "space",
        ] {
            assert!(has(name), "{name}");
        }
        assert!(!has("there is no such key"));
        assert!(!keys[&symbol_of('a')].1 && keys[&symbol_of('A')].1 && keys[&symbol_of('?')].1);
        assert_eq!(symbol_of('\n'), Keysym::Return);
    }

    #[test]
    fn each_character_of_a_text_can_have_a_key() {
        let characters = [
            ('a', Keycode::new(38)),
            ('打', Keycode::new(39)),
            ('🦀', Keycode::new(40)),
        ];
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
        let text = keymap_for(&characters);
        let keymap =
            xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, flags);
        let state = xkb::State::new(&keymap.unwrap());
        for (character, code) in characters {
            assert_eq!(state.key_get_utf8(code), character.to_string());
        }
    }

    #[test]
    fn the_requests_are_easy_to_write() {
        let read = |text| serde_json::from_str::<AgentRequest>(text).unwrap();
        let all = AgentRequest::Screenshot { area: None };
        assert_eq!(read(r#"{"Screenshot":{"area":null}}"#), all);
        let click = read(r#"{"Input":{"Button":{"button":"Left","pressed":true}}}"#);
        let button = Button::Left;
        let expected = AgentInput::Button {
            button,
            pressed: true,
        };
        assert_eq!(click, AgentRequest::Input(expected));
        let start = Request::Agent { name: "a".into() };
        assert_eq!(line(&start).unwrap(), "{\"Agent\":{\"name\":\"a\"}}\n");
    }
}
