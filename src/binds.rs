//! The keys that start the actions of Tatami, in its compositor and in niri.

use crate::action::Action;
use crate::keys::HardwareKey;

pub struct Bind {
    pub key: &'static str,
    pub title: &'static str,
    pub action: Action,
}

pub const BINDS: &[Bind] = &[
    Bind {
        key: "Mod+Space",
        title: "Open launcher",
        action: Action::Launcher,
    },
    Bind {
        key: "Mod+T",
        title: "Open terminal",
        action: Action::Terminal,
    },
    Bind {
        key: "Alt+G",
        title: "Toggle lazygit",
        action: Action::Lazygit,
    },
    Bind {
        key: "Alt+J",
        title: "Run just recipe",
        action: Action::Just,
    },
    Bind {
        key: "Alt+N",
        title: "Rename workspace",
        action: Action::Rename,
    },
    Bind {
        key: "Mod+Shift+Q",
        title: "Close workspace",
        action: Action::CloseWorkspace,
    },
    Bind {
        key: "Mod+Shift+V",
        title: "Open clipboard history",
        action: Action::Clipboard,
    },
    Bind {
        key: "Mod+A",
        title: "Open control center",
        action: Action::ControlCenter,
    },
    Bind {
        key: "Mod+P",
        title: "Open projection menu",
        action: Action::Projection,
    },
    Bind {
        key: "Mod+Print",
        title: "Record the screen, or stop",
        action: Action::Record,
    },
    // In the compositor of Tatami, this key also continues an AI agent.
    Bind {
        key: "Mod+Return",
        title: "Go to window that needs you",
        action: Action::Attention,
    },
];

/// These keys also work when the screen is locked, and they repeat.
pub const HARDWARE_KEYS: &[(&str, &str, HardwareKey)] = &[
    ("XF86AudioRaiseVolume", "Volume up", HardwareKey::VolumeUp),
    (
        "XF86AudioLowerVolume",
        "Volume down",
        HardwareKey::VolumeDown,
    ),
    ("XF86AudioMute", "Mute audio", HardwareKey::Mute),
    (
        "XF86AudioMicMute",
        "Mute microphone",
        HardwareKey::MuteMicrophone,
    ),
    (
        "XF86AudioPlay",
        "Play or pause media",
        HardwareKey::PlayPause,
    ),
    ("XF86AudioStop", "Stop media", HardwareKey::Stop),
    ("XF86AudioPrev", "Previous track", HardwareKey::Previous),
    ("XF86AudioNext", "Next track", HardwareKey::Next),
    (
        "XF86MonBrightnessUp",
        "Brightness up",
        HardwareKey::BrightnessUp,
    ),
    (
        "XF86MonBrightnessDown",
        "Brightness down",
        HardwareKey::BrightnessDown,
    ),
];

/// The action of a key, for the compositor of Tatami. Example: `Mod+Space`.
pub fn action(key: &str) -> Option<Action> {
    let is_key = |name: &str| name.eq_ignore_ascii_case(key);
    let bind = BINDS.iter().find(|bind| is_key(bind.key));
    let hardware = || HARDWARE_KEYS.iter().find(|(name, ..)| is_key(name));
    bind.map(|bind| bind.action.clone())
        .or_else(|| hardware().map(|(.., key)| Action::Key { key: *key }))
}
