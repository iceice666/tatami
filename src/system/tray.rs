//! The icons that the apps put into the bar: `StatusNotifierItem`, with menus from DBusMenu.
//!
//! The core has the D-Bus name of the watcher, so the icons stay when the shell restarts. Each app
//! has its own task and a time limit, so an app that does not answer cannot stop the others.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{OnceCell, mpsc};
use tokio::task::AbortHandle;
use zbus::message::{Header, Type};
use zbus::names::{BusName, UniqueName};
use zbus::zvariant::{OwnedValue, Structure, Value};
use zbus::{Connection, MatchRule, MessageStream, interface};

use super::dbus::{self, Values};
use super::{State, images};
use crate::apps;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const DEFAULT_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
/// The time in which an app must answer.
const ANSWER: Duration = Duration::from_secs(1);
const ICON_SIZE: u32 = 48;
/// The largest number of menu levels.
const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tray {
    pub items: Vec<Item>,
    /// The open menu.
    pub menu: Option<Menu>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The D-Bus name and the path of the object.
    pub address: String,
    /// The name that the app uses for itself. It is the same after a restart.
    pub id: String,
    pub title: String,
    pub status: Status,
    pub icon: Option<PathBuf>,
    /// The app has only a menu.
    pub only_menu: bool,
    /// The path of the menu object.
    pub menu: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// The icon is not important, so the bar does not show it.
    Passive,
    Active,
    NeedsAttention,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Menu {
    /// The address of the tray item.
    pub item: String,
    pub entries: Vec<Entry>,
    /// `false` until the app sends the entries.
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub toggle: Option<Toggle>,
    pub icon: Option<PathBuf>,
    /// The entries of the submenu, if this entry has one.
    pub children: Option<Vec<Entry>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toggle {
    /// Only one entry of a group can be on.
    pub radio: bool,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrayControl {
    /// The first mouse button. Opens the menu if the app has only a menu.
    Activate(String),
    /// The middle mouse button.
    Secondary(String),
    OpenMenu(String),
    /// Tells the app that the user opened a submenu.
    OpenSubmenu(i32),
    CloseMenu,
    /// Selects an entry of the open menu, and closes the menu.
    Select(i32),
    Scroll {
        item: String,
        /// 120 for each step of the wheel. Positive values are up or left.
        delta: i32,
        horizontal: bool,
    },
}

impl Tray {
    pub fn get(&self, address: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.address == address)
    }
}

/// Splits an address into the D-Bus name and the path.
fn split(address: &str) -> (&str, &str) {
    let slash = address.find('/').unwrap_or(address.len());
    address.split_at(slash)
}

/// The controls for the tray.
#[derive(Clone)]
pub struct Client {
    state: State,
    icons: PathBuf,
    connection: Arc<OnceCell<Connection>>,
    /// The task that reads the open menu again after a change.
    menu: Arc<Mutex<Option<AbortHandle>>>,
}

impl Client {
    pub fn new(state: State) -> Self {
        let runtime =
            std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into);
        Self {
            state,
            icons: runtime.join("tatami-icons"),
            connection: Arc::default(),
            menu: Arc::default(),
        }
    }

    /// Starts the watcher.
    pub fn start(&self) {
        let client = self.clone();
        tokio::spawn(async move {
            // The icons of the last session are not necessary.
            let _ = std::fs::remove_dir_all(&client.icons);
            if let Err(error) = client.serve().await {
                tracing::error!("no system tray: {error:#}");
            }
        });
    }

    async fn connection(&self) -> Result<&Connection> {
        let connect = || async { Ok(Connection::session().await?) };
        self.connection.get_or_try_init(connect).await
    }

    async fn serve(&self) -> Result<()> {
        let connection = self.connection().await?;
        let (sender, mut new_items) = mpsc::unbounded_channel();
        let items = Arc::new(Mutex::new(HashSet::new()));
        let watcher = Watcher {
            items: items.clone(),
            sender,
        };
        connection.object_server().at(WATCHER_PATH, watcher).await?;
        dbus::wait_for_name(connection, WATCHER).await?;
        signal(connection, "StatusNotifierHostRegistered", &()).await?;

        while let Some(address) = new_items.recv().await {
            let (client, connection) = (self.clone(), connection.clone());
            let items = items.clone();
            tokio::spawn(async move {
                if let Err(error) = client.watch_item(&connection, &address).await {
                    tracing::warn!("the tray item {address} has an error: {error:#}");
                }
                client.state.update(|system| {
                    let tray = &mut system.tray;
                    tray.items.retain(|item| item.address != address);
                    tray.menu.take_if(|menu| menu.item == address);
                });
                items.lock().unwrap().remove(&address);
                let _ = signal(&connection, "StatusNotifierItemUnregistered", &address).await;
            });
        }
        Ok(())
    }

    /// Reads the item after each change, until the app disconnects.
    async fn watch_item(&self, connection: &Connection, address: &str) -> Result<()> {
        let (name, path) = split(address);
        let changes = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BusName::try_from(name)?)?
            .path(path)?
            .interface(ITEM)?
            .build();
        let owner = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg(0, name)?
            .build();
        let mut changes = MessageStream::for_match_rule(changes, connection, None).await?;
        let mut owner = MessageStream::for_match_rule(owner, connection, None).await?;
        let has_owner = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &name,
            )
            .await?;
        if !has_owner.body().deserialize::<bool>()? {
            return Ok(());
        }
        // The icon theme has different icons for a dark and a light bar.
        let mut system = self.state.subscribe();
        let mut tries = 0;
        loop {
            let dark = system.borrow_and_update().dark.unwrap_or(true);
            match self.read_item(connection, address, dark).await {
                Ok(item) => {
                    tries = 0;
                    self.state.update(|system| put(&mut system.tray, item));
                }
                // Some apps register before their object is ready.
                Err(error) if tries < 5 => {
                    tracing::debug!("cannot read the tray item {address}: {error:#}");
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(200 * tries)).await;
                    continue;
                }
                Err(error) => tracing::warn!("cannot read the tray item {address}: {error:#}"),
            }
            tokio::select! {
                _ = owner.next() => return Ok(()),
                result = dbus::changed(&mut changes, |_| ()) => result?,
                result = system.wait_for(|system| system.dark.unwrap_or(true) != dark) => {
                    result?;
                }
            }
        }
    }

    async fn read_item(&self, connection: &Connection, address: &str, dark: bool) -> Result<Item> {
        let (name, path) = split(address);
        let values = answer(dbus::properties(connection, (name, path, ITEM))).await?;
        let (address, icons) = (address.to_owned(), self.icons.clone());
        let item = move || item(address, &values, dark, &icons);
        Ok(tokio::task::spawn_blocking(item).await?)
    }

    pub async fn run(&self, control: TrayControl) -> Result<()> {
        tracing::debug!("{control:?}");
        match control {
            TrayControl::Activate(address) => {
                let item = self.item(&address)?;
                if item.only_menu && item.menu.is_some() {
                    return self.open_menu(item).await;
                }
                match self.call_item(&address, "Activate", &(0, 0)).await {
                    // The app has no such method, so its menu is the only possible action.
                    Err(zbus::Error::MethodError(name, ..))
                        if name.ends_with(".UnknownMethod") && item.menu.is_some() =>
                    {
                        self.open_menu(item).await
                    }
                    result => explain(&item, result),
                }
            }
            TrayControl::Secondary(address) => {
                let item = self.item(&address)?;
                match self.call_item(&address, "SecondaryActivate", &(0, 0)).await {
                    // Not all apps have an action for this button.
                    Err(zbus::Error::MethodError(..)) => Ok(()),
                    result => explain(&item, result),
                }
            }
            TrayControl::Scroll {
                item: address,
                delta,
                horizontal,
            } => {
                let item = self.item(&address)?;
                let direction = if horizontal { "horizontal" } else { "vertical" };
                let body = (delta, direction);
                match self.call_item(&address, "Scroll", &body).await {
                    Err(zbus::Error::MethodError(..)) => Ok(()),
                    result => explain(&item, result),
                }
            }
            TrayControl::OpenMenu(address) => {
                let item = self.item(&address)?;
                if item.menu.is_none() {
                    let result = self.call_item(&address, "ContextMenu", &(0, 0)).await;
                    return explain(&item, result);
                }
                self.open_menu(item).await
            }
            TrayControl::OpenSubmenu(entry) => {
                let (item, path) = self.current_menu()?;
                let connection = self.connection().await?;
                self.about_to_show(connection, &item, &path, entry).await?;
                self.read_menu(connection, &item, &path).await
            }
            TrayControl::CloseMenu => {
                self.close_menu().await;
                Ok(())
            }
            TrayControl::Select(entry) => {
                let (item, path) = self.current_menu()?;
                let connection = self.connection().await?;
                let result = event(connection, &item, &path, entry, "clicked").await;
                self.close_menu().await;
                explain(&item, result)
            }
        }
    }

    fn item(&self, address: &str) -> Result<Item> {
        let tray = self.state.get().tray;
        let item = tray.get(address).cloned();
        item.context("The app is not in the tray now")
    }

    fn current_menu(&self) -> Result<(Item, String)> {
        let menu = self.state.get().tray.menu;
        let item = self.item(&menu.context("The menu is closed")?.item)?;
        let path = item.menu.clone().context("The app has no menu now")?;
        Ok((item, path))
    }

    async fn call_item<B>(&self, address: &str, method: &str, body: &B) -> zbus::Result<()>
    where
        B: Serialize + zbus::zvariant::DynamicType,
    {
        let connection = self.connection().await;
        let connection = connection.map_err(|error| zbus::Error::Failure(error.to_string()))?;
        let (name, path) = split(address);
        let call = connection.call_method(Some(name), path, Some(ITEM), method, body);
        in_time(call).await.map(drop)
    }

    async fn open_menu(&self, item: Item) -> Result<()> {
        self.close_menu().await;
        let path = item.menu.clone().context("The app has no menu")?;
        let connection = self.connection().await?;
        let (name, _) = split(&item.address);
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BusName::try_from(name)?)?
            .path(&*path)?
            .interface(MENU)?
            .build();
        let mut changes = MessageStream::for_match_rule(rule, connection, None).await?;

        self.state.update(|system| {
            system.tray.menu = Some(Menu {
                item: item.address.clone(),
                entries: Vec::new(),
                ready: false,
            });
        });
        let result = match self.about_to_show(connection, &item, &path, 0).await {
            Ok(()) => self.read_menu(connection, &item, &path).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.state.update(|system| system.tray.menu = None);
            return Err(error);
        }
        let (client, connection) = (self.clone(), connection.clone());
        let task = tokio::spawn(async move {
            while dbus::changed(&mut changes, |_| ()).await.is_ok() {
                if let Err(error) = client.read_menu(&connection, &item, &path).await {
                    tracing::debug!("cannot read the menu again: {error:#}");
                }
            }
        });
        let old = self.menu.lock().unwrap().replace(task.abort_handle());
        if let Some(old) = old {
            old.abort();
        }
        Ok(())
    }

    async fn close_menu(&self) {
        if let Some(task) = self.menu.lock().unwrap().take() {
            task.abort();
        }
        let Ok((item, path)) = self.current_menu() else {
            return;
        };
        self.state.update(|system| system.tray.menu = None);
        if let Ok(connection) = self.connection().await {
            self.tell(connection, &item, &path, 0, "closed");
        }
    }

    /// Sends an event. The user must not wait for the answer.
    fn tell(
        &self,
        connection: &Connection,
        item: &Item,
        path: &str,
        entry: i32,
        kind: &'static str,
    ) {
        let (connection, item, path) = (connection.clone(), item.clone(), path.to_owned());
        tokio::spawn(async move { drop(event(&connection, &item, &path, entry, kind).await) });
    }

    /// The app can change the menu now. Many apps do not have this method, so only a missing answer
    /// is an error.
    async fn about_to_show(
        &self,
        connection: &Connection,
        item: &Item,
        path: &str,
        entry: i32,
    ) -> Result<()> {
        let (name, _) = split(&item.address);
        let call = connection.call_method(Some(name), path, Some(MENU), "AboutToShow", &entry);
        if let Err(error @ zbus::Error::InputOutput(_)) = in_time(call).await {
            return explain(item, Err(error));
        }
        self.tell(connection, item, path, entry, "opened");
        Ok(())
    }

    async fn read_menu(&self, connection: &Connection, item: &Item, path: &str) -> Result<()> {
        let (name, _) = split(&item.address);
        let body = (0, -1, Vec::<String>::new());
        let call = connection.call_method(Some(name), path, Some(MENU), "GetLayout", &body);
        let reply = match in_time(call).await {
            Ok(reply) => reply,
            Err(error) => return explain(item, Err(error)),
        };
        type Layout = (u32, (i32, Values, Vec<OwnedValue>));
        let (_, (_, _, children)): Layout = reply.body().deserialize()?;
        let dark = self.state.get().dark.unwrap_or(true);
        let icons = self.icons.clone();
        let read = move || {
            let read = |child: &OwnedValue| entry(child, dark, &icons, 0);
            children.iter().filter_map(read).collect::<Vec<_>>()
        };
        let entries = tokio::task::spawn_blocking(read).await?;
        self.state.update(|system| {
            // The user can close the menu before the app answers.
            let menu = system.tray.menu.as_mut();
            if let Some(menu) = menu.filter(|menu| menu.item == item.address) {
                menu.entries = tidy(entries);
                menu.ready = true;
            }
        });
        Ok(())
    }
}

/// An app that does not answer gives the error `InputOutput`.
async fn in_time<T>(call: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    let error = || std::io::Error::from(std::io::ErrorKind::TimedOut);
    tokio::time::timeout(ANSWER, call)
        .await
        .unwrap_or_else(|_| Err(error().into()))
}

async fn answer<T>(call: impl Future<Output = Result<T>>) -> Result<T> {
    let result = tokio::time::timeout(ANSWER, call).await;
    result.unwrap_or_else(|_| Err(anyhow!("no answer")))
}

fn explain(item: &Item, result: zbus::Result<()>) -> Result<()> {
    let name = if item.title.is_empty() {
        &item.id
    } else {
        &item.title
    };
    match result {
        Ok(()) => Ok(()),
        Err(zbus::Error::InputOutput(_)) => bail!("{name} does not answer"),
        Err(error) => bail!("{name}: {error}"),
    }
}

async fn event(
    connection: &Connection,
    item: &Item,
    path: &str,
    entry: i32,
    kind: &str,
) -> zbus::Result<()> {
    let (name, _) = split(&item.address);
    let time = (super::media::now() / 1000) as u32;
    let body = (entry, kind, Value::from(0), time);
    let call = connection.call_method(Some(name), path, Some(MENU), "Event", &body);
    in_time(call).await.map(drop)
}

async fn signal<B>(connection: &Connection, name: &str, body: &B) -> zbus::Result<()>
where
    B: Serialize + zbus::zvariant::DynamicType,
{
    let target = None::<&str>;
    connection
        .emit_signal(target, WATCHER_PATH, WATCHER, name, body)
        .await
}

/// Adds or replaces the item. The order does not change when an app starts again.
fn put(tray: &mut Tray, item: Item) {
    tray.items.retain(|other| other.address != item.address);
    tray.items.push(item);
    tray.items
        .sort_by_cached_key(|item| (item.id.to_lowercase(), item.address.clone()));
}

fn item(address: String, values: &Values, dark: bool, icons: &Path) -> Item {
    let text = |name| dbus::get::<String>(values, name).filter(|text| !text.is_empty());
    let status = match text("Status").as_deref() {
        Some("Passive") => Status::Passive,
        Some("NeedsAttention") => Status::NeedsAttention,
        _ => Status::Active,
    };
    let theme = text("IconThemePath");
    let icon = |name, pixels| {
        let find = |name: String| apps::tray_icon(&name, theme.as_deref(), dark);
        text(name)
            .and_then(find)
            .or_else(|| pixmap(values.get(pixels)?, icons))
    };
    let attention = (status == Status::NeedsAttention)
        .then(|| icon("AttentionIconName", "AttentionIconPixmap"))
        .flatten();
    let menu = dbus::get::<zbus::zvariant::OwnedObjectPath>(values, "Menu");
    Item {
        id: text("Id").unwrap_or_else(|| address.clone()),
        title: text("Title").unwrap_or_default(),
        status,
        icon: attention.or_else(|| icon("IconName", "IconPixmap")),
        only_menu: dbus::get(values, "ItemIsMenu").unwrap_or(false),
        // Some apps use these paths if they have no menu.
        menu: menu
            .map(|path| path.to_string())
            .filter(|path| path != "/" && path != "/NO_DBUSMENU"),
        address,
    }
}

/// The largest picture of the list.
fn pixmap(value: &Value<'_>, icons: &Path) -> Option<PathBuf> {
    let pictures: Vec<(i32, i32, Vec<u8>)> = value.try_clone().ok()?.try_into().ok()?;
    let (width, height, pixels) = pictures.into_iter().max_by_key(|picture| picture.0)?;
    let image = images::from_argb(width, height, pixels).ok()?;
    images::store(icons, image, ICON_SIZE).ok()
}

fn entry(value: &Value<'_>, dark: bool, icons: &Path, depth: usize) -> Option<Entry> {
    let fields = value.downcast_ref::<&Structure<'_>>().ok()?.fields();
    let [id, values, children] = fields else {
        return None;
    };
    let values: HashMap<String, OwnedValue> = values.try_clone().ok()?.try_into().ok()?;
    if dbus::get::<bool>(&values, "visible") == Some(false) {
        return None;
    }
    let text = |name| dbus::get::<String>(&values, name).filter(|text| !text.is_empty());
    let Value::Array(children) = children else {
        return None;
    };
    let children: Vec<_> = children
        .iter()
        .filter(|_| depth < MAX_DEPTH)
        // Each child is in a variant.
        .map(|child| match child {
            Value::Value(inner) => &**inner,
            child => child,
        })
        .filter_map(|child| entry(child, dark, icons, depth + 1))
        .collect();
    let has_children =
        !children.is_empty() || text("children-display").as_deref() == Some("submenu");
    let picture = || {
        let data: Vec<u8> = dbus::get(&values, "icon-data")?;
        let image = image::load_from_memory(&data).ok()?;
        images::store(icons, image, ICON_SIZE).ok()
    };
    Some(Entry {
        id: id.downcast_ref().ok()?,
        label: label(&text("label").unwrap_or_default()),
        enabled: dbus::get(&values, "enabled").unwrap_or(true),
        separator: text("type").as_deref() == Some("separator"),
        toggle: text("toggle-type").map(|kind| Toggle {
            radio: kind == "radio",
            on: dbus::get::<i32>(&values, "toggle-state") == Some(1),
        }),
        icon: text("icon-name")
            .and_then(|name| apps::tray_icon(&name, None, dark))
            .or_else(picture),
        children: has_children.then(|| tidy(children)),
    })
}

/// One underscore marks the letter for the keyboard. Two underscores are one underscore.
fn label(text: &str) -> String {
    let mut result = String::new();
    let mut letters = text.chars();
    while let Some(letter) = letters.next() {
        result.extend(match letter {
            '_' => letters.next(),
            letter => Some(letter),
        });
    }
    result
}

/// Removes the separators that separate nothing.
fn tidy(entries: Vec<Entry>) -> Vec<Entry> {
    let mut result: Vec<Entry> = Vec::new();
    for entry in entries {
        let is_useful = !entry.separator || result.last().is_some_and(|last| !last.separator);
        if is_useful {
            result.push(entry);
        }
    }
    result.pop_if(|last| last.separator);
    result
}

struct Watcher {
    items: Arc<Mutex<HashSet<String>>>,
    sender: mpsc::UnboundedSender<String>,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(UniqueName::to_string);
        let sender = sender.ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?;
        // The argument is a path, or a name whose owner is normally the sender.
        let address = if service.starts_with('/') {
            zbus::zvariant::ObjectPath::try_from(&*service)
                .map_err(|error| zbus::fdo::Error::InvalidArgs(error.to_string()))?;
            format!("{sender}{service}")
        } else {
            let name = BusName::try_from(service)
                .map_err(|error| zbus::fdo::Error::InvalidArgs(error.to_string()))?;
            let owner = zbus::fdo::DBusProxy::new(connection)
                .await?
                .get_name_owner(name)
                .await?;
            format!("{owner}{DEFAULT_PATH}")
        };
        if self.items.lock().unwrap().insert(address.clone()) {
            let _ = self.sender.send(address.clone());
            signal(connection, "StatusNotifierItemRegistered", &address).await?;
        }
        Ok(())
    }

    /// Tatami is the host, so another host is not necessary.
    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().unwrap().iter().cloned().collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn separator() -> Entry {
        Entry {
            id: 0,
            label: String::new(),
            enabled: true,
            separator: true,
            toggle: None,
            icon: None,
            children: None,
        }
    }

    #[test]
    fn splits_the_address() {
        assert_eq!(split(":1.5/org/blueman/sni"), (":1.5", "/org/blueman/sni"));
    }

    #[test]
    fn keeps_a_double_underscore() {
        assert_eq!(label("_Quit"), "Quit");
        assert_eq!(label("Cafe__5G"), "Cafe_5G");
        assert_eq!(label("繁体 → 简体_"), "繁体 → 简体");
    }

    #[test]
    fn removes_separators_at_the_ends() {
        let item = Entry {
            separator: false,
            label: "a".into(),
            ..separator()
        };
        let entries = vec![
            separator(),
            item.clone(),
            separator(),
            separator(),
            item.clone(),
            separator(),
        ];
        assert_eq!(tidy(entries), [item.clone(), separator(), item]);
    }

    #[test]
    fn reads_an_entry_with_a_submenu() {
        type Raw = (i32, HashMap<String, Value<'static>>, Vec<Value<'static>>);
        let raw = |id, values: Vec<(&str, Value<'static>)>, children| -> Raw {
            let values = values.into_iter();
            (
                id,
                values.map(|(name, value)| (name.into(), value)).collect(),
                children,
            )
        };
        let hidden = raw(3, vec![("visible", false.into())], vec![]);
        let child = raw(
            2,
            vec![
                ("label", "None".into()),
                ("toggle-type", "checkmark".into()),
                ("toggle-state", 1.into()),
                ("enabled", false.into()),
            ],
            vec![],
        );
        let children = vec![
            Value::new(Value::new(child)),
            Value::new(Value::new(hidden)),
        ];
        let parent = Value::new(raw(1, vec![("label", "_Exit nodes".into())], children));
        let entry = entry(&parent, true, Path::new("/none"), 0).unwrap();
        assert_eq!((entry.id, &*entry.label), (1, "Exit nodes"));
        assert!(entry.enabled && entry.toggle.is_none());
        let children = entry.children.unwrap();
        assert_eq!(children.len(), 1);
        assert!(!children[0].enabled);
        let on = Toggle {
            radio: false,
            on: true,
        };
        assert_eq!(children[0].toggle, Some(on));
    }

    #[test]
    fn the_order_of_the_items_is_stable() {
        let mut tray = Tray::default();
        for (address, id) in [(":1.9/a", "nm"), (":1.2/a", "Fcitx"), (":1.9/a", "nm")] {
            let values = HashMap::from([("Id".into(), Value::from(id).try_into().unwrap())]);
            put(
                &mut tray,
                item(address.into(), &values, true, Path::new("/none")),
            );
        }
        let ids: Vec<_> = tray.items.iter().map(|item| &*item.id).collect();
        assert_eq!(ids, ["Fcitx", "nm"]);
    }
}
