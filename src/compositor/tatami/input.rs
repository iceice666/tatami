//! The keys, the pointer, and the gestures.
//!
//! A window of a different compositor does not get swipes with three fingers: the outer compositor
//! uses them. In the window, two fingers together with Alt do the same.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::desktop::WindowSurfaceType;
use smithay::input::keyboard::{FilterResult, Keysym, KeysymHandle, ModifiersState};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use super::State;
use super::monitor::Placement;
use super::workspace::Side;

/// niri makes the movement of two fingers smaller, with `scroll-factor 0.4`.
const FINGER_SCALE: f64 = 2.5;
/// The movement of two fingers that makes a window two times as wide.
const PINCH_DISTANCE: f64 = 400.0;
/// One step of the wheel, in pixels.
const WHEEL_STEP: f64 = 15.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Focus(Side),
    Move(Side),
    FocusWorkspace { down: bool },
    MoveToWorkspace { down: bool },
    Wider,
    Narrower,
    Close,
    Start,
}

/// The action of a key together with Mod. In the window, Mod is Alt.
fn key(modifiers: &ModifiersState, symbol: Keysym) -> Option<Key> {
    if !modifiers.alt || modifiers.logo {
        return None;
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
        (Keysym::q, false) => Key::Close,
        (Keysym::t, false) => Key::Start,
        _ => return None,
    };
    (!modifiers.shift).then_some(action)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Swipe,
    /// The movement of the fingers since the start.
    Pinch(f64),
}

impl State {
    /// `person` is the index of the seat with this device.
    pub fn input<B: InputBackend>(&mut self, person: usize, event: InputEvent<B>) {
        match event {
            InputEvent::Keyboard { event } => self.keyboard::<B>(person, &event),
            InputEvent::PointerMotionAbsolute { event } => {
                let output = &self.screens[self.people[person].screen].output;
                let size = super::logical_size(output).to_i32_round();
                let position = event.position_transformed(size);
                self.pointer_motion(person, position, event.time_msec());
            }
            InputEvent::PointerButton { event } => self.pointer_button::<B>(person, &event),
            InputEvent::PointerAxis { event } => self.pointer_axis::<B>(person, &event),
            _ => {}
        }
    }

    fn keyboard<B: InputBackend>(&mut self, person: usize, event: &B::KeyboardKeyEvent) {
        let keyboard = self.people[person].seat.get_keyboard();
        let keyboard = keyboard.expect("each seat has a keyboard");
        let (code, key_state) = (event.key_code(), event.state());
        let serial = SERIAL_COUNTER.next_serial();
        let filter = |state: &mut Self, modifiers: &ModifiersState, handle: KeysymHandle<'_>| {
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
            let symbol = handle.raw_latin_sym_or_raw_current_sym();
            match symbol.and_then(|symbol| key(modifiers, symbol)) {
                Some(action) => {
                    used.push(code);
                    FilterResult::Intercept(Some(action))
                }
                None => FilterResult::Forward,
            }
        };
        let action = keyboard.input(self, code, key_state, serial, event.time_msec(), filter);
        if !keyboard.modifier_state().alt {
            self.end_gesture(person);
        }
        if let Some(action) = action.flatten() {
            self.run_key(person, action);
        }
    }

    fn run_key(&mut self, person: usize, action: Key) {
        let now = self.now();
        self.people[person].gesture = None;
        let monitor = &mut self.screens[self.people[person].screen].monitor;
        match action {
            Key::Focus(side) => monitor.focus_side(side, now),
            Key::Move(side) => monitor.move_side(side, now),
            Key::FocusWorkspace { down } => monitor.focus_workspace(down, now),
            Key::MoveToWorkspace { down } => monitor.move_to_workspace(down, now),
            Key::Wider => monitor.resize_by(0.1, now),
            Key::Narrower => monitor.resize_by(-0.1, now),
            Key::Close => {
                if let Some(toplevel) = monitor.focused().and_then(|window| window.toplevel()) {
                    toplevel.send_close();
                }
            }
            Key::Start => self.start_command(),
        }
        self.update_windows();
    }

    /// The window at this position of a screen.
    fn window_at(
        &self,
        screen: usize,
        position: Point<f64, Logical>,
    ) -> Option<Placement<smithay::desktop::Window>> {
        let monitor = &self.screens[screen].monitor;
        let mut placements = monitor.placements(self.now()).into_iter();
        placements.find(|place| place.rect.contains(position.x, position.y))
    }

    /// The surface at this position, and the position of its corner. A menu can be outside its
    /// window.
    fn surface_at(
        &self,
        screen: usize,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let placements = self.screens[screen].monitor.placements(self.now());
        let find = |kind: WindowSurfaceType, inside: bool| {
            placements.iter().find_map(|place| {
                if inside && !place.rect.contains(position.x, position.y) {
                    return None;
                }
                let corner = Point::from((place.rect.x, place.rect.y))
                    - place.window.geometry().loc.to_f64();
                let (surface, offset) = place.window.surface_under(position - corner, kind)?;
                Some((surface, corner + offset.to_f64()))
            })
        };
        let popup = WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE;
        let window = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
        find(popup, false).or_else(|| find(window, true))
    }

    fn pointer_motion(&mut self, person: usize, position: Point<f64, Logical>, time: u32) {
        let screen = self.people[person].screen;
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        // The focus follows the mouse to a different window, if all of this window is visible.
        let last = self.window_at(screen, pointer.current_location());
        if self.people[person].gesture.is_none()
            && !pointer.is_grabbed()
            && let Some(place) = self.window_at(screen, position)
            && last.is_none_or(|last| last.window != place.window)
        {
            let monitor = &mut self.screens[screen].monitor;
            if monitor.is_fully_visible(&place) && monitor.focused() != Some(&place.window) {
                monitor.hover(&place.window);
                self.update_windows();
            }
        }
        let under = self.surface_at(screen, position);
        let motion = MotionEvent {
            location: position,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        pointer.motion(self, under, &motion);
        pointer.frame(self);
    }

    fn pointer_button<B: InputBackend>(&mut self, person: usize, event: &B::PointerButtonEvent) {
        let screen = self.people[person].screen;
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        if event.state() == ButtonState::Pressed
            && !pointer.is_grabbed()
            && let Some(place) = self.window_at(screen, pointer.current_location())
        {
            let now = self.now();
            self.screens[screen]
                .monitor
                .focus_window(&place.window, now);
            self.update_windows();
        }
        let button = ButtonEvent {
            button: event.button_code(),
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
        if event.source() != AxisSource::Wheel
            && (modifiers.alt || self.people[person].gesture.is_some())
        {
            // The numbers are the movement of the view, and the fingers go the other way.
            let amount = |axis| -event.amount(axis).unwrap_or_default() * FINGER_SCALE;
            let movement = (amount(Axis::Horizontal), amount(Axis::Vertical));
            self.two_fingers(person, modifiers, movement);
            return;
        }

        let mut frame = AxisFrame::new(event.time_msec()).source(event.source());
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let steps = event.amount_v120(axis);
            let amount = event.amount(axis);
            let amount = amount.unwrap_or_else(|| steps.unwrap_or_default() / 120.0 * WHEEL_STEP);
            if amount != 0.0 {
                frame = frame.value(axis, amount);
                if let Some(steps) = steps {
                    frame = frame.v120(axis, steps as i32);
                }
            } else if event.source() != AxisSource::Wheel {
                frame = frame.stop(axis);
            }
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Two fingers do the gestures of three fingers in the window. Shift moves the focused window,
    /// and Ctrl changes its width.
    fn two_fingers(&mut self, person: usize, modifiers: ModifiersState, (x, y): (f64, f64)) {
        // The outer compositor sends a movement of 0 when the fingers leave the touchpad.
        if x == 0.0 && y == 0.0 {
            self.end_gesture(person);
            return;
        }
        let now = self.now();
        let monitor = &mut self.screens[self.people[person].screen].monitor;
        let gesture = self.people[person].gesture.get_or_insert_with(|| {
            if modifiers.ctrl {
                monitor.pinch_begin(now);
                Gesture::Pinch(0.0)
            } else {
                monitor.swipe_begin(modifiers.shift, now);
                Gesture::Swipe
            }
        });
        match gesture {
            Gesture::Swipe => monitor.swipe_update(x, y, now),
            Gesture::Pinch(distance) => {
                *distance += x;
                monitor.pinch_update((*distance / PINCH_DISTANCE).exp2(), now);
            }
        }
        self.update_windows();
    }

    fn end_gesture(&mut self, person: usize) {
        if self.people[person].gesture.take().is_some() {
            let now = self.now();
            let monitor = &mut self.screens[self.people[person].screen].monitor;
            monitor.gesture_end(now);
            self.update_windows();
        }
    }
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
        assert_eq!(key(&ModifiersState::default(), Keysym::h), None);
        assert_eq!(key(&alt, Keysym::h), Some(Key::Focus(Side::Left)));
        assert_eq!(key(&with_ctrl, Keysym::l), Some(Key::Move(Side::Right)));
        assert_eq!(
            key(&with_ctrl, Keysym::i),
            Some(Key::MoveToWorkspace { down: false })
        );
        assert_eq!(key(&alt, Keysym::a), None);
    }
}
