//! Apps that want the focus for a window, or the attention of the user.
//!
//! An app gets the focus only if the user just did something in the app that asks. An example is a
//! click on a link in a terminal, which opens the browser. In all other cases the window only gets a
//! mark. A terminal asks in this way when a program in it rings the bell.

use std::time::Duration;

use smithay::desktop::Window;
use smithay::input::Seat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};

use super::layer::root_of;
use super::{State, control};

/// An app can take some time to start before it uses the token.
const TOKEN_TIME: Duration = Duration::from_secs(10);

/// The token comes from an input of the user.
struct FromUser;

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.activation
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let tokens = &mut self.protocols.activation;
        tokens.retain_tokens(|_, data| data.timestamp.elapsed() < TOKEN_TIME);
        if self.is_from_user(&data) {
            data.user_data.insert_if_missing(|| FromUser);
        }
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.protocols.activation.remove_token(&token);
        let root = root_of(&surface);
        // The screen of an agent has no bar, and it shows one window.
        if data.timestamp.elapsed() >= TOKEN_TIME || self.agent_of(&root).is_some() {
            return;
        }
        let Some(window) = self.window(&root) else {
            return;
        };
        if data.user_data.get::<FromUser>().is_some() && !self.is_locked() {
            self.focus(&window);
        } else if !self.has_keyboard(&window) {
            control::set_urgent(&window, self.now());
        }
        self.update_windows();
    }
}

impl State {
    /// Whether the user used this app since it got the keyboard.
    fn is_from_user(&self, data: &XdgActivationTokenData) -> bool {
        let Some((serial, seat)) = &data.serial else {
            return false;
        };
        let Some(seat) = Seat::<Self>::from_resource(seat) else {
            return false;
        };
        if !self.people.iter().any(|person| person.seat == seat) {
            return false;
        }
        // A click also gives the keyboard to the app.
        let enter = seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.last_enter());
        enter.is_some_and(|enter| serial.is_no_older_than(&enter))
    }

    fn has_keyboard(&self, window: &Window) -> bool {
        let surface = window.toplevel().map(|toplevel| toplevel.wl_surface());
        self.people.iter().any(|person| {
            let keyboard = person.seat.get_keyboard();
            keyboard
                .and_then(|keyboard| keyboard.current_focus())
                .as_ref()
                == surface
        })
    }

    fn focus(&mut self, window: &Window) {
        let now = self.now();
        let mut screens = self.screens.iter_mut();
        let screen = screens.position(|screen| screen.monitor.show_window(window, now));
        if let Some(screen) = screen {
            self.go_to_screen(screen);
        }
    }

    /// Goes to the window that waits for the longest time.
    pub fn focus_urgent(&mut self) -> bool {
        let screens = self.screens.iter();
        let windows = screens.flat_map(|screen| screen.monitor.windows());
        let waiting =
            windows.filter_map(|(window, _)| Some((control::urgent_since(window)?, window)));
        let Some((_, window)) = waiting.min_by_key(|(since, _)| *since) else {
            return false;
        };
        let window = window.clone();
        self.focus(&window);
        self.update_windows();
        true
    }
}

smithay::delegate_xdg_activation!(State);
