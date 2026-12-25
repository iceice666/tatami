//! The compositor of Tatami. At this time, it runs only in a window of a different compositor.
//!
//! There can be more than one screen and more than one seat. Each seat controls one screen.

mod handlers;
mod input;
mod monitor;
mod motion;
mod nested;
mod workspace;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use smithay::backend::renderer::element::Id;
use smithay::desktop::{PopupManager, Window};
use smithay::input::keyboard::{Keycode, XkbConfig};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, LoopSignal, Mode, PostAction};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as WindowState;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle};
use smithay::utils::{Clock, Monotonic, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::wayland::viewporter::ViewporterState;

use self::monitor::Monitor;
use self::nested::Nested;
use crate::theme::Theme;

/// An output, and the workspaces on it.
struct Screen {
    output: Output,
    monitor: Monitor<Window>,
}

/// A keyboard and a pointer, for example of the user.
struct Person {
    seat: Seat<State>,
    /// The screen that the keyboard controls.
    screen: usize,
    /// The keys that the compositor used. The apps do not get the release of these keys.
    used_keys: Vec<Keycode>,
    gesture: Option<input::Gesture>,
}

struct State {
    display: DisplayHandle,
    clock: Clock<Monotonic>,
    signal: LoopSignal,
    /// The name of the Wayland socket for the apps.
    socket: String,
    command: Vec<String>,
    theme: Theme,

    screens: Vec<Screen>,
    people: Vec<Person>,
    /// The windows that have no content yet.
    new_windows: Vec<Window>,
    popups: PopupManager,
    cursor: CursorImageStatus,
    nested: Nested,

    protocols: Protocols,
}

/// The state of the Wayland protocols. Most of the fields only keep a protocol available.
struct Protocols {
    compositor: CompositorState,
    xdg_shell: XdgShellState,
    shm: ShmState,
    seats: SeatState<State>,
    data_device: DataDeviceState,
    primary_selection: PrimarySelectionState,
    _outputs: OutputManagerState,
    _decoration: XdgDecorationState,
    _viewporter: ViewporterState,
    _fractional_scale: FractionalScaleManagerState,
    _cursor_shape: CursorShapeManagerState,
    _single_pixel: SinglePixelBufferState,
}

impl Protocols {
    fn new(display: &DisplayHandle) -> Self {
        Self {
            compositor: CompositorState::new_v6::<State>(display),
            xdg_shell: XdgShellState::new::<State>(display),
            shm: ShmState::new::<State>(display, Vec::new()),
            seats: SeatState::new(),
            data_device: DataDeviceState::new::<State>(display),
            primary_selection: PrimarySelectionState::new::<State>(display),
            _outputs: OutputManagerState::new_with_xdg_output::<State>(display),
            _decoration: XdgDecorationState::new::<State>(display),
            _viewporter: ViewporterState::new::<State>(display),
            _fractional_scale: FractionalScaleManagerState::new::<State>(display),
            _cursor_shape: CursorShapeManagerState::new::<State>(display),
            _single_pixel: SinglePixelBufferState::new::<State>(display),
        }
    }
}

/// The data of each Wayland client.
#[derive(Default)]
struct Client {
    compositor: CompositorClientState,
}

impl ClientData for Client {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

/// The IDs of the four lines around a window. The renderer uses them to find changes.
struct Ring([Id; 4]);

impl Default for Ring {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Id::new()))
    }
}

/// Runs until the user closes the window.
pub fn run(command: Vec<String>) -> Result<()> {
    let mut events: EventLoop<State> = EventLoop::try_new()?;
    let display: Display<State> = Display::new()?;
    let handle = display.handle();

    let (mut nested, host_events) = Nested::open(&handle)?;
    let mut protocols = Protocols::new(&handle);
    protocols.shm.update_formats(nested.shm_formats());
    let mut seat = protocols.seats.new_wl_seat(&handle, "user");
    seat.add_keyboard(XkbConfig::default(), 600, 25)
        .context("cannot load the keyboard layout")?;
    seat.add_pointer();

    let output = nested.output().clone();
    let size = logical_size(&output);
    let mut state = State {
        clock: Clock::new(),
        signal: events.get_signal(),
        socket: listen(&events, display)?,
        display: handle,
        command,
        theme: Theme::load(),
        screens: vec![Screen {
            output,
            monitor: Monitor::new(size.w, size.h),
        }],
        people: vec![Person {
            seat,
            screen: 0,
            used_keys: Vec::new(),
            gesture: None,
        }],
        new_windows: Vec::new(),
        popups: PopupManager::default(),
        cursor: CursorImageStatus::default_named(),
        nested,
        protocols,
    };
    nested::listen(&events, host_events)?;

    tracing::info!("the apps can use WAYLAND_DISPLAY={}", state.socket);
    state.start_command();
    events.run(None, &mut state, |state| {
        state.popups.cleanup();
        if let Err(error) = state.display.flush_clients() {
            tracing::warn!("cannot send events to the apps: {error}");
        }
    })?;
    Ok(())
}

/// Accepts the apps on a new Wayland socket. Returns its name.
fn listen(events: &EventLoop<State>, display: Display<State>) -> Result<String> {
    let socket = ListeningSocketSource::new_auto()?;
    let name = socket.socket_name().to_string_lossy().into_owned();
    let handle = events.handle();
    let accepted = handle.insert_source(socket, |stream, (), state| {
        let client = Arc::new(Client::default());
        if let Err(error) = state.display.insert_client(stream, client) {
            tracing::warn!("cannot accept an app: {error}");
        }
    });
    accepted.map_err(|error| error.error)?;
    let source = Generic::new(display, Interest::READ, Mode::Level);
    let dispatched = handle.insert_source(source, |_, display, state| {
        // SAFETY: the display stays in its event source until the end.
        unsafe { display.get_mut() }.dispatch_clients(state)?;
        Ok(PostAction::Continue)
    });
    dispatched.map_err(|error| error.error)?;
    Ok(name)
}

fn logical_size(output: &Output) -> Size<f64, smithay::utils::Logical> {
    let size = output.current_mode().map(|mode| mode.size);
    let scale = output.current_scale().fractional_scale();
    size.unwrap_or_default().to_f64().to_logical(scale)
}

impl State {
    fn now(&self) -> Duration {
        self.clock.now().into()
    }

    /// Starts the program of the user in this compositor.
    fn start_command(&self) {
        let Some((program, arguments)) = self.command.split_first() else {
            return;
        };
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env("WAYLAND_DISPLAY", &self.socket)
            // The app must not use the other compositor.
            .env_remove("DISPLAY")
            .env_remove("NIRI_SOCKET");
        match command.spawn() {
            Ok(mut child) => {
                // The system keeps a process that ended until its parent waits for it.
                std::thread::spawn(move || child.wait());
            }
            Err(error) => tracing::warn!("cannot start {program}: {error}"),
        }
    }

    /// The window with this surface, if it is on a screen.
    fn window(&self, surface: &WlSurface) -> Option<Window> {
        let windows = self.screens.iter().flat_map(|screen| {
            let windows = screen.monitor.windows();
            windows.map(|(window, _)| window)
        });
        find(windows, surface).cloned()
    }

    /// Sends the sizes and the focus to the windows after a change of the layout.
    fn update_windows(&mut self) {
        let focused: Vec<_> = self
            .people
            .iter()
            .map(|person| self.screens[person.screen].monitor.focused().cloned())
            .collect();
        for screen in &self.screens {
            for (window, (width, height)) in screen.monitor.windows() {
                window.set_activated(focused.iter().flatten().any(|other| other == window));
                configure(window, width, height);
            }
        }
        for (index, window) in focused.into_iter().enumerate() {
            let surface = window.as_ref().and_then(Window::toplevel);
            let surface = surface.map(|toplevel| toplevel.wl_surface().clone());
            let keyboard = self.people[index].seat.get_keyboard();
            let keyboard = keyboard.expect("each seat has a keyboard");
            if keyboard.current_focus() != surface {
                keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            }
        }
        self.nested.request_redraw();
    }
}

/// Sends the size to a window if it is different from the last one.
fn configure(window: &Window, width: f64, height: f64) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    toplevel.with_pending_state(|state| {
        state.size = Some((width.round() as i32, height.round() as i32).into());
        // A tiled window has no shadow and no round corners.
        for side in [
            WindowState::TiledLeft,
            WindowState::TiledRight,
            WindowState::TiledTop,
            WindowState::TiledBottom,
        ] {
            state.states.set(side);
        }
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}

fn find<'a>(
    mut windows: impl Iterator<Item = &'a Window>,
    surface: &WlSurface,
) -> Option<&'a Window> {
    windows.find(|window| {
        let toplevel = window.toplevel();
        toplevel.is_some_and(|toplevel| toplevel.wl_surface() == surface)
    })
}
