//! Bluetooth, through BlueZ.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zbus::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};

use super::dbus::{self, Objects};
use super::{CONFIRM, State};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const AGENT_PATH: &str = "/dev/iceice666/tatami/agent";
/// The time in which the user must accept a pairing.
const ANSWER: Duration = Duration::from_secs(60);
/// A scan stops after this time if the shell does not ask for it again.
const SCAN: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bluetooth {
    pub enabled: bool,
    pub scanning: bool,
    /// First the connected devices, then the paired devices, then the new devices.
    pub devices: Vec<Device>,
    pub pairing: Option<Pairing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// The D-Bus path.
    pub path: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    /// In percent.
    pub battery: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub device: String,
    pub code: String,
    /// Whether the user must compare the code. If not, the user types the code on the device.
    pub confirm: bool,
}

/// The connection of the core to BlueZ. BlueZ stops a scan when the connection that started it
/// closes, and it sends the questions about a pairing to the connection that started the pairing.
#[derive(Clone, Default)]
pub struct Client(Arc<Mutex<Shared>>);

#[derive(Default)]
struct Shared {
    connection: Option<Connection>,
    answer: Option<oneshot::Sender<bool>>,
    /// The number of started scans. An old timer must not stop a newer scan.
    scans: u64,
}

pub async fn watch(state: State, client: Client) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, BLUEZ).await?;
    let objects = Objects::read(&connection, BLUEZ, "/").await?;
    register_agent(&connection, &state, &client).await?;
    client.shared().connection = Some(connection.clone());

    let mut bluetooth = read(&objects);
    loop {
        state.update(|system| {
            let pairing = system.bluetooth.take().and_then(|old| old.pairing);
            system.bluetooth = bluetooth.map(|new| Bluetooth { pairing, ..new });
        });
        dbus::changed(&mut signals, |_| ()).await?;
        bluetooth = read(&Objects::read(&connection, BLUEZ, "/").await?);
    }
}

async fn register_agent(connection: &Connection, state: &State, client: &Client) -> Result<()> {
    let agent = Agent {
        state: state.clone(),
        client: client.clone(),
    };
    connection.object_server().at(AGENT_PATH, agent).await?;
    let target = (BLUEZ, "/org/bluez", "org.bluez.AgentManager1");
    let path = ObjectPath::try_from(AGENT_PATH)?;
    dbus::run(
        connection,
        target,
        "RegisterAgent",
        &(path, "KeyboardDisplay"),
    )
    .await
}

fn read(objects: &Objects) -> Option<Bluetooth> {
    let (adapter, _) = objects.with(ADAPTER).next()?;
    let mut devices: Vec<_> = objects
        .with(DEVICE)
        .filter_map(|(path, values)| {
            let flag = |property| dbus::get::<bool>(values, property).unwrap_or_default();
            let paired = flag("Paired");
            // BlueZ uses the address if it does not know the name. This does not help the user.
            let name: Option<String> = dbus::get(values, "Name");
            if name.is_none() && !paired {
                return None;
            }
            Some(Device {
                path: path.into(),
                name: dbus::get(values, "Alias").or(name)?,
                paired,
                connected: flag("Connected"),
                battery: objects.get(path, BATTERY, "Percentage"),
            })
        })
        .collect();
    devices.sort_by(|a, b| {
        (b.connected, b.paired)
            .cmp(&(a.connected, a.paired))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    let flag = |property| objects.get(adapter, ADAPTER, property).unwrap_or_default();
    Some(Bluetooth {
        enabled: flag("Powered"),
        scanning: flag("Discovering"),
        devices,
        pairing: None,
    })
}

impl Client {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.0.lock().expect("no task panics with this lock")
    }

    /// The connection and the path of the first adapter.
    async fn adapter(&self) -> Result<(Connection, String)> {
        let connection = self.shared().connection.clone();
        let connection = connection.context("Bluetooth is not available")?;
        let objects = Objects::read(&connection, BLUEZ, "/").await?;
        let path = objects
            .with(ADAPTER)
            .next()
            .map(|(path, _)| path.to_owned())
            .context("There is no Bluetooth adapter")?;
        Ok((connection, path))
    }

    pub async fn enable(&self, state: &State, on: bool) -> Result<()> {
        let (connection, adapter) = self.adapter().await?;
        dbus::set(&connection, (BLUEZ, &adapter, ADAPTER), "Powered", on)
            .await
            .map_err(|error| readable(&error))?;
        state
            .wait(CONFIRM, |system| {
                let bluetooth = system.bluetooth.as_ref();
                bluetooth.is_some_and(|bluetooth| bluetooth.enabled == on)
            })
            .await;
        Ok(())
    }

    pub async fn scan(&self, on: bool) -> Result<()> {
        let (connection, adapter) = self.adapter().await?;
        let method = if on {
            "StartDiscovery"
        } else {
            "StopDiscovery"
        };
        let result = dbus::run(&connection, (BLUEZ, &adapter, ADAPTER), method, &()).await;
        match result {
            // The scan runs already.
            Err(error) if on && !error.to_string().contains("progress") => Err(readable(&error)),
            _ => {
                if on {
                    self.stop_scan_later();
                }
                Ok(())
            }
        }
    }

    fn stop_scan_later(&self) {
        let mut shared = self.shared();
        shared.scans += 1;
        let scan = shared.scans;
        drop(shared);
        let client = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SCAN).await;
            let (Ok((connection, adapter)), true) =
                (client.adapter().await, client.shared().scans == scan)
            else {
                return;
            };
            let target = (BLUEZ, &*adapter, ADAPTER);
            let _ = dbus::run(&connection, target, "StopDiscovery", &()).await;
        });
    }

    pub async fn connect(&self, state: &State, path: &str) -> Result<()> {
        // A scan makes a new connection slow.
        let _ = self.scan(false).await;
        let (connection, _) = self.adapter().await?;
        let device = (BLUEZ, path, DEVICE);
        if !find(state, path)?.paired {
            let result = dbus::run(&connection, device, "Pair", &()).await;
            state.update(|system| {
                if let Some(bluetooth) = &mut system.bluetooth {
                    bluetooth.pairing = None;
                }
            });
            result.map_err(|error| readable(&error))?;
            // A trusted device can connect again without a question.
            dbus::set(&connection, device, "Trusted", true).await?;
        }
        dbus::run(&connection, device, "Connect", &())
            .await
            .map_err(|error| readable(&error))?;
        wait(state, path, |device| device.connected).await
    }

    pub async fn disconnect(&self, state: &State, path: &str) -> Result<()> {
        let (connection, _) = self.adapter().await?;
        dbus::run(&connection, (BLUEZ, path, DEVICE), "Disconnect", &())
            .await
            .map_err(|error| readable(&error))?;
        wait(state, path, |device| !device.connected).await
    }

    pub async fn forget(&self, state: &State, path: &str) -> Result<()> {
        let (connection, adapter) = self.adapter().await?;
        let device = ObjectPath::try_from(path)?;
        dbus::run(
            &connection,
            (BLUEZ, &adapter, ADAPTER),
            "RemoveDevice",
            &device,
        )
        .await
        .map_err(|error| readable(&error))?;
        state
            .wait(CONFIRM, |system| {
                let bluetooth = system.bluetooth.as_ref();
                bluetooth.is_none_or(|bluetooth| {
                    bluetooth.devices.iter().all(|device| device.path != path)
                })
            })
            .await;
        Ok(())
    }

    pub fn confirm(&self, yes: bool) {
        if let Some(answer) = self.shared().answer.take() {
            let _ = answer.send(yes);
        }
    }
}

fn find(state: &State, path: &str) -> Result<Device> {
    state
        .get()
        .bluetooth
        .and_then(|bluetooth| {
            let mut devices = bluetooth.devices.into_iter();
            devices.find(|device| device.path == path)
        })
        .context("The device is not in range")
}

async fn wait(state: &State, path: &str, condition: fn(&Device) -> bool) -> Result<()> {
    let is_done = state
        .wait(CONFIRM, |system| {
            let bluetooth = system.bluetooth.as_ref();
            bluetooth.is_some_and(|bluetooth| {
                let mut devices = bluetooth.devices.iter();
                devices.any(|device| device.path == path && condition(device))
            })
        })
        .await;
    if !is_done {
        bail!("The device did not answer");
    }
    Ok(())
}

/// BlueZ has short codes for the most frequent errors.
fn readable(error: &anyhow::Error) -> anyhow::Error {
    let error = error.to_string();
    let contains = |parts: &[&str]| parts.iter().any(|part| error.contains(part));
    if contains(&["page-timeout", "Page Timeout", "Host is down", "Timeout"]) {
        anyhow!("The device did not answer. Make sure that it is on, near, and ready to pair.")
    } else if contains(&["Authentication Failed", "Authentication Rejected"]) {
        anyhow!("The device refused the pairing")
    } else if contains(&["Authentication Canceled"]) {
        anyhow!("The pairing was canceled")
    } else if contains(&["profile-unavailable", "Protocol not available"]) {
        anyhow!("The device has no service that this computer can use")
    } else if contains(&["rfkill", "Blocked"]) {
        anyhow!("Bluetooth is blocked. Look at the hardware switch or airplane mode.")
    } else {
        anyhow!("The Bluetooth service reported: {error}")
    }
}

/// Answers the questions of BlueZ during a pairing.
struct Agent {
    state: State,
    client: Client,
}

impl Agent {
    fn show(&self, device: &OwnedObjectPath, code: String, confirm: bool) {
        let name = find(&self.state, device.as_str())
            .map_or_else(|_| "A device".into(), |device| device.name);
        self.state.update(|system| {
            if let Some(bluetooth) = &mut system.bluetooth {
                bluetooth.pairing = Some(Pairing {
                    device: name,
                    code,
                    confirm,
                });
            }
        });
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
    ) -> zbus::fdo::Result<()> {
        let (sender, answer) = oneshot::channel();
        self.client.shared().answer = Some(sender);
        self.show(&device, format!("{passkey:06}"), true);
        match tokio::time::timeout(ANSWER, answer).await {
            Ok(Ok(true)) => Ok(()),
            _ => Err(zbus::fdo::Error::AuthFailed("The user said no".into())),
        }
    }

    async fn display_passkey(&self, device: OwnedObjectPath, passkey: u32, _entered: u16) {
        self.show(&device, format!("{passkey:06}"), false);
    }

    async fn display_pin_code(&self, device: OwnedObjectPath, code: String) {
        self.show(&device, code, false);
    }

    /// Only very old devices use this. Almost all of them have this code.
    async fn request_pin_code(&self, _device: OwnedObjectPath) -> &'static str {
        "0000"
    }

    async fn request_passkey(&self, _device: OwnedObjectPath) -> u32 {
        0
    }

    /// BlueZ asks this only for a pairing that this agent started, and that has no code.
    async fn request_authorization(&self, _device: OwnedObjectPath) {}

    async fn authorize_service(&self, _device: OwnedObjectPath, _uuid: String) {}

    async fn cancel(&self) {
        self.client.shared().answer = None;
        self.state.update(|system| {
            if let Some(bluetooth) = &mut system.bluetooth {
                bluetooth.pairing = None;
            }
        });
    }

    async fn release(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_the_errors_of_the_service() {
        let text = |error: &str| readable(&anyhow!(error.to_owned())).to_string();
        assert!(text("br-connection-page-timeout").starts_with("The device did not answer"));
        assert_eq!(
            text("Authentication Failed"),
            "The device refused the pairing"
        );
        assert_eq!(text("x"), "The Bluetooth service reported: x");
    }
}
