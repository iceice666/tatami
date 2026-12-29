//! The state of the system services, and the changes that the user can make.
//!
//! Each service has a task that reads its state after each event. A control returns after the
//! service confirms the change, so the shell can show that the change is in progress.

pub mod audio;
pub mod bluetooth;
mod dbus;
pub mod desktop;
pub mod images;
pub mod load;
pub mod media;
pub mod network;
pub mod notifications;
pub mod polkit;
pub mod portal;
pub mod power;
pub mod recording;
pub mod session;
pub mod tailscale;
pub mod tray;

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use self::notifications::{NotificationControl, Notifications};
use self::session::SessionAction;
use self::tray::{Tray, TrayControl};
use crate::ipc::Event;
use crate::projection::{Projection, ProjectionControl};

/// A part is `None` if its service is not available.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct System {
    pub wifi: Option<network::Wifi>,
    pub bluetooth: Option<bluetooth::Bluetooth>,
    pub audio: Option<audio::Audio>,
    pub players: Vec<media::Player>,
    pub battery: Option<power::Battery>,
    pub profiles: Option<power::Profiles>,
    pub tailscale: Option<tailscale::Tailscale>,
    /// In percent.
    pub brightness: Option<u8>,
    pub dark: Option<bool>,
    pub do_not_disturb: Option<bool>,
    /// Whether the laptop sleeps when the user closes it.
    pub lid_sleep: Option<bool>,
    pub load: Option<load::Load>,
    pub notifications: Notifications,
    pub tray: Tray,
    /// Whether the settings have a command for the lock.
    pub can_lock: bool,
    pub can_hibernate: bool,
    pub projection: Projection,
    /// Whether Tatami records the screen to a file.
    pub recording: bool,
    /// A program waits for the password of the user.
    pub authentication: Option<polkit::Authentication>,
    /// The apps that wait for files.
    pub files: Vec<portal::FileQuestion>,
}

/// A change that the user makes in the control center.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Control {
    Wifi(bool),
    WifiScan,
    /// Without a login, this uses the saved login.
    WifiConnect {
        ssid: String,
        login: Option<Login>,
    },
    WifiDisconnect,
    WifiForget(String),
    WifiAutoconnect {
        ssid: String,
        on: bool,
    },
    Bluetooth(bool),
    BluetoothScan(bool),
    /// Pairs with the device first if this is necessary.
    BluetoothConnect(String),
    BluetoothDisconnect(String),
    BluetoothForget(String),
    /// The answer to `Bluetooth::pairing`.
    BluetoothConfirm(bool),
    DefaultOutput(String),
    DefaultInput(String),
    Volume {
        target: audio::Target,
        percent: u8,
    },
    Mute {
        target: audio::Target,
        muted: bool,
    },
    Player {
        bus: String,
        command: media::PlayerCommand,
    },
    PowerProfile(String),
    Tailscale(bool),
    Brightness(u8),
    Dark(bool),
    DoNotDisturb(bool),
    LidSleep(bool),
    Notification(NotificationControl),
    Tray(TrayControl),
    Session(SessionAction),
    Projection(ProjectionControl),
    Authentication(polkit::AuthenticationControl),
    Files(portal::FileControl),
    StopRecording,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Login {
    Password(Secret),
    /// 802.1X, for example eduroam.
    Account {
        identity: String,
        password: Secret,
        /// The end of the server name in the certificate.
        domain: Option<String>,
    },
}

/// A password. It does not appear in the log.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

/// The state that the tasks write and the clients read.
#[derive(Debug, Clone, Default)]
pub struct State(Arc<watch::Sender<System>>);

impl State {
    pub fn update(&self, change: impl FnOnce(&mut System)) {
        self.0.send_if_modified(|system| {
            let old = system.clone();
            change(system);
            *system != old
        });
    }

    pub fn subscribe(&self) -> watch::Receiver<System> {
        self.0.subscribe()
    }

    pub fn get(&self) -> System {
        self.0.borrow().clone()
    }

    /// Waits until the service reports the new state. Returns whether it did in this time.
    pub async fn wait(&self, time: Duration, condition: impl FnMut(&System) -> bool) -> bool {
        let mut receiver = self.subscribe();
        tokio::time::timeout(time, receiver.wait_for(condition))
            .await
            .is_ok_and(|result| result.is_ok())
    }
}

/// The time in which a service must confirm a simple change.
const CONFIRM: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Services {
    pub state: State,
    bluetooth: bluetooth::Client,
    lid: desktop::Lid,
    notifications: notifications::Center,
    polkit: polkit::Client,
    portal: portal::Client,
    tray: tray::Client,
    pub recorder: recording::Recorder,
}

impl Services {
    /// Starts the tasks. `dir` is the directory for the saved notifications.
    pub fn start(state: State, events: broadcast::Sender<Event>, dir: &Path) -> Self {
        // This also reads the setting "do not disturb".
        let notifications = notifications::Center::start(state.clone(), events.clone(), dir);
        let tray = tray::Client::new(state.clone());
        tray.start();
        tokio::spawn(session::check(state.clone()));
        keep_running("load", &state, load::watch, |system| system.load = None);
        let bluetooth = bluetooth::Client::default();
        keep_running("Wi-Fi", &state, network::watch, |system| system.wifi = None);
        let client = bluetooth.clone();
        keep_running(
            "Bluetooth",
            &state,
            move |state| bluetooth::watch(state, client.clone()),
            |system| system.bluetooth = None,
        );
        let polkit = polkit::Client::default();
        let client = polkit.clone();
        keep_running(
            "polkit",
            &state,
            move |state| polkit::watch(state, client.clone()),
            |system| system.authentication = None,
        );
        let portal = portal::Client::default();
        let client = portal.clone();
        keep_running(
            "file chooser",
            &state,
            move |state| portal::serve(state, client.clone()),
            |system| system.files.clear(),
        );
        keep_running("audio", &state, audio::watch, |system| system.audio = None);
        keep_running("media", &state, media::watch, |system| {
            system.players.clear();
        });
        keep_running("battery", &state, power::watch_battery, |system| {
            system.battery = None;
        });
        tokio::spawn(power::warn(state.clone(), events));
        keep_running("power profile", &state, power::watch_profiles, |system| {
            system.profiles = None;
        });
        keep_running("Tailscale", &state, tailscale::watch, |system| {
            system.tailscale = None;
        });
        keep_running("appearance", &state, desktop::watch_dark, |system| {
            system.dark = None;
        });
        keep_running("brightness", &state, desktop::watch_brightness, |system| {
            system.brightness = None
        });
        state.update(|system| system.lid_sleep = Some(true));
        Self {
            recorder: recording::Recorder::new(state.clone()),
            state,
            bluetooth,
            lid: desktop::Lid::default(),
            notifications,
            polkit,
            portal,
            tray,
        }
    }

    #[cfg(test)]
    pub fn without_tasks(state: State) -> Self {
        Self {
            bluetooth: bluetooth::Client::default(),
            lid: desktop::Lid::default(),
            notifications: notifications::Center::without_service(state.clone()),
            polkit: polkit::Client::default(),
            portal: portal::Client::default(),
            tray: tray::Client::new(state.clone()),
            recorder: recording::Recorder::new(state.clone()),
            state,
        }
    }

    /// Makes a change. The core handles `Control::Projection` and some session actions.
    pub async fn run(&self, control: Control) -> Result<()> {
        let state = &self.state;
        match control {
            Control::Wifi(on) => network::enable(state, on).await,
            Control::WifiScan => network::scan().await,
            Control::WifiConnect { ssid, login } => network::connect(state, &ssid, login).await,
            Control::WifiDisconnect => network::disconnect(state).await,
            Control::WifiForget(ssid) => network::forget(state, &ssid).await,
            Control::WifiAutoconnect { ssid, on } => {
                network::set_autoconnect(state, &ssid, on).await
            }
            Control::Bluetooth(on) => self.bluetooth.enable(state, on).await,
            Control::BluetoothScan(on) => self.bluetooth.scan(on).await,
            Control::BluetoothConnect(path) => self.bluetooth.connect(state, &path).await,
            Control::BluetoothDisconnect(path) => self.bluetooth.disconnect(state, &path).await,
            Control::BluetoothForget(path) => self.bluetooth.forget(state, &path).await,
            Control::BluetoothConfirm(yes) => {
                self.bluetooth.confirm(yes);
                Ok(())
            }
            Control::DefaultOutput(name) => audio::set_default(state, name, false).await,
            Control::DefaultInput(name) => audio::set_default(state, name, true).await,
            Control::Volume { target, percent } => audio::set_volume(&target, percent).await,
            Control::Mute { target, muted } => audio::set_mute(&target, muted).await,
            Control::Player { bus, command } => media::control(&bus, command).await,
            Control::PowerProfile(name) => power::set_profile(state, &name).await,
            Control::Tailscale(on) => tailscale::enable(state, on).await,
            Control::Brightness(percent) => desktop::set_brightness(state, percent).await,
            Control::Dark(on) => desktop::set_dark(state, on).await,
            Control::DoNotDisturb(on) => {
                state.update(|system| system.do_not_disturb = Some(on));
                Ok(())
            }
            Control::LidSleep(on) => self.lid.set(state, on).await,
            Control::Notification(control) => self.notifications.run(control).await,
            Control::Tray(control) => self.tray.run(control).await,
            Control::Authentication(control) => self.polkit.run(control),
            Control::Files(control) => self.portal.run(control),
            Control::StopRecording => {
                self.recorder.stop();
                Ok(())
            }
            Control::Session(action) => session::run(action).await,
            Control::Projection(_) => unreachable!("the core handles this control"),
        }
    }
}

/// Runs the task of a service again when it stops, for example because the service restarts.
fn keep_running<F: Future<Output = Result<()>> + Send>(
    name: &'static str,
    state: &State,
    task: impl Fn(State) -> F + Send + 'static,
    reset: fn(&mut System),
) {
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = task(state.clone()).await {
                tracing::debug!("no {name} service: {error:#}");
            }
            state.update(reset);
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_is_not_in_the_log() {
        let control = Control::WifiConnect {
            ssid: "eduroam".into(),
            login: Some(Login::Account {
                identity: "user".into(),
                password: Secret("hunter2".into()),
                domain: None,
            }),
        };
        let text = format!("{control:?}");
        assert!(text.contains("eduroam") && !text.contains("hunter2"));
    }
}
