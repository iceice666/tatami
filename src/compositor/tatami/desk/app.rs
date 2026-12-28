//! An app for the tests. It is a real Wayland client, and each of its surfaces has one color.

use std::os::unix::net::UnixStream;

use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, ZwlrLayerSurfaceV1,
};

pub use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1 as Lock;

/// Red, green, and blue.
pub type Color = [u8; 3];

/// The size of a window if the compositor does not give one.
const OWN_SIZE: (i32, i32) = (300, 200);

pub struct App {
    connection: Connection,
    queue: EventQueue<Seen>,
    registry: WlRegistry,
    pub seen: Seen,
}

/// What the compositor told the app.
#[derive(Default)]
pub struct Seen {
    pub globals: Vec<Global>,
    /// The numbers of the globals that went away.
    pub removed: Vec<u32>,
    pub surfaces: Vec<Surface>,
    /// The surface with the keyboard.
    focus: Option<ObjectId>,
    /// The keys that the app got, as codes of Linux.
    pub keys: Vec<u32>,
    pub lock: LockState,
    outputs: Vec<(WlOutput, String)>,
    /// The number of answers to `App::ask`.
    pub answers: usize,
    pub is_disconnected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Global {
    pub number: u32,
    pub interface: String,
    version: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    #[default]
    Unknown,
    Locked,
    /// The compositor refused the lock.
    Finished,
}

pub struct Surface {
    surface: WlSurface,
    viewport: WpViewport,
    buffer: WlBuffer,
    /// The size from the compositor. A side is 0 if the app decides.
    pub size: Option<(i32, i32)>,
    /// The compositor asked the app to close it.
    pub must_close: bool,
    /// The names of the outputs that show the surface.
    pub outputs: Vec<String>,
}

impl Surface {
    /// Draws the surface in the size from the compositor.
    fn draw(&self) {
        let (width, height) = self.size.unwrap_or_default();
        let or_own = |side: i32, own: i32| if side > 0 { side } else { own };
        let size = (or_own(width, OWN_SIZE.0), or_own(height, OWN_SIZE.1));
        self.viewport.set_destination(size.0, size.1);
        self.surface.attach(Some(&self.buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.surface.commit();
    }
}

impl App {
    pub fn new(stream: UnixStream) -> Self {
        let connection = Connection::from_socket(stream).expect("a new connection works");
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        Self {
            connection,
            queue,
            registry,
            seen: Seen::default(),
        }
    }

    /// Sends the requests, and reads the events that are there. This does not wait.
    pub fn work(&mut self) {
        let is_error = |error: &WaylandError| match error {
            WaylandError::Io(error) => error.kind() != std::io::ErrorKind::WouldBlock,
            WaylandError::Protocol(_) => true,
        };
        let sent = self.connection.flush();
        let read = self.queue.prepare_read().map(|guard| guard.read());
        // The compositor can send an event before it closes the connection.
        let handled = self.queue.dispatch_pending(&mut self.seen);
        if let Err(WaylandError::Protocol(error)) = &sent {
            panic!("the app made an error: {error}");
        }
        self.seen.is_disconnected |= sent.is_err_and(|error| is_error(&error))
            || read.is_some_and(|read| read.is_err_and(|error| is_error(&error)))
            || handled.is_err();
    }

    /// The compositor answers after it did all requests before this one.
    pub fn ask(&self) {
        self.connection.display().sync(&self.queue.handle(), ());
    }

    pub fn has(&self, interface: &str) -> bool {
        self.count(interface) > 0
    }

    pub fn count(&self, interface: &str) -> usize {
        let globals = self.seen.globals.iter();
        let globals = globals.filter(|global| global.interface == interface);
        globals.count()
    }

    fn bind<I>(&self) -> I
    where
        I: Proxy + 'static,
        Seen: Dispatch<I, ()>,
    {
        let name = I::interface().name;
        let mut globals = self.seen.globals.iter();
        let global = globals.find(|global| global.interface == name);
        let global = global.unwrap_or_else(|| panic!("the app cannot see {name}"));
        let version = global.version.min(I::interface().version);
        self.registry
            .bind(global.number, version, &self.queue.handle(), ())
    }

    fn surface(&mut self, color: Color) -> (usize, WlSurface) {
        let handle = self.queue.handle();
        let index = self.seen.surfaces.len();
        let surface = self.bind::<WlCompositor>().create_surface(&handle, index);
        // One byte becomes four equal bytes.
        let [red, green, blue] = color.map(|part| u32::from(part) * 0x0101_0101);
        let pixels = self.bind::<WpSinglePixelBufferManagerV1>();
        self.seen.surfaces.push(Surface {
            viewport: self
                .bind::<WpViewporter>()
                .get_viewport(&surface, &handle, ()),
            buffer: pixels.create_u32_rgba_buffer(red, green, blue, u32::MAX, &handle, ()),
            surface: surface.clone(),
            size: None,
            must_close: false,
            outputs: Vec::new(),
        });
        (index, surface)
    }

    /// Opens a window. The app draws it when it knows the size. Returns the index of the surface.
    pub fn open_window(&mut self, title: &str, color: Color) -> usize {
        let handle = self.queue.handle();
        let (index, surface) = self.surface(color);
        let shell = self.bind::<XdgWmBase>();
        let window = shell.get_xdg_surface(&surface, &handle, index);
        let window = window.get_toplevel(&handle, index);
        window.set_title(title.into());
        window.set_app_id("test".into());
        surface.commit();
        index
    }

    /// Opens a bar at the top of the current screen.
    pub fn open_bar(&mut self, height: u32, color: Color) -> usize {
        let handle = self.queue.handle();
        let (index, surface) = self.surface(color);
        let shell = self.bind::<ZwlrLayerShellV1>();
        let name = "bar".to_owned();
        let bar = shell.get_layer_surface(&surface, None, Layer::Top, name, &handle, index);
        bar.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
        bar.set_size(0, height);
        bar.set_exclusive_zone(height as i32);
        surface.commit();
        index
    }

    /// Asks the compositor to lock the session, without a surface.
    pub fn lock(&self) -> ExtSessionLockV1 {
        let manager = self.bind::<ExtSessionLockManagerV1>();
        manager.lock(&self.queue.handle(), ())
    }

    /// Shows the lock screen on this output.
    pub fn cover(&mut self, lock: &ExtSessionLockV1, output: &str, color: Color) -> usize {
        let handle = self.queue.handle();
        let (index, surface) = self.surface(color);
        let mut outputs = self.seen.outputs.iter();
        let output = outputs.find(|(_, name)| name == output);
        let (output, _) = output.expect("the app knows the output");
        lock.get_lock_surface(&surface, output, &handle, index);
        index
    }

    pub fn has_focus(&self, surface: usize) -> bool {
        self.seen.focus.as_ref() == Some(&self.seen.surfaces[surface].surface.id())
    }
}

impl Dispatch<WlRegistry, ()> for Seen {
    fn event(
        seen: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name: number,
                interface,
                version,
            } => {
                match interface.as_str() {
                    "wl_seat" => {
                        registry.bind::<WlSeat, _, _>(number, version.min(5), handle, ());
                    }
                    "wl_output" => {
                        let output = registry.bind(number, version.min(4), handle, ());
                        seen.outputs.push((output, String::new()));
                    }
                    _ => {}
                }
                seen.globals.push(Global {
                    number,
                    interface,
                    version,
                });
            }
            wl_registry::Event::GlobalRemove { name } => seen.removed.push(name),
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            seen.answers += 1;
        }
    }
}

impl Dispatch<WlSeat, ()> for Seen {
    fn event(
        _: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(wl_seat::Capability::Keyboard)
        {
            seat.get_keyboard(handle, ());
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => seen.focus = Some(surface.id()),
            wl_keyboard::Event::Leave { .. } => seen.focus = None,
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => seen.keys.push(key),
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for Seen {
    fn event(
        seen: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            let mut outputs = seen.outputs.iter_mut();
            if let Some((_, own)) = outputs.find(|(other, _)| other == output) {
                *own = name;
            }
        }
    }
}

impl Dispatch<WlSurface, usize> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let name = |output: &WlOutput| {
            let mut outputs = seen.outputs.iter();
            let output = outputs.find(|(other, _)| other == output);
            output.map(|(_, name)| name.clone())
        };
        match event {
            wl_surface::Event::Enter { output } => {
                let name = name(&output);
                seen.surfaces[*index].outputs.extend(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = name(&output);
                let outputs = &mut seen.surfaces[*index].outputs;
                outputs.retain(|other| Some(other) != name.as_ref());
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Seen {
    fn event(
        _: &mut Self,
        shell: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<XdgToplevel, usize> for Seen {
    fn event(
        seen: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                seen.surfaces[*index].size = Some((width, height));
            }
            xdg_toplevel::Event::Close => seen.surfaces[*index].must_close = true,
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, usize> for Seen {
    fn event(
        seen: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            seen.surfaces[*index].draw();
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, usize> for Seen {
    fn event(
        seen: &mut Self,
        surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                surface.ack_configure(serial);
                seen.surfaces[*index].size = Some((width as i32, height as i32));
                seen.surfaces[*index].draw();
            }
            zwlr_layer_surface_v1::Event::Closed => seen.surfaces[*index].must_close = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        seen.lock = match event {
            ext_session_lock_v1::Event::Locked => LockState::Locked,
            ext_session_lock_v1::Event::Finished => LockState::Finished,
            _ => return,
        };
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, usize> for Seen {
    fn event(
        seen: &mut Self,
        surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surface.ack_configure(serial);
            seen.surfaces[*index].size = Some((width as i32, height as i32));
            seen.surfaces[*index].draw();
        }
    }
}

delegate_noop!(Seen: WlCompositor);
delegate_noop!(Seen: WpViewporter);
delegate_noop!(Seen: WpViewport);
delegate_noop!(Seen: WpSinglePixelBufferManagerV1);
delegate_noop!(Seen: ZwlrLayerShellV1);
delegate_noop!(Seen: ExtSessionLockManagerV1);
delegate_noop!(Seen: ignore WlBuffer);
