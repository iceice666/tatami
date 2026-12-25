//! The brightness, the dark style, "do not disturb", and the sleep of a closed laptop.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures_util::StreamExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use zbus::message::Type;
use zbus::zvariant::OwnedFd;
use zbus::{Connection, MatchRule, MessageStream};

use super::dbus;
use super::{CONFIRM, State};

const LOGIN: &str = "org.freedesktop.login1";
const DARKMAN: &str = "nl.whynothugo.darkman";
const DARKMAN_TARGET: (&str, &str, &str) = (DARKMAN, "/nl/whynothugo/darkman", DARKMAN);
/// AGS shows the notifications until stage 4 of Tatami. It reads this key at each notification.
const DO_NOT_DISTURB: &str = "/io/astal/notifd/dont-disturb";
/// Replaces `/sys/class/backlight`, for tests.
const BACKLIGHT_ENV: &str = "TATAMI_BACKLIGHT";

struct Backlight {
    name: String,
    path: PathBuf,
    max: u32,
}

impl Backlight {
    fn find() -> Result<Self> {
        let directory =
            std::env::var(BACKLIGHT_ENV).unwrap_or_else(|_| "/sys/class/backlight".into());
        let entry = fs::read_dir(directory)?
            .next()
            .context("there is no backlight")??;
        let path = entry.path();
        Ok(Self {
            name: entry.file_name().to_string_lossy().into_owned(),
            max: number(&path.join("max_brightness"))?.max(1),
            path,
        })
    }

    fn percent(&self) -> Result<u8> {
        let value = number(&self.path.join("brightness"))?;
        let percent = (u64::from(value) * 100 + u64::from(self.max) / 2) / u64::from(self.max);
        Ok(percent.min(100) as u8)
    }
}

fn number(path: &std::path::Path) -> Result<u32> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}

/// The kernel has no event that all programs can read for this value. One small read in each
/// second needs almost no time.
pub async fn watch_brightness(state: State) -> Result<()> {
    let backlight = Backlight::find()?;
    loop {
        let percent = backlight.percent()?;
        state.update(|system| system.brightness = Some(percent));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub async fn set_brightness(state: &State, percent: u8) -> Result<()> {
    let backlight = Backlight::find()?;
    // The screen of some laptops is off at 0.
    let percent = percent.clamp(1, 100);
    let value = (u64::from(percent) * u64::from(backlight.max) / 100).max(1) as u32;
    let connection = Connection::system().await?;
    let session = (
        LOGIN,
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
    );
    let body = ("backlight", &*backlight.name, value);
    dbus::run(&connection, session, "SetBrightness", &body).await?;
    state.update(|system| system.brightness = Some(percent));
    Ok(())
}

pub async fn watch_dark(state: State) -> Result<()> {
    let connection = Connection::session().await?;
    let mut signals = dbus::signals(&connection, DARKMAN).await?;
    loop {
        let values = dbus::properties(&connection, DARKMAN_TARGET).await?;
        let dark = dbus::get::<String>(&values, "Mode").map(|mode| mode == "dark");
        state.update(|system| system.dark = dark);
        dbus::changed(&mut signals, |_| ()).await?;
    }
}

pub async fn set_dark(state: &State, on: bool) -> Result<()> {
    let connection = Connection::session().await?;
    let mode = if on { "dark" } else { "light" };
    dbus::set(&connection, DARKMAN_TARGET, "Mode", mode).await?;
    if !state.wait(CONFIRM, |system| system.dark == Some(on)).await {
        bail!("darkman did not change the style");
    }
    Ok(())
}

pub async fn watch_do_not_disturb(state: State) -> Result<()> {
    let connection = Connection::session().await?;
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("ca.desrt.dconf.Writer")?
        .build();
    let mut signals = MessageStream::for_match_rule(rule, &connection, None).await?;
    loop {
        let on = dconf(&["read", DO_NOT_DISTURB]).await? == "true";
        state.update(|system| system.do_not_disturb = Some(on));
        if signals.next().await.is_none() {
            bail!("the D-Bus connection closed");
        }
    }
}

pub async fn set_do_not_disturb(state: &State, on: bool) -> Result<()> {
    dconf(&["write", DO_NOT_DISTURB, &on.to_string()]).await?;
    state.update(|system| system.do_not_disturb = Some(on));
    Ok(())
}

async fn dconf(arguments: &[&str]) -> Result<String> {
    let output = Command::new("dconf")
        .args(arguments)
        .output()
        .await
        .context("cannot run dconf")?;
    if !output.status.success() {
        bail!("dconf: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

/// Prevents the sleep of a closed laptop while the file is open.
#[derive(Clone, Default)]
pub struct Lid(Arc<Mutex<Option<OwnedFd>>>);

impl Lid {
    pub async fn set(&self, state: &State, sleep: bool) -> Result<()> {
        let mut inhibitor = self.0.lock().await;
        if sleep {
            *inhibitor = None;
        } else if inhibitor.is_none() {
            let connection = Connection::system().await?;
            let manager = (
                LOGIN,
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            );
            let body = (
                "handle-lid-switch",
                "Tatami",
                "The user turned off the sleep of the closed laptop",
                "block",
            );
            *inhibitor = Some(dbus::call(&connection, manager, "Inhibit", &body).await?);
        }
        state.update(|system| system.lid_sleep = Some(sleep));
        Ok(())
    }
}
