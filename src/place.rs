//! The project that a workspace belongs to.
//!
//! The name of a workspace is a path relative to `$HOME`. The name is the only source for this
//! data: Tatami does not store the connection between a workspace and a project anywhere else.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git::{self, Repo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The workspace has a name, but the name is not a repository. Examples: `home`, `scratch`.
    Named {
        name: String,
        /// The directory with this name, if there is one.
        dir: Option<PathBuf>,
    },
    Checkout(Checkout),
    /// The workspace has no name.
    Unbound,
}

/// One worktree of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    pub path: PathBuf,
    pub repo: String,
    pub branch: String,
}

impl From<Repo> for Checkout {
    fn from(repo: Repo) -> Self {
        Self {
            path: repo.root,
            repo: repo.name,
            branch: repo.branch,
        }
    }
}

impl Place {
    pub fn from_workspace_name(name: Option<&str>, home: &Path) -> Self {
        let Some(name) = name else {
            return Self::Unbound;
        };
        // `join` replaces the whole path if the name is an absolute path.
        let relative = match name {
            "~" => "",
            _ => name.strip_prefix("~/").unwrap_or(name),
        };
        let path = home.join(relative).canonicalize().ok();

        if let Some(repo) = path.as_deref().and_then(git::find) {
            return Self::Checkout(repo.into());
        }
        Self::Named {
            name: name.to_owned(),
            dir: path.filter(|path| path.is_dir()),
        }
    }

    /// The directory in which new terminals and commands start.
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Self::Named { dir, .. } => dir.as_deref(),
            Self::Checkout(checkout) => Some(&checkout.path),
            Self::Unbound => None,
        }
    }
}

/// The workspace name for a worktree root.
pub fn workspace_name(root: &Path, home: &Path) -> String {
    root.strip_prefix(home)
        .unwrap_or(root)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::golem;

    #[test]
    fn name_and_place_convert_both_ways() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let worktree = golem(&home.join("code")).join(".worktrees/fix-auth");

        let name = workspace_name(&worktree, &home);
        assert_eq!(name, "code/golem/.worktrees/fix-auth");

        let expected = Place::Checkout(Checkout {
            path: worktree.clone(),
            repo: "golem".into(),
            branch: "fix-auth".into(),
        });
        for name in [&*name, &format!("~/{name}"), worktree.to_str().unwrap()] {
            assert_eq!(Place::from_workspace_name(Some(name), &home), expected);
        }
    }

    #[test]
    fn names_that_are_not_repositories() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("music")).unwrap();

        let dir = |name| {
            let place = Place::from_workspace_name(Some(name), &home);
            assert!(matches!(place, Place::Named { .. }));
            place.dir().map(Path::to_owned)
        };
        assert_eq!(dir("scratch"), None);
        assert_eq!(dir("music"), Some(home.join("music")));
        assert_eq!(dir("~"), Some(home.clone()));
        assert_eq!(Place::from_workspace_name(None, &home), Place::Unbound);
    }
}
