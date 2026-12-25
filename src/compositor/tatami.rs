//! The compositor of Tatami. It runs on a console, or in a window of a different compositor.
//!
//! There can be more than one screen and more than one seat. Each seat controls one screen.

mod cursor;
mod handlers;
mod input;
mod monitor;
mod motion;
mod nested;
mod render;
mod tty;
mod workspace;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use smithay::backend::renderer::ImportMemWl;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::space::SpaceElement;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{PopupManager, Window};
use smithay::input::keyboard::{Keycode, ModifiersState, XkbConfig};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, LoopSignal, Mode, PostAction};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as WindowState;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle};
use smithay::utils::{
    Clock, Logical, Monotonic, Point, Rectangle, SERIAL_COUNTER, Size, Transform,
};
use smithay::wayland::compositor::{
    CompositorClientState, CompositorState, SurfaceData, send_surface_state,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState};
use smithay::wayland::fractional_scale::{FractionalScaleManagerState, with_fractional_scale};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::wayland::viewporter::ViewporterState;

use self::cursor::Cursor;
use self::monitor::{Monitor, Placement, Rect};
use self::nested::Nested;
use self::tty::Tty;
use crate::theme::Theme;

/// The apps that are not visible still get this many frames, because some apps wait for a frame
/// before they continue.
const HIDDEN_FRAME: Duration = Duration::from_millis(995);

/// An output, and the workspaces on it.
struct Screen {
    output: Output,
    /// The corner of the output. All outputs are next to each other, from left to right.
    position: Point<f64, Logical>,
    /// The last screen stays when the user removes its display, so the windows have a place.
    is_connected: bool,
    monitor: Monitor<Window>,
}

impl Screen {
    fn size(&self) -> Size<f64, Logical> {
        let size = self.output.current_mode().map(|mode| mode.size);
        size.unwrap_or_default().to_f64().to_logical(self.scale())
    }

    fn area(&self) -> Rectangle<f64, Logical> {
        Rectangle::new(self.position, self.size())
    }

    fn scale(&self) -> f64 {
        self.output.current_scale().fractional_scale()
    }
}

/// What a screen shows at one time.
struct Scene {
    placements: Vec<Placement<Window>>,
    /// The workspaces, if they do not fill the screen.
    rows: Vec<(u64, Rect)>,
    /// The place where the dragged window goes.
    mark: Option<Rect>,
    /// Whether the next frame is different.
    moves: bool,
    /// The position of the pointer on this screen.
    pointer: Option<Point<f64, Logical>>,
    scale: f64,
}

enum Backend {
    Nested(Box<Nested>),
    Tty(Box<Tty>),
}

impl Backend {
    fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Self::Nested(nested) => nested.renderer(),
            Self::Tty(tty) => tty.renderer(),
        }
    }

    fn is_nested(&self) -> bool {
        matches!(self, Self::Nested(_))
    }

    /// `None` means all screens.
    fn request_redraw(&mut self, output: Option<&Output>) {
        match self {
            Self::Nested(nested) => nested.request_redraw(),
            Self::Tty(tty) => tty.request_redraw(output),
        }
    }
}

/// A keyboard and a pointer, for example of the user.
struct Person {
    seat: Seat<State>,
    /// The screen with the pointer. The keyboard controls this screen.
    screen: usize,
    /// The keys that the compositor used. The apps do not get the release of these keys.
    used_keys: Vec<Keycode>,
    gesture: Option<input::Gesture>,
    /// The button that the compositor used, until the user releases it.
    press: Option<input::Press>,
    /// The movement of the wheel in the overview, until there is one step.
    wheel: (f64, f64),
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
    cursor: Cursor,
    backend: Backend,
    dmabuf: (DmabufState, DmabufGlobal),
    shapes: render::Shapes,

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
    _pointer_gestures: PointerGesturesState,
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
            _pointer_gestures: PointerGesturesState::new::<State>(display),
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

/// Runs until the user closes the window, or presses Mod+Shift+E.
pub fn run(command: Vec<String>) -> Result<()> {
    let mut events: EventLoop<State> = EventLoop::try_new()?;
    let display: Display<State> = Display::new()?;
    let handle = display.handle();

    let loop_handle = events.handle();
    let has_display = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let mut backend = if has_display("WAYLAND_DISPLAY") || has_display("DISPLAY") {
        let (nested, sources) = Nested::open()?;
        nested::listen(&loop_handle, sources)?;
        Backend::Nested(Box::new(nested))
    } else {
        ensure!(
            !command.is_empty(),
            "give the program to start, for example: tatami compositor -- ghostty"
        );
        let (mut tty, sources) = Tty::open(&loop_handle, &handle)?;
        tty::listen(&loop_handle, &mut tty, sources)?;
        Backend::Tty(Box::new(tty))
    };
    let dmabuf = render::share_gpu_buffers(backend.renderer(), &handle)?;
    let mut protocols = Protocols::new(&handle);
    protocols
        .shm
        .update_formats(backend.renderer().shm_formats());
    let mut seat = protocols.seats.new_wl_seat(&handle, "user");
    let keyboard = seat.add_keyboard(XkbConfig::default(), 600, 25);
    let keyboard = keyboard.context("cannot load the keyboard layout")?;
    if !backend.is_nested() {
        keyboard.set_modifier_state(ModifiersState {
            num_lock: true,
            ..Default::default()
        });
    }
    seat.add_pointer();

    let mut state = State {
        clock: Clock::new(),
        signal: events.get_signal(),
        socket: listen(&events, display)?,
        display: handle,
        command,
        theme: Theme::load(),
        screens: Vec::new(),
        people: vec![Person {
            seat,
            screen: 0,
            used_keys: Vec::new(),
            gesture: None,
            press: None,
            wheel: (0.0, 0.0),
        }],
        new_windows: Vec::new(),
        popups: PopupManager::default(),
        cursor: Cursor::new(backend.is_nested()),
        backend,
        dmabuf,
        shapes: render::Shapes::default(),
        protocols,
    };
    if let Backend::Nested(nested) = &state.backend {
        let output = nested.output.clone();
        output.create_global::<State>(&state.display);
        state.add_screen(output);
    }
    state.scan_displays();
    ensure!(!state.screens.is_empty(), "no display found");
    let timer =
        events
            .handle()
            .insert_source(Timer::from_duration(HIDDEN_FRAME), |_, (), state| {
                state.send_hidden_frames();
                TimeoutAction::ToDuration(HIDDEN_FRAME)
            });
    timer.map_err(|error| error.error)?;

    tracing::info!("the apps can use WAYLAND_DISPLAY={}", state.socket);
    state.start_command();
    events.run(None, &mut state, |state| {
        state.popups.cleanup();
        state.draw_displays();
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
            .env("XDG_SESSION_TYPE", "wayland")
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
        let monitors = self.people.iter();
        let monitors = monitors.map(|person| &self.screens[person.screen].monitor);
        let focused: Vec<_> = monitors.map(|monitor| monitor.focused().cloned()).collect();
        for screen in &self.screens {
            let others = self.screens.iter().map(|other| &other.output);
            let others = others.filter(|other| **other != screen.output);
            for (window, (width, height)) in screen.monitor.windows() {
                for other in others.clone() {
                    window.output_leave(other);
                }
                window.with_surfaces(|surface, data| send_scale(&screen.output, surface, data));
                window.set_activated(focused.iter().flatten().any(|other| other == window));
                configure(window, width, height);
            }
        }
        for (index, window) in focused.into_iter().enumerate() {
            // The keys control the overview while it is open.
            let window = window.filter(|_| !self.is_overview());
            let surface = window.as_ref().and_then(Window::toplevel);
            let surface = surface.map(|toplevel| toplevel.wl_surface().clone());
            let keyboard = self.people[index].seat.get_keyboard();
            let keyboard = keyboard.expect("each seat has a keyboard");
            if keyboard.current_focus() != surface {
                keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            }
        }
        self.backend.request_redraw(None);
    }

    /// The overview is open on all screens, or on none.
    fn is_overview(&self) -> bool {
        self.screens
            .iter()
            .any(|screen| screen.monitor.is_overview())
    }

    fn show_overview(&mut self, show: bool) {
        let now = self.now();
        if show {
            self.close_menus();
        }
        for screen in &mut self.screens {
            screen.monitor.show_overview(show, now);
        }
        self.update_windows();
        self.update_pointer(0);
    }

    fn close_menus(&mut self) {
        for person in 0..self.people.len() {
            let seat = self.people[person].seat.clone();
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(keyboard) = seat.get_keyboard() {
                keyboard.unset_grab(self);
            }
            if let Some(pointer) = seat.get_pointer() {
                pointer.unset_grab(self, serial, self.now().as_millis() as u32);
            }
        }
        for screen in &self.screens {
            for (window, _) in screen.monitor.windows() {
                let Some(toplevel) = window.toplevel() else {
                    continue;
                };
                let root = toplevel.wl_surface();
                for (popup, _) in PopupManager::popups_for_surface(root) {
                    if let Err(error) = PopupManager::dismiss_popup(root, &popup) {
                        tracing::debug!("cannot close a menu: {error}");
                    }
                }
            }
        }
    }

    /// Adds a display that the user connected.
    fn add_screen(&mut self, output: Output) {
        match self.screens.iter_mut().find(|screen| !screen.is_connected) {
            // The windows of the last display wait for this one.
            Some(screen) => {
                screen.output = output;
                screen.is_connected = true;
            }
            None => self.screens.push(Screen {
                output,
                position: Point::default(),
                is_connected: true,
                monitor: Monitor::new(1.0, 1.0),
            }),
        }
        self.arrange_screens();
    }

    /// Moves the windows of a removed display to a different one.
    fn remove_screen(&mut self, output: &Output) {
        let index = self
            .screens
            .iter()
            .position(|screen| screen.output == *output);
        let Some(index) = index else {
            return;
        };
        if self.screens.len() == 1 {
            self.screens[index].is_connected = false;
            return;
        }
        self.stop_drag(false);
        let removed = self.screens.remove(index);
        let now = self.now();
        self.screens[0].monitor.adopt(removed.monitor, now);
        for person in &mut self.people {
            person.gesture = None;
            person.press = None;
            if person.screen == index {
                person.screen = 0;
            } else if person.screen > index {
                person.screen -= 1;
            }
        }
        self.arrange_screens();
    }

    /// Puts the screens next to each other after a change of a size.
    fn arrange_screens(&mut self) {
        let now = self.now();
        let mut x = 0.0;
        for screen in &mut self.screens {
            screen.position = (x, 0.0).into();
            let place = screen.position.to_i32_round();
            screen
                .output
                .change_current_state(None, None, None, Some(place));
            let size = screen.size();
            screen.monitor.resize(size.w, size.h, now);
            // The apps get whole numbers for the positions.
            x += size.w.ceil();
        }
        for person in &self.people {
            let pointer = person.seat.get_pointer();
            let pointer = pointer.expect("each seat has a pointer");
            let area = self.screens[person.screen].area();
            if !area.contains(pointer.current_location()) {
                pointer.set_location(area.loc + area.size.downscale(2.0).to_point());
            }
        }
        self.update_windows();
    }

    fn scene(&mut self, index: usize) -> Scene {
        let now = self.now();
        let screen = &mut self.screens[index];
        let moves = screen.monitor.settle(now);
        let placements = screen.monitor.placements(now);
        let bounds = Rectangle::from_size(screen.size().to_i32_round());
        for place in &placements {
            // The app gets the name of its output.
            place.window.output_enter(&screen.output, bounds);
        }
        let pointer = self.people[0].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer").current_location();
        let area = screen.area();
        Scene {
            placements,
            rows: screen.monitor.rows(now),
            mark: screen.monitor.mark(now),
            moves,
            pointer: area.contains(pointer).then(|| pointer - area.loc),
            scale: screen.scale(),
        }
    }

    /// Tells the visible apps that they can draw the next frame.
    fn send_frames(&mut self, index: usize, scene: &Scene) {
        let now = self.now();
        let output = &self.screens[index].output;
        let on_screen = |_: &_, _: &_| Some(output.clone());
        let always = Some(Duration::ZERO);
        for place in &scene.placements {
            place.window.send_frame(output, now, always, on_screen);
        }
        if scene.pointer.is_some()
            && let CursorImageStatus::Surface(surface) = self.cursor.image()
        {
            send_frames_surface_tree(surface, output, now, always, on_screen);
        }
    }

    fn send_hidden_frames(&self) {
        let now = self.now();
        for Screen {
            output, monitor, ..
        } in &self.screens
        {
            let on_screen = |_: &_, _: &_| Some(output.clone());
            for (window, _) in monitor.windows() {
                window.send_frame(output, now, Some(HIDDEN_FRAME), on_screen);
            }
        }
    }
}

/// Tells an app how large its content must be on this output.
fn send_scale(output: &Output, surface: &WlSurface, data: &SurfaceData) {
    let scale = output.current_scale();
    send_surface_state(surface, data, scale.integer_scale(), Transform::Normal);
    with_fractional_scale(data, |fractional| {
        fractional.set_preferred_scale(scale.fractional_scale());
    });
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
