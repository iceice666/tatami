//! The order of the apps in the Launchpad.
//!
//! The layout keeps the apps that are not installed at the moment. They are hidden, and they
//! return to their old position after the next installation.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Item {
    /// A desktop ID.
    App(String),
    Folder {
        name: String,
        apps: Vec<String>,
    },
}

impl Layout {
    pub fn load(path: &Path) -> Self {
        let Ok(json) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&json).unwrap_or_else(|error| {
            // The next save replaces the file, so keep a copy of it.
            let copy = path.with_extension("json.bad");
            tracing::warn!(
                "cannot read {}: {error}. The old file is now {}.",
                path.display(),
                copy.display()
            );
            let _ = std::fs::rename(path, copy);
            Self::default()
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("the path has no directory")?;
        std::fs::create_dir_all(dir)?;
        // A crash during the write must not destroy the old file.
        let new = path.with_extension("json.new");
        std::fs::write(&new, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(new, path).with_context(|| format!("cannot write {}", path.display()))
    }

    /// Adds the new apps at the end. Returns whether there were new apps.
    pub fn add_new<'a>(&mut self, ids: impl Iterator<Item = &'a str>) -> bool {
        let known: HashSet<_> = self.items.iter().flat_map(Item::apps).cloned().collect();
        let old_len = self.items.len();
        self.items.extend(
            ids.filter(|id| !known.contains(*id))
                .map(|id| Item::App(id.to_owned())),
        );
        self.items.len() > old_len
    }

    /// Moves an item to a gap. Gap `n` is before the item that has the index `n` now.
    pub fn move_item(&mut self, from: usize, gap: usize) {
        move_in(&mut self.items, from, gap);
    }

    /// Moves an app into a folder, or creates a folder from two apps.
    pub fn merge(&mut self, from: usize, onto: usize) {
        let Item::App(app) = &self.items[from] else {
            return;
        };
        if from == onto {
            return;
        }
        let app = app.clone();
        match &mut self.items[onto] {
            Item::Folder { apps, .. } => apps.push(app),
            item @ Item::App(_) => {
                let Item::App(first) = item.clone() else {
                    unreachable!()
                };
                *item = Item::Folder {
                    name: "Folder".into(),
                    apps: vec![first, app],
                };
            }
        }
        self.items.remove(from);
    }

    pub fn move_in_folder(&mut self, folder: usize, from: usize, gap: usize) {
        if let Item::Folder { apps, .. } = &mut self.items[folder] {
            move_in(apps, from, gap);
        }
    }

    /// Moves an app out of a folder to the position after the folder. A folder with only one
    /// remaining app becomes that app.
    pub fn take_out(&mut self, folder: usize, app: usize) {
        let Item::Folder { apps, .. } = &mut self.items[folder] else {
            return;
        };
        let app = apps.remove(app);
        if let [last] = &**apps {
            self.items[folder] = Item::App(last.clone());
        }
        self.items.insert(folder + 1, Item::App(app));
    }

    pub fn rename(&mut self, folder: usize, new_name: &str) {
        if let Item::Folder { name, .. } = &mut self.items[folder] {
            new_name.clone_into(name);
        }
    }
}

impl Item {
    pub fn apps(&self) -> &[String] {
        match self {
            Self::App(id) => std::slice::from_ref(id),
            Self::Folder { apps, .. } => apps,
        }
    }
}

fn move_in<T>(items: &mut Vec<T>, from: usize, gap: usize) {
    let item = items.remove(from);
    items.insert(if gap > from { gap - 1 } else { gap }, item);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> Item {
        Item::App(id.into())
    }

    fn folder(apps: &[&str]) -> Item {
        Item::Folder {
            name: "Folder".into(),
            apps: apps.iter().map(|id| (*id).into()).collect(),
        }
    }

    fn layout(items: impl Into<Vec<Item>>) -> Layout {
        Layout {
            items: items.into(),
        }
    }

    #[test]
    fn new_apps_are_at_the_end_and_removed_apps_keep_their_position() {
        let mut layout = layout([app("b"), folder(&["a", "x"])]);
        assert!(!layout.add_new(["a", "b"].into_iter()));
        assert!(layout.add_new(["a", "b", "c"].into_iter()));
        assert_eq!(layout.items, [app("b"), folder(&["a", "x"]), app("c")]);
        // "b" is not installed now. Its item stays.
        assert!(!layout.add_new(["a", "c"].into_iter()));
        assert_eq!(layout.items[0], app("b"));
    }

    #[test]
    fn move_to_a_gap() {
        for (from, gap, expected) in [
            (0, 2, ["b", "a", "c"]),
            (0, 3, ["b", "c", "a"]),
            (2, 0, ["c", "a", "b"]),
            (1, 1, ["a", "b", "c"]),
            (1, 2, ["a", "b", "c"]),
        ] {
            let mut layout = layout([app("a"), app("b"), app("c")]);
            layout.move_item(from, gap);
            assert_eq!(layout.items, expected.map(app), "{from} to {gap}");
        }
    }

    #[test]
    fn create_fill_and_remove_a_folder() {
        let mut layout = layout([app("a"), app("b"), app("c")]);
        layout.merge(0, 2);
        assert_eq!(layout.items, [app("b"), folder(&["c", "a"])]);
        layout.merge(0, 1);
        assert_eq!(layout.items, [folder(&["c", "a", "b"])]);
        layout.move_in_folder(0, 2, 0);
        assert_eq!(layout.items, [folder(&["b", "c", "a"])]);
        layout.take_out(0, 0);
        assert_eq!(layout.items, [folder(&["c", "a"]), app("b")]);
        layout.take_out(0, 1);
        assert_eq!(layout.items, [app("c"), app("a"), app("b")]);
    }

    #[test]
    fn a_folder_cannot_be_in_a_folder() {
        let items = [folder(&["a", "b"]), folder(&["c", "d"])];
        let mut layout = layout(items.clone());
        layout.merge(0, 1);
        assert_eq!(layout.items, items);
    }

    #[test]
    fn file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tatami/launchpad.json");
        assert_eq!(Layout::load(&path), Layout::default());

        let layout = layout([app("a"), folder(&["b", "c"])]);
        layout.save(&path).unwrap();
        assert_eq!(Layout::load(&path), layout);

        std::fs::write(&path, "{").unwrap();
        assert_eq!(Layout::load(&path), Layout::default());
        assert!(path.with_extension("json.bad").exists());
    }
}
