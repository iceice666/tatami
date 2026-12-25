//! What the compositor does with the requests of the apps.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy, Window, find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::dnd::{DnDGrab, DndGrabHandler, GrabType, Source};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client as WaylandClient, Resource};
use smithay::utils::{Logical, Point, Rectangle, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, is_sync_subsurface, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::fractional_scale::{FractionalScaleHandler};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;

use super::layer::root_of;
use super::{Backend, Client, Screen, State, configure, find, send_scale};

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.protocols.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a WaylandClient) -> &'a CompositorClientState {
        let client = client.get_data::<Client>();
        &client.expect("each client has its data").compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.send_first_scale(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let root = root_of(surface);
            if let Some(window) = self.window(&root) {
                window.on_commit();
            }
        }
        self.show_or_hide(surface);
        self.commit_layer(surface);
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(error) = popup.send_configure()
        {
            tracing::warn!("cannot open a menu: {error}");
        }
        self.redraw_surface(surface);
    }
}

impl State {
    /// Draws the screen with this surface again. A surface that is not in a window can be anywhere,
    /// for example the image of the pointer.
    fn redraw_surface(&mut self, surface: &WlSurface) {
        let mut root = root_of(surface);
        if let Some(popup) = self.popups.find_popup(&root)
            && let Ok(window) = find_popup_root_surface(&popup)
        {
            root = window;
        }
        let screen = self.screens.iter().find(|screen| {
            let mut windows = screen.monitor.windows().map(|(window, _)| window);
            find(&mut windows, &root).is_some()
        });
        let layer = self.layer(&root);
        let screen = screen.or_else(|| layer.map(|(index, _)| &self.screens[index]));
        self.backend
            .request_redraw(screen.map(|screen| &screen.output));
    }

    /// Adds a window to the layout when it has content, and removes it when it has none.
    fn show_or_hide(&mut self, surface: &WlSurface) {
        let has_content = with_renderer_surface_state(surface, |state| state.buffer().is_some());
        let has_content = has_content.unwrap_or_default();
        if let Some(window) = find(self.new_windows.iter(), surface).cloned() {
            if has_content {
                self.new_windows.retain(|other| *other != window);
                window.on_commit();
                let now = self.now();
                // A new window opens on the screen of the user.
                let screen = self.people[0].screen;
                self.screens[screen].monitor.insert(window, now);
                self.update_windows();
            } else if let Some(toplevel) = window.toplevel()
                && !toplevel.is_initial_configure_sent()
            {
                let (width, height) = self.screens[self.people[0].screen].monitor.new_size();
                configure(&window, width, height);
                toplevel.send_configure();
            }
        } else if !has_content && let Some(window) = self.window(surface) {
            self.remove(&window);
            self.new_windows.push(window);
        }
    }

    fn remove(&mut self, window: &Window) {
        let now = self.now();
        for screen in &mut self.screens {
            screen.monitor.remove(window, now);
        }
        self.update_windows();
    }

    /// The surface that gets the keyboard of this seat.
    fn focused_surface(&self, seat: &Seat<Self>) -> Option<WlSurface> {
        let mut people = self.people.iter();
        let index = people.position(|person| person.seat == *seat)?;
        if let Some(layer) = self.layer_with_keyboard(index) {
            return Some(layer.wl_surface().clone());
        }
        let person = &self.people[index];
        let window = self.screens[person.screen].monitor.focused()?;
        Some(window.toplevel()?.wl_surface().clone())
    }

    /// A new window opens on the screen of the user, so its surfaces get the scale of this screen.
    fn send_first_scale(&self, surface: &WlSurface) {
        let layer = self.layer(&root_of(surface));
        let screen = layer.map_or(self.people[0].screen, |(screen, _)| screen);
        let output = &self.screens[screen].output;
        with_states(surface, |data| send_scale(output, surface, data));
    }

    /// Moves a menu so that all of it is on the screen.
    pub fn place_popup(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let now = self.now();
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let place = |screen: &Screen, corner: Point<i32, Logical>| {
            let mut area = Rectangle::from_size(screen.size().to_i32_round());
            area.loc -= corner;
            area.loc -= get_popup_toplevel_coords(&kind);
            popup.with_pending_state(|state| {
                state.geometry = state.positioner.get_unconstrained_geometry(area);
            });
        };
        if let Some((screen, layer)) = self.layer(&root) {
            place(&self.screens[screen], layer.corner);
            return;
        }
        let Some(window) = self.window(&root) else {
            return;
        };
        for screen in &self.screens {
            let mut placements = screen.monitor.placements(now).into_iter();
            if let Some(window) = placements.find(|place| place.window == window) {
                place(screen, (window.rect.x as i32, window.rect.y as i32).into());
            }
        }
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.protocols.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.new_windows.push(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let surface = surface.wl_surface();
        if let Some(window) = self.window(surface) {
            self.remove(&window);
        }
        let is_other = |window: &Window| find(std::iter::once(window), surface).is_none();
        self.new_windows.retain(is_other);
    }

    fn new_popup(&mut self, surface: PopupSurface, _: PositionerState) {
        self.place_popup(&surface);
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("cannot open a menu: {error}");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.place_popup(&surface);
        surface.send_repositioned(token);
    }

    /// A menu gets the keyboard, and a click outside closes it.
    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let popup = PopupKind::Xdg(surface);
        let Some((seat, root)) =
            Seat::from_resource(&seat).zip(find_popup_root_surface(&popup).ok())
        else {
            return;
        };
        let (Some(keyboard), Some(pointer)) = (seat.get_keyboard(), seat.get_pointer()) else {
            return;
        };
        // Only the focused window can open such a menu. A bar can also open one after a click, and
        // it gets no keys if it does not want the keyboard.
        let layer = self.layer(&root).map(|(_, place)| place.surface);
        let wants_keys = layer.is_none_or(|layer| layer.can_receive_keyboard_focus());
        if wants_keys && self.focused_surface(&seat).as_ref() != Some(&root) {
            if let Err(error) = PopupManager::dismiss_popup(&root, &popup) {
                tracing::debug!("cannot close a menu: {error}");
            }
            return;
        }
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };
        let last = grab.previous_serial().unwrap_or(serial);
        let has_other_keyboard_grab =
            keyboard.is_grabbed() && !keyboard.has_grab(serial) && !keyboard.has_grab(last);
        let has_other_pointer_grab =
            pointer.is_grabbed() && !pointer.has_grab(serial) && !pointer.has_grab(last);
        if (wants_keys && has_other_keyboard_grab) || has_other_pointer_grab {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        if wants_keys {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // The windows have no title bar.
        toplevel.with_pending_state(|state| state.decoration_mode = Some(Mode::ServerSide));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _: Mode) {
        self.unset_mode(toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(Mode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }
}

/// GTK apps use this older protocol to find out that they need no title bar.
impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.protocols.kde_decoration
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.protocols.seats
    }

    fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
        self.cursor.set(image);
        self.backend.request_redraw(None);
    }

    fn led_state_changed(&mut self, _: &Seat<Self>, leds: LedState) {
        if let Backend::Tty(tty) = &mut self.backend {
            tty.show_leds(leds);
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(Resource::client);
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
    }
}

impl TabletSeatHandler for State {}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf.0
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        if self.backend.renderer().import_dmabuf(&buffer, None).is_ok() {
            if let Err(error) = notifier.successful::<Self>() {
                tracing::warn!("cannot use a buffer: {error}");
            }
        } else {
            notifier.failed();
        }
    }
}

impl DndGrabHandler for State {}

impl WaylandDndGrabHandler for State {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        _: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        kind: GrabType,
    ) {
        let pointer = seat.get_pointer().filter(|_| kind == GrabType::Pointer);
        let start = pointer
            .as_ref()
            .and_then(|pointer| pointer.grab_start_data());
        if let Some((pointer, start)) = pointer.zip(start) {
            let grab = DnDGrab::new_pointer(&self.display, start, source, seat);
            pointer.set_grab(self, grab, serial, Focus::Keep);
        } else {
            source.cancel();
        }
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.protocols.data_device
    }
}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.protocols.primary_selection
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.protocols.shm
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.send_first_scale(&surface);
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl OutputHandler for State {}

smithay::delegate_compositor!(State);
smithay::delegate_cursor_shape!(State);
smithay::delegate_data_device!(State);
smithay::delegate_dmabuf!(State);
smithay::delegate_fractional_scale!(State);
smithay::delegate_kde_decoration!(State);
smithay::delegate_output!(State);
smithay::delegate_pointer_gestures!(State);
smithay::delegate_primary_selection!(State);
smithay::delegate_seat!(State);
smithay::delegate_shm!(State);
smithay::delegate_single_pixel_buffer!(State);
smithay::delegate_viewporter!(State);
smithay::delegate_xdg_decoration!(State);
smithay::delegate_xdg_shell!(State);
