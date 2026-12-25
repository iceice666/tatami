//! Wi-Fi, through NetworkManager.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::dbus::{self, Objects, Values};
use super::{CONFIRM, Login, State};

const NM: &str = "org.freedesktop.NetworkManager";
const MANAGER: (&str, &str, &str) = (NM, "/org/freedesktop/NetworkManager", NM);
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wifi {
    pub enabled: bool,
    /// First the connected network, then the other networks in range, then the saved networks.
    pub networks: Vec<Network>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub ssid: String,
    /// In percent. `None` if the network is not in range.
    pub signal: Option<u8>,
    pub security: Security,
    /// Whether the network is saved, and whether the computer connects to it automatically.
    pub autoconnect: Option<bool>,
    pub link: Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Security {
    Open,
    /// The network is open, but the traffic has encryption.
    EncryptedOpen,
    Password,
    /// A password that only works with WPA3.
    PasswordWpa3,
    /// 802.1X
    Account,
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Link {
    #[default]
    None,
    Connecting,
    Connected,
}

impl Wifi {
    pub fn current(&self) -> Option<&Network> {
        self.networks
            .iter()
            .find(|network| network.link != Link::None)
    }

    fn network(&self, ssid: &str) -> Option<&Network> {
        self.networks.iter().find(|network| network.ssid == ssid)
    }
}

impl Security {
    fn from_flags(privacy: bool, flags: u32) -> Self {
        const PSK: u32 = 0x100;
        const IEEE_802_1X: u32 = 0x200;
        const SAE: u32 = 0x400;
        const OWE: u32 = 0x800;
        match flags {
            flags if flags & PSK != 0 => Self::Password,
            flags if flags & SAE != 0 => Self::PasswordWpa3,
            flags if flags & IEEE_802_1X != 0 => Self::Account,
            flags if flags & OWE != 0 => Self::EncryptedOpen,
            0 if !privacy => Self::Open,
            // WEP, or a new type.
            _ => Self::Unsupported,
        }
    }
}

type Settings = HashMap<String, Values>;

#[derive(Debug, Clone)]
struct Profile {
    path: String,
    ssid: Vec<u8>,
    autoconnect: bool,
    security: Security,
}

/// NetworkManager sends many signals about the signal strength. The profiles change only rarely.
type Profiles = Option<Vec<Profile>>;

pub async fn watch(state: State) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, NM).await?;
    let mut profiles = None;
    loop {
        let wifi = read(&connection, &mut profiles).await?;
        state.update(|system| system.wifi = wifi);
        dbus::changed(&mut signals, |message| {
            let header = message.header();
            let is_profile = header
                .path()
                .is_some_and(|path| path.contains("/NetworkManager/Settings"));
            // The object manager reports the new and the removed profiles.
            if is_profile
                || header
                    .member()
                    .is_some_and(|name| name.contains("Interfaces"))
            {
                profiles = None;
            }
        })
        .await?;
    }
}

/// `None` if the computer has no Wi-Fi device.
async fn read(connection: &Connection, profiles: &mut Profiles) -> Result<Option<Wifi>> {
    let objects = Objects::read(connection, NM, "/org/freedesktop").await?;
    let Some((device, _)) = objects.with(WIRELESS).next() else {
        return Ok(None);
    };
    let profiles = match profiles {
        Some(profiles) => profiles,
        None => profiles.insert(read_profiles(connection, &objects).await),
    };
    let enabled = objects
        .get(MANAGER.1, NM, "WirelessEnabled")
        .unwrap_or_default();
    Ok(Some(Wifi {
        enabled,
        networks: networks(&objects, device, profiles),
    }))
}

async fn read_profiles(connection: &Connection, objects: &Objects) -> Vec<Profile> {
    let mut profiles = Vec::new();
    for (path, _) in objects.with(PROFILE) {
        // The user cannot read the profiles of other users.
        if let Ok(settings) = settings(connection, path).await {
            profiles.extend(profile(path, &settings));
        }
    }
    profiles.sort_by(|a, b| a.path.cmp(&b.path));
    profiles
}

async fn settings(connection: &Connection, path: &str) -> Result<Settings> {
    dbus::call(connection, (NM, path, PROFILE), "GetSettings", &()).await
}

fn profile(path: &str, settings: &Settings) -> Option<Profile> {
    let key: Option<String> = settings
        .get("802-11-wireless-security")
        .and_then(|security| dbus::get(security, "key-mgmt"));
    Some(Profile {
        path: path.into(),
        ssid: dbus::get(settings.get("802-11-wireless")?, "ssid")?,
        autoconnect: dbus::get(settings.get("connection")?, "autoconnect").unwrap_or(true),
        security: match key.as_deref() {
            None => Security::Open,
            Some("wpa-psk") => Security::Password,
            Some("sae") => Security::PasswordWpa3,
            Some("wpa-eap") => Security::Account,
            Some("owe") => Security::EncryptedOpen,
            Some(_) => Security::Unsupported,
        },
    })
}

fn networks(objects: &Objects, device: &str, profiles: &[Profile]) -> Vec<Network> {
    let mut networks: Vec<Network> = Vec::new();
    let access_points: Vec<OwnedObjectPath> = objects
        .get(device, WIRELESS, "AccessPoints")
        .unwrap_or_default();
    for path in access_points {
        let number = |property| objects.get::<u32>(&path, ACCESS_POINT, property);
        let ssid: Vec<u8> = objects.get(&path, ACCESS_POINT, "Ssid").unwrap_or_default();
        if ssid.is_empty() {
            continue;
        }
        let ssid = text(&ssid);
        let signal = objects.get::<u8>(&path, ACCESS_POINT, "Strength");
        match networks.iter_mut().find(|network| network.ssid == ssid) {
            // A network can have many access points.
            Some(network) => network.signal = network.signal.max(signal),
            None => networks.push(Network {
                ssid,
                signal: Some(signal.unwrap_or_default()),
                security: Security::from_flags(
                    number("Flags").unwrap_or_default() & 1 != 0,
                    number("WpaFlags").unwrap_or_default() | number("RsnFlags").unwrap_or_default(),
                ),
                autoconnect: None,
                link: Link::None,
            }),
        }
    }
    for profile in profiles {
        let ssid = text(&profile.ssid);
        match networks.iter_mut().find(|network| network.ssid == ssid) {
            Some(network) => network.autoconnect = Some(profile.autoconnect),
            None => networks.push(Network {
                ssid,
                signal: None,
                security: profile.security,
                autoconnect: Some(profile.autoconnect),
                link: Link::None,
            }),
        }
    }

    let link = match objects.get::<u32>(device, DEVICE, "State") {
        Some(100) => Link::Connected,
        Some(40..100) => Link::Connecting,
        _ => Link::None,
    };
    let current = objects
        .get::<OwnedObjectPath>(device, DEVICE, "ActiveConnection")
        .and_then(|active| objects.get::<OwnedObjectPath>(&active, ACTIVE, "Connection"))
        .and_then(|path| {
            profiles
                .iter()
                .find(|profile| profile.path == path.as_str())
        })
        .map(|profile| text(&profile.ssid));
    for network in &mut networks {
        if Some(&network.ssid) == current.as_ref() {
            network.link = link;
        }
    }
    networks.sort_by(|a, b| {
        (b.link != Link::None)
            .cmp(&(a.link != Link::None))
            .then(b.signal.is_some().cmp(&a.signal.is_some()))
            .then(b.autoconnect.is_some().cmp(&a.autoconnect.is_some()))
            // The signal changes all the time. The order must not change with it.
            .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
    });
    networks
}

fn text(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).into_owned()
}

pub async fn enable(state: &State, on: bool) -> Result<()> {
    let connection = Connection::system().await?;
    dbus::set(&connection, MANAGER, "WirelessEnabled", on).await?;
    let is_done = state
        .wait(CONFIRM, |system| {
            system.wifi.as_ref().is_some_and(|wifi| wifi.enabled == on)
        })
        .await;
    if !is_done {
        bail!("NetworkManager did not change the Wi-Fi state. Look at the hardware switch.");
    }
    Ok(())
}

/// The Wi-Fi device and all objects.
async fn device(connection: &Connection) -> Result<(Objects, String)> {
    let objects = Objects::read(connection, NM, "/org/freedesktop").await?;
    let device = objects
        .with(WIRELESS)
        .next()
        .map(|(path, _)| path.to_owned())
        .context("There is no Wi-Fi device")?;
    Ok((objects, device))
}

pub async fn scan() -> Result<()> {
    let connection = Connection::system().await?;
    let (_, device) = device(&connection).await?;
    let options: HashMap<&str, Value> = HashMap::new();
    // NetworkManager refuses a scan if the last scan was only a short time ago.
    if let Err(error) = dbus::run(
        &connection,
        (NM, &device, WIRELESS),
        "RequestScan",
        &options,
    )
    .await
    {
        tracing::debug!("no Wi-Fi scan: {error}");
    }
    Ok(())
}

pub async fn connect(state: &State, ssid: &str, login: Option<Login>) -> Result<()> {
    let connection = Connection::system().await?;
    let (objects, device) = device(&connection).await?;
    let device_path = OwnedObjectPath::try_from(device.as_str())?;
    let security = state
        .get()
        .wifi
        .and_then(|wifi| Some(wifi.network(ssid)?.security))
        .context("The network is not in range")?;
    if let Some(Login::Password(password)) = &login {
        check_password(&password.0)?;
    }
    let saved = read_profiles(&connection, &objects)
        .await
        .into_iter()
        .find(|profile| text(&profile.ssid) == ssid);

    // Listen before the start, so that no signal is lost.
    let mut signals = dbus::signals(&connection, NM).await?;
    let any = OwnedObjectPath::try_from("/")?;
    let new = match saved {
        Some(profile) => {
            if let Some(login) = &login {
                let mut settings = settings(&connection, &profile.path).await?;
                add_login(&mut settings, security, Some(login))?;
                let target = (NM, &*profile.path, PROFILE);
                dbus::run(&connection, target, "Update", &(settings,)).await?;
            }
            let path = OwnedObjectPath::try_from(profile.path)?;
            let body = (path, device_path, any);
            dbus::run(&connection, MANAGER, "ActivateConnection", &body).await?;
            None
        }
        None => {
            let (ssid, access_point) = access_point(&objects, &device, ssid)?;
            let mut settings = Settings::new();
            let wireless = Values::from([("ssid".into(), owned(ssid)?)]);
            settings.insert("802-11-wireless".into(), wireless);
            add_login(&mut settings, security, login.as_ref())?;
            let options: HashMap<&str, Value> = HashMap::new();
            let body = (settings, device_path, access_point, options);
            let (path, ..): (OwnedObjectPath, OwnedObjectPath, Values) =
                dbus::call(&connection, MANAGER, "AddAndActivateConnection2", &body).await?;
            Some(path)
        }
    };

    let result = async {
        while let Some(message) = signals.next().await {
            let message = message?;
            let header = message.header();
            if header.path().is_none_or(|path| path.as_str() != device)
                || header.member().is_none_or(|name| name != "StateChanged")
            {
                continue;
            }
            let (new, _, reason): (u32, u32, u32) = message.body().deserialize()?;
            match (new, reason) {
                (100, _) => return Ok(()),
                (120, reason) => return Err(anyhow!(failure(reason))),
                // The user disconnected, or started a different connection.
                (30, 39) => bail!("The connection was canceled"),
                _ => {}
            }
        }
        bail!("NetworkManager stopped")
    };
    let result = tokio::time::timeout(Duration::from_secs(60), result)
        .await
        .unwrap_or_else(|_| Err(anyhow!("The network did not answer in 60 seconds")));
    if result.is_err()
        && let Some(path) = new
    {
        // Do not keep a network that never worked.
        let _ = dbus::run(&connection, (NM, &path, PROFILE), "Delete", &()).await;
    }
    result?;
    state
        .wait(CONFIRM, |system| {
            let network = system.wifi.as_ref().and_then(|wifi| wifi.network(ssid));
            network.is_some_and(|network| network.link == Link::Connected)
        })
        .await;
    Ok(())
}

/// The exact name and the access point with the best signal.
fn access_point(objects: &Objects, device: &str, ssid: &str) -> Result<(Vec<u8>, OwnedObjectPath)> {
    let access_points: Vec<OwnedObjectPath> = objects
        .get(device, WIRELESS, "AccessPoints")
        .unwrap_or_default();
    access_points
        .into_iter()
        .filter_map(|path| {
            let bytes: Vec<u8> = objects.get(&path, ACCESS_POINT, "Ssid")?;
            (text(&bytes) == ssid).then_some((bytes, path))
        })
        .max_by_key(|(_, path)| objects.get::<u8>(path, ACCESS_POINT, "Strength"))
        .context("The network is not in range")
}

fn check_password(password: &str) -> Result<()> {
    let is_key = password.len() == 64 && password.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !(8..=63).contains(&password.len()) && !is_key {
        bail!("The password must have 8 to 63 characters");
    }
    Ok(())
}

fn add_login(settings: &mut Settings, security: Security, login: Option<&Login>) -> Result<()> {
    let key = match security {
        Security::Open => return Ok(()),
        Security::EncryptedOpen => "owe",
        Security::Password => "wpa-psk",
        Security::PasswordWpa3 => "sae",
        Security::Account => "wpa-eap",
        Security::Unsupported => bail!("Tatami does not support the security of this network"),
    };
    let group = settings
        .entry("802-11-wireless-security".into())
        .or_default();
    group.insert("key-mgmt".into(), owned(key)?);
    match (security, login) {
        (Security::EncryptedOpen, _) => {}
        (Security::Password | Security::PasswordWpa3, Some(Login::Password(password))) => {
            group.insert("psk".into(), owned(&*password.0)?);
        }
        (
            Security::Account,
            Some(Login::Account {
                identity,
                password,
                domain,
            }),
        ) => {
            let account = settings.entry("802-1x".into()).or_default();
            account.insert("eap".into(), owned(vec!["peap"])?);
            account.insert("phase2-auth".into(), owned("mschapv2")?);
            account.insert("identity".into(), owned(&**identity)?);
            account.insert("password".into(), owned(&*password.0)?);
            if let Some(domain) = domain {
                account.insert("system-ca-certs".into(), owned(true)?);
                account.insert("domain-suffix-match".into(), owned(&**domain)?);
            }
        }
        _ => bail!("This network needs a password"),
    }
    Ok(())
}

fn owned<'a>(value: impl Into<Value<'a>>) -> Result<OwnedValue> {
    Ok(value.into().try_to_owned()?)
}

/// The text for a `NMDeviceStateReason`.
fn failure(reason: u32) -> &'static str {
    match reason {
        5 | 15..=17 => "The network did not give an IP address",
        7 => "The password is not correct",
        8..=11 => "The network refused the connection. Check the password.",
        53 => "The network is not in range",
        _ => "The connection failed",
    }
}

pub async fn disconnect(state: &State) -> Result<()> {
    let connection = Connection::system().await?;
    let (_, device) = device(&connection).await?;
    dbus::run(&connection, (NM, &device, DEVICE), "Disconnect", &()).await?;
    state
        .wait(CONFIRM, |system| {
            system
                .wifi
                .as_ref()
                .is_some_and(|wifi| wifi.current().is_none())
        })
        .await;
    Ok(())
}

/// The paths of all profiles for this network. There can be more than one.
async fn saved(connection: &Connection, ssid: &str) -> Result<Vec<String>> {
    let (objects, _) = device(connection).await?;
    let paths: Vec<_> = read_profiles(connection, &objects)
        .await
        .into_iter()
        .filter(|profile| text(&profile.ssid) == ssid)
        .map(|profile| profile.path)
        .collect();
    if paths.is_empty() {
        bail!("The network is not saved");
    }
    Ok(paths)
}

pub async fn forget(state: &State, ssid: &str) -> Result<()> {
    let connection = Connection::system().await?;
    for path in saved(&connection, ssid).await? {
        dbus::run(&connection, (NM, &path, PROFILE), "Delete", &()).await?;
    }
    state
        .wait(CONFIRM, |system| {
            let network = system.wifi.as_ref().and_then(|wifi| wifi.network(ssid));
            network.is_none_or(|network| network.autoconnect.is_none())
        })
        .await;
    Ok(())
}

pub async fn set_autoconnect(state: &State, ssid: &str, on: bool) -> Result<()> {
    let connection = Connection::system().await?;
    for path in saved(&connection, ssid).await? {
        let target = (NM, &*path, PROFILE);
        let mut settings = settings(&connection, &path).await?;
        // `Update` removes the passwords that are not in the new settings.
        for group in ["802-11-wireless-security", "802-1x"] {
            if !settings.contains_key(group) {
                continue;
            }
            let secrets: Settings = dbus::call(&connection, target, "GetSecrets", &group).await?;
            for (name, values) in secrets {
                settings.entry(name).or_default().extend(values);
            }
        }
        settings
            .entry("connection".into())
            .or_default()
            .insert("autoconnect".into(), owned(on)?);
        dbus::run(&connection, target, "Update", &(settings,)).await?;
    }
    state
        .wait(CONFIRM, |system| {
            let network = system.wifi.as_ref().and_then(|wifi| wifi.network(ssid));
            network.is_some_and(|network| network.autoconnect == Some(on))
        })
        .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Secret;

    #[test]
    fn reads_the_security_of_an_access_point() {
        assert_eq!(Security::from_flags(false, 0), Security::Open);
        assert_eq!(Security::from_flags(true, 0), Security::Unsupported);
        assert_eq!(Security::from_flags(true, 0x188), Security::Password);
        // WPA2 and WPA3 at the same time.
        assert_eq!(Security::from_flags(true, 0x588), Security::Password);
        assert_eq!(Security::from_flags(true, 0x488), Security::PasswordWpa3);
        assert_eq!(Security::from_flags(true, 0x288), Security::Account);
    }

    #[test]
    fn an_account_login_checks_the_server_only_with_a_domain() {
        let settings = |domain: Option<&str>| {
            let mut settings = Settings::new();
            let login = Login::Account {
                identity: "me@example.edu".into(),
                password: Secret("pw".into()),
                domain: domain.map(Into::into),
            };
            add_login(&mut settings, Security::Account, Some(&login)).unwrap();
            settings.remove("802-1x").unwrap()
        };
        let account = settings(Some("example.edu"));
        let text = |key| dbus::get::<String>(&account, key);
        assert_eq!(text("identity").unwrap(), "me@example.edu");
        assert_eq!(text("domain-suffix-match").unwrap(), "example.edu");
        assert_eq!(dbus::get::<bool>(&account, "system-ca-certs"), Some(true));
        assert!(!settings(None).contains_key("system-ca-certs"));
    }

    #[test]
    fn checks_the_length_of_a_password() {
        assert!(check_password("1234567").is_err());
        assert!(check_password("12345678").is_ok());
        assert!(check_password(&"a".repeat(64)).is_ok());
        assert!(check_password(&"z".repeat(64)).is_err());
    }
}
