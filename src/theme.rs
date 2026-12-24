//! The colors, from a file that themegen writes.

use std::path::PathBuf;

use iced::Color;
use serde::{Deserialize, Deserializer};

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Theme {
    #[serde(deserialize_with = "color")]
    pub surface: Color,
    #[serde(deserialize_with = "color")]
    pub outline: Color,
    #[serde(deserialize_with = "color")]
    pub text: Color,
    #[serde(deserialize_with = "color")]
    pub primary: Color,
    #[serde(deserialize_with = "color")]
    pub error: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            surface: Color::from_rgb8(0x19, 0x1c, 0x20),
            outline: Color::from_rgb8(0x8d, 0x91, 0x99),
            text: Color::from_rgb8(0xe1, 0xe2, 0xe8),
            primary: Color::from_rgb8(0xa1, 0xca, 0xfd),
            error: Color::from_rgb8(0xff, 0xb4, 0xab),
        }
    }
}

impl Theme {
    pub const INVISIBLE: Self = Self {
        surface: Color::TRANSPARENT,
        outline: Color::TRANSPARENT,
        text: Color::TRANSPARENT,
        primary: Color::TRANSPARENT,
        error: Color::TRANSPARENT,
    };

    /// Reads `~/.config/tatami/theme.json`. Uses the default colors if the file does not exist.
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        let Ok(json) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&json).unwrap_or_else(|error| {
            tracing::warn!("cannot read {}: {error}", path.display());
            Self::default()
        })
    }
}

fn path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".config")))?;
    Some(config.join("tatami/theme.json"))
}

fn color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Color, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse()
        .map_err(|_| serde::de::Error::custom(format!("\"{text}\" is not a color")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hex_colors() {
        let json = r##"{"surface": "#191c20", "outline": "#8d9199", "text": "#e1e2e8",
            "primary": "#a1cafd", "error": "#ffb4ab"}"##;
        assert_eq!(
            serde_json::from_str::<Theme>(json).unwrap(),
            Theme::default()
        );
        assert!(serde_json::from_str::<Theme>(&json.replace("#191c20", "blue")).is_err());
    }
}
