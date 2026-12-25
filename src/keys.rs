//! The keys for the volume, the brightness, and the media players.

use std::time::Duration;

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::ipc::{Osd, OsdKind};
use crate::system::audio::{Level, Target};
use crate::system::media::PlayerCommand;
use crate::system::{Control, Services};

const VOLUME_STEP: u8 = 5;
const BRIGHTNESS_STEP: u8 = 10;
/// The time in which the sound server normally reports a change.
const REPORT: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
pub enum HardwareKey {
    VolumeUp,
    VolumeDown,
    Mute,
    MuteMicrophone,
    BrightnessUp,
    BrightnessDown,
    PlayPause,
    Stop,
    Previous,
    Next,
}

/// Makes the change, and returns the message for the user.
pub async fn press(key: HardwareKey, services: &Services) -> Result<Option<Osd>> {
    use HardwareKey as Key;
    // A key that the user holds sends many events. Each one needs the result of the last one.
    static ORDER: Mutex<()> = Mutex::const_new(());
    let _order = ORDER.lock().await;
    let system = services.state.get();
    let osd = match key {
        Key::VolumeUp | Key::VolumeDown | Key::Mute => {
            let output = system.audio.as_ref().and_then(|audio| audio.output());
            let output = output.context("There is no sound output")?;
            let target = Target::Output(output.id.clone());
            let (control, level) = match key {
                Key::Mute => {
                    let muted = !output.level.muted;
                    let control = Control::Mute { target, muted };
                    (
                        control,
                        Level {
                            muted,
                            ..output.level
                        },
                    )
                }
                _ => {
                    let percent = step(output.level.percent, VOLUME_STEP, key == Key::VolumeUp);
                    let control = Control::Volume { target, percent };
                    (
                        control,
                        Level {
                            percent,
                            ..output.level
                        },
                    )
                }
            };
            services.run(control).await?;
            let is_done = services.state.wait(REPORT, |system| {
                let audio = system.audio.as_ref();
                let output = audio.and_then(|audio| audio.output());
                output.is_none_or(|output| output.level == level)
            });
            is_done.await;
            message("Volume", level)
        }
        Key::MuteMicrophone => {
            let input = system.audio.as_ref().and_then(|audio| audio.input());
            let input = input.context("There is no microphone")?;
            let muted = !input.level.muted;
            let target = Target::Input(input.id.clone());
            services.run(Control::Mute { target, muted }).await?;
            let is_done = services.state.wait(REPORT, |system| {
                let audio = system.audio.as_ref();
                let input = audio.and_then(|audio| audio.input());
                input.is_none_or(|input| input.level.muted == muted)
            });
            is_done.await;
            message(
                "Microphone",
                Level {
                    muted,
                    ..input.level
                },
            )
        }
        Key::BrightnessUp | Key::BrightnessDown => {
            let percent = system.brightness.context("There is no backlight")?;
            let percent = step(percent, BRIGHTNESS_STEP, key == Key::BrightnessUp).max(1);
            services.run(Control::Brightness(percent)).await?;
            let muted = false;
            message("Brightness", Level { percent, muted })
        }
        Key::PlayPause | Key::Stop | Key::Previous | Key::Next => {
            let playing = system.players.iter().find(|player| player.playing);
            let Some(player) = playing.or(system.players.first()) else {
                return Ok(None);
            };
            let command = match key {
                Key::PlayPause => PlayerCommand::PlayPause,
                Key::Stop => PlayerCommand::Stop,
                Key::Previous => PlayerCommand::Previous,
                _ => PlayerCommand::Next,
            };
            let bus = player.bus.clone();
            services.run(Control::Player { bus, command }).await?;
            return Ok(None);
        }
    };
    Ok(Some(osd))
}

/// The next multiple of the step, in percent.
fn step(percent: u8, step: u8, up: bool) -> u8 {
    let percent = percent.min(100);
    if up {
        (percent / step + 1).saturating_mul(step).min(100)
    } else {
        percent.div_ceil(step).saturating_sub(1) * step
    }
}

fn message(name: &str, level: Level) -> Osd {
    Osd {
        kind: OsdKind::Level(level),
        title: name.into(),
        detail: None,
        output: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stay_in_the_range() {
        assert_eq!(step(50, 5, true), 55);
        assert_eq!(step(52, 5, true), 55);
        assert_eq!(step(52, 5, false), 50);
        assert_eq!(step(50, 5, false), 45);
        assert_eq!(step(100, 10, true), 100);
        assert_eq!(step(130, 5, false), 95);
        assert_eq!(step(0, 10, false), 0);
    }
}
