//! The browser of an agent. It has its own profile, so it has no accounts and no history of the
//! user.

use std::fs::{File, create_dir_all, read_dir, remove_dir_all};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use freedesktop_desktop_entry::DesktopEntry;

const FIREFOX: [&str; 5] = ["firefox", "librewolf", "zen", "floorp", "waterfox"];
const CHROMIUM: [&str; 7] = [
    "chrom", "helium", "brave", "vivaldi", "opera", "edge", "thorium",
];

pub fn is_browser(entry: &DesktopEntry) -> bool {
    let categories = entry.categories().unwrap_or_default();
    categories.contains(&"WebBrowser")
}

/// The directory of a profile. It goes away together with this value.
pub struct Profile {
    path: PathBuf,
    /// Shows to the other agents that this one still uses the directory.
    _lock: File,
}

impl Profile {
    pub fn new(cache: &Path) -> Result<Self> {
        let all = cache.join("agent-browsers");
        remove_old(&all);
        let path = all.join(std::process::id().to_string());
        create_dir_all(&path).with_context(|| format!("cannot create {}", path.display()))?;
        let lock = File::create(path.join("lock"))?;
        lock.lock()?;
        Ok(Self { path, _lock: lock })
    }

    /// The options that make the browser use this profile.
    pub fn options(&self, entry: &DesktopEntry) -> Result<Vec<String>> {
        let id = entry.id().to_lowercase();
        let is_one_of = |names: &[&str]| names.iter().any(|name| id.contains(name));
        let path = self.path.join("profile");
        if is_one_of(&CHROMIUM) {
            Ok(vec![
                format!("--user-data-dir={}", path.display()),
                "--ozone-platform=wayland".into(),
                "--no-first-run".into(),
                // The tool `read_tree` needs this.
                "--force-renderer-accessibility".into(),
                "--no-default-browser-check".into(),
                // The browser must not ask for the passwords of the user.
                "--password-store=basic".into(),
            ])
        } else if is_one_of(&FIREFOX) {
            create_dir_all(&path)?;
            let path = path.display().to_string();
            Ok(vec!["--new-instance".into(), "--profile".into(), path])
        } else {
            bail!("Tatami does not know how to give the browser {id} a separate profile")
        }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // If the browser still writes files, the next agent removes the rest.
        if let Err(error) = remove_dir_all(&self.path) {
            tracing::debug!("cannot remove the profile of the browser: {error}");
        }
    }
}

/// Removes the profiles of agents that stopped.
fn remove_old(all: &Path) {
    for entry in read_dir(all).into_iter().flatten().flatten() {
        let path = entry.path();
        let lock = File::open(path.join("lock"));
        if lock.map_or(true, |lock| lock.try_lock().is_ok()) {
            let _ = remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> DesktopEntry {
        let path = format!("/{id}.desktop");
        let text = "[Desktop Entry]\nType=Application\nCategories=Network;WebBrowser;\n";
        DesktopEntry::from_str(path, text, None::<&[&str]>).unwrap()
    }

    #[test]
    fn each_browser_gets_the_options_for_its_profile() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::new(dir.path()).unwrap();
        let helium = entry("helium");
        assert!(is_browser(&helium));
        let options = profile.options(&helium).unwrap();
        let path = profile.path.join("profile").display().to_string();
        assert_eq!(options[0], format!("--user-data-dir={path}"));
        let options = profile.options(&entry("firefox")).unwrap();
        assert_eq!(options[2], path);
        assert!(profile.options(&entry("org.gnome.Epiphany")).is_err());
    }

    #[test]
    fn old_profiles_go_away() {
        let dir = tempfile::tempdir().unwrap();
        let all = dir.path().join("agent-browsers");
        create_dir_all(all.join("1/profile")).unwrap();
        File::create(all.join("1/lock")).unwrap();
        let profile = Profile::new(dir.path()).unwrap();
        assert!(!all.join("1").exists() && profile.path.exists());
        // A profile that is in use stays.
        remove_old(&all);
        let path = profile.path.clone();
        assert!(path.exists());
        drop(profile);
        assert!(!path.exists());
    }
}
