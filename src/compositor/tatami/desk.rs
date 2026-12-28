//! Tests of the complete compositor, with real Wayland clients.
//!
//! The displays have no hardware, but the compositor draws each picture, and the tests read its
//! pixels. The apps are in the same thread, so the tests control the order of all steps. They need
//! `XDG_RUNTIME_DIR` for the sockets, and OpenGL ES. Without a GPU, Mesa uses the processor.

mod app;

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use smithay::backend::input::{
    Device, DeviceCapability, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
    UnusedEvent,
};
use smithay::input::keyboard::Keycode;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::Display;
use tokio::sync::mpsc::UnboundedReceiver;

use self::app::{App, Color, LockState};
use super::agent::Task;
use super::headless::Headless;
use super::{Backend, Client, Role, State, bus};
use crate::compositor::remote::{AgentScreen, Reply};

/// A slow computer needs more time, but a step that takes longer never ends.
const TIMEOUT: Duration = Duration::from_secs(20);

const LAPTOP: &str = "eDP-1";
const EXTERNAL: &str = "DP-1";
const SIZE: (i32, i32) = (1000, 600);

const RED: Color = [255, 0, 0];
const GREEN: Color = [0, 255, 0];
const BLUE: Color = [0, 0, 255];
const YELLOW: Color = [255, 255, 0];

/// The codes of the keys in Linux.
const KEY_Q: u32 = 16;
const KEY_A: u32 = 30;
const KEY_SUPER: u32 = 125;
/// XKB uses larger numbers for the same keys.
const XKB_OFFSET: u32 = 8;

/// The index of an app in `Desk::apps`.
type AppId = usize;

/// A running compositor and its apps.
struct Desk {
    state: State,
    events: EventLoop<'static, State>,
    /// `None` is an app that crashed.
    apps: Vec<Option<App>>,
    /// The bus does not run in the tests, but the compositor sends its messages.
    _notices: UnboundedReceiver<bus::Notice>,
}

impl Desk {
    fn new() -> Self {
        let events = EventLoop::try_new().unwrap();
        let headless = Headless::open().expect("the tests need OpenGL ES, for example from Mesa");
        let backend = Backend::Headless(Box::new(headless));
        let display = Display::new().unwrap();
        let state = State::new(&events, display, backend, Vec::new(), Role::Desktop);
        let (mut state, notices) = state.expect("the tests need XDG_RUNTIME_DIR");
        state.connect_display(LAPTOP, SIZE);
        Self {
            state,
            events,
            apps: Vec::new(),
            _notices: notices,
        }
    }

    /// Does one step of the compositor, and one of each app.
    fn step(&mut self) {
        for app in self.apps.iter_mut().flatten() {
            app.work();
        }
        let wait = Some(Duration::from_millis(1));
        self.events.dispatch(wait, &mut self.state).unwrap();
        self.state.refresh();
        for app in self.apps.iter_mut().flatten() {
            app.work();
        }
    }

    fn wait(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + TIMEOUT;
        while !is_done(self) {
            assert!(Instant::now() < end, "this did not happen: {what}");
            self.step();
        }
    }

    /// Waits until all apps and the compositor know everything, and nothing moves.
    fn settle(&mut self) {
        // An answer of an app can cause one more event, for example a new size.
        for _ in 0..3 {
            let answers = self.apps.iter().map(|app| {
                let app = app.as_ref().filter(|app| !app.seen.is_disconnected)?;
                app.ask();
                Some(app.seen.answers + 1)
            });
            let answers: Vec<_> = answers.collect();
            self.wait("the apps and the compositor are ready", |desk| {
                let mut apps = desk.apps.iter().zip(&answers);
                let is_ready = apps.all(|(app, wanted)| {
                    let seen = app.as_ref().map(|app| &app.seen);
                    wanted.is_none_or(|wanted| {
                        seen.is_some_and(|seen| seen.is_disconnected || seen.answers >= wanted)
                    })
                });
                is_ready && !desk.state.needs_frame()
            });
        }
    }

    fn add(&mut self, app: App) -> AppId {
        self.apps.push(Some(app));
        self.settle();
        self.apps.len() - 1
    }

    /// Starts an app of the user.
    fn start(&mut self) -> AppId {
        let (own, other) = UnixStream::pair().unwrap();
        let client = Arc::new(Client::default());
        self.state.display.insert_client(own, client).unwrap();
        self.add(App::new(other))
    }

    /// Starts an app with one window.
    fn start_window(&mut self, title: &str, color: Color) -> AppId {
        let app = self.start();
        self.app(app).open_window(title, color);
        self.settle();
        app
    }

    fn app(&mut self, app: AppId) -> &mut App {
        self.apps[app].as_mut().expect("the app runs")
    }

    /// The app ends without a request. The compositor sees the same when an app crashes.
    fn crash(&mut self, app: AppId) {
        self.apps[app] = None;
        // The compositor learns this from the closed connection.
        for _ in 0..3 {
            self.step();
        }
        self.settle();
    }

    /// The titles of the windows on each screen, from the left to the right.
    fn windows(&self) -> Vec<Vec<String>> {
        let titles = |screen: &super::Screen| {
            let windows = screen.monitor.windows();
            let titles = windows.map(|(window, _)| super::control::names(window).1);
            titles.map(Option::unwrap_or_default).collect()
        };
        self.state.screens.iter().map(titles).collect()
    }

    /// Whether this color is on the display.
    fn shows(&mut self, display: &str, color: Color) -> bool {
        let points = (0..SIZE.1 as u32).step_by(20);
        let mut points = points.flat_map(|y| (0..SIZE.0 as u32).step_by(20).map(move |x| (x, y)));
        points.any(|point| self.state.color_at(display, point) == color)
    }

    fn key(&mut self, code: u32, state: KeyState) {
        let time = self.state.now().as_micros() as u64;
        let event = InputEvent::<Keyboard>::Keyboard {
            event: KeyPress { code, state, time },
        };
        self.state.note_input(&event);
        self.state.input(0, event);
    }

    /// Presses these keys together, and releases them.
    fn press(&mut self, codes: &[u32]) {
        for code in codes {
            self.key(*code, KeyState::Pressed);
        }
        for code in codes.iter().rev() {
            self.key(*code, KeyState::Released);
        }
        self.settle();
    }

    /// Locks the session with a new program that covers all displays.
    fn lock(&mut self, displays: &[&str], color: Color) -> (AppId, app::Lock) {
        let app = self.start();
        let lock = self.app(app).lock();
        for display in displays {
            self.app(app).cover(&lock, display, color);
        }
        self.wait("the compositor answers the lock screen", |desk| {
            desk.app(app).seen.lock != LockState::Unknown
        });
        self.settle();
        (app, lock)
    }
}

/// A keyboard for the tests.
#[derive(Debug)]
struct Keyboard;

#[derive(Debug, PartialEq, Eq, Hash)]
struct NoDevice;

#[derive(Debug)]
struct KeyPress {
    code: u32,
    state: KeyState,
    /// In microseconds.
    time: u64,
}

impl Device for NoDevice {
    fn id(&self) -> String {
        "test".into()
    }

    fn name(&self) -> String {
        "test".into()
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        capability == DeviceCapability::Keyboard
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

impl Event<Keyboard> for KeyPress {
    fn time(&self) -> u64 {
        self.time
    }

    fn device(&self) -> NoDevice {
        NoDevice
    }
}

impl KeyboardKeyEvent<Keyboard> for KeyPress {
    fn key_code(&self) -> Keycode {
        (self.code + XKB_OFFSET).into()
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        1
    }
}

impl InputBackend for Keyboard {
    type Device = NoDevice;
    type KeyboardKeyEvent = KeyPress;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = ();
}

#[test]
fn a_window_opens_and_closes() {
    let mut desk = Desk::new();
    let one = desk.start_window("one", RED);
    assert_eq!(desk.windows(), [["one"]]);
    assert!(desk.shows(LAPTOP, RED));
    assert!(desk.app(one).has_focus(0));
    assert_eq!(desk.app(one).seen.surfaces[0].outputs, [LAPTOP]);

    let two = desk.start_window("two", GREEN);
    assert_eq!(desk.windows(), [["one", "two"]]);
    assert!(desk.shows(LAPTOP, RED) && desk.shows(LAPTOP, GREEN));
    assert!(!desk.app(one).has_focus(0) && desk.app(two).has_focus(0));

    desk.press(&[KEY_A]);
    assert_eq!(desk.app(two).seen.keys, [KEY_A]);
    desk.press(&[KEY_SUPER, KEY_Q]);
    assert!(desk.app(two).seen.surfaces[0].must_close);
    assert!(!desk.app(one).seen.surfaces[0].must_close);
    // The app does not get the key that Tatami used.
    assert_eq!(desk.app(two).seen.keys, [KEY_A, KEY_SUPER]);
    assert!(desk.app(one).seen.keys.is_empty());
}

#[test]
fn the_next_window_gets_the_focus_after_a_crash() {
    let mut desk = Desk::new();
    let one = desk.start_window("one", RED);
    let two = desk.start_window("two", GREEN);
    desk.crash(two);
    assert_eq!(desk.windows(), [["one"]]);
    assert!(desk.app(one).has_focus(0));
    assert!(desk.shows(LAPTOP, RED) && !desk.shows(LAPTOP, GREEN));
}

#[test]
fn a_crash_of_the_bar_gives_its_space_back() {
    let mut desk = Desk::new();
    let app = desk.start_window("one", RED);
    let height = |desk: &mut Desk| desk.app(app).seen.surfaces[0].size.unwrap().1;
    let full = height(&mut desk);
    let bar = desk.start();
    desk.app(bar).open_bar(40, BLUE);
    desk.settle();
    assert_eq!(height(&mut desk), full - 40);
    assert_eq!(desk.state.color_at(LAPTOP, (500, 20)), BLUE);
    desk.crash(bar);
    assert_eq!(height(&mut desk), full);
    assert!(!desk.shows(LAPTOP, BLUE));
    assert!(desk.app(app).has_focus(0));
}

#[test]
fn the_lock_screen_hides_the_windows() {
    let mut desk = Desk::new();
    let window = desk.start_window("one", RED);
    let app = desk.start();
    let lock = desk.app(app).lock();
    desk.app(app).cover(&lock, LAPTOP, BLUE);
    desk.wait("the session is locked", |desk| {
        desk.app(app).seen.lock == LockState::Locked
    });
    desk.settle();
    assert_eq!(desk.state.color_at(LAPTOP, (500, 300)), BLUE);
    assert!(desk.app(app).has_focus(0) && !desk.app(window).has_focus(0));

    desk.press(&[KEY_A]);
    desk.press(&[KEY_SUPER, KEY_Q]);
    assert!(desk.app(window).seen.keys.is_empty());
    assert!(!desk.app(window).seen.surfaces[0].must_close);
    assert!(desk.app(app).seen.keys.contains(&KEY_A));

    // A window that opens now is also hidden.
    let late = desk.start_window("late", GREEN);
    assert!(!desk.shows(LAPTOP, GREEN) && !desk.app(late).has_focus(0));

    lock.unlock_and_destroy();
    desk.settle();
    assert!(desk.shows(LAPTOP, RED) && desk.shows(LAPTOP, GREEN));
    assert!(!desk.app(app).has_focus(0));
}

#[test]
fn the_session_is_not_locked_while_a_display_shows_a_window() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    let app = desk.start();
    desk.state.set_busy(true);
    let lock = desk.app(app).lock();
    desk.app(app).cover(&lock, LAPTOP, BLUE);
    desk.wait("the windows are hidden", |desk| desk.state.is_locked());
    for _ in 0..20 {
        desk.step();
    }
    // The computer can sleep after this answer, so it must not come too early.
    assert!(desk.shows(LAPTOP, RED));
    assert_eq!(desk.app(app).seen.lock, LockState::Unknown);
    desk.state.set_busy(false);
    desk.settle();
    assert_eq!(desk.app(app).seen.lock, LockState::Locked);
    assert!(!desk.shows(LAPTOP, RED));
}

#[test]
fn a_crash_of_the_lock_screen_does_not_open_the_session() {
    let mut desk = Desk::new();
    let window = desk.start_window("one", RED);
    let (app, _lock) = desk.lock(&[LAPTOP], BLUE);
    assert_eq!(desk.app(app).seen.lock, LockState::Locked);
    desk.crash(app);
    assert!(desk.state.is_locked());
    // The dark red says that the lock screen is not there.
    let [red, green, blue] = desk.state.color_at(LAPTOP, (500, 300));
    assert!((60..100).contains(&red) && green < 40 && blue < 40);
    assert!(!desk.shows(LAPTOP, RED) && !desk.shows(LAPTOP, BLUE));
    desk.press(&[KEY_A]);
    assert!(desk.app(window).seen.keys.is_empty() && !desk.app(window).has_focus(0));

    // The next program can open the session.
    let (next, lock) = desk.lock(&[LAPTOP], YELLOW);
    assert_eq!(desk.app(next).seen.lock, LockState::Locked);
    assert_eq!(desk.state.color_at(LAPTOP, (500, 300)), YELLOW);
    lock.unlock_and_destroy();
    desk.settle();
    assert!(!desk.state.is_locked());
    assert!(desk.shows(LAPTOP, RED) && desk.app(window).has_focus(0));
}

#[test]
fn a_second_lock_screen_cannot_open_the_session() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    let (first, _lock) = desk.lock(&[LAPTOP], BLUE);
    let (second, lock) = desk.lock(&[], YELLOW);
    assert_eq!(desk.app(second).seen.lock, LockState::Finished);
    lock.destroy();
    desk.settle();
    desk.crash(second);
    assert!(desk.state.is_locked());
    assert_eq!(desk.state.color_at(LAPTOP, (500, 300)), BLUE);
    assert!(desk.app(first).has_focus(0));
}

#[test]
fn a_lock_program_that_draws_nothing_still_locks() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    let (app, _lock) = desk.lock(&[], BLUE);
    assert_eq!(desk.app(app).seen.lock, LockState::Locked);
    assert!(desk.state.is_locked() && !desk.shows(LAPTOP, RED));
}

#[test]
fn the_windows_of_a_removed_display_stay() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    desk.state.connect_display(EXTERNAL, (800, 500));
    desk.state.go_to_screen(1);
    let two = desk.start_window("two", GREEN);
    assert_eq!(desk.windows(), [["one"], ["two"]]);
    assert_eq!(desk.app(two).seen.surfaces[0].outputs, [EXTERNAL]);
    let small = desk.app(two).seen.surfaces[0].size.unwrap();

    desk.state.disconnect_display(EXTERNAL);
    desk.settle();
    assert_eq!(desk.windows(), [["one", "two"]]);
    let large = desk.app(two).seen.surfaces[0].size.unwrap();
    assert!(large.0 > small.0 && large.1 > small.1);

    // The same display gets its window again.
    desk.state.connect_display(EXTERNAL, (800, 500));
    desk.settle();
    assert_eq!(desk.windows(), [["one"], ["two"]]);
    assert_eq!(desk.app(two).seen.surfaces[0].size, Some(small));
}

#[test]
fn the_windows_stay_without_a_display() {
    let mut desk = Desk::new();
    let app = desk.start_window("one", RED);
    desk.state.disconnect_display(LAPTOP);
    desk.settle();
    assert_eq!(desk.windows(), [["one"]]);
    // An app can also start in this time.
    desk.start_window("two", GREEN);
    desk.state.connect_display(LAPTOP, SIZE);
    desk.settle();
    assert_eq!(desk.windows(), [["one", "two"]]);
    assert!(desk.shows(LAPTOP, RED) && desk.shows(LAPTOP, GREEN));
    assert!(!desk.app(app).seen.is_disconnected);
}

#[test]
fn a_new_display_shows_no_window_while_the_session_is_locked() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    let (app, lock) = desk.lock(&[LAPTOP], BLUE);
    desk.state.connect_display(EXTERNAL, SIZE);
    desk.settle();
    assert!(desk.state.is_locked() && !desk.shows(EXTERNAL, RED));
    desk.app(app).cover(&lock, EXTERNAL, YELLOW);
    desk.settle();
    assert_eq!(desk.state.color_at(EXTERNAL, (500, 300)), YELLOW);

    // The other lock screen gets the keyboard.
    desk.state.disconnect_display(LAPTOP);
    desk.settle();
    assert!(desk.state.is_locked() && desk.app(app).has_focus(1));
    assert_eq!(desk.state.color_at(EXTERNAL, (500, 300)), YELLOW);
    lock.unlock_and_destroy();
    desk.settle();
    assert!(desk.shows(EXTERNAL, RED));
}

#[test]
fn a_display_that_goes_away_does_not_stop_the_lock() {
    let mut desk = Desk::new();
    desk.start_window("one", RED);
    desk.state.connect_display(EXTERNAL, SIZE);
    desk.settle();
    let app = desk.start();
    let lock = desk.app(app).lock();
    // The program did not draw on the second display yet.
    desk.app(app).cover(&lock, LAPTOP, BLUE);
    desk.settle();
    desk.state.disconnect_display(EXTERNAL);
    desk.wait("the session is locked", |desk| {
        desk.app(app).seen.lock == LockState::Locked
    });
    desk.settle();
    assert_eq!(desk.state.color_at(LAPTOP, (500, 300)), BLUE);
}

#[test]
fn the_end_of_an_agent_does_not_change_the_apps_of_the_user() {
    let mut desk = Desk::new();
    let user = desk.start_window("user", RED);
    let globals = desk.app(user).seen.globals.clone();

    let id = 7;
    let (sender, answers) = mpsc::channel();
    let (stream, _agent) = UnixStream::pair().unwrap();
    let start = Task::Start("helper".into(), stream);
    desk.state.run_task(id, start, sender);
    let screen: Reply<AgentScreen> = serde_json::from_str(&answers.recv().unwrap()).unwrap();
    let directory = std::env::var_os("XDG_RUNTIME_DIR").unwrap();
    let socket = Path::new(&directory).join(screen.unwrap().socket);
    let stream = UnixStream::connect(socket).unwrap();
    let own = desk.add(App::new(stream));
    desk.app(own).open_window("agent", GREEN);
    // The screen of the agent has its own timer for the frames.
    desk.wait("the agent sees its window", |desk| {
        desk.app(own).seen.surfaces[0].outputs == ["agent-7"]
    });
    desk.settle();

    // The app of the agent sees one seat and one output. The user keeps the keyboard.
    assert_eq!(desk.app(own).count("wl_seat"), 1);
    assert!(!desk.app(own).has("zwlr_layer_shell_v1"));
    assert!(!desk.app(own).has("ext_session_lock_manager_v1"));
    assert_eq!(desk.windows(), [["user"]]);
    assert!(desk.app(user).has_focus(0) && desk.app(own).has_focus(0));
    desk.press(&[KEY_A]);
    assert_eq!(desk.app(user).seen.keys, [KEY_A]);
    assert!(desk.app(own).seen.keys.is_empty());

    let (sender, answers) = mpsc::channel();
    desk.state.run_task(id, Task::Stop, sender);
    desk.settle();
    assert!(desk.app(own).seen.surfaces[0].must_close);
    // This app does not close its window, so the compositor ends the connection. The Wayland library
    // does this together with the next request of an app.
    desk.wait("the agent stopped", |_| answers.try_recv().is_ok());
    desk.settle();
    assert!(desk.app(own).seen.is_disconnected);
    assert!(desk.state.agents.is_empty());
    // `xwayland-satellite` stops if a global goes away that it did not see.
    assert_eq!(desk.app(user).seen.removed, Vec::<u32>::new());
    assert_eq!(desk.app(user).seen.globals, globals);
    assert!(!desk.app(user).seen.is_disconnected);
    assert!(desk.app(user).has_focus(0) && desk.shows(LAPTOP, RED));
}
