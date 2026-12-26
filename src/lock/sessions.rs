//! The users and the sessions on the login screen.

use std::path::{Path, PathBuf};

use freedesktop_desktop_entry::DesktopEntry;
use serde::{Deserialize, Serialize};

/// The last login. The user of the login screen must be able to write this file.
const LAST: &str = "/var/lib/tatami-login/last.json";
/// The session that the first login uses.
const DEFAULT: &str = "tatami";
/// The range for the accounts of people on most Linux systems.
const USER_IDS: std::ops::Range<u32> = 1000..60000;

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub id: String,
    pub name: String,
    /// A command for `sh`.
    pub command: String,
    pub desktops: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Last {
    user: String,
    session: String,
}

#[derive(Debug, Clone)]
pub struct Choices {
    users: Vec<String>,
    sessions: Vec<Session>,
    user: usize,
    session: usize,
}

impl Choices {
    pub fn load(directories: &[PathBuf]) -> Self {
        let directories = match directories {
            [] => default_directories(),
            _ => directories.to_vec(),
        };
        let users = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        let last = std::fs::read_to_string(LAST).ok();
        let last = last.and_then(|json| serde_json::from_str(&json).ok());
        Self::new(users_in(&users), read(&directories), last)
    }

    fn new(users: Vec<String>, sessions: Vec<Session>, last: Option<Last>) -> Self {
        let last = last.unwrap_or_default();
        let find = |id: &str| sessions.iter().position(|session| session.id == id);
        Self {
            user: users
                .iter()
                .position(|user| *user == last.user)
                .unwrap_or(0),
            session: find(&last.session).or_else(|| find(DEFAULT)).unwrap_or(0),
            users,
            sessions,
        }
    }

    pub fn user(&self) -> Option<&str> {
        self.users.get(self.user).map(String::as_str)
    }

    pub fn session(&self) -> Option<&Session> {
        self.sessions.get(self.session)
    }

    pub fn next_user(&mut self) {
        self.user = (self.user + 1) % self.users.len().max(1);
    }

    pub fn next_session(&mut self) {
        self.session = (self.session + 1) % self.sessions.len().max(1);
    }
}

/// Remembers the login for the next time.
pub fn save(user: &str, session: &Session) {
    let last = Last {
        user: user.into(),
        session: session.id.clone(),
    };
    let json = serde_json::to_string(&last).expect("two strings are always correct JSON");
    if let Err(error) = std::fs::write(LAST, json) {
        tracing::warn!("cannot write {LAST}: {error}");
    }
}

fn default_directories() -> Vec<PathBuf> {
    let data = std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/share".into());
    let data = std::env::split_paths(&data);
    data.map(|directory| directory.join("wayland-sessions"))
        .collect()
}

/// The accounts of people, from the text of `/etc/passwd`.
fn users_in(passwd: &str) -> Vec<String> {
    let user = |line: &str| {
        let fields: Vec<_> = line.split(':').collect();
        let [name, _, id, _, _, _, shell] = fields[..] else {
            return None;
        };
        let can_log_in = !shell.ends_with("/nologin") && !shell.ends_with("/false");
        let is_person = id.parse().is_ok_and(|id| USER_IDS.contains(&id));
        (is_person && can_log_in).then(|| name.to_owned())
    };
    passwd.lines().filter_map(user).collect()
}

fn read(directories: &[PathBuf]) -> Vec<Session> {
    let mut sessions: Vec<Session> = Vec::new();
    for directory in directories {
        let Ok(files) = std::fs::read_dir(directory) else {
            continue;
        };
        for file in files.flatten() {
            if let Some(session) = session(&file.path())
                // The first directory is the most important.
                && !sessions.iter().any(|other| other.id == session.id)
            {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by(|a, b| a.name.cmp(&b.name));
    sessions
}

fn session(path: &Path) -> Option<Session> {
    path.extension()
        .filter(|extension| *extension == "desktop")?;
    let entry = DesktopEntry::from_path(path, None::<&[&str]>).ok()?;
    if entry.hidden() || entry.no_display() {
        return None;
    }
    let desktops = entry.desktop_entry("DesktopNames").unwrap_or_default();
    let desktops = desktops.split(';').filter(|name| !name.is_empty());
    let id = path.file_stem()?.to_string_lossy().into_owned();
    Some(Session {
        name: entry
            .name::<&str>(&[])
            .map_or_else(|| id.clone(), |name| name.into_owned()),
        command: entry.exec()?.to_owned(),
        desktops: desktops.map(str::to_owned).collect(),
        id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_accounts_of_people() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\n\
            greeter:x:990:990::/var/empty:/bin/nologin\n\
            me:x:1000:100:Me:/home/me:/bin/fish\n\
            nixbld1:x:30001:30000::/var/empty:/bin/nologin\n\
            nobody:x:65534:65534::/var/empty:/bin/sh\n";
        assert_eq!(users_in(passwd), ["me"]);
    }

    #[test]
    fn reads_the_sessions_and_uses_the_last_one() {
        let directory = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let text = format!("[Desktop Entry]\nType=Application\n{text}");
            std::fs::write(directory.path().join(name), text).unwrap();
        };
        write(
            "tatami.desktop",
            "Name=Tatami\nExec=tatami-session\nDesktopNames=tatami\n",
        );
        write(
            "niri.desktop",
            "Name=Niri\nExec=niri-session -l\nDesktopNames=niri;GNOME;\n",
        );
        write("old.desktop", "Name=Old\nExec=old\nHidden=true\n");
        write("notes.txt", "Name=Notes\nExec=notes\n");
        let sessions = read(&[directory.path().into()]);
        let names: Vec<_> = sessions
            .iter()
            .map(|session| session.name.as_str())
            .collect();
        assert_eq!(names, ["Niri", "Tatami"]);
        assert_eq!(sessions[0].command, "niri-session -l");
        assert_eq!(sessions[0].desktops, ["niri", "GNOME"]);

        let users = vec!["me".to_owned(), "you".to_owned()];
        let first = Choices::new(users.clone(), sessions.clone(), None);
        assert_eq!(first.user(), Some("me"));
        assert_eq!(first.session().unwrap().id, "tatami");
        let last = Last {
            user: "you".into(),
            session: "niri".into(),
        };
        let mut next = Choices::new(users, sessions, Some(last));
        assert_eq!(next.user(), Some("you"));
        assert_eq!(next.session().unwrap().id, "niri");
        next.next_session();
        next.next_session();
        assert_eq!(next.session().unwrap().id, "niri");
    }

    #[test]
    fn works_without_users_and_sessions() {
        let mut choices = Choices::new(Vec::new(), Vec::new(), None);
        choices.next_user();
        choices.next_session();
        assert!(choices.user().is_none() && choices.session().is_none());
    }
}
