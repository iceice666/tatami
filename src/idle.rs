//! What happens after some time without input, and before the computer sleeps.
//!
//! The compositor measures the time. The core asks for it with the protocol `ext-idle-notify-v1`,
//! which Tatami and niri have. An app that shows a video stops the time.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Deserialize;
use tokio::process::Command as Process;
use tokio::sync::mpsc;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    Event, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

use crate::config::Config;

/// logind waits 5 seconds before the sleep, if the administrator did not change this.
const SLEEP_DELAY: Duration = Duration::from_secs(4);

/// A step that the core does after a time without input.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The time without input, in seconds.
    pub after: u32,
    pub run: Step,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Lock,
    /// The next input turns on the screens again.
    ScreensOff,
    Command(Vec<String>),
}

/// Sends the index of a rule each time its time without input is over.
struct Watcher(mpsc::UnboundedSender<usize>);

impl Dispatch<ExtIdleNotificationV1, usize> for Watcher {
    fn event(
        watcher: &mut Self,
        _: &ExtIdleNotificationV1,
        event: Event,
        rule: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, Event::Idled) {
            let _ = watcher.0.send(*rule);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Watcher {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Watcher: ExtIdleNotifierV1);
delegate_noop!(Watcher: ignore WlSeat);

/// The time of a rule in milliseconds, for the compositor.
fn milliseconds(rule: &Rule) -> u32 {
    rule.after.saturating_mul(1000)
}

fn run(times: &[u32], sender: mpsc::UnboundedSender<usize>) -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Watcher>(&connection)?;
    let handle = queue.handle();
    let notifier = globals.bind::<ExtIdleNotifierV1, _, _>(&handle, 1..=1, ());
    let notifier = notifier.context("the compositor does not have the protocol")?;
    let seat = globals.bind::<WlSeat, _, _>(&handle, 1..=1, ());
    let seat = seat.context("there is no keyboard and no pointer")?;
    for (rule, time) in times.iter().enumerate() {
        notifier.get_idle_notification(*time, &seat, &handle, rule);
    }
    let mut watcher = Watcher(sender);
    loop {
        queue.blocking_dispatch(&mut watcher)?;
    }
}

/// Gives the index of a rule each time its time without input is over. Without rules, the channel
/// is closed.
pub fn watch(rules: &[Rule]) -> mpsc::UnboundedReceiver<usize> {
    let (sender, steps) = mpsc::unbounded_channel();
    let times: Vec<u32> = rules.iter().map(milliseconds).collect();
    if !times.is_empty() {
        std::thread::spawn(move || {
            if let Err(error) = run(&times, sender) {
                tracing::warn!("cannot measure the time without input: {error:#}");
            }
        });
    }
    steps
}

/// Locks the session before the computer sleeps. Returns when the session is locked, or when
/// logind does not wait longer.
pub async fn lock_for_sleep(home: &Path) {
    let config = Config::load(home);
    let Some(mut command) = config.lock() else {
        tracing::warn!("there is no lock screen for the sleep");
        return;
    };
    // The lock screen of Tatami returns when the session is locked. A different one must do the
    // same with its own options.
    if config.lock_command.is_empty() {
        command.push("--daemonize".into());
    }
    let mut process = Process::new(&command[0]);
    let status = process.args(&command[1..]).stdin(Stdio::null()).status();
    match tokio::time::timeout(SLEEP_DELAY, status).await {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => tracing::warn!("the lock screen stopped: {status}"),
        Ok(Err(error)) => tracing::warn!("cannot start the lock screen: {error}"),
        Err(_) => tracing::warn!("the lock screen was not ready before the sleep"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_have_the_steps() {
        let json = r#"[
            { "after": 300, "run": "lock" },
            { "after": 600, "run": "screens-off" },
            { "after": 1200, "run": { "command": ["systemctl", "suspend"] } }
        ]"#;
        let rules: Vec<Rule> = serde_json::from_str(json).unwrap();
        let steps: Vec<&Step> = rules.iter().map(|rule| &rule.run).collect();
        let suspend = Step::Command(vec!["systemctl".into(), "suspend".into()]);
        assert_eq!(steps, [&Step::Lock, &Step::ScreensOff, &suspend]);
        assert_eq!(milliseconds(&rules[0]), 300_000);
        assert!(serde_json::from_str::<Rule>(r#"{ "after": 5, "run": "sleep" }"#).is_err());
    }

    #[test]
    fn a_long_time_is_not_a_short_time() {
        let rule = Rule {
            after: u32::MAX,
            run: Step::Lock,
        };
        assert_eq!(milliseconds(&rule), u32::MAX);
    }
}
