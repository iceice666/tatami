//! Hibernation, restart, and shutdown through logind.

use anyhow::{Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use zbus::Connection;

use super::{State, dbus};

const MANAGER: (&str, &str, &str) = (
    "org.freedesktop.login1",
    "/org/freedesktop/login1",
    "org.freedesktop.login1.Manager",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionAction {
    /// The core runs the command from the settings.
    Lock,
    /// The core tells the compositor to stop.
    LogOut,
    Hibernate,
    Restart,
    ShutDown,
}

/// Finds the actions that are possible.
pub async fn check(state: State) {
    let hibernate = async {
        let connection = Connection::system().await?;
        let answer: String = dbus::call(&connection, MANAGER, "CanHibernate", &()).await?;
        anyhow::Ok(matches!(&*answer, "yes" | "challenge"))
    };
    let can_hibernate = hibernate.await.unwrap_or(false);
    state.update(|system| system.can_hibernate = can_hibernate);
}

pub async fn run(action: SessionAction) -> Result<()> {
    let method = match action {
        SessionAction::Hibernate => "Hibernate",
        SessionAction::Restart => "Reboot",
        SessionAction::ShutDown => "PowerOff",
        SessionAction::Lock | SessionAction::LogOut => unreachable!("the core handles this action"),
    };
    let connection = Connection::system().await?;
    // `true` permits a question for the password.
    dbus::run(&connection, MANAGER, method, &(true,)).await
}

/// Reports `true` when the computer starts to shut down or to restart, and `false` if this stops.
/// logind sends the signal before it stops the programs of the session.
pub async fn watch_shutdown(report: impl Fn(bool)) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, MANAGER.0).await?;
    while let Some(signal) = signals.next().await {
        let signal = signal?;
        let header = signal.header();
        if header
            .member()
            .is_none_or(|name| name != "PrepareForShutdown")
        {
            continue;
        }
        if let Ok(starts) = signal.body().deserialize::<bool>() {
            report(starts);
        }
    }
    bail!("the D-Bus connection closed")
}
