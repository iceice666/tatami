//! The installed apps, from their `.desktop` files.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use freedesktop_desktop_entry::{DesktopEntry, Iter, default_paths, get_languages_from_env};
use serde::{Deserialize, Serialize};

const ICON_THEME: &str = "Papirus";
const ICON_SIZE: u16 = 64;
/// Papirus has icons with one color in this size.
const TRAY_ICON_SIZE: u16 = 24;
/// The time until Tatami looks again for an icon that did not exist.
const SEARCH_AGAIN: Duration = Duration::from_secs(60);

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

/// Finds an app by its desktop ID or its name, or by a part of the name if only one app has it.
pub fn search(name: &str) -> Result<DesktopEntry> {
    let apps = list();
    let id = match_name(&apps, name)?;
    find(&id)
}

fn match_name(apps: &[App], name: &str) -> Result<String> {
    let wanted = name.to_lowercase();
    let texts = |app: &App| {
        let texts = [&app.id, &app.name].into_iter().chain(&app.keywords);
        texts.map(|text| text.to_lowercase()).collect::<Vec<_>>()
    };
    let id = |app: &&App| app.id.to_lowercase() == wanted;
    let exact = |app: &&App| app.name.to_lowercase() == wanted;
    let first = apps.iter().find(id).or_else(|| apps.iter().find(exact));
    if let Some(app) = first {
        return Ok(app.id.clone());
    }
    let has_part = |app: &&App| texts(app).iter().any(|text| text.contains(&wanted));
    let found: Vec<&App> = apps.iter().filter(has_part).collect();
    match found[..] {
        [app] => Ok(app.id.clone()),
        [] => bail!("The app \"{name}\" is not installed"),
        _ => {
            let names = found.iter().map(|app| format!("{} ({})", app.name, app.id));
            let names: Vec<String> = names.collect();
            bail!("More than one app matches \"{name}\": {}", names.join(", "))
        }
    }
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

/// The icon of the app that a window or a notification belongs to.
pub fn window_icon(app_id: &str) -> Option<PathBuf> {
    static CACHE: Mutex<BTreeMap<String, (Option<PathBuf>, Instant)>> = Mutex::new(BTreeMap::new());
    let cached = CACHE.lock().unwrap().get(app_id).cloned();
    match cached {
        Some((Some(path), _)) if path.is_file() => return Some(path),
        // The user can install the app later.
        Some((None, time)) if time.elapsed() < SEARCH_AGAIN => return None,
        _ => {}
    }
    let path = entries(default_paths(), &[])
        .find(|entry| has_window(entry, app_id))
        .and_then(|entry| icon(entry.icon()?))
        .or_else(|| icon(app_id))
        .or_else(|| icon(&app_id.to_lowercase()));
    let result = (path.clone(), Instant::now());
    CACHE.lock().unwrap().insert(app_id.into(), result);
    path
}

/// A small icon for the bar. `directory` is the icon directory of the app itself.
pub fn tray_icon(name: &str, directory: Option<&str>, dark: bool) -> Option<PathBuf> {
    if name.starts_with('/') {
        return icon(name);
    }
    let own = directory.into_iter().flat_map(|directory| {
        let sizes = [
            "",
            "hicolor/scalable/apps",
            "hicolor/48x48/apps",
            "hicolor/32x32/apps",
        ];
        let files = |size| ["svg", "png"].map(|kind| format!("{size}/{name}.{kind}"));
        let directory = Path::new(directory);
        sizes
            .into_iter()
            .flat_map(files)
            .map(|file| directory.join(file.trim_start_matches('/')))
    });
    own.into_iter().find(|path| path.is_file()).or_else(|| {
        let theme = if dark {
            "Papirus-Dark"
        } else {
            "Papirus-Light"
        };
        themed(name, theme, TRAY_ICON_SIZE)
    })
}

pub fn icon(name: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        return Some(name.into()).filter(|path: &PathBuf| path.is_file());
    }
    themed(name, ICON_THEME, ICON_SIZE)
}

fn themed(name: &str, theme: &str, size: u16) -> Option<PathBuf> {
    let lookup = || {
        freedesktop_icons::lookup(name)
            .with_theme(theme)
            .with_size(size)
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

        assert_eq!(match_name(&apps, "E").unwrap(), "e");
        assert_eq!(match_name(&apps, "user a").unwrap(), "a");
        assert_eq!(match_name(&apps, "five").unwrap(), "e");
        let error = match_name(&apps, "").unwrap_err().to_string();
        assert!(error.ends_with("User A (a), 戊 (e)"), "{error}");
        assert!(match_name(&apps, "nothing").is_err());

        let e = found.iter().find(|entry| entry.id() == "e").unwrap();
        assert!(has_window(e, "eee") && has_window(e, "e") && !has_window(e, "a"));
    }
}
