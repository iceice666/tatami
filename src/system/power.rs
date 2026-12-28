//! The battery through UPower, and the power profile through the daemon of TLP or
//! power-profiles-daemon.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use zbus::Connection;

use super::dbus::{self, Values};
use super::notifications::{self, Message};
use super::{CONFIRM, State};
use crate::ipc::Event;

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
    /// Whether the computer gets its power from the battery. A battery that is full, or that waits
    /// at its limit, does not charge and does not discharge.
    pub discharging: bool,
    /// The seconds until the battery is empty, or full if it charges.
    pub remaining: Option<u64>,
}

/// The user gets a warning when the battery has only this percentage.
const LEVELS: [u8; 3] = [20, 10, 5];
/// From this level, the warning is also visible with "Do not disturb".
const CRITICAL: u8 = 10;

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
        discharging: matches!(status, 2 | 3),
        // UPower uses 0 if it does not know the time.
        remaining: dbus::get::<i64>(values, time)
            .and_then(|seconds| u64::try_from(seconds).ok())
            .filter(|seconds| *seconds > 0),
    })
}

/// Warns the user about a low battery, one time for each level. The warning disappears when the
/// computer gets power.
pub async fn warn(state: State, events: broadcast::Sender<Event>) {
    let mut system = state.subscribe();
    let mut last = None;
    let mut warning = 0;
    loop {
        // After a restart of UPower, the battery is unknown for some seconds.
        let battery = system.borrow_and_update().battery.clone();
        let level = battery
            .as_ref()
            .map_or(last, |battery| level(last, battery));
        if level != last {
            let percent = battery.map_or(0, |battery| battery.percent);
            match show_warning(level, percent, warning).await {
                Ok(id) => (last, warning) = (level, id),
                Err(error) => {
                    tracing::info!("cannot warn about the battery: {error:#}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    system.mark_changed();
                    continue;
                }
            }
            let is_quiet = state.get().do_not_disturb == Some(true);
            if is_quiet && level.is_some_and(|level| level <= CRITICAL) {
                let _ = events.send(Event::Popup(warning));
            }
        }
        if system.changed().await.is_err() {
            return;
        }
    }
}

/// The level of the last warning after this change. It does not go up while the battery is in use,
/// because the percentage can change to the next number and back.
fn level(last: Option<u8>, battery: &Battery) -> Option<u8> {
    if !battery.discharging {
        return None;
    }
    let levels = LEVELS.into_iter();
    let level = levels.filter(|level| battery.percent <= *level).min();
    level.into_iter().chain(last).min()
}

/// Shows the warning for this level, or removes the old one. Returns the ID of the warning.
async fn show_warning(level: Option<u8>, percent: u8, old: u32) -> Result<u32> {
    let connection = Connection::session().await?;
    let Some(level) = level else {
        // The user can close the warning first.
        if let Err(error) = notifications::close(&connection, old).await {
            tracing::debug!("cannot close the warning: {error:#}");
        }
        return Ok(0);
    };
    let is_critical = level <= CRITICAL;
    let message = Message {
        app: "Battery",
        icon: "battery-caution",
        title: if is_critical {
            "The battery is almost empty"
        } else {
            "The battery is low"
        },
        text: &format!("{percent} % left. Connect the charger."),
        is_critical,
        replaces: old,
    };
    notifications::send(&connection, message).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_one_time_for_each_level() {
        let mut last = None;
        let mut warnings = Vec::new();
        for percent in [40, 21, 20, 21, 19, 10, 11, 7, 5, 1] {
            let battery = Battery {
                percent,
                charging: false,
                discharging: true,
                remaining: None,
            };
            let new = level(last, &battery);
            if new != last {
                warnings.push((percent, new));
            }
            last = new;
        }
        assert_eq!(warnings, [(20, Some(20)), (10, Some(10)), (5, Some(5))]);
    }

    #[test]
    fn a_charger_removes_the_warning() {
        let mut battery = Battery {
            percent: 8,
            charging: true,
            discharging: false,
            remaining: None,
        };
        assert_eq!(level(Some(10), &battery), None);
        // The battery waits at its limit.
        battery.charging = false;
        assert_eq!(level(None, &battery), None);
        battery.discharging = true;
        assert_eq!(level(None, &battery), Some(10));
    }
}
