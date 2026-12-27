//! The settings from `~/.config/tatami/config.json`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::idle::Rule;
use crate::lock;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The desktop IDs of the apps that open in the project directory of the workspace.
    pub dev_tools: Vec<String>,
    /// The command that locks the screen. The default is `tatami lock`.
    pub lock_command: Vec<String>,
    /// The commands that the compositor runs at the start of the session.
    pub startup: Vec<Vec<String>>,
    /// The IDs of the tray icons that the bar always shows. The others are visible only while the
    /// mouse is on the tray.
    pub tray_pinned: Vec<String>,
    /// The font of the bar. The default is the sans-serif font of the system.
    pub bar_font: Option<String>,
    /// What happens after some time without input.
    pub idle: Vec<Rule>,
    /// Whether the session locks before the computer sleeps.
    pub lock_before_sleep: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dev_tools: vec!["com.mitchellh.ghostty".into(), "med".into()],
            lock_command: Vec::new(),
            startup: Vec::new(),
            tray_pinned: Vec::new(),
            bar_font: None,
            idle: Vec::new(),
            lock_before_sleep: false,
        }
    }
}

impl Config {
    /// The command that locks the screen, if there is one that can work.
    pub fn lock(&self) -> Option<Vec<String>> {
        if !self.lock_command.is_empty() {
            return Some(self.lock_command.clone());
        }
        let program = std::env::current_exe().ok()?;
        let program = program.into_os_string().into_string().ok()?;
        lock::is_available().then(|| vec![program, "lock".into()])
    }

    pub fn load(home: &Path) -> Self {
        let path = config_dir(home).join("config.json");
        let Ok(json) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&json).unwrap_or_else(|error| {
            tracing::warn!("cannot read {}: {error}", path.display());
            Self::default()
        })
    }
}

/// Writes a file. A crash during the write does not destroy the old file.
pub fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("the path has no directory")?;
    std::fs::create_dir_all(dir)?;
    let new = path.with_extension("json.new");
    std::fs::write(&new, serde_json::to_string_pretty(value)?)?;
    std::fs::rename(new, path).with_context(|| format!("cannot write {}", path.display()))
}

pub fn config_dir(home: &Path) -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", home, ".config")
}

pub fn state_dir(home: &Path) -> PathBuf {
    xdg_dir("XDG_STATE_HOME", home, ".local/state")
}

pub fn cache_dir(home: &Path) -> PathBuf {
    xdg_dir("XDG_CACHE_HOME", home, ".cache")
}

fn xdg_dir(variable: &str, home: &Path, default: &str) -> PathBuf {
    std::env::var_os(variable)
        .map_or_else(|| home.join(default), PathBuf::from)
        .join("tatami")
}
