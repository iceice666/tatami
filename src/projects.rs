//! The repositories in `~/code`, with their worktrees.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::git;
use crate::place::Checkout;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub main: Checkout,
    /// The linked worktrees, in the order of their branches.
    pub worktrees: Vec<Checkout>,
}

/// Finds the repositories that are direct children of `code`.
pub fn list(code: &Path) -> Vec<Project> {
    let Ok(dirs) = std::fs::read_dir(code) else {
        return Vec::new();
    };
    // A linked worktree can also be in `code`. It belongs to the project of its main worktree.
    let mains: BTreeSet<_> = dirs
        .filter_map(|dir| git::open(&dir.ok()?.path().canonicalize().ok()?))
        .map(|repo| repo.main_root)
        .collect();

    let mut projects: Vec<_> = mains
        .iter()
        .filter_map(|root| {
            let mut worktrees: Vec<Checkout> =
                git::worktrees(root).into_iter().map(Into::into).collect();
            worktrees.sort_by(|a, b| a.branch.cmp(&b.branch));
            Some(Project {
                main: git::open(root)?.into(),
                worktrees,
            })
        })
        .collect();
    projects.sort_by_cached_key(|project| project.main.repo.to_lowercase());
    projects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::{git, golem};

    #[test]
    fn each_worktree_belongs_to_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let code = dir.path().canonicalize().unwrap();
        let root = golem(&code);
        git(&root, &["worktree", "add", "-q", "-b", "a", "../golem-a"]);
        std::fs::create_dir(code.join("notes")).unwrap();

        let projects = list(&code);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].main.path, root);
        let worktrees: Vec<_> = projects[0]
            .worktrees
            .iter()
            .map(|worktree| (&*worktree.branch, worktree.path.clone()))
            .collect();
        assert_eq!(
            worktrees,
            [
                ("a", code.join("golem-a")),
                ("fix-auth", root.join(".worktrees/fix-auth"))
            ]
        );
    }
}
