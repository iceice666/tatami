//! The compositor of Tatami. It runs on a console, or in a window of a different compositor.
//!
//! There can be more than one screen and more than one seat. Each seat controls one screen.

mod agent;
mod attention;
mod blur;
mod bus;
mod cast;
mod closing;
mod constraint;
mod control;
mod cursor;
#[cfg(test)]
mod desk;
mod floating;
mod handlers;
#[cfg(test)]
mod headless;
mod idle;
mod input;
mod layer;
mod lock;
mod login;
mod mirror;
mod monitor;
mod motion;
mod nested;
mod picture;
mod render;
mod rules;
mod screencopy;
mod screenshot;
mod stream;
mod tty;
mod wallpaper;
mod workspace;
mod x11;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use smithay::backend::renderer::ImportMemWl;
use smithay::backend::renderer::element::RenderElementStates;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::space::SpaceElement;
use smithay::desktop::utils::{
    OutputPresentationFeedback, send_frames_surface_tree,
    surface_presentation_feedback_flags_from_states, take_presentation_feedback_surface_tree,
};
use smithay::desktop::{LayerSurface, PopupKind, PopupManager, Window};
use smithay::input::keyboard::{Keycode, ModifiersState, XkbConfig};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::channel::Sender;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{State as WindowState, WmCapabilities};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeMode;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle, Resource};
use smithay::utils::{
    Clock, ClockSource, Logical, Monotonic, Physical, Point, Rectangle, SERIAL_COUNTER, Size, Transform,
};
use smithay::wayland::compositor::{
    CompositorClientState, CompositorState, SurfaceData, send_surface_state,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState};
use smithay::wayland::fractional_scale::{FractionalScaleManagerState, with_fractional_scale};
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::input_method::{InputMethodManagerState, InputMethodSeat};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState as WlrDataControlState;
use smithay::wayland::session_lock::{LockSurface, SessionLockManagerState};
use smithay::wayland::background_effect::BackgroundEffectState;
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::wlr_layer::{Layer, WlrLayerShellState};
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::wayland::text_input::TextInputManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xdg_foreign::XdgForeignState;
use tokio::sync::mpsc::UnboundedReceiver;

use self::agent::{Agent, is_user};
use self::cast::Casts;
use self::closing::Closing;
use self::control::{Socket, Watchers};
use self::cursor::Cursor;
use self::idle::Awake;
use self::layer::LayerPlace;
use self::lock::Lock;
use self::login::Login;
use self::monitor::{Monitor, Placement, Rect};
use self::nested::Nested;
use self::tty::Tty;
use self::wallpaper::Wallpaper;
use self::x11::X11;
use crate::action::HOME_WORKSPACE;
use crate::compositor::{is_laptop, remote};
use crate::config::Config;
use crate::ipc;
use crate::restore;
use crate::theme::Theme;

/// The apps that are not visible still get this many frames, because some apps wait for a frame
/// before they continue.
const HIDDEN_FRAME: Duration = Duration::from_millis(995);

/// The longest time until the first programs start.
const START_TIMEOUT: Duration = Duration::from_secs(3);
/// The time before the core or the shell starts again.
const RESTART_DELAY: Duration = Duration::from_secs(1);

/// An output, and the workspaces on it.
struct Screen {
    output: Output,
    /// The corner of the output.
    position: Point<f64, Logical>,
    /// The position from the user.
    wanted: Option<Point<i32, Logical>>,
    /// The last screen stays when the user removes its display, so the windows have a place.
    is_connected: bool,
    monitor: Monitor<Window>,
    /// The windows that closed a moment ago.
    closing: Vec<Closing>,
    /// The lock screen on this output.
    lock: Option<LockSurface>,
    /// Whether the last picture on the output was the lock screen.
    shows_lock: bool,
}

impl Screen {
    fn size(&self) -> Size<f64, Logical> {
        let size = self.output.current_mode().map(|mode| mode.size);
        size.unwrap_or_default().to_f64().to_logical(self.scale())
    }

    fn area(&self) -> Rectangle<f64, Logical> {
        Rectangle::new(self.position, self.size())
    }

    /// The size in pixels, after the rotation of the screen.
    fn pixels(&self) -> Size<i32, Physical> {
        let size = self.output.current_mode().map(|mode| mode.size);
        let transform = self.output.current_transform();
        transform.transform_size(size.unwrap_or_default())
    }

    /// The bars are behind a window that fills the screen.
    fn front_layers(&self) -> &'static [Layer] {
        if self.monitor.is_filled() {
            &layer::FRONT[..1]
        } else {
            &layer::FRONT
        }
    }

    fn scale(&self) -> f64 {
        self.output.current_scale().fractional_scale()
    }
}

/// The positions from the user, if all screens have one and the screens do not overlap.
fn wanted_positions(
    areas: impl Iterator<Item = Option<Rectangle<f64, Logical>>>,
) -> Option<Vec<Point<f64, Logical>>> {
    let areas: Vec<_> = areas.collect::<Option<_>>()?;
    let overlap = areas.iter().enumerate().any(|(index, area)| {
        let mut others = areas[..index].iter();
        others.any(|other| other.overlaps(*area))
    });
    // One screen alone is always at the corner.
    (areas.len() > 1 && !overlap).then(|| areas.into_iter().map(|area| area.loc).collect())
}

/// What a screen shows at one time.
struct Scene {
    /// While the session is locked, there are no windows and no bars.
    is_locked: bool,
    /// Nothing is hidden behind the login screen, so an empty screen is not a problem to show.
    is_login: bool,
    /// The screen shows the picture of a different one.
    is_mirror: bool,
    lock: Option<WlSurface>,
    placements: Vec<Placement<Window>>,
    closing: Vec<closing::View>,
    /// The screens of the agents, on their workspaces.
    agents: Vec<agent::View>,
    /// The bars and the menus in front of the windows, and the surfaces behind them.
    front: Vec<LayerPlace>,
    back: Vec<LayerPlace>,
    /// The workspaces, if they do not fill the screen.
    rows: Vec<(u64, Rect)>,
    /// The size of the workspaces, as a part of the size of the screen.
    zoom: f64,
    /// The place where the dragged window goes.
    mark: Option<Rect>,
    /// Whether the next frame is different.
    moves: bool,
    /// The picture behind the windows.
    wallpaper: Option<wallpaper::View>,
    /// The size of the screen.
    size: Size<i32, Physical>,
    /// The position of the pointer on this screen.
    pointer: Option<Point<f64, Logical>>,
    /// The image of the content that the user drags between apps, and its corner.
    drag_image: Option<(WlSurface, Point<f64, Logical>)>,
    scale: f64,
}

enum Backend {
    Nested(Box<Nested>),
    Tty(Box<Tty>),
    #[cfg(test)]
    Headless(Box<headless::Headless>),
}

impl Backend {
    fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Self::Nested(nested) => nested.renderer(),
            Self::Tty(tty) => tty.renderer(),
            #[cfg(test)]
            Self::Headless(headless) => headless.renderer(),
        }
    }

    /// Whether the user can see the screens.
    fn is_visible(&self) -> bool {
        match self {
            Self::Nested(_) => true,
            Self::Tty(tty) => tty.is_visible(),
            #[cfg(test)]
            Self::Headless(_) => true,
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
            #[cfg(test)]
            Self::Headless(headless) => headless.request_redraw(),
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
    /// The bar or menu that got the keyboard with a click.
    layer: Option<LayerSurface>,
}

/// The image that an app shows while the user drags some of its content.
struct DragImage {
    surface: WlSurface,
    /// The position of the corner, relative to the pointer.
    offset: Point<i32, Logical>,
}

/// The size of a new window on each screen, and the surface with the keyboard.
type LayerChange = (Vec<(f64, f64)>, Option<LayerSurface>);

struct State {
    display: DisplayHandle,
    clock: Clock<Monotonic>,
    signal: LoopSignal,
    events: LoopHandle<'static, Self>,
    /// The name of the Wayland socket for the apps.
    socket: String,
    /// The socket for the core.
    control: Socket,
    watchers: Watchers,
    command: Vec<String>,
    /// Whether the compositor also starts the core and the shell.
    has_shell: bool,
    /// The login screen, if this compositor is only for it.
    login: Option<Login>,
    has_started: bool,
    theme: Theme,

    screens: Vec<Screen>,
    people: Vec<Person>,
    /// The agents have their own screens and seats, so they cannot disturb the user.
    agents: Vec<Agent>,
    /// The windows that have no content yet.
    new_windows: Vec<Window>,
    popups: PopupManager,
    /// The layer surfaces that have content.
    visible_layers: Vec<LayerSurface>,
    /// The state after the last change of the bars.
    last_layers: Option<LayerChange>,
    /// The timer that repeats the action of a key.
    repeat: Option<RegistrationToken>,
    lock: Lock,
    awake: Awake,
    mirror: Option<mirror::Running>,
    casts: Casts,
    /// The copies that wait for a change on their screens.
    copies: Vec<screencopy::Copy>,
    /// The channel for the clipboard.
    clipboard: Sender<screenshot::Image>,
    /// `None` if the X11 apps cannot run.
    x11: Option<X11>,
    drag_image: Option<DragImage>,
    wallpaper: Wallpaper,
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
    layer_shell: WlrLayerShellState,
    shm: ShmState,
    seats: SeatState<State>,
    data_device: DataDeviceState,
    primary_selection: PrimarySelectionState,
    /// The programs for the history of the clipboard use one of these two.
    wlr_data_control: WlrDataControlState,
    ext_data_control: ExtDataControlState,
    activation: XdgActivationState,
    /// A dialog of a different program gets a window as its parent. The dialogs for files do this.
    xdg_foreign: XdgForeignState,
    _outputs: OutputManagerState,
    _decoration: XdgDecorationState,
    kde_decoration: KdeDecorationState,
    /// The shell asks for a blur behind its panels with this protocol.
    _background_effect: BackgroundEffectState,
    _viewporter: ViewporterState,
    _fractional_scale: FractionalScaleManagerState,
    _cursor_shape: CursorShapeManagerState,
    _single_pixel: SinglePixelBufferState,
    _pointer_gestures: PointerGesturesState,
    /// A video player learns the time when a screen shows a picture.
    _presentation: PresentationState,
    /// A game holds the pointer, and gets its movement, with these two.
    _pointer_constraints: PointerConstraintsState,
    _relative_pointer: RelativePointerManagerState,
    session_lock: SessionLockManagerState,
    idle_notifier: IdleNotifierState<State>,
    _idle_inhibit: IdleInhibitManagerState,
    _text_input: TextInputManagerState,
    _input_method: InputMethodManagerState,
    /// The input method sends the keys that it does not use back to the app with this protocol.
    _virtual_keyboard: VirtualKeyboardManagerState,
}

impl Protocols {
    fn new(display: &DisplayHandle, events: LoopHandle<'static, State>) -> Self {
        let primary = PrimarySelectionState::new::<State>(display);
        let wlr = WlrDataControlState::new::<State, _>(display, Some(&primary), is_user);
        let ext = ExtDataControlState::new::<State, _>(display, Some(&primary), is_user);
        Self {
            compositor: CompositorState::new_v6::<State>(display),
            xdg_shell: XdgShellState::new_with_capabilities::<State>(
                display,
                [WmCapabilities::Fullscreen],
            ),
            layer_shell: WlrLayerShellState::new_with_filter::<State, _>(display, is_user),
            shm: ShmState::new::<State>(display, Vec::new()),
            seats: SeatState::new(),
            data_device: DataDeviceState::new::<State>(display),
            primary_selection: primary,
            wlr_data_control: wlr,
            ext_data_control: ext,
            activation: XdgActivationState::new::<State>(display),
            xdg_foreign: XdgForeignState::new::<State>(display),
            _outputs: OutputManagerState::new_with_xdg_output::<State>(display),
            _decoration: XdgDecorationState::new::<State>(display),
            kde_decoration: KdeDecorationState::new::<State>(display, KdeMode::Server),
            _background_effect: BackgroundEffectState::new::<State>(display),
            _viewporter: ViewporterState::new::<State>(display),
            _fractional_scale: FractionalScaleManagerState::new::<State>(display),
            _cursor_shape: CursorShapeManagerState::new::<State>(display),
            _single_pixel: SinglePixelBufferState::new::<State>(display),
            _pointer_gestures: PointerGesturesState::new::<State>(display),
            _presentation: PresentationState::new::<State>(display, Monotonic::ID as u32),
            _pointer_constraints: PointerConstraintsState::new::<State>(display),
            _relative_pointer: RelativePointerManagerState::new::<State>(display),
            session_lock: SessionLockManagerState::new::<State, _>(display, is_user),
            idle_notifier: IdleNotifierState::new(display, events),
            _idle_inhibit: IdleInhibitManagerState::new::<State>(display),
            _text_input: TextInputManagerState::new::<State>(display),
            _input_method: InputMethodManagerState::new::<State, _>(display, is_user),
            _virtual_keyboard: VirtualKeyboardManagerState::new::<State, _>(display, is_user),
        }
    }
}

/// The data of each Wayland client.
#[derive(Default)]
struct Client {
    compositor: CompositorClientState,
    /// The ID of the agent that this app belongs to.
    agent: Option<u64>,
}

impl ClientData for Client {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

/// What the compositor is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Only the program of the user.
    Apps,
    /// Also the core and the shell.
    Desktop,
    /// Only the login screen. There is no way to open the screens.
    Login,
}

/// Runs until the user closes the window, or presses Mod+Shift+E.
pub fn run(command: Vec<String>, role: Role) -> Result<()> {
    let mut events: EventLoop<'static, State> = EventLoop::try_new()?;
    let display: Display<State> = Display::new()?;
    let handle = display.handle();

    let loop_handle = events.handle();
    let has_display = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let backend = if has_display("WAYLAND_DISPLAY") || has_display("DISPLAY") {
        let (nested, sources) = Nested::open()?;
        nested::listen(&loop_handle, sources)?;
        Backend::Nested(Box::new(nested))
    } else {
        ensure!(
            role == Role::Desktop || !command.is_empty(),
            "give the program to start, for example: tatami compositor -- ghostty"
        );
        let (mut tty, sources) = Tty::open(&loop_handle, &handle)?;
        tty::listen(&loop_handle, &mut tty, sources)?;
        Backend::Tty(Box::new(tty))
    };
    let is_nested = backend.is_nested();
    let (mut state, notices) = State::new(&events, display, backend, command, role)?;
    if role != Role::Login {
        state.x11 = x11::open(&state.events)
            .inspect_err(|error| tracing::info!("X11 apps cannot run: {error:#}"))
            .ok();
    }
    if let Backend::Nested(nested) = &state.backend {
        let output = nested.output.clone();
        output.create_global_with_filter::<State, _>(&state.display, is_user);
        state.add_screen(output);
    }
    state.scan_displays();
    ensure!(!state.screens.is_empty(), "no display found");
    state.wait_for_x11();
    let timer =
        events
            .handle()
            .insert_source(Timer::from_duration(HIDDEN_FRAME), |_, (), state| {
                state.send_hidden_frames();
                TimeoutAction::ToDuration(HIDDEN_FRAME)
            });
    timer.map_err(|error| error.error)?;

    tracing::info!("the apps can use WAYLAND_DISPLAY={}", state.socket);
    let address = bus::Address {
        socket: state.socket.clone(),
        core: state.core_socket().display().to_string(),
        compositor: state.control.path.display().to_string(),
        x11: state.x11.as_ref().map(|x11| x11.display.clone()),
    };
    let address = (!is_nested && role != Role::Login).then_some(address);
    let bus = bus::listen(&state.events, notices, state.awake.on_bus.clone(), address)?;
    if role == Role::Login {
        state.start_login();
    } else if is_nested {
        state.start_programs();
    } else {
        // The programs start before this time if the services for them are ready.
        let timer = Timer::from_duration(START_TIMEOUT);
        let timer = state.events.insert_source(timer, |_, (), state| {
            state.start_programs();
            TimeoutAction::Drop
        });
        timer.map_err(|error| error.error)?;
    }
    events.run(None, &mut state, State::refresh)?;
    drop(state);
    bus.wait();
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
    /// The state before there is a screen. The bus gets the notices from the channel.
    fn new(
        events: &EventLoop<'static, Self>,
        display: Display<Self>,
        mut backend: Backend,
        command: Vec<String>,
        role: Role,
    ) -> Result<(Self, UnboundedReceiver<bus::Notice>)> {
        let handle = display.handle();
        let loop_handle = events.handle();
        let dmabuf = render::share_gpu_buffers(backend.renderer(), &handle)?;
        let shapes = render::Shapes::new(backend.renderer());
        let mut protocols = Protocols::new(&handle, loop_handle.clone());
        protocols
            .shm
            .update_formats(backend.renderer().shm_formats());
        screencopy::share_screens(&handle);
        let mut seat = protocols
            .seats
            .new_wl_seat_with_filter(&handle, "user", is_user);
        let keyboard = seat.add_keyboard(XkbConfig::default(), 600, 25);
        let keyboard = keyboard.context("cannot load the keyboard layout")?;
        if !backend.is_nested() {
            keyboard.set_modifier_state(ModifiersState {
                num_lock: true,
                ..Default::default()
            });
        }
        seat.add_pointer();

        let socket = listen(events, display)?;
        let (to_bus, notices) = tokio::sync::mpsc::unbounded_channel();
        let casts = Casts::new(&loop_handle, to_bus)?;
        let clipboard = screenshot::listen(&loop_handle)?;
        // A compositor in a window is for tests, and only a full session has a wallpaper of its own.
        let is_session = role == Role::Desktop && matches!(backend, Backend::Tty(_));
        let home = std::env::home_dir().filter(|_| is_session);
        let wallpaper = Wallpaper::new(&loop_handle, home.as_deref())?;
        let state = Self {
            clock: Clock::new(),
            signal: events.get_signal(),
            control: control::listen(&loop_handle, &socket)?,
            socket,
            events: loop_handle,
            watchers: Watchers::default(),
            has_shell: role == Role::Desktop,
            login: Login::new(role),
            has_started: false,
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
                layer: None,
            }],
            agents: Vec::new(),
            new_windows: Vec::new(),
            popups: PopupManager::default(),
            visible_layers: Vec::new(),
            last_layers: None,
            repeat: None,
            lock: match role {
                Role::Login => Lock::Closed(None),
                _ => Lock::Open,
            },
            awake: Awake::default(),
            mirror: None,
            casts,
            copies: Vec::new(),
            clipboard,
            x11: None,
            drag_image: None,
            wallpaper,
            cursor: Cursor::new(backend.is_nested()),
            backend,
            dmabuf,
            shapes,
            protocols,
        };
        Ok((state, notices))
    }

    /// Continues the work after some events. The event loop does this before it waits again.
    fn refresh(&mut self) {
        self.popups.cleanup();
        self.send_snapshot();
        self.refresh_casts();
        self.draw_displays();
        #[cfg(test)]
        self.draw_headless();
        self.confirm_lock();
        self.refresh_awake();
        if let Err(error) = self.display.flush_clients() {
            tracing::warn!("cannot send events to the apps: {error}");
        }
    }

    fn now(&self) -> Duration {
        self.clock.now().into()
    }

    /// Starts the core, the shell, and the program of the user. This happens only one time.
    fn start_programs(&mut self) {
        if std::mem::replace(&mut self.has_started, true) {
            return;
        }
        if self.has_shell {
            self.start_shell();
        }
        // In a window, these programs already run in the outer compositor.
        if self.has_shell && !self.backend.is_nested() {
            let home = std::env::home_dir().unwrap_or_default();
            for command in Config::load(&home).startup {
                if let Err(error) = self.start(&command) {
                    tracing::warn!("{error:#}");
                }
            }
        }
        self.start_command();
    }

    fn start_command(&self) {
        if !self.command.is_empty()
            && let Err(error) = self.start(&self.command)
        {
            tracing::warn!("{error:#}");
        }
    }

    /// Starts a program in this compositor.
    fn start(&self, command: &[String]) -> Result<()> {
        let (program, arguments) = command.split_first().context("the command is empty")?;
        let mut process = self.process(program);
        let child = process.args(arguments).spawn();
        let mut child = child.with_context(|| format!("cannot start {program}"))?;
        // The system keeps a process that ended until its parent waits for it.
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    fn process(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env("WAYLAND_DISPLAY", &self.socket)
            .env(remote::SOCKET_ENV, &self.control.path)
            .env(ipc::SOCKET_ENV, self.core_socket())
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", bus::DESKTOP)
            .env("XDG_SESSION_DESKTOP", bus::DESKTOP)
            // The app must not use the other compositor.
            .env_remove("DISPLAY")
            .env_remove("NIRI_SOCKET");
        if let Some(x11) = &self.x11 {
            command.env("DISPLAY", &x11.display);
        }
        command
    }

    /// A different path from the core in niri, because both can run at the same time.
    fn core_socket(&self) -> PathBuf {
        self.control.path.with_extension("core.sock")
    }

    /// Starts the core and the shell, and starts them again if they stop. The windows do not depend
    /// on them.
    fn start_shell(&self) {
        let program = match std::env::current_exe() {
            Ok(program) => program,
            Err(error) => {
                tracing::warn!("cannot start the core and the shell: {error}");
                return;
            }
        };
        for name in ["core", "shell"] {
            let mut command = self.process(&program);
            command.arg(name);
            // The compositor in a window is for tests. Its core must not bring back the workspaces
            // of the real session, or replace them in the file.
            if self.backend.is_nested() && std::env::var_os(restore::FILE_ENV).is_none() {
                command.env(restore::FILE_ENV, "");
            }
            std::thread::spawn(move || {
                loop {
                    match command.status() {
                        Ok(status) => tracing::warn!("the {name} stopped: {status}"),
                        Err(error) => tracing::warn!("cannot start the {name}: {error}"),
                    }
                    std::thread::sleep(RESTART_DELAY);
                }
            });
        }
    }

    /// The window with this surface, if it is on a screen.
    fn window(&self, surface: &WlSurface) -> Option<Window> {
        let screens = self.screens.iter().map(|screen| &screen.monitor);
        let monitors = screens.chain(self.agents.iter().map(|agent| &agent.monitor));
        let windows = monitors.flat_map(Monitor::windows);
        find(windows.map(|(window, _)| window), surface).cloned()
    }

    /// The layouts of the user, and of the agents.
    fn monitors_mut(&mut self) -> impl Iterator<Item = &mut Monitor<Window>> {
        let screens = self.screens.iter_mut().map(|screen| &mut screen.monitor);
        screens.chain(self.agents.iter_mut().map(|agent| &mut agent.monitor))
    }

    /// Sends the sizes and the focus to the windows after a change of the layout.
    fn update_windows(&mut self) {
        let is_locked = self.is_locked();
        // The bars and the lock screen get the keyboard before the windows.
        let in_front = |person: usize| {
            if is_locked {
                return self.lock_with_keyboard(person);
            }
            let layer = self.layer_with_keyboard(person);
            layer.map(|layer| layer.wl_surface().clone())
        };
        let in_front: Vec<_> = (0..self.people.len()).map(in_front).collect();
        let monitors = self.people.iter();
        let monitors = monitors.map(|person| &self.screens[person.screen].monitor);
        let focused = monitors.map(|monitor| monitor.focused().filter(|_| !is_locked).cloned());
        let focused: Vec<_> = focused.collect();
        for monitor in self.monitors_mut() {
            monitor.raise_dialogs(|dialog, parent| {
                let parent = parent.toplevel().map(|parent| parent.wl_surface());
                let wanted = dialog.toplevel().and_then(|dialog| dialog.parent());
                wanted.is_some() && wanted.as_ref() == parent
            });
        }
        for screen in &self.screens {
            let others = self.screens.iter().map(|other| &other.output);
            let others = others.filter(|other| **other != screen.output);
            for (window, request) in screen.monitor.windows() {
                for other in others.clone() {
                    window.output_leave(other);
                }
                window.with_surfaces(|surface, data| send_scale(&screen.output, surface, data));
                let mut focused = focused.iter().zip(&in_front);
                window.set_activated(
                    focused.any(|(other, front)| other.as_ref() == Some(window) && front.is_none()),
                );
                configure(window, Some(request.size), request.fullscreen);
            }
        }
        for (index, window) in focused.into_iter().enumerate() {
            // The keys control the overview while it is open.
            let window = window.filter(|_| !self.is_overview());
            let surface = window.as_ref().and_then(Window::toplevel);
            let surface = surface.map(|toplevel| toplevel.wl_surface().clone());
            let front = in_front[index].clone();
            let has_front = front.is_some();
            let surface = front.or(surface);
            let keyboard = self.people[index].seat.get_keyboard();
            let keyboard = keyboard.expect("each seat has a keyboard");
            if let Some(window) = window.filter(|_| !has_front)
                && keyboard.current_focus() != surface
            {
                control::set_focus_time(&window, self.now());
            }
            if keyboard.current_focus() != surface {
                keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            }
        }
        for index in 0..self.agents.len() {
            self.update_agent(index);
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

    /// The user continues on this screen. The pointer goes there too.
    fn go_to_screen(&mut self, index: usize) {
        if self.people[0].screen == index || self.is_mirror(&self.screens[index]) {
            return;
        }
        self.people[0].screen = index;
        let area = self.screens[index].area();
        let pointer = self.people[0].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        pointer.set_location(area.loc + area.size.downscale(2.0).to_point());
        self.update_pointer(0);
    }

    fn close_menus(&mut self) {
        for person in 0..self.people.len() {
            let seat = self.people[person].seat.clone();
            let serial = SERIAL_COUNTER.next_serial();
            // The input method ends its own grab when the text field loses the focus.
            if let Some(keyboard) = seat.get_keyboard()
                && !seat.input_method().keyboard_grabbed()
            {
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
                    if matches!(popup, PopupKind::InputMethod(_)) {
                        continue;
                    }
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
                screen.shows_lock = false;
                screen.wanted = None;
            }
            None => {
                let mut monitor = Monitor::new(1.0, 1.0);
                if self.has_shell && self.screens.is_empty() {
                    monitor.add_named(&[HOME_WORKSPACE]);
                }
                let screen = Screen {
                    output,
                    position: Point::default(),
                    wanted: None,
                    is_connected: true,
                    monitor,
                    closing: Vec::new(),
                    lock: None,
                    shows_lock: false,
                };
                // The screen of the laptop is on the left.
                let index = if is_laptop(&screen.output.name()) {
                    0
                } else {
                    self.screens.len()
                };
                for person in &mut self.people {
                    if index <= person.screen && !self.screens.is_empty() {
                        person.screen += 1;
                    }
                }
                self.screens.insert(index, screen);
                self.bring_back(index);
            }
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
        self.close_layers(output);
        self.cancel_copies(output);
        if self
            .mirror
            .as_ref()
            .is_some_and(|mirror| mirror.uses(output))
        {
            self.stop_mirror();
        }
        if self.screens.len() == 1 {
            self.screens[index].is_connected = false;
            self.screens[index].lock = None;
            return;
        }
        self.stop_drag(false);
        let removed = self.screens.remove(index);
        let now = self.now();
        self.screens[0]
            .monitor
            .adopt(removed.monitor, &output.name(), now);
        for person in &mut self.people {
            person.gesture = None;
            person.press = None;
            person.layer = None;
            if person.screen == index {
                person.screen = 0;
            } else if person.screen > index {
                person.screen -= 1;
            }
        }
        self.arrange_screens();
        self.continue_lock();
    }

    /// Puts the screens next to each other after a change of a size.
    fn arrange_screens(&mut self) {
        let now = self.now();
        // The pointer cannot go to a mirror, so it is not between the other screens.
        let mut order: Vec<_> = (0..self.screens.len()).collect();
        order.sort_by_key(|index| self.is_mirror(&self.screens[*index]));
        let screens = self.screens.iter();
        let screens = screens.filter(|screen| !self.is_mirror(screen));
        let wanted = wanted_positions(screens.map(|screen| {
            let corner = screen.wanted?.to_f64();
            Some(Rectangle::new(corner, screen.size()))
        }));
        let mut wanted = wanted.unwrap_or_default().into_iter();
        // The next screen without a position from the user is on the right of the other ones.
        let mut x: f64 = 0.0;
        for index in order {
            let screen = &mut self.screens[index];
            screen.position = wanted.next().unwrap_or_else(|| (x, 0.0).into());
            let place = screen.position.to_i32_round();
            screen
                .output
                .change_current_state(None, None, None, Some(place));
            let size = screen.size();
            screen.monitor.resize(size.w, size.h, now);
            // The apps get whole numbers for the positions.
            x = x.max(screen.position.x + size.w.ceil());
        }
        let _ = self.casts.to_bus.send(bus::Notice::DisplaysChanged);
        for index in 0..self.screens.len() {
            self.arrange_layers(index);
        }
        self.arrange_locks();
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
        let pointer = area.contains(pointer).then(|| pointer - area.loc);
        let is_locked = matches!(self.lock, Lock::Closing(_) | Lock::Closed(_));
        let agents = agent::views(&self.agents, &screen.monitor, now);
        let drag_image = self.drag_image.as_ref().zip(pointer);
        let drag_image = drag_image
            .filter(|(image, _)| image.surface.is_alive())
            .map(|(image, pointer)| (image.surface.clone(), pointer + image.offset.to_f64()));
        let mirror = self.mirror.as_ref();
        let is_mirror = mirror.is_some_and(|mirror| mirror.is_on(&screen.output));
        if is_locked || is_mirror {
            screen.closing.clear();
            let lock = screen.lock.as_ref().filter(|lock| lock.alive());
            // The core can put a black surface in front of the mirror.
            let front = if is_locked {
                &[][..]
            } else {
                &layer::FRONT[..1]
            };
            return Scene {
                is_locked,
                is_login: self.login.is_some(),
                is_mirror: !is_locked,
                lock: lock.map(|lock| lock.wl_surface().clone()),
                placements: Vec::new(),
                closing: Vec::new(),
                agents: Vec::new(),
                front: layer::layers_on(&screen.output, front),
                back: Vec::new(),
                rows: Vec::new(),
                zoom: 1.0,
                mark: None,
                moves: false,
                wallpaper: None,
                size: screen.pixels(),
                pointer,
                drag_image: None,
                scale: screen.scale(),
            };
        }
        let closing = closing::views(&mut screen.closing, &screen.monitor, now);
        let moves = moves || !screen.closing.is_empty();
        let (wallpaper, fades) = self.wallpaper.view(screen.pixels(), now);
        Scene {
            is_locked: false,
            is_login: false,
            is_mirror: false,
            lock: None,
            placements,
            closing,
            agents,
            front: layer::layers_on(&screen.output, screen.front_layers()),
            back: layer::layers_on(&screen.output, &layer::BACK),
            rows: screen.monitor.rows(now),
            zoom: screen.monitor.zoom(now),
            mark: screen.monitor.mark(now),
            moves: moves || fades,
            wallpaper,
            size: screen.pixels(),
            pointer,
            drag_image,
            scale: screen.scale(),
        }
    }

    /// Tells the visible apps that they can draw the next frame.
    fn send_frames(&mut self, index: usize, scene: &Scene) {
        let now = self.now();
        let output = &self.screens[index].output;
        let on_screen = |_: &_, _: &_| Some(output.clone());
        let always = Some(Duration::ZERO);
        if let Some(surface) = &scene.lock {
            send_frames_surface_tree(surface, output, now, always, on_screen);
        }
        if let Some((surface, _)) = &scene.drag_image {
            send_frames_surface_tree(surface, output, now, always, on_screen);
        }
        for place in &scene.placements {
            place.window.send_frame(output, now, always, on_screen);
        }
        for place in scene.front.iter().chain(&scene.back) {
            place.surface.send_frame(output, now, always, on_screen);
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
        for agent in &self.agents {
            agent.send_hidden_frames(now, HIDDEN_FRAME);
        }
    }
}

/// Takes the requests of the visible apps to learn when the output shows their content. The
/// surfaces are the same as in `State::send_frames`.
fn take_feedback(
    output: &Output,
    scene: &Scene,
    cursor: &CursorImageStatus,
    states: &RenderElementStates,
) -> OutputPresentationFeedback {
    let mut feedback = OutputPresentationFeedback::new(output);
    let on_screen = |_: &_, _: &_| Some(output.clone());
    let flags = |surface: &WlSurface, _: &SurfaceData| {
        surface_presentation_feedback_flags_from_states(surface, None, states)
    };
    let cursor = match cursor {
        CursorImageStatus::Surface(surface) if scene.pointer.is_some() => Some(surface),
        _ => None,
    };
    let drag_image = scene.drag_image.as_ref().map(|(surface, _)| surface);
    for surface in scene.lock.iter().chain(drag_image).chain(cursor) {
        take_presentation_feedback_surface_tree(surface, &mut feedback, on_screen, flags);
    }
    for place in &scene.placements {
        let window = &place.window;
        window.take_presentation_feedback(&mut feedback, on_screen, flags);
    }
    for place in scene.front.iter().chain(&scene.back) {
        let layer = &place.surface;
        layer.take_presentation_feedback(&mut feedback, on_screen, flags);
    }
    feedback
}

/// Tells an app how large its content must be on this output.
fn send_scale(output: &Output, surface: &WlSurface, data: &SurfaceData) {
    let scale = output.current_scale();
    send_surface_state(surface, data, scale.integer_scale(), Transform::Normal);
    with_fractional_scale(data, |fractional| {
        fractional.set_preferred_scale(scale.fractional_scale());
    });
}

/// Sends the size to a window if it is different from the last one. Without a size, the app decides.
fn configure(window: &Window, size: Option<(f64, f64)>, fullscreen: bool) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    toplevel.with_pending_state(|state| {
        state.size =
            size.map(|(width, height)| (width.round() as i32, height.round() as i32).into());
        // A tiled window has no shadow and no round corners. The floating windows look the same.
        for side in [
            WindowState::TiledLeft,
            WindowState::TiledRight,
            WindowState::TiledTop,
            WindowState::TiledBottom,
        ] {
            state.states.set(side);
        }
        if fullscreen {
            state.states.set(WindowState::Fullscreen);
        } else {
            state.states.unset(WindowState::Fullscreen);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_that_overlap_do_not_get_their_positions() {
        let area = |x, y, width| Some(Rectangle::new((x, y).into(), (width, 1000.0).into()));
        let above =
            wanted_positions([area(0.0, 1000.0, 1500.0), area(300.0, 0.0, 1920.0)].into_iter());
        assert_eq!(above.unwrap()[1], (300.0, 0.0).into());
        let screens = [area(0.0, 0.0, 1500.0), area(1499.0, 0.0, 1920.0)];
        assert_eq!(wanted_positions(screens.into_iter()), None);
        let screens = [area(0.0, 0.0, 1500.0), None];
        assert_eq!(wanted_positions(screens.into_iter()), None);
        assert_eq!(wanted_positions([area(5.0, 0.0, 1500.0)].into_iter()), None);
    }
}
