//! The installed apps, from their `.desktop` files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use freedesktop_desktop_entry::{DesktopEntry, Iter, default_paths, get_languages_from_env};
use serde::{Deserialize, Serialize};

const ICON_THEME: &str = "Papirus";
const ICON_SIZE: u16 = 64;

/// The data that the Launchpad needs to show an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// The desktop ID. It does not change when the app gets a new Nix store path.
    pub id: String,
    pub name: String,
    /// More texts that the search uses: the English name, the generic name, and the keywords.
    pub keywords: Vec<String>,
    pub icon: Option<PathBuf>,
}

/// All apps that a menu must show, in the order of their names.
pub fn list() -> Vec<App> {
    let locales = get_languages_from_env();
    let mut apps: Vec<_> = entries(default_paths(), &locales)
        .filter(is_visible)
        .map(|entry| app(&entry, &locales))
        .collect();
    apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.clone()));
    apps
}

pub fn find(id: &str) -> Result<DesktopEntry> {
    entries(default_paths(), &get_languages_from_env())
        .find(|entry| entry.id() == id)
        .with_context(|| format!("The app {id} is not installed"))
}

/// Whether a window with this app ID belongs to the app.
pub fn has_window(entry: &DesktopEntry, app_id: &str) -> bool {
    entry.id().eq_ignore_ascii_case(app_id)
        || entry
            .startup_wm_class()
            .is_some_and(|class| class.eq_ignore_ascii_case(app_id))
}

/// An entry in an earlier directory replaces the entries with the same ID in later directories.
fn entries(
    dirs: impl Iterator<Item = PathBuf>,
    locales: &[String],
) -> impl Iterator<Item = DesktopEntry> {
    let mut seen = HashSet::new();
    Iter::new(dirs)
        .filter_map(move |path| DesktopEntry::from_path(path, Some(locales)).ok())
        .filter(move |entry| seen.insert(entry.id().to_owned()))
}

fn is_visible(entry: &DesktopEntry) -> bool {
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let is_current = |names: Vec<&str>| desktops.split(':').any(|name| names.contains(&name));
    entry.type_() == Some("Application")
        && entry.exec().is_some()
        && !entry.no_display()
        && !entry.hidden()
        && entry.only_show_in().is_none_or(is_current)
        && !entry.not_show_in().is_some_and(is_current)
        && entry.try_exec().is_none_or(is_executable)
}

fn is_executable(program: &str) -> bool {
    if program.starts_with('/') {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

fn app(entry: &DesktopEntry, locales: &[String]) -> App {
    let name = entry
        .name(locales)
        .map_or_else(|| entry.id().to_owned(), Into::into);
    let keywords = [
        entry.desktop_entry("Name").map(Into::into),
        entry.generic_name(locales),
    ]
    .into_iter()
    .flatten()
    .chain(entry.keywords(locales).unwrap_or_default())
    .map(String::from)
    .filter(|keyword| !keyword.is_empty() && *keyword != name)
    .collect();

    App {
        id: entry.id().to_owned(),
        name,
        keywords,
        icon: entry.icon().and_then(icon),
    }
}

fn icon(name: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        return Some(name.into()).filter(|path: &PathBuf| path.is_file());
    }
    let lookup = || {
        freedesktop_icons::lookup(name)
            .with_theme(ICON_THEME)
            .with_size(ICON_SIZE)
    };
    // One lookup takes up to 10 ms. The cache can have a path that does not exist now.
    lookup()
        .with_cache()
        .find()
        .filter(|path| path.is_file())
        .or_else(|| lookup().find())
        // The shell cannot read the old XPM format.
        .filter(|path| {
            path.extension()
                .is_some_and(|kind| kind == "svg" || kind == "png")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, id: &str, extra: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let text = format!("[Desktop Entry]\nType=Application\nExec=true %U\n{extra}\n");
        std::fs::write(dir.join(format!("{id}.desktop")), text).unwrap();
    }

    #[test]
    fn earlier_directories_have_priority_and_hidden_entries_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (user, system) = (dir.path().join("user"), dir.path().join("system"));
        write(&user, "a", "Name=User A");
        write(&system, "a", "Name=System A");
        // This is how a user hides an app of the system.
        write(&user, "b", "Name=B\nHidden=true");
        write(&system, "b", "Name=B");
        write(&system, "c", "Name=C\nNoDisplay=true");
        write(&system, "d", "Name=D\nTryExec=/does/not/exist");
        write(
            &system,
            "e",
            "Name=E\nName[zh_TW]=戊\nKeywords=five;\nStartupWMClass=Eee",
        );

        let locales = ["zh_TW".to_owned()];
        let found: Vec<_> = entries([user, system].into_iter(), &locales)
            .filter(is_visible)
            .collect();
        let mut apps: Vec<_> = found.iter().map(|entry| app(entry, &locales)).collect();
        apps.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(apps.len(), 2, "{apps:?}");
        assert_eq!(apps[0].name, "User A");
        assert_eq!(apps[1].name, "戊");
        assert_eq!(apps[1].keywords, ["E", "five"]);

        let e = found.iter().find(|entry| entry.id() == "e").unwrap();
        assert!(has_window(e, "eee") && has_window(e, "e") && !has_window(e, "a"));
    }
}
