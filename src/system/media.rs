//! The media players, through MPRIS.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use zbus::message::Type;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream};

use super::State;
use super::dbus::{self, Values};

const PREFIX: &str = "org.mpris.MediaPlayer2";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    /// The D-Bus name.
    pub bus: String,
    /// The name of the app.
    pub name: String,
    pub title: String,
    pub artist: String,
    /// A URL.
    pub art: Option<String>,
    pub playing: bool,
    pub position: Option<Position>,
    pub can_go_next: bool,
    pub can_go_previous: bool,
}

/// MPRIS has no signal for the position. The shell calculates it from the time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// All times are in milliseconds.
    pub position: u64,
    pub length: u64,
    /// The time when the core read the position, since 1970.
    pub read_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayerCommand {
    PlayPause,
    Stop,
    Next,
    Previous,
}

impl Position {
    /// The position at a time.
    pub fn at(self, time: u64, playing: bool) -> u64 {
        let moved = if playing {
            time.saturating_sub(self.read_at)
        } else {
            0
        };
        (self.position + moved).min(self.length)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub async fn watch(state: State) -> Result<()> {
    let connection = Connection::session().await?;
    let players = MatchRule::builder()
        .msg_type(Type::Signal)
        .path(PATH)?
        .build();
    let names = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns(PREFIX)?
        .build();
    let mut signals = stream::select(
        MessageStream::for_match_rule(players, &connection, None).await?,
        MessageStream::for_match_rule(names, &connection, None).await?,
    );
    loop {
        let players = read(&connection).await?;
        state.update(|system| system.players = players);
        dbus::changed(&mut signals, |_| ()).await?;
    }
}

async fn read(connection: &Connection) -> Result<Vec<Player>> {
    let bus = (
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    );
    let mut names: Vec<String> = dbus::call(connection, bus, "ListNames", &()).await?;
    names.retain(|name| {
        name.strip_prefix(PREFIX)
            .is_some_and(|rest| rest.starts_with('.'))
    });
    names.sort();
    let mut players = stream::iter(names)
        .map(|name| async move {
            // One player that does not answer must not stop the others.
            let time = std::time::Duration::from_secs(1);
            tokio::time::timeout(time, read_player(connection, name)).await
        })
        .buffered(8)
        .filter_map(async |player| player.ok()?.ok()?)
        .collect::<Vec<_>>()
        .await;
    // The sort keeps the order of the names.
    players.sort_by_key(|player| !player.playing);
    Ok(players)
}

/// `None` if the player has no media.
async fn read_player(connection: &Connection, bus: String) -> Result<Option<Player>> {
    let values = dbus::properties(connection, (&bus, PATH, PLAYER)).await?;
    let app = dbus::properties(connection, (&bus, PATH, PREFIX)).await?;
    Ok(player(bus, &app, &values, now()))
}

fn player(bus: String, app: &Values, values: &Values, now: u64) -> Option<Player> {
    let metadata: Values = dbus::get(values, "Metadata").unwrap_or_default();
    let text = |key| dbus::get::<String>(&metadata, key).unwrap_or_default();
    let title = text("xesam:title");
    let status: String = dbus::get(values, "PlaybackStatus").unwrap_or_default();
    if title.is_empty() || status == "Stopped" {
        return None;
    }
    let flag = |key| dbus::get::<bool>(values, key).unwrap_or_default();
    let art = text("mpris:artUrl");
    let length = metadata.get("mpris:length").and_then(microseconds);
    let position = values.get("Position").and_then(microseconds);
    Some(Player {
        name: dbus::get(app, "Identity").unwrap_or_default(),
        title,
        artist: dbus::get::<Vec<String>>(&metadata, "xesam:artist")
            .unwrap_or_default()
            .join(", "),
        art: (!art.is_empty()).then_some(art),
        playing: status == "Playing",
        // A live stream has no length, or a length that is too large.
        position: length
            .filter(|length| (1..86_400_000).contains(length))
            .map(|length| Position {
                position: position.unwrap_or_default(),
                length,
                read_at: now,
            }),
        can_go_next: flag("CanGoNext"),
        can_go_previous: flag("CanGoPrevious"),
        bus,
    })
}

/// Reads a time in microseconds. Some players use a type that is not in the specification.
fn microseconds(value: &OwnedValue) -> Option<u64> {
    let number = i64::try_from(value)
        .ok()
        .or_else(|| u64::try_from(value).ok().and_then(|n| n.try_into().ok()))
        .or_else(|| f64::try_from(value).ok().map(|number| number as i64))?;
    Some(u64::try_from(number).ok()? / 1000)
}

pub async fn control(bus: &str, command: PlayerCommand) -> Result<()> {
    if !bus.starts_with(PREFIX) {
        bail!("{bus} is not a media player");
    }
    let connection = Connection::session().await?;
    let method = match command {
        PlayerCommand::PlayPause => "PlayPause",
        PlayerCommand::Stop => "Stop",
        PlayerCommand::Next => "Next",
        PlayerCommand::Previous => "Previous",
    };
    dbus::run(&connection, (bus, PATH, PLAYER), method, &()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_the_position() {
        let position = Position {
            position: 1_000,
            length: 5_000,
            read_at: 100,
        };
        assert_eq!(position.at(1_100, true), 2_000);
        assert_eq!(position.at(1_100, false), 1_000);
        assert_eq!(position.at(99_000, true), 5_000);
    }
}
