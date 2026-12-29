//! The colors. One color comes from the wallpaper, and the other colors derive from it.

use iced::Color;
use serde::{Deserialize, Deserializer};

use crate::config::config_dir;

/// The tint, if no file gives one.
const TINT: Color = Color::from_rgb8(0xa1, 0xca, 0xfd);
/// How opaque the glass is. The compositor blurs the things behind the glass, so the text stays
/// easy to read with these values.
const THIN: f32 = 0.69;
const THICK: f32 = 0.8;
/// The same without a blur. The things behind the glass are sharp, so the glass hides more of them.
const THIN_WITHOUT_BLUR: f32 = 0.8;
const THICK_WITHOUT_BLUR: f32 = 0.94;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// The color behind the workspaces. It is the color of the glass, but opaque.
    pub ground: Color,
    /// The bar and the small messages.
    pub glass: Color,
    /// The panels that have much text.
    pub glass_thick: Color,
    /// The line around the glass.
    pub rim: Color,
    pub label: Color,
    /// Text that is less important.
    pub label_dim: Color,
    /// The background of a part that is under the pointer.
    pub fill: Color,
    pub accent: Color,
    /// Text and icons on the accent.
    pub on_accent: Color,
    /// Errors, and things that need the user.
    pub red: Color,
    pub orange: Color,
    pub yellow: Color,
    pub green: Color,
    pub cyan: Color,
    /// The agents that work. No other part of the desktop uses it.
    pub purple: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::from_tint(TINT, true)
    }
}

impl Theme {
    pub const INVISIBLE: Self = Self {
        ground: Color::TRANSPARENT,
        glass: Color::TRANSPARENT,
        glass_thick: Color::TRANSPARENT,
        rim: Color::TRANSPARENT,
        label: Color::TRANSPARENT,
        label_dim: Color::TRANSPARENT,
        fill: Color::TRANSPARENT,
        accent: Color::TRANSPARENT,
        on_accent: Color::TRANSPARENT,
        red: Color::TRANSPARENT,
        orange: Color::TRANSPARENT,
        yellow: Color::TRANSPARENT,
        green: Color::TRANSPARENT,
        cyan: Color::TRANSPARENT,
        purple: Color::TRANSPARENT,
    };

    /// Makes all colors from one color. The glass, the text, and the accent get the hue of the
    /// tint. The six last colors do not change with the tint.
    pub fn from_tint(tint: Color, dark: bool) -> Self {
        let (_, chroma, hue) = to_oklch(tint);
        let tinted = |lightness, chroma| from_oklch(lightness, chroma, hue);
        // The lightness, the chroma, and the hue in degrees. The colors are darker on light glass.
        let fixed: [(f32, f32, f32); 6] = if dark {
            [
                (0.72, 0.17, 25.0),
                (0.78, 0.15, 60.0),
                (0.86, 0.14, 95.0),
                (0.8, 0.16, 150.0),
                (0.8, 0.11, 215.0),
                (0.76, 0.14, 300.0),
            ]
        } else {
            [
                (0.48, 0.18, 25.0),
                (0.55, 0.15, 55.0),
                (0.6, 0.13, 90.0),
                (0.52, 0.15, 150.0),
                (0.52, 0.11, 220.0),
                (0.5, 0.17, 300.0),
            ]
        };
        let [red, orange, yellow, green, cyan, purple] =
            fixed.map(|(lightness, chroma, degrees)| {
                from_oklch(lightness, chroma, degrees.to_radians())
            });
        // A pale wallpaper gives a tint with a low chroma. The accent and the dark glass have a
        // minimum chroma, so that they do not look gray. `from_oklch` decreases it if the screen
        // cannot show it.
        let (glass, label, label_dim, rim, accent, on_accent) = if dark {
            (
                tinted(0.24, chroma.clamp(0.065, 0.075)),
                tinted(0.97, 0.02),
                tinted(0.83, 0.055),
                tinted(0.96, 0.02).scale_alpha(0.2),
                tinted(0.76, chroma.clamp(0.15, 0.19)),
                tinted(0.18, 0.03),
            )
        } else {
            let label = tinted(0.22, 0.04);
            (
                tinted(0.965, chroma.min(0.024)),
                label,
                tinted(0.45, 0.07),
                // The shell has no shadows, so a white line is not visible on light glass.
                label.scale_alpha(0.16),
                tinted(0.52, chroma.clamp(0.15, 0.2)),
                tinted(0.99, 0.005),
            )
        };
        Self {
            ground: glass,
            glass: see_through(glass, THIN),
            glass_thick: see_through(glass, THICK),
            rim,
            label,
            label_dim,
            fill: label.scale_alpha(0.1),
            accent,
            on_accent,
            red,
            orange,
            yellow,
            green,
            cyan,
            purple,
        }
    }

    /// The colors for a compositor that does not blur the things behind the glass.
    pub fn without_blur(self) -> Self {
        Self {
            glass: see_through(self.ground, THIN_WITHOUT_BLUR),
            glass_thick: see_through(self.ground, THICK_WITHOUT_BLUR),
            ..self
        }
    }

    /// Whether the glass is dark.
    pub fn is_dark(self) -> bool {
        is_dark(self.ground)
    }

    /// Reads `~/.config/tatami/theme.json`. Uses the default colors if the file does not exist.
    pub fn load() -> Self {
        let Some(home) = std::env::home_dir() else {
            return Self::default();
        };
        let path = config_dir(&home).join("theme.json");
        let Ok(json) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse(&json).unwrap_or_else(|error| {
            tracing::warn!("cannot read {}: {error}", path.display());
            Self::default()
        })
    }

    fn parse(json: &str) -> serde_json::Result<Self> {
        let file: File = serde_json::from_str(json)?;
        let tint = file.tint.or(file.primary).unwrap_or(TINT);
        let dark = file.dark.or(file.surface.map(is_dark)).unwrap_or(true);
        Ok(Self::from_tint(tint, dark))
    }
}

/// The color for a part that has only the things behind the window behind it.
///
/// iced multiplies the color with the alpha in linear light, but a compositor adds the things behind
/// the window to the sRGB values. Without this change, light glass is always white.
pub fn see_through(color: Color, alpha: f32) -> Color {
    let weak = Color::from_rgb(color.r * alpha, color.g * alpha, color.b * alpha);
    let [red, green, blue, _] = weak.into_linear();
    Color::from_linear_rgba(red / alpha, green / alpha, blue / alpha, alpha)
}

/// The content of the file. All keys are optional.
#[derive(Deserialize)]
struct File {
    #[serde(default, deserialize_with = "color")]
    tint: Option<Color>,
    dark: Option<bool>,
    /// The old files have no tint. This color has the same hue.
    #[serde(default, deserialize_with = "color")]
    primary: Option<Color>,
    /// The old files do not say whether they are dark. This color shows it.
    #[serde(default, deserialize_with = "color")]
    surface: Option<Color>,
}

fn color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Color>, D::Error> {
    let text = String::deserialize(deserializer)?;
    let color = text.parse();
    color
        .map(Some)
        .map_err(|_| serde::de::Error::custom(format!("\"{text}\" is not a color")))
}

fn is_dark(color: Color) -> bool {
    to_oklch(color).0 < 0.6
}

/// The lightness, the chroma, and the hue in radians. See <https://bottosson.github.io/posts/oklab/>.
fn to_oklch(color: Color) -> (f32, f32, f32) {
    let [red, green, blue, _] = color.into_linear();
    let long = (0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue).cbrt();
    let medium = (0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue).cbrt();
    let short = (0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue).cbrt();
    let lightness = 0.210_454_26 * long + 0.793_617_8 * medium - 0.004_072_047 * short;
    let a = 1.977_998_5 * long - 2.428_592_2 * medium + 0.450_593_7 * short;
    let b = 0.025_904_037 * long + 0.782_771_77 * medium - 0.808_675_77 * short;
    (lightness, a.hypot(b), b.atan2(a))
}

/// An opaque color. Decreases the chroma until the screen can show the color.
fn from_oklch(lightness: f32, mut chroma: f32, hue: f32) -> Color {
    loop {
        let (a, b) = (chroma * hue.cos(), chroma * hue.sin());
        let long = (lightness + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let medium = (lightness - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let short = (lightness - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let parts = [
            4.076_741_7 * long - 3.307_711_6 * medium + 0.230_969_94 * short,
            -1.268_438 * long + 2.609_757_4 * medium - 0.341_319_38 * short,
            -0.004_196_086_3 * long - 0.703_418_6 * medium + 1.707_614_7 * short,
        ];
        let is_visible = parts.iter().all(|part| (-0.0005..=1.0005).contains(part));
        if is_visible || chroma < 0.002 {
            let [red, green, blue] = parts.map(|part| part.clamp(0.0, 1.0));
            return Color::from_linear_rgba(red, green, blue, 1.0);
        }
        chroma *= 0.93;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(color: Color) -> String {
        let [red, green, blue, _] = color.into_rgba8();
        format!("#{red:02x}{green:02x}{blue:02x}")
    }

    /// Each channel can differ by one step, because the numbers have 32 bits.
    fn assert_near(color: Color, expected: &str) {
        let expected: Color = expected.parse().unwrap();
        let (color, expected) = (color.into_rgba8(), expected.into_rgba8());
        let is_near = (0..3).all(|part| color[part].abs_diff(expected[part]) <= 1);
        assert!(is_near, "{color:?} is not {expected:?}");
    }

    #[test]
    fn derives_the_colors_from_the_tint() {
        let tint = "#d4648a".parse().unwrap();
        let theme = Theme::from_tint(tint, true);
        assert!(theme.is_dark());
        assert_near(theme.ground, "#3a0b1d");
        assert_near(theme.label, "#fef1f4");
        assert_near(theme.label_dim, "#e7b9c5");
        assert_near(theme.accent, "#fd85ac");
        assert_near(theme.on_accent, "#1c0c11");
        assert_eq!(theme.glass.a, THIN);
        assert_eq!(theme.glass_thick.a, THICK);
        let opaque = theme.without_blur();
        assert_eq!(opaque.glass.a, THIN_WITHOUT_BLUR);
        assert_eq!(opaque.glass_thick.a, THICK_WITHOUT_BLUR);
        assert_eq!((opaque.ground, opaque.label), (theme.ground, theme.label));
        assert_near(theme.red, "#fd736d");
        assert_near(theme.orange, "#fc9e47");
        assert_near(theme.yellow, "#eed059");
        assert_near(theme.green, "#66da85");
        assert_near(theme.cyan, "#5cd0ea");
        assert_near(theme.purple, "#bf9bfc");
        let theme = Theme::from_tint(tint, false);
        assert!(!theme.is_dark());
        assert_near(theme.ground, "#ffeff3");
        assert_near(theme.accent, "#aa3b64");
    }

    /// Glass in front of its own color must not change the color.
    #[test]
    fn the_glass_is_not_too_bright() {
        for dark in [true, false] {
            let theme = Theme::from_tint(TINT, dark);
            let sharp = theme.without_blur();
            for glass in [
                theme.glass,
                theme.glass_thick,
                sharp.glass,
                sharp.glass_thick,
            ] {
                let [red, green, blue, alpha] = glass.into_linear();
                let drawn = Color::from_linear_rgba(red * alpha, green * alpha, blue * alpha, 1.0);
                let add = |drawn: f32, behind: f32| drawn + behind * (1.0 - alpha);
                let ground = theme.ground;
                let seen = Color::from_rgb(
                    add(drawn.r, ground.r),
                    add(drawn.g, ground.g),
                    add(drawn.b, ground.b),
                );
                assert_near(seen, &hex(ground));
            }
        }
    }

    #[test]
    fn the_text_is_readable() {
        for tint in ["#d4648a", "#4f8f66", "#3f93c4", "#d08a3c", "#808080"] {
            for dark in [true, false] {
                let theme = Theme::from_tint(tint.parse().unwrap(), dark);
                let on_ground = |color: Color| color.relative_contrast(theme.ground);
                assert!(on_ground(theme.label) > 12.0, "{tint} {dark}");
                assert!(on_ground(theme.label_dim) > 4.5, "{tint} {dark}");
                assert!(on_ground(theme.accent) > 4.5, "{tint} {dark}");
                assert!(theme.on_accent.relative_contrast(theme.accent) > 4.5);
                let fixed = [
                    theme.red,
                    theme.orange,
                    theme.yellow,
                    theme.green,
                    theme.cyan,
                    theme.purple,
                ];
                // These colors are for icons and lines, not for small text.
                for color in fixed {
                    assert!(on_ground(color) > 3.0, "{tint} {dark} {}", hex(color));
                }
            }
        }
    }

    #[test]
    fn reads_the_file() {
        let tint = "#3f93c4".parse().unwrap();
        let theme = Theme::parse(r##"{"tint": "#3f93c4", "dark": false}"##).unwrap();
        assert_eq!(theme, Theme::from_tint(tint, false));
        let theme = Theme::parse(r##"{"tint": "#3f93c4"}"##).unwrap();
        assert_eq!(theme, Theme::from_tint(tint, true));
        assert_eq!(Theme::parse("{}").unwrap(), Theme::default());
        assert!(Theme::parse(r#"{"tint": "blue"}"#).is_err());
    }

    #[test]
    fn reads_the_old_file() {
        let dark = r##"{"surface": "#191c20", "outline": "#8d9199", "text": "#e1e2e8",
            "primary": "#a1cafd", "error": "#ffb4ab"}"##;
        assert_eq!(Theme::parse(dark).unwrap(), Theme::default());
        let light = r##"{"surface": "#f2f3fa", "outline": "#73777f", "text": "#191c20",
            "primary": "#37618e", "error": "#ba1a1a"}"##;
        let tint = "#37618e".parse().unwrap();
        assert_eq!(Theme::parse(light).unwrap(), Theme::from_tint(tint, false));
    }
}
