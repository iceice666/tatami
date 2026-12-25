//! Hibernation, restart, and shutdown through logind.

use anyhow::Result;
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
