//! Reads the repository name and the branch from the files in `.git`.
//!
//! The core does this on each workspace switch, so it does not start a `git` process.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The root of the worktree that contains the path.
    pub root: PathBuf,
    /// The root of the main worktree. It is the same as `root` if this is the main worktree.
    pub main_root: PathBuf,
    /// The directory name of the main worktree. All linked worktrees have the same name.
    pub name: String,
    /// The branch, or `@` and a short commit hash if no branch is checked out.
    pub branch: String,
}

/// Finds the worktree that contains `path`.
pub fn find(path: &Path) -> Option<Repo> {
    path.ancestors().find_map(open)
}

/// The linked worktrees of the repository that has its main worktree at `main_root`.
pub fn worktrees(main_root: &Path) -> Vec<Repo> {
    let Ok(dirs) = fs::read_dir(main_root.join(".git/worktrees")) else {
        return Vec::new();
    };
    dirs.filter_map(|dir| {
        let dir = dir.ok()?.path();
        // The file has the path of the `.git` file in the worktree.
        let dot_git = dir.join(fs::read_to_string(dir.join("gitdir")).ok()?.trim());
        open(dot_git.canonicalize().ok()?.parent()?)
    })
    .collect()
}

/// Reads the worktree that has its root at `root`.
pub fn open(root: &Path) -> Option<Repo> {
    let git_dir = git_dir(root)?;
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(relative) => git_dir.join(relative.trim()).canonicalize().ok()?,
        Err(_) => git_dir,
    };

    // The common directory of a submodule is `.git/modules/<name>`, not `.git`.
    let main_root = if common_dir.ends_with(".git") {
        common_dir.parent()?
    } else {
        root
    };

    Some(Repo {
        root: root.to_owned(),
        main_root: main_root.to_owned(),
        name: main_root.file_name()?.to_string_lossy().into_owned(),
        branch: branch(head.trim()),
    })
}

/// `.git` is a directory in the main worktree, and a file with a path in a linked worktree.
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let link = fs::read_to_string(&dot_git).ok()?;
    Some(root.join(link.strip_prefix("gitdir:")?.trim()))
}

fn branch(head: &str) -> String {
    match head.strip_prefix("ref: ") {
        Some(name) => name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
        None => format!("@{}", head.get(..7).unwrap_or(head)),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::process::Command;

    pub fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git must be installed to run the tests");
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    /// Creates `<dir>/golem` on `main`, with a linked worktree for `fix-auth`.
    pub fn golem(dir: &Path) -> PathBuf {
        let root = dir.join("golem");
        fs::create_dir_all(root.join("src")).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix-auth",
                ".worktrees/fix-auth",
            ],
        );
        root
    }

    #[test]
    fn main_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = golem(dir.path());
        let expected = Repo {
            root: root.clone(),
            main_root: root.clone(),
            name: "golem".into(),
            branch: "main".into(),
        };
        assert_eq!(find(&root), Some(expected.clone()));
        assert_eq!(find(&root.join("src")), Some(expected));
    }

    #[test]
    fn linked_worktree_has_the_name_of_the_main_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = golem(dir.path()).join(".worktrees/fix-auth");
        let repo = find(&worktree).unwrap();
        assert_eq!(repo.root, worktree);
        assert_eq!(repo.main_root, dir.path().join("golem"));
        assert_eq!((&*repo.name, &*repo.branch), ("golem", "fix-auth"));
    }

    #[test]
    fn branch_with_a_slash_and_detached_head() {
        let dir = tempfile::tempdir().unwrap();
        let root = golem(dir.path());
        git(&root, &["switch", "-q", "-c", "feat/a"]);
        assert_eq!(find(&root).unwrap().branch, "feat/a");
        git(&root, &["switch", "-q", "--detach"]);
        let branch = find(&root).unwrap().branch;
        assert!(branch.starts_with('@') && branch.len() == 8, "{branch}");
    }

    #[test]
    fn not_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find(dir.path()), None);
    }
}
