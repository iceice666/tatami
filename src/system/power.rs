//! The battery through UPower, and the power profile through the daemon of TLP or
//! power-profiles-daemon.

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use zbus::Connection;

use super::dbus::{self, Values};
use super::{CONFIRM, State};

const UPOWER: &str = "org.freedesktop.UPower";
const DISPLAY_DEVICE: (&str, &str, &str) = (
    UPOWER,
    "/org/freedesktop/UPower/devices/DisplayDevice",
    "org.freedesktop.UPower.Device",
);
const PROFILES: &str = "org.freedesktop.UPower.PowerProfiles";
const PROFILES_TARGET: (&str, &str, &str) =
    (PROFILES, "/org/freedesktop/UPower/PowerProfiles", PROFILES);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// The seconds until the battery is empty, or full if it charges.
    pub remaining: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profiles {
    pub active: String,
    pub choices: Vec<String>,
}

pub async fn watch_battery(state: State) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, UPOWER).await?;
    loop {
        let values = dbus::properties(&connection, DISPLAY_DEVICE).await?;
        state.update(|system| system.battery = battery(&values));
        dbus::changed(&mut signals, |_| ()).await?;
    }
}

fn battery(values: &Values) -> Option<Battery> {
    if !dbus::get::<bool>(values, "IsPresent")? {
        return None;
    }
    let status = dbus::get::<u32>(values, "State").unwrap_or_default();
    let charging = status == 1;
    let time = if charging {
        "TimeToFull"
    } else {
        "TimeToEmpty"
    };
    Some(Battery {
        percent: dbus::get::<f64>(values, "Percentage")?.round() as u8,
        charging,
        // UPower uses 0 if it does not know the time.
        remaining: dbus::get::<i64>(values, time)
            .and_then(|seconds| u64::try_from(seconds).ok())
            .filter(|seconds| *seconds > 0),
    })
}

pub async fn watch_profiles(state: State) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, PROFILES).await?;
    loop {
        let values = dbus::properties(&connection, PROFILES_TARGET).await?;
        state.update(|system| system.profiles = profiles(&values));
        dbus::changed(&mut signals, |_| ()).await?;
    }
}

fn profiles(values: &Values) -> Option<Profiles> {
    let choices: Vec<HashMap<String, zbus::zvariant::OwnedValue>> = dbus::get(values, "Profiles")?;
    Some(Profiles {
        active: dbus::get(values, "ActiveProfile")?,
        choices: choices
            .iter()
            .filter_map(|choice| dbus::get(choice, "Profile"))
            .collect(),
    })
}

pub async fn set_profile(state: &State, name: &str) -> Result<()> {
    let connection = Connection::system().await?;
    dbus::set(&connection, PROFILES_TARGET, "ActiveProfile", name).await?;
    let is_done = state
        .wait(CONFIRM, |system| {
            let profiles = system.profiles.as_ref();
            profiles.is_some_and(|profiles| profiles.active == name)
        })
        .await;
    if !is_done {
        bail!("The power service did not change the profile");
    }
    Ok(())
}
