//! The compositor of the login screen. The screens are hidden from the start, and only the login
//! screen can show something.

use std::time::Duration;

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use super::{RESTART_DELAY, Role, State};

/// The screens go off after this time without input.
const SCREEN_TIME: Duration = Duration::from_mins(10);

#[derive(Default)]
pub struct Login {
    screens_off: Option<RegistrationToken>,
}

impl Login {
    pub fn new(role: Role) -> Option<Self> {
        (role == Role::Login).then(Self::default)
    }
}

impl State {
    /// Starts the login screen again until it ends without an error. The compositor then stops, and
    /// greetd starts the session.
    pub fn start_login(&mut self) {
        self.watch_login_input();
        let Some((program, arguments)) = self.command.split_first() else {
            return;
        };
        let mut command = self.process(program);
        command.args(arguments);
        let signal = self.signal.clone();
        std::thread::spawn(move || {
            loop {
                match command.status() {
                    Ok(status) if status.success() => break,
                    Ok(status) => tracing::warn!("the login screen stopped: {status}"),
                    Err(error) => tracing::warn!("cannot start the login screen: {error}"),
                }
                std::thread::sleep(RESTART_DELAY);
            }
            signal.stop();
            signal.wakeup();
        });
    }

    /// The user did something, so the time until the screens go off starts again.
    pub fn watch_login_input(&mut self) {
        let Some(login) = &mut self.login else {
            return;
        };
        if let Some(old) = login.screens_off.take() {
            self.events.remove(old);
        }
        let timer = Timer::from_duration(SCREEN_TIME);
        let timer = self.events.insert_source(timer, |_, (), state| {
            state.turn_off_screens();
            // The timer ends itself.
            if let Some(login) = &mut state.login {
                login.screens_off = None;
            }
            TimeoutAction::Drop
        });
        match timer {
            Ok(timer) => login.screens_off = Some(timer),
            Err(error) => tracing::warn!("the screens stay on: {error}"),
        }
    }
}
