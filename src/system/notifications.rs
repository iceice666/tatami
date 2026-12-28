//! The notification service of the desktop. The core has the D-Bus name, so the notifications stay
//! when the shell restarts. A file keeps them when the core restarts.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use zbus::zvariant::{OwnedValue, Structure, Value};
use zbus::{Connection, interface};

use super::media::now;
use super::{State, dbus, images};
use crate::apps;
use crate::ipc::Event;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The number of notifications in the list. The oldest ones leave first.
const LIMIT: usize = 50;
/// The largest length of a text, in characters.
const MAX_TEXT: usize = 2000;
const IMAGE_SIZE: u32 = 128;
/// The time until a notification that is not for the list disappears.
const TRANSIENT_TIME: Duration = Duration::from_secs(10);

/// The reasons for `NotificationClosed`.
const EXPIRED: u32 = 1;
const DISMISSED: u32 = 2;
const CLOSED: u32 = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notifications {
    /// The newest one is first.
    pub list: Vec<Notification>,
    /// The apps whose notifications open no window.
    pub muted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub id: u32,
    /// The name of the app.
    pub app: String,
    pub icon: Option<PathBuf>,
    pub image: Option<PathBuf>,
    pub summary: String,
    pub body: String,
    /// The buttons. The key `default` is for a click on the notification.
    pub actions: Vec<Button>,
    pub urgency: Urgency,
    /// In milliseconds since 1970.
    pub time: u64,
    pub unread: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Button {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Urgency {
    Low,
    Normal,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationControl {
    Close(u32),
    /// Removes the notifications of one app, or of all apps.
    Clear(Option<String>),
    /// The user clicked a button of the notification.
    Invoke {
        id: u32,
        key: String,
    },
    Read(u32),
    ReadAll,
    Mute {
        app: String,
        muted: bool,
    },
}

impl Notifications {
    pub fn unread(&self) -> usize {
        self.list.iter().filter(|item| item.unread).count()
    }

    pub fn get(&self, id: u32) -> Option<&Notification> {
        self.list.iter().find(|item| item.id == id)
    }
}

impl Notification {
    pub fn has_default(&self) -> bool {
        self.actions.iter().any(|button| button.key == "default")
    }
}

/// The content of the file.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    do_not_disturb: bool,
    notifications: Notifications,
}

/// The controls for the notifications.
#[derive(Clone)]
pub struct Center {
    state: State,
    connection: Arc<OnceLock<Connection>>,
}

struct Server {
    state: State,
    events: broadcast::Sender<Event>,
    images: PathBuf,
    last_id: AtomicU32,
}

impl Center {
    /// Reads the saved notifications, and starts the service.
    pub fn start(state: State, events: broadcast::Sender<Event>, dir: &Path) -> Self {
        let file = dir.join("notifications.json");
        let images = dir.join("images");
        let saved = read(&file).unwrap_or_else(|error| {
            tracing::warn!("cannot read {}: {error:#}", file.display());
            Saved::default()
        });
        let last_id = saved.notifications.list.iter().map(|item| item.id).max();
        state.update(|system| {
            system.do_not_disturb = Some(saved.do_not_disturb);
            system.notifications = saved.notifications;
        });
        let center = Self {
            state: state.clone(),
            connection: Arc::default(),
        };
        tokio::spawn(save(state.clone(), file, images.clone()));
        let server = Server {
            state,
            events,
            images,
            last_id: AtomicU32::new(last_id.unwrap_or(0)),
        };
        let slot = center.connection.clone();
        tokio::spawn(async move {
            match serve(server).await {
                Ok(connection) => drop(slot.set(connection)),
                Err(error) => tracing::error!("no notification service: {error:#}"),
            }
        });
        center
    }

    #[cfg(test)]
    pub fn without_service(state: State) -> Self {
        Self {
            state,
            connection: Arc::default(),
        }
    }

    pub async fn run(&self, control: NotificationControl) -> Result<()> {
        match control {
            NotificationControl::Close(id) => self.close(&[id]).await,
            NotificationControl::Clear(app) => {
                let list = self.state.get().notifications.list;
                let ids: Vec<_> = list
                    .iter()
                    .filter(|item| app.as_ref().is_none_or(|app| item.app == *app))
                    .map(|item| item.id)
                    .collect();
                self.close(&ids).await
            }
            NotificationControl::Invoke { id, key } => {
                let system = self.state.get();
                let item = system.notifications.get(id);
                let exists =
                    item.is_some_and(|item| item.actions.iter().any(|button| button.key == key));
                anyhow::ensure!(exists, "The notification does not exist now");
                self.signal("ActionInvoked", &(id, key)).await?;
                self.close(&[id]).await
            }
            NotificationControl::Read(id) => {
                self.read(|item| item.id == id);
                Ok(())
            }
            NotificationControl::ReadAll => {
                self.read(|_| true);
                Ok(())
            }
            NotificationControl::Mute { app, muted } => {
                self.state.update(|system| {
                    let list = &mut system.notifications.muted;
                    list.retain(|name| *name != app);
                    if muted {
                        list.push(app);
                    }
                });
                Ok(())
            }
        }
    }

    fn read(&self, condition: impl Fn(&Notification) -> bool) {
        self.state.update(|system| {
            for item in &mut system.notifications.list {
                item.unread &= !condition(item);
            }
        });
    }

    async fn close(&self, ids: &[u32]) -> Result<()> {
        for id in remove(&self.state, ids) {
            self.signal("NotificationClosed", &(id, DISMISSED)).await?;
        }
        Ok(())
    }

    async fn signal<B>(&self, name: &str, body: &B) -> Result<()>
    where
        B: Serialize + zbus::zvariant::DynamicType,
    {
        let connection = self.connection.get();
        let connection = connection.context("The notification service does not run")?;
        signal(connection, name, body).await
    }
}

async fn signal<B>(connection: &Connection, name: &str, body: &B) -> Result<()>
where
    B: Serialize + zbus::zvariant::DynamicType,
{
    let target = None::<&str>;
    Ok(connection
        .emit_signal(target, PATH, NAME, name, body)
        .await?)
}

/// A message from Tatami itself.
#[derive(Default)]
pub struct Message<'a> {
    pub app: &'a str,
    /// The name of an icon.
    pub icon: &'a str,
    pub title: &'a str,
    pub text: &'a str,
    pub is_critical: bool,
    /// The notification that this one replaces, or 0.
    pub replaces: u32,
}

/// Shows a message, and returns its ID. This uses D-Bus, because a different program can have the
/// service.
pub async fn send(connection: &Connection, message: Message<'_>) -> Result<u32> {
    let urgency = if message.is_critical { 2_u8 } else { 1 };
    let hints = HashMap::from([
        ("transient", Value::from(!message.is_critical)),
        ("urgency", Value::from(urgency)),
    ]);
    let actions: &[&str] = &[];
    let body = (
        message.app,
        message.replaces,
        message.icon,
        message.title,
        message.text,
        actions,
        hints,
        -1,
    );
    dbus::call(connection, (NAME, PATH, NAME), "Notify", &body).await
}

/// Closes a message of Tatami.
pub async fn close(connection: &Connection, id: u32) -> Result<()> {
    dbus::run(connection, (NAME, PATH, NAME), "CloseNotification", &id).await
}

/// Removes the notifications, and returns the IDs of those that existed.
fn remove(state: &State, ids: &[u32]) -> Vec<u32> {
    let mut removed = Vec::new();
    state.update(|system| {
        let list = &mut system.notifications.list;
        list.retain(|item| {
            let must_go = ids.contains(&item.id);
            removed.extend(must_go.then_some(item.id));
            !must_go
        });
    });
    removed
}

async fn serve(server: Server) -> Result<Connection> {
    let connection = Connection::session().await?;
    connection.object_server().at(PATH, server).await?;
    dbus::wait_for_name(&connection, NAME).await?;
    Ok(connection)
}

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[expect(
        clippy::too_many_arguments,
        reason = "the protocol has these arguments"
    )]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _expire_timeout: i32,
        #[zbus(connection)] connection: &Connection,
    ) -> u32 {
        let id = match replaces_id {
            0 => self.last_id.fetch_add(1, Ordering::Relaxed) + 1,
            id => {
                self.last_id.fetch_max(id, Ordering::Relaxed);
                id
            }
        };
        let is_transient = dbus::get::<bool>(&hints, "transient").unwrap_or(false);
        let images = self.images.clone();
        // Reading images and looking for icons can take some milliseconds.
        let item = tokio::task::spawn_blocking(move || {
            let entry = dbus::get::<String>(&hints, "desktop-entry");
            let name = |text: String| Some(text).filter(|text| !text.is_empty());
            Notification {
                id,
                icon: find_icon(&app_icon, &images)
                    .or_else(|| apps::window_icon(entry.as_deref()?))
                    .or_else(|| apps::window_icon(&app_name)),
                app: name(app_name)
                    .or(entry)
                    .unwrap_or_else(|| "Notification".into()),
                image: find_image(&hints, &images),
                summary: plain(&summary),
                body: plain(&body),
                actions: buttons(actions),
                urgency: match dbus::get::<u8>(&hints, "urgency") {
                    Some(0) => Urgency::Low,
                    Some(2) => Urgency::Critical,
                    _ => Urgency::Normal,
                },
                time: now(),
                unread: true,
            }
        });
        let Ok(item) = item.await else {
            return id;
        };

        let mut is_quiet = false;
        let mut old = Vec::new();
        self.state.update(|system| {
            is_quiet = system.do_not_disturb == Some(true)
                || system.notifications.muted.contains(&item.app);
            let list = &mut system.notifications.list;
            list.retain(|other| other.id != id);
            list.insert(0, item);
            old = list.drain(LIMIT.min(list.len())..).collect();
        });
        for item in old {
            let _ = signal(connection, "NotificationClosed", &(item.id, EXPIRED)).await;
        }
        if !is_quiet {
            let _ = self.events.send(Event::Popup(id));
        }
        if is_transient {
            let (state, connection) = (self.state.clone(), connection.clone());
            tokio::spawn(async move {
                tokio::time::sleep(TRANSIENT_TIME).await;
                for id in remove(&state, &[id]) {
                    let _ = signal(&connection, "NotificationClosed", &(id, EXPIRED)).await;
                }
            });
        }
        id
    }

    async fn close_notification(&self, id: u32, #[zbus(connection)] connection: &Connection) {
        for id in remove(&self.state, &[id]) {
            let _ = signal(connection, "NotificationClosed", &(id, CLOSED)).await;
        }
    }

    fn get_capabilities(&self) -> Vec<&str> {
        vec!["actions", "body", "icon-static", "persistence"]
    }

    fn get_server_information(&self) -> (&str, &str, &str, &str) {
        ("Tatami", "Tatami", env!("CARGO_PKG_VERSION"), "1.2")
    }
}

/// The list has the keys and the labels alternately.
fn buttons(actions: Vec<String>) -> Vec<Button> {
    let mut actions = actions.into_iter();
    let mut buttons = Vec::new();
    while let (Some(key), Some(label)) = (actions.next(), actions.next()) {
        let label = if label.is_empty() { key.clone() } else { label };
        buttons.push(Button { key, label });
    }
    buttons
}

/// Removes the markup. Some apps send it, although `GetCapabilities` does not have it.
fn plain(text: &str) -> String {
    const TAGS: [&str; 6] = ["a", "b", "i", "u", "img", "br"];
    let mut result = String::new();
    let mut rest = text.trim();
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        result.push_str(before);
        let name = tag[1..].trim_start_matches('/');
        let name_end = name.find(|letter: char| !letter.is_ascii_alphanumeric());
        let name = name[..name_end.unwrap_or(name.len())].to_ascii_lowercase();
        match tag.find('>') {
            Some(end) if TAGS.contains(&&*name) => {
                if name == "br" {
                    result.push('\n');
                }
                rest = &tag[end + 1..];
            }
            _ => {
                result.push('<');
                rest = &tag[1..];
            }
        }
    }
    result.push_str(rest);
    for (code, letter) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        result = result.replace(code, letter);
    }
    result.chars().take(MAX_TEXT).collect()
}

fn find_image(hints: &HashMap<String, OwnedValue>, dir: &Path) -> Option<PathBuf> {
    let pixels = |name: &str| pixels(hints.get(name)?, dir).ok();
    let file = |name: &str| find_icon(&dbus::get::<String>(hints, name)?, dir);
    pixels("image-data")
        .or_else(|| pixels("image_data"))
        .or_else(|| file("image-path"))
        .or_else(|| file("image_path"))
        .or_else(|| pixels("icon_data"))
}

fn pixels(value: &Value<'_>, dir: &Path) -> Result<PathBuf> {
    let fields = value.downcast_ref::<&Structure<'_>>()?.fields();
    let number = |index: usize| -> Result<i32> {
        Ok(fields.get(index).context("short image")?.downcast_ref()?)
    };
    let has_alpha = fields.get(3).context("short image")?.downcast_ref()?;
    let data: Vec<u8> = fields
        .get(6)
        .context("short image")?
        .try_clone()?
        .try_into()?;
    let image = images::from_rows(number(0)?, number(1)?, number(2)?, has_alpha, &data)?;
    images::store(dir, image, IMAGE_SIZE)
}

/// The name of an icon, a path, or a URL.
fn find_icon(name: &str, dir: &Path) -> Option<PathBuf> {
    let path = images::local_file(name).or_else(|| name.starts_with('/').then(|| name.into()));
    let Some(path) = path else {
        return (!name.is_empty()).then(|| apps::icon(name)).flatten();
    };
    if path.extension().is_some_and(|kind| kind == "svg") {
        return path.is_file().then_some(path);
    }
    // The app can delete the file soon, so keep a copy.
    images::store(dir, images::read(&path).ok()?, IMAGE_SIZE).ok()
}

fn read(file: &Path) -> Result<Saved> {
    match fs::read(file) {
        Ok(json) => Ok(serde_json::from_slice(&json)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(error) => Err(error.into()),
    }
}

/// Writes the file after each change.
async fn save(state: State, file: PathBuf, images: PathBuf) {
    let mut changes = state.subscribe();
    let mut last = Saved::default();
    loop {
        let new = {
            let system = changes.borrow_and_update();
            let on = system.do_not_disturb.unwrap_or(false);
            let is_same = last.do_not_disturb == on && last.notifications == system.notifications;
            (!is_same).then(|| Saved {
                do_not_disturb: on,
                notifications: system.notifications.clone(),
            })
        };
        if let Some(new) = new {
            if let Err(error) = write(&file, &new) {
                tracing::warn!("cannot write {}: {error:#}", file.display());
            }
            let list = &new.notifications.list;
            let files = list.iter().flat_map(|item| [&item.icon, &item.image]);
            images::clean(
                &images,
                &files.flatten().map(|path| &**path).collect::<Vec<_>>(),
            );
            last = new;
        }
        if changes.changed().await.is_err() {
            return;
        }
    }
}

fn write(file: &Path, saved: &Saved) -> Result<()> {
    fs::create_dir_all(file.parent().context("the file has no directory")?)?;
    let new = file.with_extension("new");
    let _ = fs::remove_file(&new);
    // Notifications can have private text.
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    serde_json::to_writer(output, saved)?;
    Ok(fs::rename(new, file)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, app: &str) -> Notification {
        Notification {
            id,
            app: app.into(),
            icon: None,
            image: None,
            summary: String::new(),
            body: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            time: 0,
            unread: true,
        }
    }

    #[test]
    fn removes_only_markup() {
        assert_eq!(
            plain("<b>Hi</b> <a href=\"x\">you</a><br/>&amp;lt;"),
            "Hi you\n&lt;"
        );
        assert_eq!(plain("a < b, Vec<String> <"), "a < b, Vec<String> <");
        assert_eq!(plain("中文 <i>字"), "中文 字");
    }

    #[test]
    fn reads_the_buttons_in_pairs() {
        let actions = ["default", "", "reply", "Reply", "extra"].map(String::from);
        let buttons = buttons(actions.into());
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].label, "default");
        assert_eq!(buttons[1].label, "Reply");
    }

    #[test]
    fn saves_and_reads_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new/notifications.json");
        assert_eq!(read(&file).unwrap(), Saved::default());
        let saved = Saved {
            do_not_disturb: true,
            notifications: Notifications {
                list: vec![item(3, "a")],
                muted: vec!["b".into()],
            },
        };
        write(&file, &saved).unwrap();
        write(&file, &saved).unwrap();
        assert_eq!(read(&file).unwrap(), saved);
        let mode = std::os::unix::fs::PermissionsExt::mode(&file.metadata().unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn controls_change_the_list() {
        let state = State::default();
        state.update(|system| {
            system.notifications.list = vec![item(3, "a"), item(2, "b"), item(1, "a")];
        });
        let center = Center::without_service(state.clone());
        center.run(NotificationControl::Read(3)).await.unwrap();
        assert_eq!(state.get().notifications.unread(), 2);
        for muted in [true, true, false, true] {
            let app = "a".to_owned();
            center
                .run(NotificationControl::Mute { app, muted })
                .await
                .unwrap();
        }
        assert_eq!(state.get().notifications.muted, ["a"]);
        assert_eq!(remove(&state, &[1, 3, 9]), [3, 1]);
        assert_eq!(state.get().notifications.list.len(), 1);
    }
}
