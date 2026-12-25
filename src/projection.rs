//! What an external display shows, and the tools for a talk.
//!
//! One task holds the state. It starts and stops `wl-mirror`, and changes the outputs of the
//! compositor.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command as Process};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::compositor::{Command, Compositor, Output, Resolution, Snapshot};
use crate::ipc::{Event, Osd, OsdKind};
use crate::system::{Control, Services, State};

/// The scales that the user can select, in percent.
pub const SCALES: [u32; 5] = [100, 125, 150, 175, 200];
/// niri has no event if a disabled output disappears.
const POLL: Duration = Duration::from_secs(2);
const OUTPUT_TIMEOUT: Duration = Duration::from_secs(5);
const NO_MIRROR: &str = "The display does not mirror the laptop screen";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Mode {
    LaptopOnly,
    Mirror,
    Extend,
    ExternalOnly,
}

impl Mode {
    pub const ALL: [Self; 4] = [
        Self::LaptopOnly,
        Self::Mirror,
        Self::Extend,
        Self::ExternalOnly,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::LaptopOnly => "Laptop only",
            Self::Mirror => "Mirror",
            Self::Extend => "Extend",
            Self::ExternalOnly => "External only",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Projection {
    /// The external display. `None` if there is none, or if this computer is not a laptop.
    pub display: Option<Display>,
    /// `None` until the user selects a mode for a new display.
    pub mode: Option<Mode>,
    /// The output that must show the menu, because the display is new. This is not an `Event`,
    /// because the shell can start later than the core.
    pub ask_on: Option<String>,
    /// Whether the display shows only a part of the laptop screen.
    pub region: bool,
    pub frozen: bool,
    pub black: bool,
    /// No notifications, and no lock or sleep after some time.
    pub presentation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    /// The name of the connector.
    pub output: String,
    pub name: String,
    pub resolutions: Vec<Resolution>,
    pub resolution: Option<Resolution>,
    /// In percent.
    pub scale: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectionControl {
    Mode(Mode),
    /// `true` lets the user select a part of the screen.
    Region(bool),
    Freeze(bool),
    Black(bool),
    Presentation(bool),
    /// Whether the sound comes from the display.
    Sound(bool),
    Resolution(Resolution),
    Scale(u32),
}

/// The last settings of each display.
type Saved = BTreeMap<String, Settings>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    mode: Option<Mode>,
    resolution: Option<Resolution>,
    scale: Option<u32>,
}

struct Call {
    control: ProjectionControl,
    /// The selected region for `wl-mirror`.
    region: Option<String>,
    reply: oneshot::Sender<Result<()>>,
}

/// Sends the controls to the task.
#[derive(Clone)]
pub struct Handle {
    calls: mpsc::Sender<Call>,
    state: State,
}

impl Handle {
    pub async fn run(&self, control: ProjectionControl) -> Result<()> {
        // The task must not wait for the user, because the user can also disconnect the display.
        let region = match control {
            ProjectionControl::Region(true)
                if self.state.get().projection.mode != Some(Mode::Mirror) =>
            {
                bail!(NO_MIRROR)
            }
            ProjectionControl::Region(true) => match select_region().await? {
                Some(region) => Some(region),
                None => return Ok(()),
            },
            _ => None,
        };
        let (reply, result) = oneshot::channel();
        let call = Call {
            control,
            region,
            reply,
        };
        self.calls.send(call).await.context("the task stopped")?;
        result.await.context("the task stopped")?
    }
}

/// Returns `None` if the user cancels.
async fn select_region() -> Result<Option<String>> {
    let output = Process::new("slurp")
        .stdin(Stdio::null())
        .output()
        .await
        .context("cannot run slurp")?;
    let region = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !region.is_empty() {
        return Ok(Some(region));
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error.contains("cancelled") {
        return Ok(None);
    }
    match error.trim() {
        "" => bail!("slurp stopped: {}", output.status),
        error => bail!("slurp: {error}"),
    }
}

/// The state before the display was connected.
struct Before {
    sound: Option<String>,
}

/// A running `wl-mirror`. It stops when `commands` closes. `Child::wait` closes the input that is
/// inside `Child`, so the input must be separate.
struct Mirror {
    process: Child,
    commands: ChildStdin,
}

struct Projector<C> {
    compositor: Arc<C>,
    services: Services,
    events: broadcast::Sender<Event>,
    path: PathBuf,
    saved: Saved,
    external: Option<Output>,
    before: Option<Before>,
    mirror: Option<Mirror>,
    /// "Do not disturb" before the presentation mode, and the connection that prevents the lock.
    presentation: Option<(Option<bool>, Option<zbus::Connection>)>,
}

/// Starts the task.
pub fn start(
    compositor: Arc<impl Compositor>,
    services: Services,
    events: broadcast::Sender<Event>,
    mut snapshots: watch::Receiver<Snapshot>,
    path: PathBuf,
) -> Handle {
    let (sender, mut calls) = mpsc::channel::<Call>(16);
    let state = services.state.clone();
    let mut projector = Projector::new(compositor, services, events, path);
    tokio::spawn(async move {
        let mut poll = tokio::time::interval(POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut screens = None;
        loop {
            tokio::select! {
                changed = snapshots.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let new = screens_of(&snapshots.borrow_and_update());
                    if screens.as_ref() != Some(&new) {
                        screens = Some(new);
                        projector.refresh().await;
                    }
                }
                _ = poll.tick(), if projector.must_poll() => projector.refresh().await,
                () = exited(&mut projector.mirror) => projector.mirror_stopped().await,
                call = calls.recv() => {
                    let Some(call) = call else { return };
                    let result = projector.run(call.control, call.region).await;
                    let _ = call.reply.send(result);
                }
            }
        }
    });
    Handle {
        calls: sender,
        state,
    }
}

/// The outputs that have a workspace. Each enabled output has one.
fn screens_of(snapshot: &Snapshot) -> Vec<String> {
    let outputs = snapshot.workspaces.iter();
    let mut outputs: Vec<_> = outputs.filter_map(|space| space.output.clone()).collect();
    outputs.sort();
    outputs.dedup();
    outputs
}

async fn exited(mirror: &mut Option<Mirror>) {
    match mirror {
        Some(mirror) => drop(mirror.process.wait().await),
        None => std::future::pending().await,
    }
}

impl<C: Compositor> Projector<C> {
    fn new(
        compositor: Arc<C>,
        services: Services,
        events: broadcast::Sender<Event>,
        path: PathBuf,
    ) -> Self {
        let saved = std::fs::read_to_string(&path)
            .ok()
            .and_then(|json| {
                serde_json::from_str(&json)
                    .inspect_err(|error| tracing::warn!("cannot read {}: {error}", path.display()))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            compositor,
            services,
            events,
            path,
            saved,
            external: None,
            before: None,
            mirror: None,
            presentation: None,
        }
    }

    fn state(&self) -> Projection {
        self.services.state.get().projection
    }

    fn update(&self, change: impl FnOnce(&mut Projection)) {
        self.services
            .state
            .update(|system| change(&mut system.projection));
    }

    /// A disabled output can disappear without an event.
    fn must_poll(&self) -> bool {
        self.external.is_some()
            && matches!(
                self.state().mode,
                Some(Mode::LaptopOnly | Mode::ExternalOnly)
            )
    }

    /// Compares the connected displays with the last state.
    async fn refresh(&mut self) {
        let outputs = match self.compositor.outputs().await {
            Ok(outputs) => outputs,
            Err(error) => {
                tracing::warn!("cannot read the outputs: {error:#}");
                return;
            }
        };
        let has_laptop = outputs.iter().any(Output::is_laptop);
        let mut others = outputs.iter().filter(|output| !output.is_laptop());
        let old = self.external.as_ref().map(identity);
        // Continue with the same display if there are more than one.
        let external = others
            .clone()
            .find(|output| Some(identity(output)) == old)
            .or_else(|| others.next())
            .filter(|_| has_laptop)
            .cloned();
        if external.as_ref().map(identity) == old {
            if external != self.external {
                self.external = external;
                self.publish();
            }
            return;
        }
        if let Some(old) = self.external.take() {
            self.disconnected(&old, &outputs).await;
        }
        if let Some(new) = external {
            self.external = Some(new);
            self.connected().await;
        }
    }

    fn publish(&self) {
        let display = self.external.as_ref().map(|output| Display {
            output: output.name.clone(),
            name: name(output),
            resolutions: output.resolutions.clone(),
            resolution: output.resolution,
            scale: output.scale,
        });
        self.update(|projection| projection.display = display);
    }

    async fn connected(&mut self) {
        let Some(external) = &self.external else {
            return;
        };
        tracing::info!("connected display: {}", identity(external));
        let system = self.services.state.get();
        self.before = Some(Before {
            sound: system
                .audio
                .as_ref()
                .and_then(|audio| Some(audio.output()?.id.clone())),
        });
        let name = name(external);
        let settings = self.saved.get(&identity(external)).cloned();
        self.publish();
        let Some((settings, mode)) = settings.and_then(|settings| {
            let mode = settings.mode?;
            Some((settings, mode))
        }) else {
            // Show only the wallpaper on a new display, until the user selects a mode.
            let laptop = self.laptop().await;
            self.update(|projection| projection.ask_on = laptop);
            return;
        };

        if let Err(error) = self.restore(&settings, mode).await {
            self.show(OsdKind::Error, format!("{error:#}"), None).await;
            return;
        }
        self.show(OsdKind::Info, mode.name().into(), Some(name))
            .await;
    }

    async fn restore(&mut self, settings: &Settings, mode: Mode) -> Result<()> {
        if let Some(resolution) = settings.resolution {
            // The display can have a different cable or adapter now.
            let external = self.external.as_ref();
            if external.is_some_and(|output| output.resolutions.contains(&resolution)) {
                self.set_resolution(resolution).await?;
            }
        }
        if let Some(scale) = settings.scale {
            self.set_scale(scale).await?;
        }
        self.set_mode(mode).await
    }

    async fn disconnected(&mut self, old: &Output, outputs: &[Output]) {
        tracing::info!("disconnected display: {}", identity(old));
        self.stop_mirror().await;
        let laptop = outputs.iter().find(|output| output.is_laptop());
        let laptop = laptop.filter(|output| !output.enabled);
        // The compositor remembers that this output was off. The next display on the same connector
        // must be on.
        for output in laptop.into_iter().chain([old]) {
            if let Err(error) = self.enable(&output.name, true).await {
                tracing::debug!("cannot enable {}: {error:#}", output.name);
            }
        }
        if let Err(error) = self.set_presentation(false).await {
            tracing::warn!("cannot end the presentation mode: {error:#}");
        }
        self.restore_sound().await;
        self.before = None;
        self.update(|projection| *projection = Projection::default());
    }

    /// Uses the sound device from the time before the display, if it still exists.
    async fn restore_sound(&self) {
        let Some(sound) = self.before.as_ref().and_then(|before| before.sound.clone()) else {
            return;
        };
        let audio = self.services.state.get().audio.unwrap_or_default();
        let is_other = audio.output().is_none_or(|device| device.id != sound);
        if is_other
            && audio.outputs.iter().any(|device| device.id == sound)
            && let Err(error) = self.services.run(Control::DefaultOutput(sound)).await
        {
            tracing::warn!("cannot restore the sound device: {error:#}");
        }
    }

    async fn run(&mut self, control: ProjectionControl, region: Option<String>) -> Result<()> {
        // The presentation mode is also useful without a display.
        if let ProjectionControl::Presentation(on) = control {
            return self.set_presentation(on).await;
        }
        if self.external.is_none() {
            bail!("There is no external display");
        }
        match control {
            ProjectionControl::Mode(mode) => {
                self.set_mode(mode).await?;
                self.save(|settings| settings.mode = Some(mode));
            }
            ProjectionControl::Region(_) => {
                match &region {
                    Some(region) => self.tell_mirror(&format!("--region '{region}'")).await?,
                    None => self.tell_mirror("--no-region").await?,
                }
                self.update(|projection| projection.region = region.is_some());
            }
            ProjectionControl::Freeze(on) => {
                self.tell_mirror(if on { "--freeze" } else { "--unfreeze" })
                    .await?;
                self.update(|projection| projection.frozen = on);
            }
            ProjectionControl::Black(on) => {
                if on && !matches!(self.state().mode, Some(Mode::Mirror | Mode::Extend)) {
                    bail!("The display must mirror or extend the laptop screen");
                }
                self.update(|projection| projection.black = on);
            }
            ProjectionControl::Sound(true) => {
                let audio = self.services.state.get().audio.unwrap_or_default();
                let device = audio.display().context("The display has no sound device")?;
                let id = device.id.clone();
                self.services.run(Control::DefaultOutput(id)).await?;
            }
            ProjectionControl::Sound(false) => self.restore_sound().await,
            ProjectionControl::Resolution(resolution) => {
                self.set_resolution(resolution).await?;
                self.save(|settings| settings.resolution = Some(resolution));
                self.refresh().await;
            }
            ProjectionControl::Scale(scale) => {
                self.set_scale(scale).await?;
                self.save(|settings| settings.scale = Some(scale));
                self.refresh().await;
            }
            ProjectionControl::Presentation(_) => {}
        }
        Ok(())
    }

    async fn set_mode(&mut self, mode: Mode) -> Result<()> {
        let external = self.external_name()?;
        let laptop = self
            .laptop()
            .await
            .context("The laptop screen is not available")?;
        self.stop_mirror().await;
        // Enable one screen before the other one goes off, so that there is always a screen.
        match mode {
            Mode::LaptopOnly => {
                self.enable(&laptop, true).await?;
                self.enable(&external, false).await?;
                self.set_presentation(false).await?;
            }
            Mode::ExternalOnly => {
                self.enable(&external, true).await?;
                self.enable(&laptop, false).await?;
            }
            Mode::Extend | Mode::Mirror => {
                self.enable(&laptop, true).await?;
                self.enable(&external, true).await?;
            }
        }
        self.update(|projection| {
            projection.mode = Some(mode);
            projection.ask_on = None;
            projection.black = false;
        });
        if mode == Mode::Mirror
            && let Err(error) = self.start_mirror(&laptop, &external).await
        {
            self.update(|projection| projection.mode = Some(Mode::Extend));
            return Err(error);
        }
        Ok(())
    }

    /// Changes an output, and waits until the compositor confirms it.
    async fn enable(&self, output: &str, on: bool) -> Result<()> {
        let command = Command::EnableOutput {
            output: output.into(),
            on,
        };
        self.compositor.run(command).await?;
        let confirmed = async {
            loop {
                let outputs = self.compositor.outputs().await?;
                match outputs.iter().find(|other| other.name == output) {
                    Some(output) if output.enabled != on => {}
                    Some(_) => return Ok(()),
                    None => bail!("{output} is not connected"),
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(OUTPUT_TIMEOUT, confirmed)
            .await
            .unwrap_or_else(|_| {
                let action = if on { "turn on" } else { "turn off" };
                Err(anyhow!("The compositor did not {action} {output}"))
            })
    }

    async fn set_resolution(&self, resolution: Resolution) -> Result<()> {
        let output = self.external_name()?;
        self.compositor
            .run(Command::SetResolution { output, resolution })
            .await
    }

    async fn set_scale(&self, scale: u32) -> Result<()> {
        let output = self.external_name()?;
        self.compositor
            .run(Command::SetScale { output, scale })
            .await
    }

    fn external_name(&self) -> Result<String> {
        let external = self.external.as_ref();
        Ok(external
            .context("There is no external display")?
            .name
            .clone())
    }

    /// The name of the laptop screen, also if it is off.
    async fn laptop(&self) -> Option<String> {
        let outputs = self.compositor.outputs().await.ok()?;
        let laptop = outputs.into_iter().find(Output::is_laptop);
        laptop.map(|output| output.name)
    }

    async fn start_mirror(&mut self, laptop: &str, external: &str) -> Result<()> {
        let mut child = Process::new("wl-mirror")
            .args(["--stream", "--fullscreen-output", external, laptop])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("cannot run wl-mirror")?;
        let commands = child.stdin.take().context("wl-mirror has no input")?;
        // It stops immediately if it cannot read the screen.
        let start = tokio::time::timeout(Duration::from_millis(700), child.wait()).await;
        let mut stderr = child.stderr.take().context("wl-mirror has no output")?;
        if start.is_ok() {
            let mut error = String::new();
            let _ = stderr.read_to_string(&mut error).await;
            let error = error.lines().last().unwrap_or("it stopped").to_owned();
            bail!("wl-mirror: {error}");
        }
        // Read the output, so that the program never waits for it.
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        });
        self.mirror = Some(Mirror {
            process: child,
            commands,
        });
        Ok(())
    }

    async fn stop_mirror(&mut self) {
        if let Some(mut mirror) = self.mirror.take() {
            let _ = mirror.process.kill().await;
        }
        self.update(|projection| {
            projection.region = false;
            projection.frozen = false;
        });
    }

    /// The user closed the window of `wl-mirror`, or it had an error.
    async fn mirror_stopped(&mut self) {
        self.stop_mirror().await;
        self.update(|projection| {
            if projection.mode == Some(Mode::Mirror) {
                projection.mode = Some(Mode::Extend);
            }
        });
        self.show(OsdKind::Info, "The mirror stopped".into(), None)
            .await;
    }

    async fn tell_mirror(&mut self, options: &str) -> Result<()> {
        let mirror = self.mirror.as_mut().context(NO_MIRROR)?;
        let stdin = &mut mirror.commands;
        stdin.write_all(format!("{options}\n").as_bytes()).await?;
        Ok(stdin.flush().await?)
    }

    async fn set_presentation(&mut self, on: bool) -> Result<()> {
        if on == self.presentation.is_some() {
            return Ok(());
        }
        if on {
            let old = self.services.state.get().do_not_disturb;
            let inhibitor = prevent_lock().await.context("cannot prevent the lock")?;
            if old == Some(false) {
                self.services.run(Control::DoNotDisturb(true)).await?;
            }
            self.presentation = Some((old, Some(inhibitor)));
        } else if let Some((old, inhibitor)) = self.presentation.take() {
            // The compositor allows the lock again when the connection closes.
            drop(inhibitor);
            if old == Some(false) {
                self.services.run(Control::DoNotDisturb(false)).await?;
            }
        }
        self.update(|projection| projection.presentation = on);
        Ok(())
    }

    fn save(&mut self, change: impl FnOnce(&mut Settings)) {
        let Some(external) = &self.external else {
            return;
        };
        change(self.saved.entry(identity(external)).or_default());
        if let Err(error) = self.write() {
            tracing::warn!("cannot save {}: {error:#}", self.path.display());
        }
    }

    fn write(&self) -> Result<()> {
        if let Some(directory) = self.path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        let new = self.path.with_extension("json.new");
        std::fs::write(&new, serde_json::to_string_pretty(&self.saved)?)?;
        Ok(std::fs::rename(new, &self.path)?)
    }

    async fn show(&self, kind: OsdKind, title: String, detail: Option<String>) {
        let output = match self.state().mode {
            Some(Mode::ExternalOnly) => self.external_name().ok(),
            _ => self.laptop().await,
        };
        let _ = self.events.send(Event::Osd(Osd {
            kind,
            title,
            detail,
            output,
        }));
    }
}

/// Prevents the lock, the dark screen, and the sleep after some time without input. This ends when
/// the connection closes.
async fn prevent_lock() -> Result<zbus::Connection> {
    let connection = zbus::Connection::session().await?;
    let name = "org.freedesktop.ScreenSaver";
    connection
        .call_method(
            Some(name),
            "/org/freedesktop/ScreenSaver",
            Some(name),
            "Inhibit",
            &("Tatami", "Presentation"),
        )
        .await?;
    Ok(connection)
}

/// The same display has the same text on each connector.
fn identity(output: &Output) -> String {
    let serial = output.serial.as_deref().unwrap_or("no serial number");
    format!("{} / {} / {serial}", output.make, output.model)
}

/// The name for the user.
fn name(output: &Output) -> String {
    match output.model.as_str() {
        "" | "Unknown" => output.name.clone(),
        model => model.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const FULL_HD: Resolution = Resolution {
        width: 1920,
        height: 1080,
        refresh: 60_000,
    };

    /// A compositor that only has outputs.
    #[derive(Default)]
    struct Screens(Mutex<Vec<Output>>);

    impl Compositor for Screens {
        fn watch(&self) -> Result<mpsc::UnboundedReceiver<Snapshot>> {
            unreachable!()
        }

        async fn run(&self, command: Command) -> Result<()> {
            let mut outputs = self.0.lock().unwrap();
            match command {
                Command::EnableOutput { output, on } => {
                    if let Some(output) = find(&mut outputs, &output) {
                        output.enabled = on;
                    }
                }
                Command::SetResolution { output, resolution } => {
                    find(&mut outputs, &output).unwrap().resolution = Some(resolution);
                }
                Command::SetScale { output, scale } => {
                    find(&mut outputs, &output).unwrap().scale = Some(scale);
                }
                _ => unreachable!(),
            }
            let has_screen = outputs.iter().any(|output| output.enabled);
            assert!(has_screen, "there must always be a screen");
            Ok(())
        }

        async fn outputs(&self) -> Result<Vec<Output>> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    fn find<'a>(outputs: &'a mut [Output], name: &str) -> Option<&'a mut Output> {
        outputs.iter_mut().find(|output| output.name == name)
    }

    impl Screens {
        fn enabled(&self) -> Vec<String> {
            let outputs = self.0.lock().unwrap();
            let outputs = outputs.iter().filter(|output| output.enabled);
            outputs.map(|output| output.name.clone()).collect()
        }

        fn connect(&self, name: &str, serial: &str) {
            self.0.lock().unwrap().push(Output {
                name: name.into(),
                make: "EPSON".into(),
                model: "EB-L200".into(),
                serial: Some(serial.into()),
                enabled: true,
                resolutions: vec![FULL_HD],
                resolution: None,
                scale: Some(100),
            });
        }

        fn disconnect(&self, name: &str) {
            self.0.lock().unwrap().retain(|output| output.name != name);
        }
    }

    struct Test {
        screens: Arc<Screens>,
        projector: Projector<Screens>,
        received: broadcast::Receiver<Event>,
        _directory: tempfile::TempDir,
    }

    fn test() -> Test {
        let screens = Arc::new(Screens::default());
        screens.connect("eDP-1", "");
        let directory = tempfile::tempdir().unwrap();
        let (events, received) = broadcast::channel(16);
        let projector = Projector::new(
            screens.clone(),
            Services::without_tasks(State::default()),
            events,
            directory.path().join("displays.json"),
        );
        Test {
            screens,
            projector,
            received,
            _directory: directory,
        }
    }

    #[tokio::test]
    async fn a_new_display_waits_for_the_user() {
        let mut test = test();
        test.projector.refresh().await;
        assert_eq!(test.projector.state(), Projection::default());
        assert!(test.received.try_recv().is_err());

        test.screens.connect("HDMI-A-1", "1");
        test.projector.refresh().await;
        let state = test.projector.state();
        assert_eq!(state.display.unwrap().name, "EB-L200");
        assert_eq!(state.mode, None);
        assert_eq!(state.ask_on.as_deref(), Some("eDP-1"));
        assert_eq!(test.screens.enabled(), ["eDP-1", "HDMI-A-1"]);

        let extend = ProjectionControl::Mode(Mode::Extend);
        test.projector.run(extend, None).await.unwrap();
        assert_eq!(test.projector.state().ask_on, None);
    }

    #[tokio::test]
    async fn the_settings_of_a_display_come_back() {
        let mut test = test();
        test.screens.connect("HDMI-A-1", "1");
        test.projector.refresh().await;
        for control in [
            ProjectionControl::Mode(Mode::ExternalOnly),
            ProjectionControl::Resolution(FULL_HD),
            ProjectionControl::Scale(150),
        ] {
            test.projector.run(control, None).await.unwrap();
        }
        assert_eq!(test.screens.enabled(), ["HDMI-A-1"]);

        // Without the display, the laptop screen must be on.
        test.screens.disconnect("HDMI-A-1");
        test.projector.refresh().await;
        assert_eq!(test.screens.enabled(), ["eDP-1"]);
        assert_eq!(test.projector.state(), Projection::default());

        // The same display on a different connector, after a restart of the core.
        test.screens.connect("DP-2", "1");
        let mut projector = Projector::new(
            test.screens.clone(),
            Services::without_tasks(State::default()),
            test.projector.events.clone(),
            test.projector.path.clone(),
        );
        projector.refresh().await;
        assert_eq!(test.screens.enabled(), ["DP-2"]);
        let display = projector.external.as_ref().unwrap();
        assert_eq!(projector.state().mode, Some(Mode::ExternalOnly));
        assert_eq!(display.name, "DP-2");
        let outputs = test.screens.outputs().await.unwrap();
        assert_eq!(outputs[1].scale, Some(150));
        assert_eq!(outputs[1].resolution, Some(FULL_HD));
    }

    #[tokio::test]
    async fn an_action_without_a_display_has_a_reason() {
        let mut test = test();
        test.projector.refresh().await;
        let mode = ProjectionControl::Mode(Mode::Mirror);
        let error = test.projector.run(mode, None).await.unwrap_err();
        assert_eq!(error.to_string(), "There is no external display");

        test.screens.connect("HDMI-A-1", "1");
        test.projector.refresh().await;
        let extend = ProjectionControl::Mode(Mode::Extend);
        test.projector.run(extend, None).await.unwrap();
        let freeze = ProjectionControl::Freeze(true);
        assert!(test.projector.run(freeze, None).await.is_err());
        let black = ProjectionControl::Black(true);
        test.projector.run(black, None).await.unwrap();
        assert!(test.projector.state().black);
        // A different mode ends the black screen.
        let laptop = ProjectionControl::Mode(Mode::LaptopOnly);
        test.projector.run(laptop, None).await.unwrap();
        assert!(!test.projector.state().black);
        assert!(test.projector.must_poll());
    }
}
