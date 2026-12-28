//! The keys, the pointer, and the gestures.
//!
//! A window of a different compositor does not get swipes with three fingers: the outer compositor
//! uses them. In the window, two fingers together with Alt do the same. Mod is Alt in the window, and
//! Super on a console.

use std::time::Duration;

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
    GestureEndEvent, GesturePinchUpdateEvent as _, GestureSwipeUpdateEvent, InputBackend,
    InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent,
};
use smithay::desktop::utils::under_from_surface_tree;
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::input::keyboard::{FilterResult, Keysym, KeysymHandle, ModifiersState, xkb};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent as AppSwipeUpdate,
    MotionEvent, RelativeMotionEvent,
};
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use super::constraint::hold_of;
use super::layer::{BACK, FRONT};
use super::monitor::{Monitor, Placement};
use super::render::content_corner;
use super::screenshot::Shot;
use super::workspace::Side;
use super::{Backend, State};
use crate::action::Action;
use crate::keys::HardwareKey;
use crate::system::Control;
use crate::system::session::SessionAction;
use crate::{binds, ipc};

/// Makes the movement of two fingers smaller for the apps.
const SCROLL_FACTOR: f64 = 0.4;
/// niri does the same in its settings, so the gestures in the window need this.
const FINGER_SCALE: f64 = 1.0 / SCROLL_FACTOR;
/// The movement of two fingers that makes a window two times as wide.
const PINCH_DISTANCE: f64 = 400.0;
/// The code of the left button in Linux.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// The desktop ID of the file manager.
const FILES: &str = "org.gnome.Nautilus";
/// The pointer must move this far before the window follows it.
const DRAG_THRESHOLD: f64 = 8.0;
/// The distance between four fingers that opens the Launchpad, as a part of the distance at the
/// start. In a natural, quick pinch, the smallest value is between 0.5 and 0.8.
const LAUNCHPAD_SCALE: f64 = 0.88;
/// The apps get the same times for their keys.
const REPEAT_DELAY: Duration = Duration::from_millis(600);
const REPEAT_INTERVAL: Duration = Duration::from_millis(40);
/// One step of the wheel, in pixels.
const WHEEL_STEP: f64 = 15.0;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Focus(Side),
    Move(Side),
    FocusWorkspace {
        down: bool,
    },
    MoveToWorkspace {
        down: bool,
    },
    Wider,
    Narrower,
    /// The window gets the full width, or its width from before.
    FullWidth,
    Close,
    /// Makes the window floating, or puts it back into the row.
    Float,
    /// The focus goes from the floating windows to the row, or back.
    SwitchFocus,
    /// The window fills the screen, or goes back to its place.
    Fullscreen,
    Start,
    /// The core starts the lock screen.
    Lock,
    ScreensOff,
    Screenshot(Shot),
    /// The core does this action.
    Core(Action),
    Quit,
    Overview,
    CloseOverview,
    Console(i32),
    PauseAgents,
    /// Gives the control back to the agent, or goes to the agent or the window that needs the user.
    ContinueAgent,
}

fn has_mod(modifiers: &ModifiersState, is_nested: bool) -> bool {
    if is_nested {
        modifiers.alt && !modifiers.logo
    } else {
        modifiers.logo && !modifiers.alt
    }
}

/// The keys are the same as in niri.
fn screenshot_key(modifiers: &ModifiersState, symbol: Keysym) -> Option<Key> {
    let shot = match (modifiers.ctrl, modifiers.alt, modifiers.shift) {
        (false, false, false) => Shot::Area,
        (false, false, true) => Shot::Edit,
        (true, false, false) => Shot::Screen,
        (false, true, false) => Shot::Window,
        _ => return None,
    };
    (symbol == Keysym::Print && !modifiers.logo).then_some(Key::Screenshot(shot))
}

/// The action of a key together with Mod.
fn key(modifiers: &ModifiersState, is_nested: bool, symbol: Keysym) -> Option<Key> {
    // In a window, the outer compositor uses these keys.
    if !is_nested && modifiers.logo && modifiers.alt && !modifiers.ctrl && !modifiers.shift {
        return match symbol {
            Keysym::l => Some(Key::Lock),
            Keysym::p => Some(Key::ScreensOff),
            _ => None,
        };
    }
    if !has_mod(modifiers, is_nested) {
        return None;
    }
    if modifiers.shift {
        return match symbol {
            Keysym::e if !modifiers.ctrl => Some(Key::Quit),
            Keysym::f if !modifiers.ctrl => Some(Key::SwitchFocus),
            Keysym::m if !modifiers.ctrl => Some(Key::Fullscreen),
            Keysym::Escape if !modifiers.ctrl => Some(Key::PauseAgents),
            _ => None,
        };
    }
    let action = match (symbol, modifiers.ctrl) {
        (Keysym::h, false) => Key::Focus(Side::Left),
        (Keysym::l, false) => Key::Focus(Side::Right),
        (Keysym::j | Keysym::u, false) => Key::FocusWorkspace { down: true },
        (Keysym::k | Keysym::i, false) => Key::FocusWorkspace { down: false },
        (Keysym::h, true) => Key::Move(Side::Left),
        (Keysym::l, true) => Key::Move(Side::Right),
        (Keysym::j | Keysym::u, true) => Key::MoveToWorkspace { down: true },
        (Keysym::k | Keysym::i, true) => Key::MoveToWorkspace { down: false },
        (Keysym::equal, false) => Key::Wider,
        (Keysym::minus, false) => Key::Narrower,
        (Keysym::m, false) => Key::FullWidth,
        (Keysym::o, false) => Key::Overview,
        (Keysym::Return, false) => Key::ContinueAgent,
        (Keysym::q, false) => Key::Close,
        (Keysym::f, false) => Key::Float,
        (Keysym::t, false) => Key::Start,
        (Keysym::e, false) => Key::Core(Action::Launch {
            id: FILES.to_owned(),
            new_window: true,
        }),
        _ => return None,
    };
    Some(action)
}

/// The action that the core does for this key. The keys are the same as in niri.
fn core_key(modifiers: &ModifiersState, is_nested: bool, symbol: Keysym) -> Option<Key> {
    let name = xkb::keysym_get_name(symbol);
    let action = if name.starts_with("XF86") {
        binds::action(&name)
    } else if modifiers.ctrl {
        None
    } else {
        // In the window, Alt is also Mod.
        let mod_key = has_mod(modifiers, is_nested).then_some("Mod+");
        let alt_key = (modifiers.alt && !modifiers.logo).then_some("Alt+");
        let shift = if modifiers.shift { "Shift+" } else { "" };
        let modifiers = [mod_key, alt_key].into_iter().flatten();
        let mut actions =
            modifiers.map(|modifier| binds::action(&format!("{modifier}{shift}{name}")));
        actions.find_map(|action| action)
    };
    action.map(Key::Core)
}

/// Whether the action happens again while the user holds the key.
fn repeats(key: &Key) -> bool {
    use HardwareKey::{BrightnessDown, BrightnessUp, VolumeDown, VolumeUp};
    match key {
        Key::Focus(_)
        | Key::Move(_)
        | Key::FocusWorkspace { .. }
        | Key::MoveToWorkspace { .. }
        | Key::Wider
        | Key::Narrower => true,
        Key::Core(Action::Key { key }) => {
            matches!(key, VolumeUp | VolumeDown | BrightnessUp | BrightnessDown)
        }
        _ => false,
    }
}

/// The lock screen gets the other keys. The end of the session is not here, because the console
/// behind it can be open.
fn works_when_locked(key: &Key) -> bool {
    matches!(
        key,
        Key::Core(Action::Key { .. }) | Key::Lock | Key::ScreensOff | Key::Console(_)
    )
}

/// The keys without Mod in the overview.
fn overview_key(modifiers: &ModifiersState, symbol: Keysym) -> Option<Key> {
    // The user can still hold Mod after the start of a drag.
    if symbol == Keysym::Escape {
        return Some(Key::CloseOverview);
    }
    if modifiers.logo || modifiers.alt || modifiers.ctrl || modifiers.shift {
        return None;
    }
    Some(match symbol {
        Keysym::Return => Key::CloseOverview,
        Keysym::Left => Key::Focus(Side::Left),
        Keysym::Right => Key::Focus(Side::Right),
        Keysym::Up => Key::FocusWorkspace { down: false },
        Keysym::Down => Key::FocusWorkspace { down: true },
        _ => return None,
    })
}

/// Ctrl+Alt+F1 to F12 go to a different console. The keyboard layout has symbols for this.
fn console(symbol: Keysym) -> Option<Key> {
    let first = Keysym::XF86_Switch_VT_1.raw();
    let number = symbol
        .raw()
        .checked_sub(first)
        .filter(|number| *number < 12)?;
    Some(Key::Console(number as i32 + 1))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Swipe,
    Overview,
    /// The movement of the fingers since the start, in the window.
    Pinch(f64),
    /// Four fingers that come together open the Launchpad.
    Launchpad,
    /// The gesture already had its effect.
    Done,
    /// The app gets this gesture.
    App,
}

/// A press of a button that the compositor uses, and not the app.
#[derive(Debug, Clone)]
pub struct Press {
    button: u32,
    /// The window under the pointer.
    window: Option<Window>,
    position: Point<f64, Logical>,
    /// The output where the drag started.
    home: Option<Output>,
    resize: Option<Resize>,
}

/// The user changes the size of a floating window.
#[derive(Debug, Clone, Copy)]
struct Resize {
    /// -1 is the left or upper edge, and 1 is the right or lower edge.
    edges: (i8, i8),
    /// The size at the start.
    size: (f64, f64),
}

impl State {
    /// `person` is the index of the seat with this device.
    pub fn input<B: InputBackend>(&mut self, person: usize, event: InputEvent<B>) {
        match event {
            InputEvent::Keyboard { event } => self.keyboard::<B>(person, &event),
            InputEvent::PointerMotionAbsolute { event } => {
                let area = self.screens[self.people[person].screen].area();
                let position = event.position_transformed(area.size.to_i32_round());
                self.pointer_motion(person, area.loc + position, event.time_msec(), None);
            }
            InputEvent::PointerMotion { event } => self.pointer_delta::<B>(person, &event),
            InputEvent::PointerButton { event } => self.pointer_button::<B>(person, &event),
            InputEvent::PointerAxis { event } => self.pointer_axis::<B>(person, &event),
            InputEvent::GestureSwipeBegin { event } => {
                self.swipe_begin(person, event.fingers(), event.time_msec());
            }
            InputEvent::GestureSwipeEnd { event } => {
                self.swipe_end(person, event.cancelled(), event.time_msec());
            }
            InputEvent::GesturePinchBegin { event } => {
                self.pinch_begin(person, event.fingers(), event.time_msec());
            }
            InputEvent::GesturePinchUpdate { event } => {
                let update = GesturePinchUpdateEvent {
                    time: event.time_msec(),
                    delta: event.delta(),
                    scale: event.scale(),
                    rotation: event.rotation(),
                };
                self.pinch_update(person, &update);
            }
            InputEvent::GesturePinchEnd { event } => {
                self.pinch_end(person, event.cancelled(), event.time_msec());
            }
            InputEvent::GestureHoldBegin { event } => {
                let hold = GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                let pointer = self.people[person].seat.get_pointer();
                let pointer = pointer.expect("each seat has a pointer");
                pointer.gesture_hold_begin(self, &hold);
            }
            InputEvent::GestureHoldEnd { event } => {
                let hold = GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                let pointer = self.people[person].seat.get_pointer();
                let pointer = pointer.expect("each seat has a pointer");
                pointer.gesture_hold_end(self, &hold);
            }
            _ => {}
        }
    }

    fn keyboard<B: InputBackend>(&mut self, person: usize, event: &B::KeyboardKeyEvent) {
        let keyboard = self.people[person].seat.get_keyboard();
        let keyboard = keyboard.expect("each seat has a keyboard");
        let (code, key_state) = (event.key_code(), event.state());
        let serial = SERIAL_COUNTER.next_serial();
        let filter = |state: &mut Self, modifiers: &ModifiersState, handle: KeysymHandle<'_>| {
            // A menu can have the keyboard in the overview.
            let is_overview = state.is_overview() && state.layer_with_keyboard(person).is_none();
            let has_shell = state.has_shell;
            let is_locked = state.is_locked();
            let used = &mut state.people[person].used_keys;
            if key_state == KeyState::Released {
                let count = used.len();
                used.retain(|used| *used != code);
                return if used.len() < count {
                    FilterResult::Intercept(None)
                } else {
                    FilterResult::Forward
                };
            }
            let is_nested = state.backend.is_nested();
            let symbol = handle.raw_latin_sym_or_raw_current_sym();
            let in_overview = symbol.filter(|_| is_overview);
            let in_overview = in_overview.and_then(|symbol| overview_key(modifiers, symbol));
            let action = symbol.and_then(|symbol| key(modifiers, is_nested, symbol));
            let core = symbol.filter(|_| has_shell);
            let core = core.and_then(|symbol| core_key(modifiers, is_nested, symbol));
            // The core opens the terminal in the directory of the project.
            let action = match (action, core) {
                (Some(Key::Start) | None, Some(core)) => Some(core),
                (action, _) => action,
            };
            let action = in_overview.or(action);
            let console = console(handle.modified_sym()).filter(|_| !is_nested);
            let action = action.or(console);
            let screenshot = symbol.and_then(|symbol| screenshot_key(modifiers, symbol));
            let action = action.or(screenshot);
            match action.filter(|action| !is_locked || works_when_locked(action)) {
                Some(action) => {
                    used.push(code);
                    FilterResult::Intercept(Some(action))
                }
                None => FilterResult::Forward,
            }
        };
        let action = keyboard.input(self, code, key_state, serial, event.time_msec(), filter);
        if self.backend.is_nested() && !keyboard.modifier_state().alt {
            self.end_gesture(person);
        }
        // Each press and each release stops the repetition of the last key.
        self.stop_repeat();
        if action.is_none() {
            self.user_types(person, code, key_state == KeyState::Pressed);
        }
        if let Some(action) = action.flatten() {
            if repeats(&action) {
                self.repeat_key(person, action.clone());
            }
            self.run_key(person, action);
        }
    }

    fn repeat_key(&mut self, person: usize, action: Key) {
        let timer = Timer::from_duration(REPEAT_DELAY);
        let token = self.events.insert_source(timer, move |_, (), state| {
            state.run_key(person, action.clone());
            TimeoutAction::ToDuration(REPEAT_INTERVAL)
        });
        match token {
            Ok(token) => self.repeat = Some(token),
            Err(error) => tracing::warn!("cannot repeat a key: {error}"),
        }
    }

    /// The release of the key does not arrive if the user goes to a different window or console.
    pub fn stop_repeat(&mut self) {
        if let Some(token) = self.repeat.take() {
            self.events.remove(token);
        }
    }

    /// Asks the core to do something. The core shows its errors to the user.
    fn ask_core(&self, request: ipc::Request) {
        let path = self.core_socket();
        std::thread::spawn(move || {
            if let Err(error) = ipc::call_at(&path, &request) {
                tracing::warn!("{error:#}");
            }
        });
    }

    fn run_key(&mut self, person: usize, action: Key) {
        let now = self.now();
        self.end_gesture(person);
        if let Key::Core(action) = action {
            // A menu gets the first click, so the user could not select an area.
            if action == Action::Record {
                self.close_menus();
            }
            self.ask_core(ipc::Request::Action(action));
            return;
        }
        // The control center and the Launchpad stay open.
        if let Key::Screenshot(shot) = action {
            self.take_screenshot(person, shot);
            return;
        }
        self.people[person].layer = None;
        let monitor = &mut self.screens[self.people[person].screen].monitor;
        match action {
            Key::Focus(side) => monitor.focus_side(side, now),
            Key::Move(side) => monitor.move_side(side, now),
            Key::FocusWorkspace { down } => monitor.focus_workspace(down, now),
            Key::MoveToWorkspace { down } => monitor.move_to_workspace(down, now),
            Key::Wider => monitor.resize_by(0.1, now),
            Key::Narrower => monitor.resize_by(-0.1, now),
            Key::FullWidth => monitor.toggle_full_width(now),
            Key::Close => {
                if let Some(toplevel) = monitor.focused().and_then(|window| window.toplevel()) {
                    toplevel.send_close();
                }
            }
            Key::Core(_) | Key::Screenshot(_) => unreachable!("these actions are done"),
            Key::Start => self.start_command(),
            Key::Quit => self.signal.stop(),
            Key::Float => monitor.toggle_floating(now),
            Key::Fullscreen => monitor.toggle_fullscreen(now),
            Key::Lock => {
                let lock = Control::Session(SessionAction::Lock);
                self.ask_core(ipc::Request::Control(lock));
            }
            Key::ScreensOff => self.turn_off_screens(),
            Key::SwitchFocus => monitor.switch_focus(now),
            Key::PauseAgents => self.pause_agents(),
            Key::ContinueAgent => self.continue_agent(person),
            Key::Overview => {
                self.stop_drag(false);
                self.show_overview(!self.is_overview());
            }
            // The first press stops only the drag.
            Key::CloseOverview => {
                if !self.stop_drag(false) {
                    self.show_overview(false);
                }
            }
            Key::Console(number) => {
                if let Backend::Tty(tty) = &mut self.backend {
                    tty.change_console(number);
                }
            }
        }
        self.update_windows();
    }

    /// The screen at this position.
    pub fn screen_at(&self, position: Point<f64, Logical>) -> Option<usize> {
        let mut screens = self.screens.iter();
        screens.position(|screen| screen.area().contains(position) && !self.is_mirror(screen))
    }

    /// The window at this position.
    pub fn window_at(&self, position: Point<f64, Logical>) -> Option<Placement<Window>> {
        if self.is_locked() || self.layer_at(position, &FRONT).is_some() {
            return None;
        }
        let screen = &self.screens[self.screen_at(position)?];
        let position = position - screen.position;
        let mut placements = screen.monitor.placements(self.now()).into_iter();
        placements.find(|place| {
            // The user can also drag a floating window at the shadow around it.
            let kind = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
            place.rect.contains(position.x, position.y)
                || (place.floating && surface_in(place, position, kind).is_some())
        })
    }

    /// The surface at this position, and the position of its corner. A menu can be outside its
    /// window.
    pub fn surface_at(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        if let Some((_, surface, corner)) = self.layer_at(position, &FRONT) {
            return Some((surface, corner));
        }
        let screen = &self.screens[self.screen_at(position)?];
        if self.is_locked() {
            let root = screen
                .lock
                .as_ref()
                .filter(|lock| lock.alive())?
                .wl_surface();
            let (kind, corner) = (WindowSurfaceType::ALL, (0, 0));
            let position = position - screen.position;
            let (surface, corner) = under_from_surface_tree(root, position, corner, kind)?;
            return Some((surface, screen.position + corner.to_f64()));
        }
        if screen.monitor.is_overview() {
            return None;
        }
        let global = position;
        let position = position - screen.position;
        let found = surface_on(&screen.monitor.placements(self.now()), position);
        let back = || self.layer_at(global, &BACK);
        found
            .map(|(surface, corner)| (surface, screen.position + corner))
            .or_else(|| back().map(|(_, surface, corner)| (surface, corner)))
    }

    /// Finds the surface under the pointer again after a change of the layout.
    pub fn update_pointer(&mut self, person: usize) {
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        if !pointer.is_grabbed() {
            let time = self.now().as_millis() as u32;
            self.pointer_motion(person, pointer.current_location(), time, None);
        }
    }

    /// Moves the dragged window, or starts to drag it.
    fn drag(&mut self, person: usize, position: Point<f64, Logical>) {
        let Some(Press {
            window: Some(window),
            position: start,
            home,
            resize,
            ..
        }) = self.people[person].press.clone()
        else {
            return;
        };
        let now = self.now();
        if let Some(Resize { edges, size }) = resize {
            let movement = position - start;
            let size = (
                size.0 + f64::from(edges.0) * movement.x,
                size.1 + f64::from(edges.1) * movement.y,
            );
            // The other edges stay.
            let anchor = |edge| if edge < 0 { 1.0 } else { 0.0 };
            for screen in &mut self.screens {
                let anchor = (anchor(edges.0), anchor(edges.1));
                screen.monitor.resize_float(&window, size, anchor);
            }
            self.update_windows();
            return;
        }
        let screen = self.people[person].screen;
        let corner = self.screens[screen].position;
        if home.is_none() {
            let distance = position - start;
            if distance.x.hypot(distance.y) < DRAG_THRESHOLD {
                return;
            }
            let start = start - corner;
            let monitor = &mut self.screens[screen].monitor;
            // A window that fills the screen cannot move.
            monitor.leave_fullscreen(&window, now);
            let is_floating = monitor.is_floating(&window);
            if !monitor.drag_begin(&window, (start.x, start.y), now) {
                self.people[person].press = None;
                return;
            }
            if let Some(press) = &mut self.people[person].press {
                press.home = Some(self.screens[screen].output.clone());
            }
            self.cursor
                .set(CursorImageStatus::Named(CursorIcon::Grabbing));
            if !self.is_overview() && !is_floating {
                self.show_overview(true);
            }
            self.update_windows();
        }
        let position = position - corner;
        self.screens[screen].monitor.drag_to(position.x, position.y);
        self.backend.request_redraw(None);
    }

    /// Drops the dragged window, or puts it back. Returns whether there was one.
    pub fn stop_drag(&mut self, drop: bool) -> bool {
        let now = self.now();
        let mut screens = self.screens.iter();
        let Some(screen) = screens.position(|screen| screen.monitor.is_dragging()) else {
            return false;
        };
        let mut home = None;
        for person in &mut self.people {
            if let Some(press) = &mut person.press {
                home = home.or(press.home.take());
                // The release of the button must do nothing.
                press.window = None;
            }
        }
        if drop {
            self.screens[screen].monitor.drop_here(now);
        } else {
            let mut screens = self.screens.iter();
            let home = screens.position(|screen| Some(&screen.output) == home.as_ref());
            let home = home.unwrap_or(screen);
            if let Some(drag) = self.screens[screen].monitor.give_drag(now) {
                self.screens[home].monitor.take_drag(drag);
            }
            self.screens[home].monitor.cancel_drag(now);
        }
        let mut closes = false;
        for screen in &mut self.screens {
            closes |= screen.monitor.drag_end(now);
        }
        self.cursor.set(CursorImageStatus::default_named());
        if closes {
            self.show_overview(false);
        }
        self.update_windows();
        true
    }

    /// The compositor uses a press that the app got first. `edges` is for a new size.
    pub fn take_press(&mut self, person: usize, window: Window, edges: Option<(i8, i8)>) {
        let monitor = &self.screens[self.people[person].screen].monitor;
        if !monitor.is_floating(&window) || monitor.is_overview() {
            return;
        }
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let button = pointer.grab_start_data().map(|start| start.button);
        let time = self.now().as_millis() as u32;
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        let position = pointer.current_location();
        self.press(
            person,
            button.unwrap_or(BTN_LEFT),
            Some(window),
            position,
            edges,
        );
        // The app does not get the release of the button.
        self.update_pointer(person);
    }

    fn press(
        &mut self,
        person: usize,
        button: u32,
        window: Option<Window>,
        position: Point<f64, Logical>,
        edges: Option<(i8, i8)>,
    ) {
        let resize = window.as_ref().zip(edges).map(|(window, edges)| {
            let size = window.geometry().size.to_f64();
            let size = (size.w, size.h);
            Resize { edges, size }
        });
        self.people[person].press = Some(Press {
            button,
            window,
            position,
            home: None,
            resize,
        });
    }

    /// The user released the button after `press`.
    fn release(&mut self, person: usize, press: &Press) {
        if self.stop_drag(true) || press.resize.is_some() {
            return;
        }
        let now = self.now();
        let screen = self.people[person].screen;
        let position = press.position - self.screens[screen].position;
        let monitor = &mut self.screens[screen].monitor;
        if monitor.is_overview() {
            if press.home.is_none() && monitor.select(position.x, position.y, now) {
                self.show_overview(false);
            }
        } else if let Some(window) = &press.window {
            monitor.focus_window(window, now);
            self.update_windows();
        }
    }

    /// A mouse or a touchpad moved the pointer. If an app holds the pointer, the pointer stays, and
    /// the app gets only the movement.
    fn pointer_delta<B: InputBackend>(&mut self, person: usize, event: &B::PointerMotionEvent) {
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let old = pointer.current_location();
        let position = old + event.delta();
        let relative = RelativeMotionEvent {
            delta: event.delta(),
            delta_unaccel: event.delta_unaccel(),
            utime: event.time(),
        };
        let focus = pointer.current_focus();
        let under = self.surface_at(old);
        let under = under.filter(|(surface, _)| focus.as_ref() == Some(surface));
        if let Some((surface, corner)) = &under
            && let Some(hold) = hold_of(surface, &pointer, old - *corner)
        {
            let next = self.surface_at(position);
            let is_same = next.is_some_and(|(next, _)| next == *surface);
            if !is_same || !hold.allows(position - *corner) {
                pointer.relative_motion(self, under, &relative);
                pointer.frame(self);
                return;
            }
        }
        self.pointer_motion(person, position, event.time_msec(), Some(&relative));
    }

    fn pointer_motion(
        &mut self,
        person: usize,
        position: Point<f64, Logical>,
        time: u32,
        relative: Option<&RelativeMotionEvent>,
    ) {
        let area = self.screens[self.people[person].screen].area();
        let is_free = self.screen_at(position).is_some();
        let position = if is_free {
            position
        } else {
            let end = area.loc + area.size.to_point();
            let x = position.x.clamp(area.loc.x, end.x - 1.0);
            (x, position.y.clamp(area.loc.y, end.y - 1.0)).into()
        };
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let can_change_focus = self.people[person].gesture.is_none() && !pointer.is_grabbed();
        let screen = self.screen_at(position);
        let screen = screen.unwrap_or(self.people[person].screen);
        if can_change_focus && screen != self.people[person].screen {
            let now = self.now();
            let old = std::mem::replace(&mut self.people[person].screen, screen);
            if let Some(drag) = self.screens[old].monitor.give_drag(now) {
                self.screens[screen].monitor.take_drag(drag);
            }
            self.update_windows();
        }
        self.drag(person, position);
        self.user_moves(person, position);
        // The focus follows the mouse to a different window, if all of this window is visible.
        let last = self.window_at(pointer.current_location());
        if can_change_focus
            && !self.is_overview()
            && let Some(place) = self.window_at(position)
            && last.is_none_or(|last| last.window != place.window)
        {
            let monitor = &mut self.screens[screen].monitor;
            if monitor.is_fully_visible(&place) && monitor.focused() != Some(&place.window) {
                monitor.hover(&place.window);
                self.people[person].layer = None;
                self.update_windows();
            }
        }
        // The compositor uses the pointer until the user releases the button.
        let is_free = self.people[person].press.is_none();
        let under = self.surface_at(position).filter(|_| is_free);
        let motion = MotionEvent {
            location: position,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        pointer.motion(self, under.clone(), &motion);
        if let Some(relative) = relative {
            pointer.relative_motion(self, under, relative);
        }
        pointer.frame(self);
        self.hold_pointer(person);
        // The window shows the pointer of the outer compositor.
        if !self.backend.is_nested() || self.drag_image.is_some() {
            self.backend.request_redraw(None);
        }
    }

    fn pointer_button<B: InputBackend>(&mut self, person: usize, event: &B::PointerButtonEvent) {
        let screen = self.people[person].screen;
        let seat = &self.people[person].seat;
        let pointer = seat.get_pointer().expect("each seat has a pointer");
        let keyboard = seat.get_keyboard().expect("each seat has a keyboard");
        let button = event.button_code();
        let is_same = |press: &mut Press| press.button == button;
        if event.state() == ButtonState::Released
            && let Some(press) = self.people[person].press.take_if(is_same)
        {
            self.release(person, &press);
            return;
        }
        self.update_pointer(person);
        let front = self.layer_at(pointer.current_location(), &FRONT);
        let front = front.map(|(layer, ..)| layer);
        let is_new = !pointer.is_grabbed() && event.state() == ButtonState::Pressed;
        if is_new {
            let position = pointer.current_location();
            let is_empty = front.is_none() && self.window_at(position).is_none();
            let back = self.layer_at(position, &BACK).filter(|_| is_empty);
            let clicked = front.clone().or(back.map(|(layer, ..)| layer));
            self.click_layer(person, clicked);
        }
        let is_overview = self.is_overview() && front.is_none();
        if is_new {
            let has_mod = has_mod(&keyboard.modifier_state(), self.backend.is_nested());
            let position = pointer.current_location();
            let place = self.window_at(position);
            if button == BTN_RIGHT
                && has_mod
                && !is_overview
                && let Some(place) = place.as_ref().filter(|place| place.floating)
            {
                let now = self.now();
                let rect = place.rect;
                let corner = self.screens[screen].position;
                let edge = |distance: f64| if distance < 0.0 { -1 } else { 1 };
                let edges = (
                    edge(position.x - corner.x - rect.x - rect.width / 2.0),
                    edge(position.y - corner.y - rect.y - rect.height / 2.0),
                );
                let monitor = &mut self.screens[screen].monitor;
                monitor.focus_window(&place.window, now);
                self.press(
                    person,
                    button,
                    Some(place.window.clone()),
                    position,
                    Some(edges),
                );
                self.update_windows();
                return;
            }
            let window = place.map(|place| place.window);
            if button == BTN_LEFT && (is_overview || (has_mod && window.is_some())) {
                self.press(person, button, window, position, None);
                return;
            }
        }
        let is_pressed = event.state() == ButtonState::Pressed;
        if !pointer.is_grabbed()
            && self.user_clicks(person, pointer.current_location(), button, is_pressed)
        {
            return;
        }
        // The overview has no use for the other buttons.
        if !pointer.is_grabbed() && is_overview {
            return;
        }
        if event.state() == ButtonState::Pressed
            && !pointer.is_grabbed()
            && let Some(place) = self.window_at(pointer.current_location())
        {
            let now = self.now();
            self.screens[screen]
                .monitor
                .focus_window(&place.window, now);
            self.update_windows();
        }
        let button = ButtonEvent {
            button,
            state: event.state(),
            serial: SERIAL_COUNTER.next_serial(),
            time: event.time_msec(),
        };
        pointer.button(self, &button);
        pointer.frame(self);
    }

    fn pointer_axis<B: InputBackend>(&mut self, person: usize, event: &B::PointerAxisEvent) {
        let seat = &self.people[person].seat;
        let pointer = seat.get_pointer().expect("each seat has a pointer");
        let keyboard = seat.get_keyboard().expect("each seat has a keyboard");
        let modifiers = keyboard.modifier_state();
        let is_nested = self.backend.is_nested();
        // The bar uses the wheel too.
        let front = self.layer_at(pointer.current_location(), &FRONT);
        let is_overview = self.is_overview() && front.is_none();
        if is_overview && event.source() == AxisSource::Wheel {
            let steps = |axis| event.amount_v120(axis).unwrap_or_default() / 120.0;
            self.overview_wheel(person, steps(Axis::Horizontal), steps(Axis::Vertical));
            return;
        }
        let is_nested_gesture = is_nested && !self.is_locked();
        let is_gesture =
            is_nested_gesture && (modifiers.alt || self.people[person].gesture.is_some());
        if event.source() != AxisSource::Wheel && (is_gesture || is_overview) {
            let scale = if is_nested { FINGER_SCALE } else { 1.0 };
            // The numbers are the movement of the view, and the fingers go the other way.
            let amount = |axis| -event.amount(axis).unwrap_or_default() * scale;
            let movement = (amount(Axis::Horizontal), amount(Axis::Vertical));
            self.two_fingers(person, modifiers, movement);
            return;
        }

        let mut frame = AxisFrame::new(event.time_msec()).source(event.source());
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let steps = event.amount_v120(axis);
            let amount = event.amount(axis);
            let amount = amount.unwrap_or_else(|| steps.unwrap_or_default() / 120.0 * WHEEL_STEP);
            // The outer compositor already did this for the window.
            let amount = if event.source() == AxisSource::Finger && !is_nested {
                amount * SCROLL_FACTOR
            } else {
                amount
            };
            if amount != 0.0 {
                frame = frame.value(axis, amount);
                if let Some(steps) = steps {
                    frame = frame.v120(axis, steps as i32);
                }
            } else if event.source() != AxisSource::Wheel {
                frame = frame.stop(axis);
            }
        }
        if self.user_scrolls(person, pointer.current_location(), frame) {
            return;
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Whether a menu, a panel, or a bar is at this position.
    pub fn is_on_front_layer(&self, position: Point<f64, Logical>) -> bool {
        self.layer_at(position, &FRONT).is_some()
    }

    /// Each step of the wheel goes to the next workspace or window.
    fn overview_wheel(&mut self, person: usize, x: f64, y: f64) {
        let wheel = &mut self.people[person].wheel;
        *wheel = (wheel.0 + x, wheel.1 + y);
        let (x, y) = *wheel;
        let action = if y.abs() >= 1.0 {
            Key::FocusWorkspace { down: y > 0.0 }
        } else if x.abs() >= 1.0 {
            Key::Focus(if x > 0.0 { Side::Right } else { Side::Left })
        } else {
            return;
        };
        *wheel = (0.0, 0.0);
        self.run_key(person, action);
    }

    /// Two fingers do the gestures of three fingers in the window and in the overview. In the
    /// window, Shift opens the overview, and Ctrl changes the width of the focused window.
    fn two_fingers(&mut self, person: usize, modifiers: ModifiersState, (x, y): (f64, f64)) {
        // The outer compositor sends a movement of 0 when the fingers leave the touchpad.
        if x == 0.0 && y == 0.0 {
            self.end_gesture(person);
            return;
        }
        let now = self.now();
        let has_mod = modifiers.alt && self.backend.is_nested();
        if self.people[person].gesture.is_none() && has_mod && modifiers.shift {
            self.overview_begin(person);
        }
        let height = self.pointer_height(person);
        let monitor = &mut self.screens[self.people[person].screen].monitor;
        let gesture = self.people[person].gesture.get_or_insert_with(|| {
            if has_mod && modifiers.ctrl {
                monitor.pinch_begin(now);
                Gesture::Pinch(0.0)
            } else {
                monitor.swipe_begin(height, now);
                Gesture::Swipe
            }
        });
        match gesture {
            Gesture::Swipe => monitor.swipe_update(x, y, now),
            Gesture::Pinch(distance) => {
                *distance += x;
                monitor.pinch_update((*distance / PINCH_DISTANCE).exp2(), now);
            }
            Gesture::Overview => self.overview_update(y),
            Gesture::Launchpad | Gesture::Done | Gesture::App => return,
        }
        self.update_windows();
    }

    /// The position of the pointer on its screen.
    fn pointer_height(&self, person: usize) -> f64 {
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        pointer.current_location().y - self.screens[self.people[person].screen].position.y
    }

    fn overview_begin(&mut self, person: usize) {
        let now = self.now();
        self.close_menus();
        for screen in &mut self.screens {
            screen.monitor.overview_begin(now);
        }
        self.people[person].gesture = Some(Gesture::Overview);
        self.update_windows();
        self.update_pointer(person);
    }

    fn overview_update(&mut self, y: f64) {
        let now = self.now();
        for screen in &mut self.screens {
            screen.monitor.overview_update(y, now);
        }
    }

    /// Three fingers move the screen, and four fingers open the overview. The apps get the other
    /// gestures.
    fn swipe_begin(&mut self, person: usize, fingers: u32, time: u32) {
        self.end_gesture(person);
        let mut monitors = self.screens.iter().map(|screen| &screen.monitor);
        if monitors.any(Monitor::is_dragging) {
            return;
        }
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let is_locked = self.is_locked();
        let gesture = match fingers {
            3 if !is_locked => {
                let now = self.now();
                let height = self.pointer_height(person);
                let monitor = &mut self.screens[self.people[person].screen].monitor;
                monitor.swipe_begin(height, now);
                Gesture::Swipe
            }
            4 if !is_locked => {
                self.overview_begin(person);
                return;
            }
            _ => {
                let begin = GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                };
                pointer.gesture_swipe_begin(self, &begin);
                Gesture::App
            }
        };
        self.people[person].gesture = Some(gesture);
    }

    /// `movement` is the movement of the fingers without acceleration.
    pub fn swipe_update<B: InputBackend>(
        &mut self,
        person: usize,
        movement: (f64, f64),
        event: &impl GestureSwipeUpdateEvent<B>,
    ) {
        match self.people[person].gesture {
            Some(Gesture::Swipe) => {
                let now = self.now();
                let monitor = &mut self.screens[self.people[person].screen].monitor;
                monitor.swipe_update(movement.0, movement.1, now);
                self.update_windows();
            }
            Some(Gesture::App) => {
                let pointer = self.people[person].seat.get_pointer();
                let pointer = pointer.expect("each seat has a pointer");
                let update = AppSwipeUpdate {
                    time: event.time_msec(),
                    delta: event.delta(),
                };
                pointer.gesture_swipe_update(self, &update);
            }
            Some(Gesture::Overview) => {
                self.overview_update(movement.1);
                self.backend.request_redraw(None);
            }
            Some(Gesture::Pinch(_) | Gesture::Launchpad | Gesture::Done) | None => {}
        }
    }

    fn swipe_end(&mut self, person: usize, cancelled: bool, time: u32) {
        if self.people[person].gesture == Some(Gesture::App) {
            let pointer = self.people[person].seat.get_pointer();
            let pointer = pointer.expect("each seat has a pointer");
            let end = GestureSwipeEndEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                cancelled,
            };
            pointer.gesture_swipe_end(self, &end);
        }
        self.end_gesture(person);
    }

    /// Two fingers with Mod change the width of the focused window.
    fn pinch_begin(&mut self, person: usize, fingers: u32, time: u32) {
        self.end_gesture(person);
        let seat = &self.people[person].seat;
        let pointer = seat.get_pointer().expect("each seat has a pointer");
        let keyboard = seat.get_keyboard().expect("each seat has a keyboard");
        let has_mod = has_mod(&keyboard.modifier_state(), self.backend.is_nested());
        let is_locked = self.is_locked();
        let gesture = if fingers == 2 && has_mod && !is_locked {
            let now = self.now();
            let monitor = &mut self.screens[self.people[person].screen].monitor;
            monitor.pinch_begin(now);
            Gesture::Pinch(0.0)
        } else if fingers == 4 && !is_locked {
            if !self.has_shell {
                return;
            }
            Gesture::Launchpad
        } else {
            let begin = GesturePinchBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                fingers,
            };
            pointer.gesture_pinch_begin(self, &begin);
            Gesture::App
        };
        self.people[person].gesture = Some(gesture);
    }

    fn pinch_update(&mut self, person: usize, update: &GesturePinchUpdateEvent) {
        match self.people[person].gesture {
            Some(Gesture::Pinch(_)) => {
                let now = self.now();
                let monitor = &mut self.screens[self.people[person].screen].monitor;
                monitor.pinch_update(update.scale, now);
                self.update_windows();
            }
            Some(Gesture::App) => {
                let pointer = self.people[person].seat.get_pointer();
                let pointer = pointer.expect("each seat has a pointer");
                pointer.gesture_pinch_update(self, update);
            }
            Some(Gesture::Launchpad) => {
                if update.scale < LAUNCHPAD_SCALE {
                    self.people[person].gesture = Some(Gesture::Done);
                    self.ask_core(ipc::Request::Action(Action::Launchpad));
                }
            }
            Some(Gesture::Swipe | Gesture::Overview | Gesture::Done) | None => {}
        }
    }

    fn pinch_end(&mut self, person: usize, cancelled: bool, time: u32) {
        if self.people[person].gesture == Some(Gesture::App) {
            let pointer = self.people[person].seat.get_pointer();
            let pointer = pointer.expect("each seat has a pointer");
            let end = GesturePinchEndEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                cancelled,
            };
            pointer.gesture_pinch_end(self, &end);
        }
        self.end_gesture(person);
    }

    pub fn end_gesture(&mut self, person: usize) {
        if self.people[person].gesture.take().is_some() {
            let now = self.now();
            for screen in &mut self.screens {
                screen.monitor.gesture_end(now);
            }
            self.update_windows();
        }
    }
}

/// The surface of an app at this position, and the position of its corner. Both positions are relative
/// to the screen. A menu can be outside its window.
pub fn surface_on(
    placements: &[Placement<Window>],
    position: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    let find = |kind: WindowSurfaceType, inside: bool| {
        placements.iter().find_map(|place| {
            let is_outside = !place.rect.contains(position.x, position.y);
            if inside && is_outside && !place.floating {
                return None;
            }
            surface_in(place, position, kind)
        })
    };
    let popup = WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE;
    let window = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
    find(popup, false).or_else(|| find(window, true))
}

/// The surface of a window at this position, and the position of its corner. Both positions are
/// relative to the screen.
fn surface_in(
    place: &Placement<Window>,
    position: Point<f64, Logical>,
    kind: WindowSurfaceType,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    let corner = Point::from(content_corner(place));
    // The overview can still be on its way back to the full size.
    let position = corner + (position - corner).downscale(place.zoom);
    let corner = corner - place.window.geometry().loc.to_f64();
    let (surface, offset) = place.window.surface_under(position - corner, kind)?;
    Some((surface, corner + offset.to_f64()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_need_mod() {
        let alt = ModifiersState {
            alt: true,
            ..Default::default()
        };
        let with_ctrl = ModifiersState { ctrl: true, ..alt };
        let logo = ModifiersState {
            logo: true,
            ..Default::default()
        };
        assert_eq!(key(&ModifiersState::default(), true, Keysym::h), None);
        assert_eq!(key(&logo, true, Keysym::h), None);
        assert_eq!(key(&logo, false, Keysym::h), Some(Key::Focus(Side::Left)));
        assert_eq!(key(&alt, false, Keysym::h), None);
        let with_shift = ModifiersState {
            shift: true,
            ..logo
        };
        assert_eq!(key(&with_shift, false, Keysym::e), Some(Key::Quit));
        assert_eq!(key(&with_shift, false, Keysym::h), None);
        assert_eq!(key(&logo, false, Keysym::m), Some(Key::FullWidth));
        assert_eq!(key(&with_shift, false, Keysym::m), Some(Key::Fullscreen));
        let with_alt = ModifiersState { alt: true, ..logo };
        assert_eq!(key(&with_alt, false, Keysym::l), Some(Key::Lock));
        assert_eq!(key(&with_alt, true, Keysym::l), None);
        assert_eq!(key(&with_alt, false, Keysym::h), None);
        assert_eq!(console(Keysym::XF86_Switch_VT_3), Some(Key::Console(3)));
        assert_eq!(console(Keysym::h), None);
        assert_eq!(
            overview_key(&logo, Keysym::Escape),
            Some(Key::CloseOverview)
        );
        assert_eq!(overview_key(&logo, Keysym::Left), None);
        let space = core_key(&logo, false, Keysym::space);
        assert_eq!(space, Some(Key::Core(Action::Launcher)));
        assert_eq!(core_key(&logo, true, Keysym::space), None);
        assert!(core_key(&ModifiersState::default(), false, Keysym::XF86_AudioMute).is_some());
        assert_eq!(core_key(&ModifiersState::default(), false, Keysym::a), None);
        assert_eq!(key(&alt, true, Keysym::h), Some(Key::Focus(Side::Left)));
        assert_eq!(
            key(&with_ctrl, true, Keysym::l),
            Some(Key::Move(Side::Right))
        );
        assert_eq!(
            key(&with_ctrl, true, Keysym::i),
            Some(Key::MoveToWorkspace { down: false })
        );
        assert_eq!(key(&alt, true, Keysym::a), None);
        let shot = |modifiers: &ModifiersState| screenshot_key(modifiers, Keysym::Print);
        let area = shot(&ModifiersState::default());
        assert_eq!(area, Some(Key::Screenshot(Shot::Area)));
        assert_eq!(shot(&alt), Some(Key::Screenshot(Shot::Window)));
        assert_eq!((shot(&logo), shot(&with_ctrl)), (None, None));
        assert_eq!(screenshot_key(&alt, Keysym::a), None);
        let with_shift = ModifiersState {
            shift: true,
            ..logo
        };
        let clipboard = core_key(&with_shift, false, Keysym::v);
        assert_eq!(clipboard, Some(Key::Core(Action::Clipboard)));
        // With Shift, the symbol is the capital letter.
        assert_eq!(key(&with_shift, false, Keysym::Q), None);
        let close = core_key(&with_shift, false, Keysym::Q);
        assert_eq!(close, Some(Key::Core(Action::CloseWorkspace)));
        assert_eq!(core_key(&logo, false, Keysym::v), None);
        assert_eq!(core_key(&with_shift, false, Keysym::a), None);
        let rename = core_key(&alt, false, Keysym::n);
        assert_eq!(rename, Some(Key::Core(Action::Rename)));
    }
}
