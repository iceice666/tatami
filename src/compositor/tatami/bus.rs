//! The D-Bus services for the portal of GNOME. The portal asks the user which screen or window an
//! app can record, and these services give it the list and the streams.
//!
//! The interfaces are the same as in niri 26.04 (the files in `dbus/`), which has them from Mutter
//! and GNOME Shell. Copyright: Ivan Molodetskikh and the niri contributors, GPL-3.0-or-later.

use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Sender};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use zbus::fdo::{self, DBusProxy, RequestNameFlags};
use zbus::message::Header;
use zbus::names::UniqueName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{
    self, DeserializeDict, NoneValue, OwnedObjectPath, OwnedValue, SerializeDict, Type, Value,
};
use zbus::{Connection, interface};

use super::control::{names, window_id};
use super::screenshot::{self, Tools};
use super::{Client, Screen, State, idle};
use crate::compositor::remote;
use crate::compositor::{self, is_laptop};
use crate::ipc;

pub const DESKTOP: &str = "tatami";
/// The Home Manager module has this target.
const TARGET: &str = "tatami-session.target";
/// systemd has this target. It is active while the other one is active.
const SESSION_TARGET: &str = "graphical-session.target";
const SESSION_TIMEOUT: Duration = Duration::from_secs(1);
/// The number of tries, and the time between two of them, to find the portal of GNOME.
const PORTAL_TRIES: u32 = 20;
const PORTAL_WAIT: Duration = Duration::from_millis(200);
const SCREEN_CAST: &str = "/org/gnome/Mutter/ScreenCast";
/// The time for the last work on D-Bus when the compositor stops.
const END_TIMEOUT: Duration = Duration::from_secs(1);

/// What the portal wants from the compositor.
enum Call {
    /// The services are ready, or they do not work.
    Ready,
    Displays(oneshot::Sender<Vec<Display>>),
    Windows(oneshot::Sender<HashMap<u64, WindowProperties>>),
    /// The IDs of the session and of the stream, and what to record.
    Start((u64, u64), Source, CursorMode),
    Stop(u64),
    Connect(UnixStream),
    /// The system or the user ends the program with a signal.
    Quit,
}

/// What the compositor tells the portal.
pub enum Notice {
    /// PipeWire knows the stream by the number of its node.
    Started {
        stream: u64,
        node: u32,
    },
    /// The session with this ID ended.
    Stopped(u64),
    DisplaysChanged,
    /// The file with the new screenshot, or the error.
    Screenshot(Result<PathBuf, String>),
    /// An agent asks the user to do something.
    AgentAsks {
        title: String,
        text: String,
    },
}

/// How the apps find the compositor.
#[derive(Clone)]
pub struct Address {
    /// The name of the Wayland socket.
    pub socket: String,
    /// The path of the socket of the core.
    pub core: String,
    /// The path of the socket of the compositor.
    pub compositor: String,
    /// The X11 display, if X11 apps can run.
    pub x11: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// The name of the connector.
    Output(String),
    Window(u64),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
pub enum CursorMode {
    #[default]
    Hidden = 0,
    /// The pointer is a part of the picture.
    Embedded = 1,
    /// The app draws the pointer.
    Metadata = 2,
}

struct Display {
    output: compositor::Output,
    position: (i32, i32),
    size: (i32, i32),
}

fn failed(text: impl Into<String>) -> fdo::Error {
    fdo::Error::Failed(text.into())
}

#[derive(Clone)]
struct Link(Sender<Call>);

impl Link {
    fn send(&self, call: Call) -> fdo::Result<()> {
        let result = self.0.send(call);
        result.map_err(|_| failed("the compositor stops"))
    }

    async fn ask<T>(&self, call: impl FnOnce(oneshot::Sender<T>) -> Call) -> fdo::Result<T> {
        let (sender, answer) = oneshot::channel();
        self.send(call(sender))?;
        answer.await.map_err(|_| failed("the compositor stops"))
    }
}

struct SessionState {
    /// The program that created the session. The session ends together with it.
    owner: String,
    streams: Vec<(u64, Source, CursorMode)>,
    is_started: bool,
}

#[derive(Clone)]
struct ScreenCast {
    link: Link,
    sessions: Arc<Mutex<HashMap<u64, SessionState>>>,
}

struct Session {
    id: u64,
    casts: ScreenCast,
}

struct Stream {
    place: (i32, i32),
    size: (i32, i32),
}

#[derive(DeserializeDict, Type)]
#[zvariant(signature = "dict")]
struct MonitorProperties {
    #[zvariant(rename = "cursor-mode")]
    cursor_mode: Option<CursorMode>,
}

#[derive(DeserializeDict, Type)]
#[zvariant(signature = "dict")]
struct RecordProperties {
    #[zvariant(rename = "window-id")]
    window_id: u64,
    #[zvariant(rename = "cursor-mode")]
    cursor_mode: Option<CursorMode>,
}

#[derive(SerializeDict, Type, Value)]
#[zvariant(signature = "dict")]
struct StreamParameters {
    position: (i32, i32),
    size: (i32, i32),
}

#[derive(SerializeDict, Type, Value)]
#[zvariant(signature = "dict")]
struct WindowProperties {
    title: String,
    /// The name of the desktop file.
    #[zvariant(rename = "app-id")]
    app_id: String,
}

fn session_path(id: u64) -> String {
    format!("{SCREEN_CAST}/Session/u{id}")
}

fn stream_path(id: u64) -> String {
    format!("{SCREEN_CAST}/Stream/u{id}")
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl ScreenCast {
    fn sessions(&self) -> MutexGuard<'_, HashMap<u64, SessionState>> {
        let sessions = self.sessions.lock();
        sessions.unwrap_or_else(PoisonError::into_inner)
    }

    async fn end(&self, bus: &Connection, id: u64) -> zbus::Result<()> {
        let session = self.sessions().remove(&id);
        let Some(session) = session else {
            return Ok(());
        };
        let _ = self.link.send(Call::Stop(id));
        let path = session_path(id);
        Session::closed(&SignalEmitter::new(bus, path.as_str())?).await?;
        let server = bus.object_server();
        for (stream, ..) in session.streams {
            server.remove::<Stream, _>(stream_path(stream)).await?;
        }
        server.remove::<Session, _>(path).await?;
        Ok(())
    }

    /// Ends the sessions of a program that closed.
    async fn end_all_of(&self, bus: &Connection, owner: &str) {
        let ended: Vec<_> = {
            let sessions = self.sessions();
            let ended = sessions.iter().filter(|(_, one)| one.owner == owner);
            ended.map(|(id, _)| *id).collect()
        };
        for id in ended {
            if let Err(error) = self.end(bus, id).await {
                tracing::warn!("cannot end a stream: {error}");
            }
        }
    }
}

#[interface(name = "org.gnome.Mutter.ScreenCast")]
impl ScreenCast {
    async fn create_session(
        &self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(header)] header: Header<'_>,
        properties: HashMap<&str, Value<'_>>,
    ) -> fdo::Result<OwnedObjectPath> {
        if properties.contains_key("remote-desktop-session-id") {
            return Err(failed("Tatami has no remote control"));
        }
        let id = next_id();
        let state = SessionState {
            owner: header.sender().map(ToString::to_string).unwrap_or_default(),
            streams: Vec::new(),
            is_started: false,
        };
        self.sessions().insert(id, state);
        let casts = self.clone();
        add_object(bus, session_path(id), Session { id, casts }).await
    }

    #[zbus(property)]
    fn version(&self) -> i32 {
        4
    }
}

async fn add_object(
    bus: &Connection,
    path: String,
    object: impl zbus::object_server::Interface,
) -> fdo::Result<OwnedObjectPath> {
    let path = OwnedObjectPath::try_from(path).map_err(|error| failed(error.to_string()))?;
    bus.object_server().at(&path, object).await?;
    Ok(path)
}

impl Session {
    async fn add(
        &self,
        bus: &Connection,
        source: Source,
        cursor: Option<CursorMode>,
        stream: Stream,
    ) -> fdo::Result<OwnedObjectPath> {
        let id = next_id();
        let gone = || failed("the session ended");
        self.casts
            .sessions()
            .get_mut(&self.id)
            .ok_or_else(gone)?
            .streams
            .push((id, source, cursor.unwrap_or_default()));
        add_object(bus, stream_path(id), stream).await
    }
}

#[interface(name = "org.gnome.Mutter.ScreenCast.Session")]
impl Session {
    async fn start(&self) -> fdo::Result<()> {
        let mut sessions = self.casts.sessions();
        let session = sessions.get_mut(&self.id);
        let session = session.ok_or_else(|| failed("the session ended"))?;
        if !std::mem::replace(&mut session.is_started, true) {
            for (stream, source, cursor) in &session.streams {
                let ids = (self.id, *stream);
                self.casts
                    .link
                    .send(Call::Start(ids, source.clone(), *cursor))?;
            }
        }
        Ok(())
    }

    async fn stop(&self, #[zbus(connection)] bus: &Connection) -> fdo::Result<()> {
        Ok(self.casts.end(bus, self.id).await?)
    }

    async fn record_monitor(
        &self,
        #[zbus(connection)] bus: &Connection,
        connector: &str,
        properties: MonitorProperties,
    ) -> fdo::Result<OwnedObjectPath> {
        let displays = self.casts.link.ask(Call::Displays).await?;
        let display = displays.iter().find(|one| one.output.name == connector);
        let display = display.ok_or_else(|| failed("no such display"))?;
        let stream = Stream {
            place: display.position,
            size: display.size,
        };
        let source = Source::Output(connector.into());
        self.add(bus, source, properties.cursor_mode, stream).await
    }

    async fn record_window(
        &self,
        #[zbus(connection)] bus: &Connection,
        properties: RecordProperties,
    ) -> fdo::Result<OwnedObjectPath> {
        // niri has these numbers too. The size of a window can change.
        let stream = Stream {
            place: (0, 0),
            size: (1, 1),
        };
        let source = Source::Window(properties.window_id);
        self.add(bus, source, properties.cursor_mode, stream).await
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[interface(name = "org.gnome.Mutter.ScreenCast.Stream")]
impl Stream {
    #[zbus(signal)]
    async fn pipe_wire_stream_added(emitter: &SignalEmitter<'_>, node_id: u32) -> zbus::Result<()>;

    #[zbus(property)]
    fn parameters(&self) -> StreamParameters {
        StreamParameters {
            position: self.place,
            size: self.size,
        }
    }
}

/// The list of windows.
struct Introspect(Link);

#[interface(name = "org.gnome.Shell.Introspect")]
impl Introspect {
    async fn get_windows(&self) -> fdo::Result<HashMap<u64, WindowProperties>> {
        self.0.ask(Call::Windows).await
    }
}

/// Gives the portal a connection to the compositor, for its own windows.
struct ServiceChannel(Link);

#[interface(name = "org.gnome.Mutter.ServiceChannel")]
impl ServiceChannel {
    async fn open_wayland_service_connection(&self, kind: u32) -> fdo::Result<zvariant::OwnedFd> {
        // The number 1 is the portal.
        if kind != 1 {
            return Err(fdo::Error::InvalidArgs("unknown kind of client".into()));
        }
        let pair = UnixStream::pair();
        let (ours, theirs) = pair.map_err(|error| failed(error.to_string()))?;
        self.0.send(Call::Connect(ours))?;
        Ok(std::os::fd::OwnedFd::from(theirs).into())
    }
}

/// The connector, the maker, the model, and the serial number.
type DisplayNames = (String, String, String, String);
type Properties = HashMap<&'static str, OwnedValue>;

#[derive(Serialize, Type)]
struct Monitor {
    names: DisplayNames,
    modes: Vec<Mode>,
    properties: Properties,
}

#[derive(Serialize, Type)]
struct Mode {
    id: String,
    width: i32,
    height: i32,
    refresh: f64,
    preferred_scale: f64,
    scales: Vec<f64>,
    properties: Properties,
}

#[derive(Serialize, Type)]
struct LogicalMonitor {
    x: i32,
    y: i32,
    scale: f64,
    transform: u32,
    is_primary: bool,
    monitors: Vec<DisplayNames>,
    properties: Properties,
}

fn text(text: String) -> OwnedValue {
    OwnedValue::from(zvariant::Str::from(text))
}

/// The two descriptions of a display that the portal needs.
fn describe(display: Display) -> (Monitor, LogicalMonitor) {
    let output = display.output;
    let is_laptop = is_laptop(&output.name);
    let name = if is_laptop {
        "Built-in display".to_owned()
    } else {
        format!("{} {}", output.make, output.model)
    };
    let modes = output.resolutions.iter().map(|mode| {
        let refresh = f64::from(mode.refresh) / 1000.0;
        let mut properties = Properties::new();
        if Some(*mode) == output.resolution {
            properties.insert("is-current", true.into());
        }
        Mode {
            id: format!("{}x{}@{refresh:.3}", mode.width, mode.height),
            width: mode.width.into(),
            height: mode.height.into(),
            refresh,
            preferred_scale: 1.0,
            scales: vec![1.0, 1.25, 1.5, 1.75, 2.0],
            properties,
        }
    });
    let modes = modes.collect();
    // The portal finds the display again with the serial number.
    let serial = output.serial.unwrap_or_else(|| output.name.clone());
    let names = (output.name, output.make, output.model, serial);
    let monitor = Monitor {
        names: names.clone(),
        modes,
        properties: HashMap::from([
            ("display-name", text(name)),
            ("is-builtin", is_laptop.into()),
        ]),
    };
    let logical = LogicalMonitor {
        x: display.position.0,
        y: display.position.1,
        scale: f64::from(output.scale.unwrap_or(100)) / 100.0,
        transform: 0,
        is_primary: false,
        monitors: vec![names],
        properties: Properties::new(),
    };
    (monitor, logical)
}

/// The screenshots for the apps. The files go to the same directory as the ones of the user.
struct Screenshot(Tools);

impl Screenshot {
    async fn take(
        &self,
        copy: impl FnOnce(&Tools) -> Result<Option<Vec<u8>>> + Send + 'static,
    ) -> fdo::Result<PathBuf> {
        let tools = self.0.clone();
        let task = tokio::task::spawn_blocking(move || match copy(&tools)? {
            Some(png) => screenshot::save(&png),
            None => Err(anyhow!("the user cancelled")),
        });
        let result = task.await.map_err(|error| failed(error.to_string()))?;
        result.map_err(|error| failed(format!("{error:#}")))
    }
}

#[interface(name = "org.gnome.Shell.Screenshot")]
impl Screenshot {
    /// Copies all screens.
    async fn screenshot(
        &self,
        include_cursor: bool,
        _flash: bool,
        _filename: &str,
    ) -> fdo::Result<(bool, String)> {
        let copy = move |tools: &Tools| {
            let arguments: &[&str] = if include_cursor { &["-c"] } else { &[] };
            tools.copy(arguments).map(Some)
        };
        let path = self.take(copy).await?;
        Ok((true, path.to_string_lossy().into_owned()))
    }

    /// Copies the area that the user selects.
    async fn interactive_screenshot(&self) -> fdo::Result<(bool, String)> {
        let path = self.take(Tools::copy_area).await?;
        Ok((true, file_url(&path)))
    }
}

fn file_url(path: &Path) -> String {
    let mut url = "file://".to_owned();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(byte) {
            url.push(char::from(*byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

struct DisplayConfig(Link);

#[interface(name = "org.gnome.Mutter.DisplayConfig")]
impl DisplayConfig {
    #[allow(clippy::type_complexity)]
    async fn get_current_state(
        &self,
    ) -> fdo::Result<(u32, Vec<Monitor>, Vec<LogicalMonitor>, Properties)> {
        let displays = self.0.ask(Call::Displays).await?;
        let (monitors, logical) = displays.into_iter().map(describe).unzip();
        // The positions are in logical pixels.
        let properties = Properties::from([("layout-mode", 1_u32.into())]);
        Ok((0, monitors, logical, properties))
    }

    #[zbus(signal)]
    async fn monitors_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property)]
    fn apply_monitors_config_allowed(&self) -> bool {
        false
    }
}

impl State {
    fn handle_call(&mut self, call: Call) {
        match call {
            Call::Ready => self.start_programs(),
            Call::Displays(reply) => drop(reply.send(self.displays())),
            Call::Windows(reply) => drop(reply.send(self.window_list())),
            Call::Start(ids, source, cursor) => self.start_cast(ids, source, cursor),
            Call::Stop(session) => self.stop_cast(session),
            Call::Quit => self.signal.stop(),
            Call::Connect(stream) => {
                let client = Arc::new(Client::default());
                if let Err(error) = self.display.insert_client(stream, client) {
                    tracing::warn!("cannot accept the portal: {error}");
                }
            }
        }
    }

    fn displays(&self) -> Vec<Display> {
        let outputs = self.outputs().into_iter().filter(|output| output.enabled);
        let displays = outputs.filter_map(|output| {
            let mut screens = self.screens.iter();
            let screen = screens.find(|screen| screen.output.name() == output.name)?;
            let place = screen.position.to_i32_round();
            let size = Screen::size(screen).to_i32_round();
            Some(Display {
                output,
                position: (place.x, place.y),
                size: (size.w, size.h),
            })
        });
        displays.collect()
    }

    fn window_list(&self) -> HashMap<u64, WindowProperties> {
        let windows = self.screens.iter().flat_map(|screen| {
            let windows = screen.monitor.windows();
            windows.map(|(window, _)| window)
        });
        let windows = windows.map(|window| {
            let (app_id, title) = names(window);
            // The portal finds the icon with the full name of the file.
            let app_id = app_id.map(|id| format!("{id}.desktop"));
            let properties = WindowProperties {
                title: title.unwrap_or_default(),
                app_id: app_id.unwrap_or_default(),
            };
            (window_id(window), properties)
        });
        windows.collect()
    }
}

/// The thread for D-Bus. It ends after the state of the compositor.
pub struct Listener(mpsc::Receiver<()>);

impl Listener {
    pub fn wait(self) {
        // The thread closes the channel at its end.
        let _ = self.0.recv_timeout(END_TIMEOUT);
    }
}

/// Starts the services. In a window, the outer compositor has the ones for the portal.
pub fn listen(
    events: &LoopHandle<'static, State>,
    notices: UnboundedReceiver<Notice>,
    awake: idle::OnBus,
    address: Option<Address>,
) -> Result<Listener> {
    let (sender, calls) = channel::channel();
    let source = events.insert_source(calls, |event, (), state| {
        if let channel::Event::Msg(call) = event {
            state.handle_call(call);
        }
    });
    source.map_err(|error| anyhow!("{error}"))?;
    let (end, listener) = mpsc::channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("bus".into())
        .spawn(move || {
            let _end: mpsc::Sender<()> = end;
            runtime.block_on(async {
                let link = Link(sender);
                tokio::spawn(quit_after_signal(link.clone()));
                run(link, notices, awake, address).await;
            });
        })?;
    Ok(Listener(listener))
}

/// The end of the login session also sends a signal. The compositor must then remove its files and its
/// variables, as it does after Mod+Shift+E.
async fn quit_after_signal(link: Link) {
    let signals = [
        SignalKind::terminate(),
        SignalKind::interrupt(),
        SignalKind::hangup(),
    ];
    for kind in signals {
        match signal(kind) {
            Ok(mut signal) => {
                let link = link.clone();
                tokio::spawn(async move {
                    while signal.recv().await.is_some() {
                        let _ = link.send(Call::Quit);
                    }
                });
            }
            Err(error) => tracing::warn!("cannot wait for a signal: {error}"),
        }
    }
}

async fn run(
    link: Link,
    mut notices: UnboundedReceiver<Notice>,
    awake: idle::OnBus,
    address: Option<Address>,
) {
    let calls = link.clone();
    let bus = match Connection::session().await {
        Ok(bus) => bus,
        Err(error) => {
            let _ = calls.send(Call::Ready);
            tracing::info!("the apps cannot use D-Bus: {error}");
            // The signals need this thread until the end.
            while notices.recv().await.is_some() {}
            return;
        }
    };
    let screen_saver = async {
        if let Err(error) = idle::serve(&bus, &awake).await {
            tracing::info!("the apps cannot use {}: {error:#}", idle::NAME);
        }
        awake.clear();
        std::future::pending::<()>().await;
    };
    let portal = async {
        if let Some(address) = address
            && let Err(error) = serve(&bus, link, &mut notices, &address).await
        {
            tracing::info!("the apps cannot record the screen: {error:#}");
        }
        let _ = calls.send(Call::Ready);
        while let Some(notice) = notices.recv().await {
            tell_user(&bus, notice);
        }
    };
    tokio::select! {
        () = screen_saver => {}
        () = portal => {}
    }
}

/// Runs until the compositor stops.
async fn serve(
    bus: &Connection,
    link: Link,
    notices: &mut UnboundedReceiver<Notice>,
    address: &Address,
) -> Result<()> {
    let casts = ScreenCast {
        link: link.clone(),
        sessions: Arc::default(),
    };
    let server = bus.object_server();
    server.at(SCREEN_CAST, casts.clone()).await?;
    let display_config = "/org/gnome/Mutter/DisplayConfig";
    server
        .at(display_config, DisplayConfig(link.clone()))
        .await?;
    let introspect = Introspect(link.clone());
    server.at("/org/gnome/Shell/Introspect", introspect).await?;
    let screenshot = Screenshot(Tools {
        socket: address.socket.clone(),
    });
    server.at("/org/gnome/Shell/Screenshot", screenshot).await?;
    let channel = ServiceChannel(link.clone());
    server
        .at("/org/gnome/Mutter/ServiceChannel", channel)
        .await?;

    let proxy = DBusProxy::new(bus).await?;
    let gone = [(2, UniqueName::null_value())];
    let mut gone = proxy.receive_name_owner_changed_with_args(&gone).await?;
    // The portal must find all services when the first name appears.
    for name in [
        "Mutter.ServiceChannel",
        "Mutter.DisplayConfig",
        "Shell.Introspect",
        "Shell.Screenshot",
        "Mutter.ScreenCast",
    ] {
        let name = format!("org.gnome.{name}");
        bus.request_name_with_flags(name.as_str(), RequestNameFlags::DoNotQueue.into())
            .await
            .with_context(|| format!("a different program has the name {name}"))?;
    }
    let old = share_environment(bus, address).await;
    if let Err(error) = start_session(bus).await {
        tracing::info!("cannot start {TARGET}: {error}");
        // Without systemd, nothing can start the portal again. So it must not start too early.
        has_gnome_portal(bus).await;
    }
    let _ = link.send(Call::Ready);
    let portal = bus.clone();
    tokio::spawn(async move {
        if let Err(error) = check_portal(&portal).await {
            tracing::info!("cannot use the portal: {error}");
        }
    });
    loop {
        tokio::select! {
            notice = notices.recv() => {
                let Some(notice) = notice else { break };
                if let Err(error) = tell(bus, &casts, notice).await {
                    tracing::warn!("cannot tell the portal about a change: {error}");
                }
            }
            Some(change) = gone.next() => {
                let change = change.args()?;
                if let Some(name) = change.old_owner().as_ref() {
                    casts.end_all_of(bus, name).await;
                }
            }
        }
    }
    if let Err(error) = change_unit(bus, "StopUnit", TARGET).await {
        tracing::debug!("cannot stop {TARGET}: {error}");
    }
    if let Err(error) = change_systemd(bus, &old).await {
        tracing::debug!("cannot change the environment of systemd: {error}");
    }
    Ok(())
}

async fn tell(bus: &Connection, casts: &ScreenCast, notice: Notice) -> zbus::Result<()> {
    match notice {
        Notice::Started { stream, node } => {
            let emitter = SignalEmitter::new(bus, stream_path(stream))?;
            Stream::pipe_wire_stream_added(&emitter, node).await
        }
        Notice::Stopped(session) => casts.end(bus, session).await,
        Notice::DisplaysChanged => {
            let emitter = SignalEmitter::new(bus, "/org/gnome/Mutter/DisplayConfig")?;
            DisplayConfig::monitors_changed(&emitter).await
        }
        notice => {
            tell_user(bus, notice);
            Ok(())
        }
    }
}

/// Shows the notices that need no other program.
fn tell_user(bus: &Connection, notice: Notice) {
    match notice {
        Notice::Screenshot(result) => show_result(bus, &result),
        Notice::AgentAsks { title, text } => notify(bus, String::new(), title, text),
        _ => {}
    }
}

/// Tells the user about a new screenshot.
fn show_result(bus: &Connection, result: &Result<PathBuf, String>) {
    let (image, title, text) = match result {
        Ok(path) => (
            file_url(path),
            "Screenshot captured",
            "You can paste the image from the clipboard.",
        ),
        Err(error) => (String::new(), "Cannot take a screenshot", error.as_str()),
    };
    notify(bus, image, title.into(), text.into());
}

fn notify(bus: &Connection, image: String, title: String, text: String) {
    let bus = bus.clone();
    // The service for the notifications can be slow or not there.
    tokio::spawn(async move {
        let name = "org.freedesktop.Notifications";
        let actions: &[&str] = &[];
        let hints = HashMap::from([
            ("transient", Value::from(true)),
            ("urgency", Value::from(1_u8)),
        ]);
        let message = ("Tatami", 0_u32, image, title, text, actions, hints, -1);
        let path = "/org/freedesktop/Notifications";
        let answer = bus.call_method(Some(name), path, Some(name), "Notify", &message);
        if let Err(error) = answer.await {
            tracing::info!("cannot show a notification: {error}");
        }
    });
}

/// The variables, and `None` for each one that must not exist.
type Environment = Vec<(&'static str, Option<String>)>;

/// The programs that D-Bus and systemd start must find this compositor. Returns the old variables
/// of systemd.
async fn share_environment(bus: &Connection, address: &Address) -> Environment {
    let new: Environment = vec![
        ("WAYLAND_DISPLAY", Some(address.socket.clone())),
        ("DISPLAY", address.x11.clone()),
        // `swayidle` and other services run `tatami ctl`.
        (ipc::SOCKET_ENV, Some(address.core.clone())),
        // `tatami mcp` can run in a terminal that D-Bus started.
        (remote::SOCKET_ENV, Some(address.compositor.clone())),
        ("XDG_CURRENT_DESKTOP", Some(DESKTOP.to_owned())),
        ("XDG_SESSION_DESKTOP", Some(DESKTOP.to_owned())),
        ("XDG_SESSION_TYPE", Some("wayland".to_owned())),
    ];
    // Some sessions have no systemd, for example the ones in a test. D-Bus can also change the
    // variables of systemd, so this must happen first.
    let old = async {
        let systemd = systemd(bus).await?;
        let old: Vec<String> = systemd.get_property("Environment").await?;
        change_systemd(bus, &new).await?;
        zbus::Result::Ok(old_values(&new, &old))
    };
    let old = old.await.unwrap_or_else(|error| {
        tracing::debug!("cannot change the environment of systemd: {error}");
        Vec::new()
    });
    let variables = new
        .iter()
        .filter_map(|(name, value)| Some((*name, value.as_deref()?)));
    let result = async {
        let proxy = DBusProxy::new(bus).await?;
        proxy
            .update_activation_environment(variables.collect())
            .await?;
        zbus::Result::Ok(())
    };
    if let Err(error) = result.await {
        tracing::warn!("the services of D-Bus cannot find the compositor: {error}");
    }
    old
}

/// The values of the same variables in the list of systemd.
fn old_values(new: &Environment, old: &[String]) -> Environment {
    let value = |name: &str| {
        let mut lines = old.iter().filter_map(|line| line.split_once('='));
        let (_, value) = lines.find(|(other, _)| *other == name)?;
        Some(value.to_owned())
    };
    new.iter().map(|(name, _)| (*name, value(name))).collect()
}

async fn systemd(bus: &Connection) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::Proxy::new_owned(
        bus.clone(),
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
}

/// Starts the services of a graphical session. The portal of GNOME runs only in such a session.
async fn start_session(bus: &Connection) -> zbus::Result<()> {
    change_unit(bus, "StartUnit", TARGET).await?;
    let systemd = systemd(bus).await?;
    let unit: OwnedObjectPath = systemd.call("GetUnit", &SESSION_TARGET).await?;
    let interface = "org.freedesktop.systemd1.Unit";
    let unit = zbus::Proxy::new(bus, systemd.destination(), unit, interface).await?;
    let mut changes = unit.receive_property_changed::<String>("ActiveState").await;
    let is_active = async {
        while let Some(change) = changes.next().await {
            if change.get().await.is_ok_and(|state| state == "active") {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(SESSION_TIMEOUT, is_active).await;
    Ok(())
}

/// Starts the portal of GNOME, and waits until it can record the screen.
///
/// `xdg-desktop-portal` reads the functions of this portal only one time, when it starts. The portal
/// of GNOME is sometimes some milliseconds too late, because it looks for our names first.
async fn has_gnome_portal(bus: &Connection) -> bool {
    let name = "org.freedesktop.impl.portal.desktop.gnome";
    let interface = "org.freedesktop.impl.portal.ScreenCast";
    for _ in 0..PORTAL_TRIES {
        match portal_version(bus, name, interface).await {
            Ok(_) => return true,
            Err(fdo::Error::ServiceUnknown(_)) => break,
            Err(_) => tokio::time::sleep(PORTAL_WAIT).await,
        }
    }
    false
}

/// Starts `xdg-desktop-portal` again if it started too early.
async fn check_portal(bus: &Connection) -> zbus::Result<()> {
    let name = "org.freedesktop.portal.Desktop";
    let version = portal_version(bus, name, "org.freedesktop.portal.ScreenCast").await?;
    if version == 0 && has_gnome_portal(bus).await {
        tracing::info!("the portal started too early, so it starts again");
        change_unit(bus, "TryRestartUnit", "xdg-desktop-portal.service").await?;
    }
    Ok(())
}

async fn portal_version(bus: &Connection, name: &str, interface: &str) -> fdo::Result<u32> {
    let path = "/org/freedesktop/portal/desktop";
    let properties = fdo::PropertiesProxy::builder(bus).destination(name)?;
    let properties = properties.path(path)?.build().await?;
    let version = properties.get(interface.try_into().map_err(zbus::Error::from)?, "version");
    Ok(version.await?.try_into().map_err(zbus::Error::from)?)
}

async fn change_unit(bus: &Connection, method: &str, unit: &str) -> zbus::Result<()> {
    let systemd = systemd(bus).await?;
    let _: OwnedObjectPath = systemd.call(method, &(unit, "replace")).await?;
    Ok(())
}

async fn change_systemd(bus: &Connection, variables: &Environment) -> zbus::Result<()> {
    if variables.is_empty() {
        return Ok(());
    }
    let lines = variables
        .iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", value.as_ref()?)));
    let removed = variables.iter().filter(|(_, value)| value.is_none());
    let removed: Vec<_> = removed.map(|(name, _)| *name).collect();
    let lines: Vec<_> = lines.collect();
    let systemd = systemd(bus).await?;
    systemd
        .call("UnsetAndSetEnvironment", &(removed, lines))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::Resolution;

    #[test]
    fn systemd_gets_its_old_variables_back() {
        let new: Environment = vec![
            ("WAYLAND_DISPLAY", Some("wayland-2".into())),
            ("XDG_CURRENT_DESKTOP", Some("tatami".into())),
        ];
        let old = ["PATH=/bin".into(), "XDG_CURRENT_DESKTOP=niri".into()];
        let expected: Environment = vec![
            ("WAYLAND_DISPLAY", None),
            ("XDG_CURRENT_DESKTOP", Some("niri".into())),
        ];
        assert_eq!(old_values(&new, &old), expected);
    }

    #[test]
    fn a_url_has_no_special_letters() {
        let url = file_url(Path::new("/a/Screenshot 1 (é).png"));
        assert_eq!(url, "file:///a/Screenshot%201%20%28%C3%A9%29.png");
    }

    #[test]
    fn the_portal_knows_the_current_mode() {
        let mode = |width| Resolution {
            width,
            height: 1080,
            refresh: 59_940,
        };
        let output = compositor::Output {
            name: "HDMI-A-1".into(),
            make: "Maker".into(),
            model: "Model".into(),
            serial: None,
            enabled: true,
            resolutions: vec![mode(1280), mode(1920)],
            resolution: Some(mode(1920)),
            scale: Some(150),
            area: None,
        };
        let (monitor, logical) = describe(Display {
            output,
            position: (1504, 0),
            size: (1280, 720),
        });
        let current: Vec<_> = monitor
            .modes
            .iter()
            .filter(|mode| mode.properties.contains_key("is-current"))
            .map(|mode| mode.id.as_str())
            .collect();
        assert_eq!(current, ["1920x1080@59.940"]);
        assert_eq!(monitor.names.3, "HDMI-A-1");
        assert_eq!((logical.x, logical.scale), (1504, 1.5));
        assert_eq!(logical.monitors, [monitor.names]);
    }
}
