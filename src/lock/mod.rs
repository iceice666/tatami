//! The lock screen and the login screen. Both are the same picture with a password field. The code
//! comes from the older lock screen `reimu_on_starlit_water`.
//!
//! The compositor hides the windows and keeps them hidden if this program crashes. This program only
//! draws the screen and checks the password.

mod effects;
mod greetd;
mod pam;
mod sessions;
mod style;
mod view;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Datelike, Local, Weekday};
use iced::keyboard::key::Named;
use iced::widget::image::Handle;
use iced::widget::operation::focus;
use iced::{Event, Size, Subscription, Task, keyboard, mouse, window};
use iced_exwlshell::actions::{ExWlShellCustomAction, ExWlShellCustomActionWithId};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::shell::{self, ShellEvent};

use self::pam::Pam;
use self::sessions::Choices;
use crate::compositor::tatami::{self, Role};

const BACKGROUND: &[u8] = include_bytes!("background.jpg");
const PASSWORD: &str = "password";
/// The clock comes back after this time without input.
const IDLE_AFTER: Duration = Duration::from_secs(8);
const FRAME: Duration = Duration::from_millis(33);
const SPINNER_FRAME: Duration = Duration::from_millis(16);
/// The time until the compositor must confirm that the session is locked.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const PREVIEW_DELAY: Duration = Duration::from_millis(900);

pub const WRONG: &str = "Invalid password. Try again.";

/// Whether the system has the rules for the password.
pub fn is_available() -> bool {
    pam::is_configured()
}

/// Locks the session. Returns after the user unlocks it.
pub fn lock(report: bool) -> Result<()> {
    // Without this file, PAM refuses each password, and the session stays locked.
    ensure!(
        pam::is_configured(),
        "{} does not exist, so nobody could unlock the session",
        pam::FILE
    );
    run(Door::Session(Arc::new(Pam::new())), None, report)
}

/// Locks the session in a second process. Returns after the session is locked.
pub fn lock_in_background() -> Result<()> {
    let program = std::env::current_exe()?;
    let mut child = Command::new(program)
        .args(["lock", "--report"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Ctrl+C in the terminal must not stop it.
        .process_group(0)
        .spawn()
        .context("cannot start the lock screen")?;
    let output = child.stdout.take().context("no output")?;
    let (sender, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(output).read_line(&mut line);
        let _ = sender.send(!line.is_empty());
    });
    match answer.recv_timeout(LOCK_TIMEOUT) {
        Ok(true) => Ok(()),
        Ok(false) => bail!("the lock screen stopped: {}", child.wait()?),
        Err(_) => bail!("the compositor did not confirm the lock"),
    }
}

/// Runs the login screen in its own compositor. greetd starts this.
pub fn login(directories: &[PathBuf]) -> Result<()> {
    let program = std::env::current_exe()?;
    let program = program.into_os_string().into_string();
    let program = program.map_err(|path| anyhow!("{path:?} is not correct UTF-8"))?;
    let mut command = vec![program, "login".into(), "--screen".into()];
    for directory in directories {
        command.push("--sessions".into());
        command.push(directory.display().to_string());
    }
    tatami::run(command, Role::Login)
}

/// Draws the login screen. The compositor of the login screen starts this.
pub fn login_screen(directories: &[PathBuf]) -> Result<()> {
    ensure!(
        std::env::var_os(greetd::SOCKET_ENV).is_some(),
        "only greetd can start the login screen"
    );
    run(Door::Login, Some(Choices::load(directories)), false)
}

/// Shows the lock screen or the login screen in a window. It accepts each password.
pub fn preview(login: Option<&[PathBuf]>) -> Result<()> {
    let choices = login.map(Choices::load);
    iced::application(
        move || LockScreen::new(Door::Preview, choices.clone(), None),
        LockScreen::update,
        LockScreen::preview_view,
    )
    .title("Tatami preview")
    .window(window::Settings {
        size: Size::new(1280.0, 720.0),
        ..window::Settings::default()
    })
    .subscription(LockScreen::subscription)
    .run()?;
    Ok(())
}

fn run(door: Door, choices: Option<Choices>, report: bool) -> Result<()> {
    let (shell_broadcast, compositor) = shell::channel();
    let is_done = Arc::new(AtomicBool::new(false));
    let compositor = Compositor {
        events: compositor,
        is_done: is_done.clone(),
        report,
    };
    iced_exwlshell::daemon(
        move || {
            let screen = LockScreen::new(door.clone(), choices.clone(), Some(compositor.clone()));
            (screen, Task::done(Message::Lock))
        },
        "tatami-lock",
        LockScreen::update,
        LockScreen::view,
    )
    .wl_settings(ExWlSettings {
        layer_settings: LayerShellSettings {
            start_mode: StartMode::Background,
            ..Default::default()
        },
        shell_broadcast,
        ..Default::default()
    })
    .subscription(LockScreen::subscription)
    .run()?;
    ensure!(
        is_done.load(Ordering::Relaxed),
        "the lock screen stopped too early"
    );
    Ok(())
}

/// What the password opens.
#[derive(Clone)]
enum Door {
    Session(Arc<Pam>),
    Login,
    Preview,
}

impl Door {
    /// Checks the password. This can take a long time, for example until a finger is on the sensor.
    fn open(&self, attempt: Attempt, notes: &Notes) -> Result<(), String> {
        match self {
            Door::Session(pam) => pam.check(&attempt.user, attempt.password),
            Door::Login => {
                let session = attempt.session.ok_or("No session is installed.")?;
                greetd::log_in(&attempt.user, attempt.password, &session, notes)?;
                sessions::save(&attempt.user, &session);
                Ok(())
            }
            Door::Preview => {
                std::thread::sleep(PREVIEW_DELAY);
                Ok(())
            }
        }
    }
}

struct Attempt {
    user: String,
    password: String,
    session: Option<sessions::Session>,
}

/// The messages from the login system while it checks the password.
#[derive(Clone, Default)]
struct Notes(Arc<Mutex<Option<String>>>);

impl Notes {
    fn show(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            *last = Some(text.to_owned());
        }
    }

    fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The connection to the compositor that hides the windows.
#[derive(Clone)]
struct Compositor {
    events: shell::ShellReceiver,
    /// Whether the program can stop.
    is_done: Arc<AtomicBool>,
    /// Whether a different process waits for a line on the standard output.
    report: bool,
}

impl Compositor {
    fn confirm(&self) {
        if self.report {
            let mut output = std::io::stdout();
            let _ = writeln!(output, "locked").and_then(|()| output.flush());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Shows the clock.
    Idle,
    Typing,
    Checking {
        since: Instant,
    },
}

#[derive(Debug, Clone)]
enum Message {
    Lock,
    Compositor(ShellEvent),
    Input(Event),
    Tick(Instant),
    Password(String),
    Submit,
    Checked(Result<(), String>),
    NextUser,
    NextSession,
    Restart,
    ShutDown,
    PowerFailed(String),
}

impl TryFrom<Message> for ExWlShellCustomActionWithId {
    type Error = Message;

    fn try_from(message: Message) -> Result<Self, Message> {
        match message {
            Message::Lock => Ok(Self(None, ExWlShellCustomAction::Lock)),
            other => Err(other),
        }
    }
}

struct LockScreen {
    door: Door,
    /// The users and the sessions. Only the login screen has them.
    choices: Option<Choices>,
    compositor: Option<Compositor>,
    preview: window::Id,
    /// The renderer reads the picture again for each new handle.
    background: Handle,
    start: Instant,
    mode: Mode,
    password: String,
    last_input: Instant,
    has_failed: bool,
    status: String,
    notes: Notes,
    date: String,
    time: String,
}

impl LockScreen {
    fn new(door: Door, choices: Option<Choices>, compositor: Option<Compositor>) -> Self {
        let now = Instant::now();
        let notes = match &door {
            Door::Session(pam) => pam.notes(),
            _ => Notes::default(),
        };
        let mut screen = Self {
            door,
            choices,
            compositor,
            preview: window::Id::unique(),
            background: Handle::from_bytes(BACKGROUND),
            start: now,
            mode: Mode::Idle,
            password: String::new(),
            last_input: now,
            has_failed: false,
            status: String::new(),
            notes,
            date: String::new(),
            time: String::new(),
        };
        screen.set_clock(Local::now());
        screen
    }

    fn set_clock(&mut self, now: DateTime<Local>) {
        self.date = date(now.weekday(), now.month(), now.day());
        self.time = now.format("%H:%M").to_string();
    }

    fn subscription(&self) -> Subscription<Message> {
        let frame = match self.mode {
            Mode::Checking { .. } => SPINNER_FRAME,
            _ => FRAME,
        };
        let compositor = self.compositor.as_ref();
        Subscription::batch([
            iced::event::listen().map(Message::Input),
            iced::time::every(frame).map(Message::Tick),
            compositor.map_or_else(Subscription::none, |compositor| {
                compositor.events.listen().map(Message::Compositor)
            }),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            // The runtime handles this message.
            Message::Lock => {}
            Message::Compositor(event) => return self.handle_compositor(&event),
            Message::Input(event) => return self.handle_input(event),
            Message::Tick(now) => {
                self.set_clock(Local::now());
                let is_checking = self.is_checking();
                if let Some(note) = self.notes.take().filter(|_| is_checking) {
                    self.status = note;
                }
                if self.mode == Mode::Typing && now.duration_since(self.last_input) > IDLE_AFTER {
                    self.clear();
                }
            }
            Message::Password(password) => {
                self.set_password(password);
                return self.start_typing();
            }
            Message::Submit => return self.submit(),
            Message::Checked(Ok(())) => return self.finish(),
            Message::Checked(Err(error)) => {
                self.has_failed = true;
                self.status = error;
                self.mode = Mode::Typing;
                return self.start_typing();
            }
            Message::NextUser => {
                if let Some(choices) = self.free_choices() {
                    choices.next_user();
                }
            }
            Message::NextSession => {
                if let Some(choices) = self.free_choices() {
                    choices.next_session();
                }
            }
            Message::Restart => return self.power("reboot"),
            Message::ShutDown => return self.power("poweroff"),
            Message::PowerFailed(error) => {
                self.has_failed = true;
                self.status = error;
                self.mode = Mode::Typing;
                return self.start_typing();
            }
        }
        Task::none()
    }

    fn handle_compositor(&mut self, event: &ShellEvent) -> Task<Message> {
        let Some(compositor) = &self.compositor else {
            return Task::none();
        };
        match event {
            ShellEvent::Locked => compositor.confirm(),
            ShellEvent::LockDenied if matches!(self.door, Door::Session(_)) => {
                tracing::info!("the session is locked already");
                compositor.confirm();
                compositor.is_done.store(true, Ordering::Relaxed);
                return iced::exit();
            }
            ShellEvent::LockDenied | ShellEvent::LockedFinished => return iced::exit(),
            _ => {}
        }
        Task::none()
    }

    fn handle_input(&mut self, event: Event) -> Task<Message> {
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                text,
                modifiers,
                ..
            }) => match key {
                keyboard::Key::Named(Named::Enter) => self.submit(),
                keyboard::Key::Named(_) if self.is_checking() => Task::none(),
                keyboard::Key::Named(Named::Escape) => {
                    self.clear();
                    Task::none()
                }
                keyboard::Key::Named(Named::F2) => self.update(Message::NextUser),
                keyboard::Key::Named(Named::F3) => self.update(Message::NextSession),
                keyboard::Key::Named(Named::Backspace) => {
                    let mut password = std::mem::take(&mut self.password);
                    password.pop();
                    self.set_password(password);
                    self.start_typing()
                }
                _ if modifiers.logo() || modifiers.control() || modifiers.alt() => Task::none(),
                // The password field is not on the screen yet, so it did not get this key. A person
                // can press more than one key before it gets the keyboard.
                _ => {
                    let text = text.filter(|text| !text.chars().any(char::is_control));
                    if let Some(text) = text.filter(|_| !self.is_checking()) {
                        self.set_password(format!("{}{text}", self.password));
                    }
                    self.start_typing()
                }
            },
            Event::Mouse(mouse::Event::ButtonPressed(_)) => self.start_typing(),
            _ => Task::none(),
        }
    }

    fn set_password(&mut self, password: String) {
        self.password = password;
        self.has_failed = false;
        self.status.clear();
    }

    fn clear(&mut self) {
        self.set_password(String::new());
        self.mode = Mode::Idle;
    }

    fn is_checking(&self) -> bool {
        matches!(self.mode, Mode::Checking { .. })
    }

    /// The user cannot change the choices while the system checks the password.
    fn free_choices(&mut self) -> Option<&mut Choices> {
        let is_checking = self.is_checking();
        self.choices.as_mut().filter(|_| !is_checking)
    }

    fn start_typing(&mut self) -> Task<Message> {
        if self.is_checking() {
            return Task::none();
        }
        self.mode = Mode::Typing;
        self.last_input = Instant::now();
        focus(PASSWORD)
    }

    /// An empty password also goes to the system, because it can accept a finger instead.
    fn submit(&mut self) -> Task<Message> {
        if self.is_checking() {
            return Task::none();
        }
        let attempt = Attempt {
            user: match &self.choices {
                Some(choices) => choices.user().unwrap_or_default().to_owned(),
                None => std::env::var("USER").unwrap_or_default(),
            },
            password: std::mem::take(&mut self.password),
            session: self.choices.as_ref().and_then(Choices::session).cloned(),
        };
        self.set_password(String::new());
        self.notes.take();
        self.mode = Mode::Checking {
            since: Instant::now(),
        };
        let (door, notes) = (self.door.clone(), self.notes.clone());
        Task::perform(
            async move {
                let result = tokio::task::spawn_blocking(move || door.open(attempt, &notes)).await;
                result.unwrap_or_else(|error| Err(format!("Cannot check the password: {error}")))
            },
            Message::Checked,
        )
    }

    /// The end of this program also unlocks the session.
    fn finish(&mut self) -> Task<Message> {
        match &self.compositor {
            Some(compositor) => {
                compositor.is_done.store(true, Ordering::Relaxed);
                iced::exit()
            }
            None => {
                self.clear();
                Task::none()
            }
        }
    }

    fn power(&mut self, action: &'static str) -> Task<Message> {
        if self.free_choices().is_none() || matches!(self.door, Door::Preview) {
            return Task::none();
        }
        Task::perform(
            async move {
                let output = tokio::process::Command::new("systemctl")
                    .arg(action)
                    .output()
                    .await;
                match output {
                    Ok(output) if output.status.success() => None,
                    Ok(output) => Some(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
                    Err(error) => Some(format!("Cannot start systemctl: {error}")),
                }
            },
            |error| error,
        )
        .and_then(|error| Task::done(Message::PowerFailed(error)))
    }
}

fn date(weekday: Weekday, month: u32, day: u32) -> String {
    let weekday = match weekday {
        Weekday::Mon => "週一",
        Weekday::Tue => "週二",
        Weekday::Wed => "週三",
        Weekday::Thu => "週四",
        Weekday::Fri => "週五",
        Weekday::Sat => "週六",
        Weekday::Sun => "週日",
    };
    format!("{month}月{day}日 {weekday}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> LockScreen {
        LockScreen::new(Door::Preview, None, None)
    }

    #[test]
    fn a_wrong_password_shows_the_reason_and_asks_again() {
        let mut screen = screen();
        let _ = screen.update(Message::Password("abc".into()));
        let _ = screen.update(Message::Submit);
        assert!(matches!(screen.mode, Mode::Checking { .. }));
        assert!(screen.password.is_empty());
        let _ = screen.update(Message::Checked(Err("Invalid password.".into())));
        assert_eq!(screen.mode, Mode::Typing);
        assert!(screen.has_failed);
        assert_eq!(screen.status, "Invalid password.");
        let _ = screen.update(Message::Password("a".into()));
        assert!(!screen.has_failed && screen.status.is_empty());
    }

    #[test]
    fn the_password_goes_away_after_some_time() {
        let mut screen = screen();
        let _ = screen.update(Message::Password("abc".into()));
        let _ = screen.update(Message::Tick(Instant::now()));
        assert_eq!(screen.password, "abc");
        let later = Instant::now() + IDLE_AFTER + Duration::from_secs(1);
        let _ = screen.update(Message::Tick(later));
        assert_eq!((screen.mode, screen.password.as_str()), (Mode::Idle, ""));
    }

    #[test]
    fn keeps_the_keys_before_the_password_field_appears() {
        let mut screen = screen();
        for (key, modifiers) in [
            ("a", keyboard::Modifiers::empty()),
            ("b", keyboard::Modifiers::empty()),
            ("t", keyboard::Modifiers::LOGO),
        ] {
            let pressed = keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(key.into()),
                modified_key: keyboard::Key::Character(key.into()),
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyA),
                location: keyboard::Location::Standard,
                modifiers,
                text: Some(key.into()),
                repeat: false,
            };
            let _ = screen.update(Message::Input(Event::Keyboard(pressed)));
        }
        assert_eq!(screen.password, "ab");
    }

    #[test]
    fn only_a_correct_password_ends_the_program() {
        let is_done = Arc::new(AtomicBool::new(false));
        let mut screen = screen();
        screen.compositor = Some(Compositor {
            events: shell::channel().1,
            is_done: is_done.clone(),
            report: false,
        });
        let _ = screen.update(Message::Submit);
        let _ = screen.update(Message::Checked(Err("Invalid password.".into())));
        let _ = screen.update(Message::Compositor(ShellEvent::LockedFinished));
        assert!(!is_done.load(Ordering::Relaxed));
        let _ = screen.update(Message::Checked(Ok(())));
        assert!(is_done.load(Ordering::Relaxed));
    }

    #[test]
    fn writes_the_date() {
        assert_eq!(date(Weekday::Sat, 12, 26), "12月26日 週六");
    }
}
