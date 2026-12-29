//! Asks the user for files when an app wants to open or save something.
//!
//! The app asks `xdg-desktop-portal`, and this program calls Tatami. See
//! <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.FileChooser.html>.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::message::Header;
use zbus::zvariant::{DeserializeDict, OwnedObjectPath, OwnedValue, Type, Value};

use super::images::{file_url, local_file};
use super::{State, dbus};

const NAME: &str = "org.freedesktop.impl.portal.desktop.tatami";
const PATH: &str = "/org/freedesktop/portal/desktop";

const SUCCESS: u32 = 0;
const CANCELED: u32 = 1;
const FAILED: u32 = 2;

/// What an app wants from the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileQuestion {
    pub id: u64,
    /// The window of the app, for example `wayland:` and a handle.
    pub parent: String,
    pub title: String,
    /// The text of the button. Without it, the text depends on `task`.
    pub accept: Option<String>,
    pub task: FileTask,
    pub filters: Vec<Filter>,
    /// The index of the first filter.
    pub filter: Option<usize>,
    pub folder: Option<PathBuf>,
    pub extras: Vec<Extra>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileTask {
    Open {
        multiple: bool,
    },
    OpenFolder {
        multiple: bool,
    },
    /// Saves one file. The app suggests this name.
    Save {
        name: String,
    },
    /// Saves this number of files in one folder. The app decides the names.
    SaveAll {
        count: usize,
    },
}

/// A type of files, for example "Pictures".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    pub name: String,
    /// A file must match one of these rules.
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rule {
    /// For example `*.png`.
    Name(String),
    /// A MIME type, for example `image/png` or `image/*`.
    Kind(String),
}

/// A setting of the app that is a part of the dialog, for example the encoding of a text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    pub id: String,
    pub label: String,
    /// The ID and the name of each option. Without options, the value is `true` or `false`.
    pub options: Vec<(String, String)>,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAnswer {
    /// The `file:` URLs. For `FileTask::SaveAll`, this is the URL of the folder.
    pub urls: Vec<String>,
    pub filter: Option<usize>,
    /// The ID and the value of each `Extra`.
    pub extras: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileControl {
    Answer { id: u64, answer: FileAnswer },
    Cancel { id: u64 },
}

#[derive(Clone, Default)]
pub struct Client(Arc<Mutex<Requests>>);

#[derive(Default)]
struct Requests {
    last: u64,
    /// The app gets no files when the program removes its request from the list.
    open: HashMap<u64, oneshot::Sender<FileAnswer>>,
}

impl Client {
    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self) -> (u64, oneshot::Receiver<FileAnswer>) {
        let (sender, answer) = oneshot::channel();
        let mut requests = self.requests();
        requests.last += 1;
        let id = requests.last;
        requests.open.insert(id, sender);
        (id, answer)
    }

    pub fn run(&self, control: FileControl) -> Result<()> {
        match control {
            FileControl::Answer { id, answer } => {
                let request = self.requests().open.remove(&id);
                let request = request.context("The app does not wait for the files now")?;
                let _ = request.send(answer);
            }
            FileControl::Cancel { id } => drop(self.requests().open.remove(&id)),
        }
        Ok(())
    }
}

/// Runs the service. A different program can have it now, so this waits for its end.
pub async fn serve(state: State, client: Client) -> Result<()> {
    let connection = Connection::session().await?;
    let chooser = Chooser { state, client };
    connection.object_server().at(PATH, chooser).await?;
    dbus::wait_for_name(&connection, NAME).await?;
    tracing::debug!("this program shows the dialogs for files");
    std::future::pending().await
}

type RawFilter = (String, Vec<(u32, String)>);
/// The ID, the label, the options, and the first value.
type RawExtra = (String, String, Vec<(String, String)>, String);

/// The options of all methods. Each method has only some of them.
#[derive(Debug, Default, DeserializeDict, Type)]
#[zvariant(signature = "dict")]
struct Options {
    accept_label: Option<String>,
    multiple: Option<bool>,
    directory: Option<bool>,
    filters: Option<Vec<RawFilter>>,
    current_filter: Option<RawFilter>,
    choices: Option<Vec<RawExtra>>,
    /// These paths and names end with a zero.
    current_folder: Option<Vec<u8>>,
    current_file: Option<Vec<u8>>,
    current_name: Option<String>,
    files: Option<Vec<Vec<u8>>>,
}

type Results = HashMap<String, OwnedValue>;

struct Chooser {
    state: State,
    client: Client,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl Chooser {
    #[expect(clippy::too_many_arguments, reason = "the portal defines them")]
    async fn open_file(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        handle: OwnedObjectPath,
        _app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let multiple = options.multiple.unwrap_or(false);
        let task = match options.directory {
            Some(true) => FileTask::OpenFolder { multiple },
            _ => FileTask::Open { multiple },
        };
        let caller = Caller::new(&header, connection, handle);
        let filters = filters(&options);
        let question = question(parent_window, title, task, options);
        let Some(answer) = self.ask(caller, question).await else {
            return (CANCELED, Results::new());
        };
        let mut results = results(&answer, &filters);
        // The dialog has no option to open a file only for reading.
        add(&mut results, "writable", true);
        add(&mut results, "uris", answer.urls);
        (SUCCESS, results)
    }

    #[expect(clippy::too_many_arguments, reason = "the portal defines them")]
    async fn save_file(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        handle: OwnedObjectPath,
        _app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let caller = Caller::new(&header, connection, handle);
        let filters = filters(&options);
        let task = FileTask::Save {
            name: suggested_name(&options),
        };
        let question = question(parent_window, title, task, options);
        let Some(answer) = self.ask(caller, question).await else {
            return (CANCELED, Results::new());
        };
        let mut results = results(&answer, &filters);
        add(&mut results, "uris", answer.urls);
        (SUCCESS, results)
    }

    #[expect(clippy::too_many_arguments, reason = "the portal defines them")]
    async fn save_files(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        handle: OwnedObjectPath,
        _app_id: String,
        parent_window: String,
        title: String,
        mut options: Options,
    ) -> (u32, Results) {
        let caller = Caller::new(&header, connection, handle);
        let names = options.files.take().unwrap_or_default();
        let task = FileTask::SaveAll { count: names.len() };
        let question = question(parent_window, title, task, options);
        let Some(answer) = self.ask(caller, question).await else {
            return (CANCELED, Results::new());
        };
        let folder = answer.urls.first().and_then(|url| local_file(url));
        let Some(paths) = folder.and_then(|folder| free_paths(&folder, &names)) else {
            return (FAILED, Results::new());
        };
        let mut results = results(&answer, &[]);
        let urls: Vec<_> = paths.iter().map(|path| file_url(path)).collect();
        add(&mut results, "uris", urls);
        (SUCCESS, results)
    }
}

/// The portal closes a request with this object, for example when the app stops.
struct Request {
    client: Client,
    id: u64,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let _ = self.client.run(FileControl::Cancel { id: self.id });
    }
}

struct Caller<'a> {
    connection: &'a Connection,
    /// The name of the portal on the bus.
    name: Option<String>,
    handle: OwnedObjectPath,
}

impl<'a> Caller<'a> {
    fn new(header: &Header<'_>, connection: &'a Connection, handle: OwnedObjectPath) -> Self {
        Self {
            connection,
            name: header.sender().map(|name| name.to_string()),
            handle,
        }
    }

    /// Waits until the portal stops. Then nobody can get the answer.
    async fn stopped(&self) -> Result<()> {
        let name = self.name.as_deref().context("the portal has no name")?;
        let bus = DBusProxy::new(self.connection).await?;
        let mut changes = bus
            .receive_name_owner_changed_with_args(&[(0, name)])
            .await?;
        changes
            .next()
            .await
            .context("the D-Bus connection closed")?;
        Ok(())
    }
}

impl Chooser {
    /// Shows the dialog. `None` if the user or the app closes it.
    async fn ask(&self, caller: Caller<'_>, mut question: FileQuestion) -> Option<FileAnswer> {
        let (id, answer) = self.client.open();
        question.id = id;
        let request = Request {
            client: self.client.clone(),
            id,
        };
        let objects = caller.connection.object_server();
        if let Err(error) = objects.at(&caller.handle, request).await {
            tracing::warn!("an app cannot close its dialog for files: {error}");
        }
        self.state.update(|system| system.files.push(question));
        let stopped = async {
            if let Err(error) = caller.stopped().await {
                tracing::debug!("cannot wait for the end of the portal: {error:#}");
                std::future::pending::<()>().await;
            }
        };
        let answer = tokio::select! {
            answer = answer => answer.ok(),
            () = stopped => None,
        };
        self.client.requests().open.remove(&id);
        self.state
            .update(|system| system.files.retain(|question| question.id != id));
        let _ = objects.remove::<Request, _>(&caller.handle).await;
        answer
    }
}

fn question(parent: String, title: String, task: FileTask, options: Options) -> FileQuestion {
    let filters = filters(&options);
    let current = options.current_filter.as_ref();
    let filter = current.and_then(|current| filters.iter().position(|filter| filter == current));
    let filter = filter.or((!filters.is_empty()).then_some(0));
    let file = options.current_file.as_deref().and_then(path);
    let folder = file.as_deref().and_then(Path::parent).map(Path::to_owned);
    let folder = folder.or_else(|| options.current_folder.as_deref().and_then(path));
    let extras = options.choices.unwrap_or_default().into_iter();
    let extras = extras.map(|(id, label, options, value)| {
        let is_known = options.iter().any(|(id, _)| *id == value);
        let value = match options.first() {
            Some((first, _)) if !is_known => first.clone(),
            None if value != "true" => "false".into(),
            _ => value,
        };
        Extra {
            id,
            label,
            options,
            value,
        }
    });
    FileQuestion {
        id: 0,
        parent,
        title,
        accept: options.accept_label.as_deref().and_then(label),
        task,
        filters: filters.into_iter().map(filter_of).collect(),
        filter,
        // The shell gets the question as JSON, and JSON has only text.
        folder: folder.filter(|folder| folder.to_str().is_some()),
        extras: extras.collect(),
    }
}

/// An app can give only the current filter. Then the user can select only this one.
fn filters(options: &Options) -> Vec<RawFilter> {
    match options.filters.as_deref() {
        Some(filters) if !filters.is_empty() => filters.to_vec(),
        _ => options.current_filter.iter().cloned().collect(),
    }
}

fn filter_of((name, rules): RawFilter) -> Filter {
    let rules = rules.into_iter().map(|(kind, text)| match kind {
        0 => Rule::Name(text),
        _ => Rule::Kind(text),
    });
    Filter {
        name,
        rules: rules.collect(),
    }
}

/// The text without the marks for the keys: `_Open` is "Open", and `a__b` is "a_b".
fn label(text: &str) -> Option<String> {
    let mut letters = text.chars();
    let mut label = String::new();
    while let Some(letter) = letters.next() {
        label.extend(match letter {
            '_' => letters.next(),
            letter => Some(letter),
        });
    }
    (!label.is_empty()).then_some(label)
}

/// The bytes before the zero at the end.
fn bytes(text: &[u8]) -> &[u8] {
    text.split(|byte| *byte == 0).next().unwrap_or_default()
}

fn path(text: &[u8]) -> Option<PathBuf> {
    let path = Path::new(OsStr::from_bytes(bytes(text)));
    path.is_absolute().then(|| path.to_owned())
}

/// The name for a new file. It is never a path, because the user decides the folder.
fn suggested_name(options: &Options) -> String {
    let name = options.current_name.as_deref().map(Path::new);
    let file = options.current_file.as_deref().and_then(path);
    let name = name.or(file.as_deref()).and_then(Path::file_name);
    name.unwrap_or_default().to_string_lossy().into_owned()
}

/// The paths for these new files. A file that exists stays, so its new version gets a number.
fn free_paths(folder: &Path, names: &[Vec<u8>]) -> Option<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for name in names {
        let name = Path::new(OsStr::from_bytes(bytes(name)));
        // The app cannot leave the folder of the user, for example with "../a".
        let name = Path::new(name.file_name()?);
        let mut path = folder.join(name);
        let mut number = 1;
        while path.symlink_metadata().is_ok() || paths.contains(&path) {
            let mut new = name.file_stem()?.to_owned();
            new.push(format!(" ({number})"));
            if let Some(ending) = name.extension() {
                new.push(".");
                new.push(ending);
            }
            path = folder.join(new);
            number += 1;
        }
        paths.push(path);
    }
    Some(paths)
}

/// The settings of the dialog that the app gets back.
fn results(answer: &FileAnswer, filters: &[RawFilter]) -> Results {
    let mut results = Results::new();
    if let Some(filter) = answer.filter.and_then(|index| filters.get(index)) {
        add(&mut results, "current_filter", filter.clone());
    }
    if !answer.extras.is_empty() {
        add(&mut results, "choices", answer.extras.clone());
    }
    results
}

fn add(results: &mut Results, name: &str, value: impl Into<Value<'static>>) {
    // Only a value with a file descriptor can fail here.
    if let Ok(value) = OwnedValue::try_from(value.into()) {
        results.insert(name.into(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_options_of_an_app() {
        let pictures: RawFilter = (
            "Pictures".into(),
            vec![(0, "*.png".into()), (1, "image/*".into())],
        );
        let all: RawFilter = ("All".into(), vec![(0, "*".into())]);
        let options = Options {
            accept_label: Some("_Attach".into()),
            filters: Some(vec![all, pictures.clone()]),
            current_filter: Some(pictures.clone()),
            current_folder: Some(b"/tmp/a\0".to_vec()),
            choices: Some(vec![
                ("copy".into(), "Copy".into(), vec![], String::new()),
                (
                    "code".into(),
                    "Encoding".into(),
                    vec![("utf8".into(), "UTF-8".into())],
                    "other".into(),
                ),
            ]),
            ..Options::default()
        };
        let task = FileTask::Open { multiple: false };
        let question = question(String::new(), "Title".into(), task.clone(), options);
        assert_eq!(question.accept.as_deref(), Some("Attach"));
        assert_eq!(question.filter, Some(1));
        let rules = [Rule::Name("*.png".into()), Rule::Kind("image/*".into())];
        assert_eq!(question.filters[1].rules, rules);
        assert_eq!(question.folder.as_deref(), Some(Path::new("/tmp/a")));
        let values: Vec<_> = question.extras.iter().map(|extra| &*extra.value).collect();
        assert_eq!(values, ["false", "utf8"]);

        let options = Options {
            current_filter: Some(pictures),
            ..Options::default()
        };
        let question = super::question(String::new(), String::new(), task, options);
        assert_eq!((question.filters.len(), question.filter), (1, Some(0)));
    }

    #[test]
    fn an_app_can_suggest_only_a_name() {
        let name = |name: Option<&str>, file: Option<&[u8]>| {
            suggested_name(&Options {
                current_name: name.map(Into::into),
                current_file: file.map(Into::into),
                ..Options::default()
            })
        };
        assert_eq!(name(Some("a.txt"), None), "a.txt");
        assert_eq!(name(Some("../../a.txt"), None), "a.txt");
        assert_eq!(name(None, Some(b"/tmp/b.txt\0")), "b.txt");
        assert_eq!(name(None, None), "");
        assert_eq!(label("a__b").as_deref(), Some("a_b"));
    }

    #[test]
    fn new_files_do_not_replace_old_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        let names = [&b"a.txt\0"[..], b"a.txt\0", b"../b\0"].map(<[u8]>::to_vec);
        let paths = free_paths(dir.path(), &names).unwrap();
        let expected = ["a (1).txt", "a (2).txt", "b"].map(|name| dir.path().join(name));
        assert_eq!(paths, expected);
        assert_eq!(free_paths(dir.path(), &[b"..\0".to_vec()]), None);
    }

    #[tokio::test]
    async fn an_answer_goes_only_to_its_request() {
        let client = Client::default();
        let (first, first_answer) = client.open();
        let (second, second_answer) = client.open();
        let answer = FileAnswer {
            urls: vec!["file:///a".into()],
            filter: None,
            extras: Vec::new(),
        };
        client.run(FileControl::Cancel { id: first }).unwrap();
        assert!(first_answer.await.is_err());
        let control = FileControl::Answer {
            id: second,
            answer: answer.clone(),
        };
        client.run(control.clone()).unwrap();
        assert_eq!(second_answer.await, Ok(answer));
        assert!(client.run(control).is_err());
    }
}
