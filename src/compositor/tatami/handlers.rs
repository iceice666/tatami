//! What the compositor does with the requests of the apps.

use std::os::fd::OwnedFd;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy, Window, find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::input::dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{ResizeEdge, State as WindowState};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client as WaylandClient, Resource};
use smithay::utils::{Logical, Point, Rectangle, Serial, Size};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, BufferAssignment, SurfaceAttributes,
    is_sync_subsurface, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::fractional_scale::{FractionalScaleHandler};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use smithay::wayland::selection::{SelectionHandler, SelectionTarget};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};
use smithay::wayland::input_method::{self, InputMethodHandler, InputMethodSeat};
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

use super::agent;
use super::layer::root_of;
use super::monitor::Request;
use super::render::content_corner;
use super::screenshot::{self, Image};
use super::{Backend, Client, DragImage, Screen, State, configure, find, rules, send_scale};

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
        // After the next line, the content is not there anymore.
        if loses_content(surface)
            && let Some(window) = self.window(surface)
        {
            self.keep_picture(&window);
        }
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let root = root_of(surface);
            if let Some(window) = self.window(&root) {
                window.on_commit();
                self.fit_floating(&window);
            }
        }
        self.show_or_hide(surface);
        self.commit_layer(surface);
        self.popups.commit(surface);
        // The list of the input method can have a different size each time.
        if let Some(popup @ PopupKind::InputMethod(_)) = self.popups.find_popup(surface) {
            self.place_popup(&popup);
        }
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(error) = popup.send_configure()
        {
            tracing::warn!("cannot open a menu: {error}");
        }
        if let Some(index) = self.agent_of(surface) {
            self.agent_drew(index);
            return;
        }
        self.continue_lock();
        self.move_drag_image(surface);
        self.redraw_surface(surface);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        // The app crashed, or did not close its window first.
        if let Some(window) = self.window(surface) {
            self.keep_picture(&window);
        }
        self.remove_lock_surface(surface);
    }
}

/// Whether the app takes the content of a surface away with this commit.
fn loses_content(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        matches!(attributes.current().buffer, Some(BufferAssignment::Removed))
    })
}

impl State {
    /// The app can change the position of the image with each new picture.
    fn move_drag_image(&mut self, surface: &WlSurface) {
        let image = self.drag_image.as_mut();
        if let Some(image) = image.filter(|image| image.surface == *surface) {
            let movement = with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                attributes.current().buffer_delta.take()
            });
            image.offset += movement.unwrap_or_default();
        }
    }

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
                self.open(window);
            } else if let Some(toplevel) = window.toplevel()
                && !toplevel.is_initial_configure_sent()
            {
                let agent = self
                    .agent_of(surface)
                    .map(|index| &self.agents[index].monitor);
                let is_agent = agent.is_some();
                let monitor = &self.screens[self.people[0].screen].monitor;
                let monitor = agent.unwrap_or(monitor);
                let fullscreen = wants_fullscreen(toplevel);
                let size = if fullscreen {
                    Some(monitor.size())
                } else if rules::opens_floating(&window) {
                    rules::first_size(&window).map(|size| monitor.part_of_area(size))
                } else if is_agent {
                    Some(monitor.new_size(1.0))
                } else {
                    Some(monitor.new_size(rules::width(&window)))
                };
                let (width, height) = monitor.part_of_area((1.0, 1.0));
                toplevel.with_pending_state(|state| {
                    state.bounds = Some((width as i32, height as i32).into());
                });
                configure(&window, size, fullscreen);
                toplevel.send_configure();
            }
        } else if !has_content && let Some(window) = self.window(surface) {
            self.remove(&window);
            self.new_windows.push(window);
        }
    }

    /// Adds a new window to the workspace of its parent, to the workspace for this app, or to the
    /// workspace of the user.
    fn open(&mut self, window: Window) {
        let now = self.now();
        let mut screen = self.people[0].screen;
        let toplevel = window.toplevel();
        let fullscreen = toplevel
            .filter(|toplevel| wants_fullscreen(toplevel))
            .is_some();
        let opened = window.clone();
        if let Some(index) = toplevel.and_then(|toplevel| self.agent_of(toplevel.wl_surface())) {
            let parent = toplevel.and_then(ToplevelSurface::parent);
            let parent = parent.and_then(|parent| self.window(&parent));
            let monitor = &mut self.agents[index].monitor;
            if rules::opens_floating(&window) {
                let size = window.geometry().size.to_f64();
                monitor.insert_float(None, window, (size.w, size.h), parent.as_ref(), now);
            } else {
                monitor.insert(None, window, 1.0, now);
            }
            if fullscreen {
                monitor.enter_fullscreen(&opened, now);
            }
            self.update_agent(index);
            return;
        }
        let workspace = rules::workspace(&window).and_then(|name| {
            let mut screens = self.screens.iter().enumerate();
            screens.find_map(|(index, screen)| Some((index, screen.monitor.find_name(name)?)))
        });
        if let Some((index, _)) = workspace {
            screen = index;
        }
        let workspace = workspace.map(|(_, id)| id);
        if rules::opens_floating(&window) {
            let parent = window.toplevel().and_then(ToplevelSurface::parent);
            let parent = parent.and_then(|parent| self.window(&parent));
            if let Some(parent) = &parent {
                let mut screens = self.screens.iter();
                let has_it =
                    |screen: &Screen| screen.monitor.windows().any(|(one, _)| one == parent);
                screen = screens.position(has_it).unwrap_or(screen);
            }
            let size = window.geometry().size.to_f64();
            let monitor = &mut self.screens[screen].monitor;
            monitor.insert_float(workspace, window, (size.w, size.h), parent.as_ref(), now);
        } else {
            let width = rules::width(&window);
            let monitor = &mut self.screens[screen].monitor;
            monitor.insert(workspace, window, width, now);
        }
        if fullscreen {
            self.screens[screen].monitor.enter_fullscreen(&opened, now);
        }
        self.update_windows();
    }

    /// An app can change the size of a floating window.
    fn fit_floating(&mut self, window: &Window) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let size = window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            return;
        }
        // The size that the app knew when it drew this content.
        let known = toplevel.with_committed_state(|state| state.and_then(|state| state.size));
        for monitor in self.monitors_mut() {
            let request = monitor.windows().find(|(one, _)| *one == window);
            let Some((_, Request { size: wanted, .. })) = request.filter(|(_, one)| one.floating)
            else {
                continue;
            };
            let wanted = (wanted.0.round() as i32, wanted.1.round() as i32);
            let is_answer = known.is_none_or(|known| (known.w, known.h) == wanted);
            let size = (f64::from(size.w), f64::from(size.h));
            monitor.drew(window, size, is_answer);
        }
    }

    /// The seat with this pointer, if the user holds a button that was pressed in the app.
    fn person_with_press(&self, seat: &WlSeat, serial: Serial) -> Option<usize> {
        let seat = Seat::<Self>::from_resource(seat)?;
        if !seat.get_pointer()?.has_grab(serial) {
            return None;
        }
        let mut people = self.people.iter();
        people.position(|person| person.seat == seat)
    }

    fn remove(&mut self, window: &Window) {
        let now = self.now();
        for monitor in self.monitors_mut() {
            monitor.remove(window, now);
        }
        self.update_windows();
    }

    /// The surface that gets the keyboard of this seat.
    fn focused_surface(&self, seat: &Seat<Self>) -> Option<WlSurface> {
        if let Some(index) = self.agent_with_seat(seat) {
            let window = self.agents[index].monitor.focused()?;
            return Some(window.toplevel()?.wl_surface().clone());
        }
        let mut people = self.people.iter();
        let index = people.position(|person| person.seat == *seat)?;
        if self.is_locked() {
            return self.lock_with_keyboard(index);
        }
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
        let output = self.agent_output(surface);
        let output = output.unwrap_or(&self.screens[screen].output);
        with_states(surface, |data| send_scale(output, surface, data));
    }

    /// Moves a menu so that all of it is on the screen.
    pub fn place_popup(&self, kind: &PopupKind) {
        let now = self.now();
        let Ok(root) = find_popup_root_surface(kind) else {
            return;
        };
        let place = |size: Size<i32, Logical>, corner: Point<i32, Logical>| {
            let mut area = Rectangle::from_size(size);
            area.loc -= corner;
            match kind {
                PopupKind::Xdg(popup) => {
                    area.loc -= get_popup_toplevel_coords(kind);
                    popup.with_pending_state(|state| {
                        state.geometry = state.positioner.get_unconstrained_geometry(area);
                    });
                }
                PopupKind::InputMethod(popup) => {
                    // The text field is relative to the surface, and not to the window in it.
                    area.loc += kind.geometry().loc;
                    let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
                    popup.set_location(next_to_text(area, popup.text_input_rectangle(), size));
                }
            }
        };
        if let Some((screen, layer)) = self.layer(&root) {
            place(self.screens[screen].size().to_i32_round(), layer.corner);
            return;
        }
        let Some(window) = self.window(&root) else {
            return;
        };
        let screens = self.screens.iter();
        let screens = screens.map(|screen| (screen.size().to_i32_round(), &screen.monitor));
        let agents = self.agents.iter();
        let agents = agents.map(|agent| (agent::size(), &agent.monitor));
        for (size, monitor) in screens.chain(agents) {
            let mut placements = monitor.placements(now).into_iter();
            if let Some(window) = placements.find(|place| place.window == window) {
                let (x, y) = content_corner(&window);
                place(size, (x as i32, y as i32).into());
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
            self.keep_picture(&window);
            self.remove(&window);
        }
        let is_other = |window: &Window| find(std::iter::once(window), surface).is_none();
        self.new_windows.retain(is_other);
    }

    fn new_popup(&mut self, surface: PopupSurface, _: PositionerState) {
        let popup = PopupKind::Xdg(surface);
        self.place_popup(&popup);
        if let Err(error) = self.popups.track_popup(popup) {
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
        self.place_popup(&PopupKind::Xdg(surface.clone()));
        surface.send_repositioned(token);
    }

    /// The user drags a floating window at its title bar.
    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        if let Some(window) = self.window(surface.wl_surface())
            && let Some(person) = self.person_with_press(&seat, serial)
        {
            self.take_press(person, window, None);
        }
    }

    /// The user drags an edge of a floating window.
    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        let edges = match edges {
            ResizeEdge::Top => (0, -1),
            ResizeEdge::Bottom => (0, 1),
            ResizeEdge::Left => (-1, 0),
            ResizeEdge::Right => (1, 0),
            ResizeEdge::TopLeft => (-1, -1),
            ResizeEdge::TopRight => (1, -1),
            ResizeEdge::BottomLeft => (-1, 1),
            ResizeEdge::BottomRight => (1, 1),
            _ => return,
        };
        if let Some(window) = self.window(surface.wl_surface())
            && let Some(person) = self.person_with_press(&seat, serial)
        {
            self.take_press(person, window, Some(edges));
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let now = self.now();
        if let Some(window) = self.window(surface.wl_surface()) {
            let output = output.as_ref().and_then(Output::from_resource);
            let mut screens = self.screens.iter();
            let target = screens.position(|screen| Some(&screen.output) == output.as_ref());
            if let Some(target) = target
                && self.agent_of(surface.wl_surface()).is_none()
                && !self.screens[target].monitor.has(&window)
            {
                let mut monitors = self.screens.iter_mut().map(|screen| &mut screen.monitor);
                if let Some(item) = monitors.find_map(|monitor| monitor.take(&window, now)) {
                    let monitor = &mut self.screens[target].monitor;
                    monitor.give(monitor.active_id(), item, now);
                }
            }
            for monitor in self.monitors_mut() {
                monitor.enter_fullscreen(&window, now);
            }
            self.update_windows();
        } else {
            let size = if self.agent_of(surface.wl_surface()).is_some() {
                agent::size()
            } else {
                self.screens[self.people[0].screen].size().to_i32_round()
            };
            surface.with_pending_state(|state| {
                state.states.set(WindowState::Fullscreen);
                state.size = Some(size);
            });
        }
        // The app must get an answer, also without a change.
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let now = self.now();
        if let Some(window) = self.window(surface.wl_surface()) {
            for monitor in self.monitors_mut() {
                monitor.leave_fullscreen(&window, now);
            }
            self.update_windows();
        } else {
            surface.with_pending_state(|state| {
                state.states.unset(WindowState::Fullscreen);
                state.size = None;
            });
        }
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
        let wants_focus = wants_keys;
        // There can be only one grab of the keyboard, and the input method keeps its own.
        let wants_keys = wants_keys && !seat.input_method().keyboard_grabbed();
        if wants_focus && self.focused_surface(&seat).as_ref() != Some(&root) {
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

impl InputMethodHandler for State {
    fn new_popup(&mut self, surface: input_method::PopupSurface) {
        self.send_first_scale(surface.wl_surface());
        let popup = PopupKind::InputMethod(surface);
        self.place_popup(&popup);
        if let Err(error) = self.popups.track_popup(popup) {
            tracing::warn!("cannot show the list of the input method: {error}");
        }
    }

    fn dismiss_popup(&mut self, surface: input_method::PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone())
            && let Err(error) = PopupManager::dismiss_popup(&parent, &surface.into())
        {
            tracing::debug!("cannot hide the list of the input method: {error}");
        }
        self.backend.request_redraw(None);
    }

    fn popup_repositioned(&mut self, surface: input_method::PopupSurface) {
        self.place_popup(&surface.into());
        self.backend.request_redraw(None);
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let window = self.window(parent);
        window.map_or_else(Rectangle::default, |window| window.geometry())
    }
}

/// Whether an app without a window yet asks for the full screen.
fn wants_fullscreen(toplevel: &ToplevelSurface) -> bool {
    toplevel.with_pending_state(|state| state.states.contains(WindowState::Fullscreen))
}

/// The position for the list of the input method: below the text, or above it if there is not enough
/// space.
fn next_to_text(
    area: Rectangle<i32, Logical>,
    text: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
) -> Point<i32, Logical> {
    let end = area.loc + area.size.to_point();
    let x = text.loc.x.min(end.x - size.w).max(area.loc.x);
    let below = text.loc.y + text.size.h;
    let y = if below + size.h <= end.y {
        below
    } else {
        text.loc.y - size.h
    };
    (x, y).into()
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

    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        if let Some(index) = self.agent_with_seat(seat) {
            self.agents[index].cursor = image;
            self.redraw_agent(index);
            return;
        }
        self.cursor.set(image);
        self.backend.request_redraw(None);
    }

    fn led_state_changed(&mut self, seat: &Seat<Self>, leds: LedState) {
        if self.agent_with_seat(seat).is_none()
            && let Backend::Tty(tty) = &mut self.backend
        {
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

impl DndGrabHandler for State {
    /// The user continues in the window that got the content.
    fn dropped(
        &mut self,
        _: Option<DndTarget<'_, Self>>,
        is_accepted: bool,
        seat: Seat<Self>,
        location: Point<f64, Logical>,
    ) {
        if self.agent_with_seat(&seat).is_some() {
            return;
        }
        self.drag_image = None;
        // The pointer still has its grab here.
        self.events.insert_idle(move |state| {
            let mut people = state.people.iter();
            let person = people.position(|person| person.seat == seat);
            if let Some((person, screen)) = person.zip(state.screen_at(location)) {
                state.people[person].screen = screen;
                if let Some(place) = state.window_at(location).filter(|_| is_accepted) {
                    let now = state.now();
                    let monitor = &mut state.screens[screen].monitor;
                    monitor.focus_window(&place.window, now);
                    state.people[person].layer = None;
                }
            }
            state.update_windows();
        });
    }

    fn cancelled(&mut self, seat: Seat<Self>, _: Point<f64, Logical>) {
        if self.agent_with_seat(&seat).is_some() {
            return;
        }
        self.drag_image = None;
        self.backend.request_redraw(None);
    }
}

impl WaylandDndGrabHandler for State {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        image: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        kind: GrabType,
    ) {
        let pointer = seat.get_pointer().filter(|_| kind == GrabType::Pointer);
        let start = pointer
            .as_ref()
            .and_then(|pointer| pointer.grab_start_data());
        if let Some((pointer, start)) = pointer.zip(start) {
            let is_agent = self.agent_with_seat(&seat).is_some();
            let grab = DnDGrab::new_pointer(&self.display, start, source, seat);
            pointer.set_grab(self, grab, serial, Focus::Keep);
            if is_agent {
                return;
            }
            self.drag_image = image.map(|surface| DragImage {
                surface,
                offset: Point::default(),
            });
            self.backend.request_redraw(None);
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
    type SelectionUserData = Image;

    /// An app reads the picture that a screenshot put into the clipboard.
    fn send_selection(
        &mut self,
        _: SelectionTarget,
        _: String,
        file: OwnedFd,
        _: Seat<Self>,
        image: &Image,
    ) {
        screenshot::send(image.clone(), file);
    }
}

impl WlrDataControlHandler for State {
    fn data_control_state(&mut self) -> &mut WlrDataControlState {
        &mut self.protocols.wlr_data_control
    }
}

impl ExtDataControlHandler for State {
    fn data_control_state(&mut self) -> &mut ExtDataControlState {
        &mut self.protocols.ext_data_control
    }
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

smithay::delegate_presentation!(State);

impl XdgForeignHandler for State {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.protocols.xdg_foreign
    }
}

smithay::delegate_xdg_foreign!(State);

smithay::delegate_compositor!(State);
smithay::delegate_cursor_shape!(State);
smithay::delegate_data_control!(State);
smithay::delegate_data_device!(State);
smithay::delegate_dmabuf!(State);
smithay::delegate_ext_data_control!(State);
smithay::delegate_fractional_scale!(State);
smithay::delegate_input_method_manager!(State);
smithay::delegate_kde_decoration!(State);
smithay::delegate_output!(State);
smithay::delegate_pointer_gestures!(State);
smithay::delegate_primary_selection!(State);
smithay::delegate_seat!(State);
smithay::delegate_shm!(State);
smithay::delegate_single_pixel_buffer!(State);
smithay::delegate_text_input_manager!(State);
smithay::delegate_viewporter!(State);
smithay::delegate_virtual_keyboard_manager!(State);
smithay::delegate_xdg_decoration!(State);
smithay::delegate_xdg_shell!(State);
