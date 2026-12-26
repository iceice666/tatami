//! The lock screen. A different program draws it, and asks for the password.
//!
//! The compositor shows nothing else until this program unlocks the session, also if the program
//! crashes. The steps are the same as in niri 26.04. Copyright: Ivan Molodetskikh and the niri
//! contributors, GPL-3.0-or-later.

use std::time::Duration;

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};

use super::{Screen, State, send_scale};

/// The lock starts after this time, also if the program did not draw yet.
const DEADLINE: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub enum Lock {
    #[default]
    Open,
    /// The program draws its first picture.
    Waiting {
        locker: SessionLocker,
        deadline: Option<RegistrationToken>,
    },
    /// Not all screens hide the windows yet.
    Closing(SessionLocker),
    /// No program is there yet if the compositor started with hidden windows.
    Closed(Option<ExtSessionLockV1>),
}

fn has_content(surface: &LockSurface) -> bool {
    let surface = surface.wl_surface();
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or_default()
}

/// Tells the program the size of the screen.
fn configure(screen: &Screen, surface: &LockSurface) {
    let size = screen.size().to_i32_round::<i32>();
    surface.with_pending_state(|state| {
        state.size = Some((size.w.max(0) as u32, size.h.max(0) as u32).into());
    });
    let root = surface.wl_surface();
    with_states(root, |data| send_scale(&screen.output, root, data));
    surface.send_configure();
}

impl State {
    /// Whether the windows are hidden, and get no input.
    pub fn is_locked(&self) -> bool {
        matches!(self.lock, Lock::Closing(_) | Lock::Closed(_))
    }

    /// The surface that gets the keyboard while the session is locked.
    pub fn lock_with_keyboard(&self, person: usize) -> Option<WlSurface> {
        let own = self.screens[self.people[person].screen].lock.as_ref();
        let mut others = self
            .screens
            .iter()
            .filter_map(|screen| screen.lock.as_ref());
        let surface = own.or_else(|| others.next())?;
        surface.alive().then(|| surface.wl_surface().clone())
    }

    /// The program drew something, or a screen went away.
    pub fn continue_lock(&mut self) {
        let is_ready = |screen: &Screen| screen.lock.as_ref().is_some_and(has_content);
        let mut screens = self.screens.iter().filter(|screen| screen.is_connected);
        if matches!(self.lock, Lock::Waiting { .. }) && screens.all(is_ready) {
            self.close_session();
        }
    }

    /// Hides everything except the lock screen.
    fn close_session(&mut self) {
        let locker = match std::mem::take(&mut self.lock) {
            Lock::Waiting { locker, deadline } => {
                if let Some(deadline) = deadline {
                    self.events.remove(deadline);
                }
                locker
            }
            other => {
                self.lock = other;
                return;
            }
        };
        self.stop_repeat();
        self.stop_drag(false);
        for person in 0..self.people.len() {
            self.end_gesture(person);
            self.people[person].press = None;
            self.people[person].layer = None;
        }
        self.close_menus();
        // The input method must not get the keys of the password from an old text field.
        let keyboards = self.people.iter();
        let keyboards: Vec<_> = keyboards
            .filter_map(|person| person.seat.get_keyboard())
            .collect();
        for keyboard in keyboards {
            keyboard.unset_grab(self);
        }
        self.show_overview(false);
        self.cursor.set(CursorImageStatus::default_named());
        self.lock = Lock::Closing(locker);
        self.update_windows();
        self.update_pointer(0);
    }

    /// Tells the program that the session is locked, after all screens hide the windows.
    pub fn confirm_lock(&mut self) {
        let is_hidden = !self.backend.is_visible()
            || self
                .screens
                .iter()
                .all(|screen| screen.shows_lock || !screen.is_connected);
        if !matches!(self.lock, Lock::Closing(_)) || !is_hidden {
            return;
        }
        if let Lock::Closing(locker) = std::mem::take(&mut self.lock) {
            self.lock = Lock::Closed(Some(locker.ext_session_lock().clone()));
            locker.lock();
            tracing::info!("the session is locked");
        }
    }

    /// The program stopped, or it does not need this surface. Without a new picture, the screen
    /// continues to show the old one, and the program looks alive.
    pub fn remove_lock_surface(&mut self, surface: &WlSurface) {
        let mut screens = self.screens.iter_mut();
        let has_surface = |screen: &&mut Screen| {
            let lock = screen.lock.as_ref();
            lock.is_some_and(|lock| lock.wl_surface() == surface)
        };
        if let Some(screen) = screens.find(has_surface) {
            screen.lock = None;
            self.update_windows();
        }
    }

    /// Tells the program about the new sizes of the screens.
    pub fn arrange_locks(&self) {
        for screen in &self.screens {
            if let Some(surface) = screen.lock.as_ref().filter(|surface| surface.alive()) {
                configure(screen, surface);
            }
        }
    }
}

impl SessionLockHandler for State {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock
    }

    /// The program gets a refusal if this function drops `locker`.
    fn lock(&mut self, locker: SessionLocker) {
        match &self.lock {
            Lock::Open => {}
            Lock::Closed(lock) if !lock.as_ref().is_some_and(Resource::is_alive) => {
                // The last program crashed, or this is the first login screen. The windows are hidden already.
                tracing::info!("a new program shows the lock screen");
                self.lock = Lock::Closed(Some(locker.ext_session_lock().clone()));
                locker.lock();
                return;
            }
            _ => {
                tracing::info!("the session is locked already");
                return;
            }
        }
        let timer = Timer::from_duration(DEADLINE);
        let deadline = self.events.insert_source(timer, |_, (), state| {
            // The timer ends itself.
            if let Lock::Waiting { deadline, .. } = &mut state.lock {
                *deadline = None;
            }
            state.close_session();
            TimeoutAction::Drop
        });
        let deadline = deadline.inspect_err(|error| tracing::warn!("cannot wait: {error}"));
        let deadline = deadline.ok();
        let must_wait = deadline.is_some();
        self.lock = Lock::Waiting { locker, deadline };
        if !must_wait {
            self.close_session();
        }
    }

    fn unlock(&mut self) {
        // The login screen ends, and the compositor ends after it. Nothing else can appear.
        if self.login.is_some() {
            return;
        }
        tracing::info!("the session is open");
        if let Lock::Waiting {
            deadline: Some(deadline),
            ..
        } = std::mem::take(&mut self.lock)
        {
            self.events.remove(deadline);
        }
        for screen in &mut self.screens {
            screen.lock = None;
        }
        self.update_windows();
        self.update_pointer(0);
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let lock = match &self.lock {
            Lock::Open | Lock::Closed(None) => return,
            Lock::Waiting { locker, .. } | Lock::Closing(locker) => locker.ext_session_lock(),
            Lock::Closed(Some(lock)) => lock,
        };
        if lock.client() != surface.wl_surface().client() {
            return;
        }
        let output = Output::from_resource(&output);
        let mut screens = self.screens.iter_mut();
        let screen = screens.find(|screen| Some(&screen.output) == output.as_ref());
        // The user can remove the display at the same time.
        if let Some(screen) = screen {
            configure(screen, &surface);
            screen.lock = Some(surface);
            if self.is_locked() {
                self.update_windows();
                self.update_pointer(0);
            }
        }
    }
}

smithay::delegate_session_lock!(State);
