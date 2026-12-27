//! Shows the screens of the computer, without a different compositor. It starts on a console.
//!
//! All screens must be on the first GPU.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::{FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime, DrmNode};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::input::{InputEvent, Switch, SwitchState, SwitchToggleEvent};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::element::RenderElementStates;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::wayland::presentation::Refresh;
use smithay::backend::session::libseat::{LibSeatSession, LibSeatSessionNotifier};
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::input::keyboard::LedState;
use smithay::output::{Mode, Output, PhysicalProperties, Scale};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, RegistrationToken};
use smithay::reexports::drm::control::{Mode as DisplayMode, ModeTypeFlags, connector, crtc};
use smithay::reexports::input::event::gesture::GestureEventCoordinates;
use smithay::reexports::input::{Device, DeviceCapability, DragLockState, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{DeviceFd, Monotonic, Physical, Raw, Size};
use smithay_drm_extras::display_info;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use super::agent::is_user;
use super::control::resolution_of;
use super::render::Part;
use super::{Backend, Scene, State, render, take_feedback};
use crate::compositor::{Resolution, is_laptop};

/// The first format that the screen can use wins.
const FORMATS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

type Allocator = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
/// The apps that get the time when the display shows a frame.
type Feedback = OutputPresentationFeedback;

/// The order is important at the end: the surfaces close first, then the device, and the session is
/// the last one, because the device needs its permission.
pub struct Tty {
    /// The events of the device. They also keep the device open.
    device_events: Option<RegistrationToken>,
    surfaces: Vec<Surface>,
    device: DrmOutputManager<Allocator, Exporter, Feedback, DrmDeviceFd>,
    /// It creates the buffers for the apps that record the screen.
    pub gbm: GbmDevice<DrmDeviceFd>,
    scanner: DrmScanner,
    renderer: GlesRenderer,
    keyboards: Vec<Device>,
    libinput: Libinput,
    events: LoopHandle<'static, State>,
    display: DisplayHandle,
    session: LibSeatSession,
    /// Whether the user, or the time without input, turned off the screens.
    is_off: bool,
    /// The displays that the user turned off, and the one of the laptop while its lid is closed.
    disabled: Vec<Disabled>,
    is_lid_closed: bool,
    /// The first output has the picture for the second one.
    pub mirror: Option<(Output, Output)>,
}

/// A connected display that shows nothing.
struct Disabled {
    crtc: crtc::Handle,
    connector: connector::Info,
    /// It keeps the settings for later.
    output: Output,
    /// The user wants this display, but the lid of the laptop is closed.
    by_lid: bool,
}

/// A connected display.
struct Surface {
    crtc: crtc::Handle,
    connector: connector::Info,
    output: Output,
    global: GlobalId,
    drm: DrmOutput<Allocator, Exporter, Feedback, DrmDeviceFd>,
    /// Something changed after the last frame.
    needs_frame: bool,
    wait: Wait,
    /// The time when the display showed the last frame.
    shown: Duration,
}

impl Surface {
    /// The time between two frames.
    fn interval(&self) -> Duration {
        let refresh = self.output.current_mode().map(|mode| mode.refresh);
        let refresh = f64::from(refresh.filter(|refresh| *refresh > 0).unwrap_or(60_000));
        Duration::from_secs_f64(1000.0 / refresh)
    }
}

/// The time when the display shows a new frame. `shown` is the time of an old frame.
fn next_time(shown: Duration, now: Duration, interval: Duration) -> Duration {
    if shown.is_zero() || now < shown {
        return now;
    }
    let frames = (now - shown).as_nanos() / interval.as_nanos().max(1) + 1;
    shown + interval.mul_f64(frames as f64)
}

/// What must happen before the next frame.
enum Wait {
    Nothing,
    /// The display shows the last frame.
    Display,
    /// The last frame had no changes, so the display does not tell when it is ready.
    Timer(RegistrationToken),
}

pub struct Sources {
    session: LibSeatSessionNotifier,
    udev: UdevBackend,
    device: smithay::backend::drm::DrmDeviceNotifier,
}

impl Drop for Tty {
    fn drop(&mut self) {
        if let Some(token) = self.device_events.take() {
            self.events.remove(token);
        }
    }
}

impl Tty {
    pub fn open(
        events: &LoopHandle<'static, State>,
        display: &DisplayHandle,
    ) -> Result<(Self, Sources)> {
        let (mut session, session_events) =
            LibSeatSession::new().context("cannot use the console; is a session active on it?")?;
        let seat = session.seat();
        let path = match primary_gpu(&seat)? {
            Some(path) => path,
            None => all_gpus(&seat)?
                .into_iter()
                .next()
                .context("no GPU found")?,
        };
        tracing::info!("the GPU is {}", path.display());
        let udev = UdevBackend::new(&seat)?;

        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
        let file = session.open(&path, flags);
        let file = file.map_err(|error| anyhow!("cannot open the GPU: {error}"))?;
        let file = DrmDeviceFd::new(DeviceFd::from(file));
        let (device, device_events) = DrmDevice::new(file.clone(), true)?;
        let gbm = GbmDevice::new(file)?;
        let renderer = open_renderer(&gbm).context("cannot draw with the GPU")?;
        let formats = renderer.egl_context().dmabuf_render_formats().clone();
        let node = DrmNode::from_path(&path)?;
        let device = DrmOutputManager::new(
            device,
            GbmAllocator::new(
                gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            ),
            GbmFramebufferExporter::new(gbm.clone(), node.into()),
            Some(gbm.clone()),
            FORMATS,
            formats,
        );

        let interface = LibinputSessionInterface::from(session.clone());
        let mut libinput = Libinput::new_with_udev(interface);
        if libinput.udev_assign_seat(&seat).is_err() {
            bail!("cannot use the input devices");
        }
        let tty = Self {
            device_events: None,
            session,
            events: events.clone(),
            display: display.clone(),
            libinput,
            keyboards: Vec::new(),
            renderer,
            surfaces: Vec::new(),
            device,
            gbm,
            scanner: DrmScanner::new(),
            is_off: false,
            disabled: Vec::new(),
            is_lid_closed: false,
            mirror: None,
        };
        let sources = Sources {
            session: session_events,
            udev,
            device: device_events,
        };
        Ok((tty, sources))
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn change_console(&mut self, number: i32) {
        if let Err(error) = self.session.change_vt(number) {
            tracing::warn!("cannot go to console {number}: {error}");
        }
    }

    pub fn show_leds(&mut self, leds: LedState) {
        for keyboard in &mut self.keyboards {
            keyboard.led_update(leds.into());
        }
    }

    /// Draws a screen again as soon as it is ready. `None` means all screens.
    pub fn request_redraw(&mut self, output: Option<&Output>) {
        let mirror = self.mirror.as_ref();
        let mirror = mirror.filter(|(source, _)| Some(source) == output);
        let mirror = mirror.map(|(_, target)| target);
        for surface in &mut self.surfaces {
            let is_wanted = output.is_none() || [output, mirror].contains(&Some(&surface.output));
            surface.needs_frame |= is_wanted;
        }
    }

    /// The displays that show nothing, and whether the user wants them.
    pub fn disabled(&self) -> impl Iterator<Item = (&Output, bool)> {
        let disabled = self.disabled.iter();
        disabled.map(|disabled| (&disabled.output, disabled.by_lid))
    }

    /// Whether the display of the laptop must be off. niri has the same rule.
    fn hides_laptop(&self) -> bool {
        let mut surfaces = self.surfaces.iter();
        self.is_lid_closed && surfaces.any(|surface| !is_laptop(&surface.output.name()))
    }

    fn is_active(&self) -> bool {
        self.device.device().is_active()
    }

    pub fn is_visible(&self) -> bool {
        self.is_active() && !self.is_off
    }

    pub fn turn_off_screens(&mut self) {
        if !self.is_visible() {
            return;
        }
        self.is_off = true;
        for surface in &mut self.surfaces {
            if let Wait::Timer(token) = std::mem::replace(&mut surface.wait, Wait::Nothing) {
                self.events.remove(token);
            }
            // The next frame turns the display on again.
            if let Err(error) = surface.drm.with_compositor(|display| display.clear()) {
                tracing::warn!("cannot turn off {}: {error}", surface.output.name());
            }
        }
    }

    pub fn turn_on_screens(&mut self) {
        if std::mem::take(&mut self.is_off) {
            self.request_redraw(None);
        }
    }

    /// Turns on a display with its old settings, or with its preferred mode.
    fn connect(
        &mut self,
        connector: &connector::Info,
        crtc: crtc::Handle,
        old: Option<&Output>,
    ) -> Result<Output> {
        let modes = connector.modes();
        let is_preferred =
            |mode: &&DisplayMode| mode.mode_type().contains(ModeTypeFlags::PREFERRED);
        let old_mode = old.and_then(Output::current_mode);
        let mode = modes
            .iter()
            .find(|mode| Some(Mode::from(**mode)) == old_mode);
        let mode = mode.or_else(|| modes.iter().find(is_preferred));
        let mode = *mode.or(modes.first()).context("the display has no modes")?;

        let name = format!(
            "{}-{}",
            connector.interface().as_str(),
            connector.interface_id()
        );
        let info = display_info::for_connector(self.device.device(), connector.handle());
        let info = info.as_ref();
        let unknown = || "Unknown".to_owned();
        let (width, height) = connector.size().unwrap_or_default();
        let size = Size::<i32, Raw>::from((width as i32, height as i32));
        let output = Output::new(
            name,
            PhysicalProperties {
                size,
                subpixel: connector.subpixel().into(),
                make: info.and_then(|info| info.make()).unwrap_or_else(unknown),
                model: info.and_then(|info| info.model()).unwrap_or_else(unknown),
                serial_number: info.and_then(|info| info.serial()).unwrap_or_else(unknown),
            },
        );
        let wayland_mode = Mode::from(mode);
        let scale = old.map(Output::current_scale);
        let scale =
            scale.unwrap_or_else(|| Scale::Fractional(guess_scale(size, wayland_mode.size)));
        for mode in modes {
            output.add_mode(Mode::from(*mode));
        }
        output.set_preferred(wayland_mode);
        output.change_current_state(Some(wayland_mode), None, Some(scale), None);

        let connectors = [connector.handle()];
        let mut device = self.device.lock();
        let drm = device.initialize_output::<_, Part>(
            crtc,
            mode,
            &connectors,
            &output,
            None,
            &mut self.renderer,
            &DrmOutputRenderElements::default(),
        );
        let drm = drm.map_err(|error| anyhow!("cannot turn on the display: {error}"))?;
        drop(device);
        self.surfaces.push(Surface {
            crtc,
            connector: connector.clone(),
            global: output.create_global_with_filter::<State, _>(&self.display, is_user),
            output: output.clone(),
            drm,
            needs_frame: true,
            wait: Wait::Nothing,
            shown: Duration::ZERO,
        });
        Ok(output)
    }

    fn disconnect(&mut self, crtc: crtc::Handle) -> Option<Output> {
        self.disabled.retain(|disabled| disabled.crtc != crtc);
        let is_removed = |surface: &Surface| surface.crtc == crtc;
        let index = self.surfaces.iter().position(is_removed)?;
        let surface = self.surfaces.remove(index);
        if let Wait::Timer(token) = surface.wait {
            self.events.remove(token);
        }
        self.display.remove_global::<State>(surface.global);
        surface.output.leave_all();
        Some(surface.output)
    }

    /// Waits for the time of one frame.
    fn wait_for_timer(&mut self, index: usize) {
        let surface = &mut self.surfaces[index];
        let crtc = surface.crtc;
        let timer = Timer::from_duration(surface.interval());
        let token = self.events.insert_source(timer, move |_, (), state| {
            if let Backend::Tty(tty) = &mut state.backend
                && let Some(surface) = tty.surface(crtc)
            {
                surface.wait = Wait::Nothing;
            }
            TimeoutAction::Drop
        });
        match token {
            Ok(token) => surface.wait = Wait::Timer(token),
            Err(error) => tracing::warn!("cannot start a timer: {error}"),
        }
    }

    fn surface(&mut self, crtc: crtc::Handle) -> Option<&mut Surface> {
        self.surfaces
            .iter_mut()
            .find(|surface| surface.crtc == crtc)
    }
}

fn open_renderer(gbm: &GbmDevice<DrmDeviceFd>) -> Result<GlesRenderer> {
    // SAFETY: the display stays as long as the renderer, and only this thread uses them.
    unsafe {
        let display = EGLDisplay::new(gbm.clone())?;
        let context = EGLContext::new_with_priority(&display, ContextPriority::High)?;
        Ok(GlesRenderer::new(context)?)
    }
}

/// The scale that makes things on a display about as large as on other computers.
///
/// This is the calculation of niri 26.04 (`utils/scale.rs`), which comes from Mutter. Copyright:
/// Ivan Molodetskikh and the niri contributors, GPL-3.0-or-later.
fn guess_scale(millimeters: Size<i32, Raw>, pixels: Size<i32, Physical>) -> f64 {
    const MIN_LOGICAL_AREA: f64 = 800.0 * 480.0;
    if millimeters.w == 0 || millimeters.h == 0 {
        return 1.0;
    }
    let diagonal = |width: i32, height: i32| f64::from(width).hypot(f64::from(height));
    let inches = diagonal(millimeters.w, millimeters.h) / 25.4;
    let target = if inches < 20.0 { 135.0 } else { 110.0 };
    let perfect = diagonal(pixels.w, pixels.h) / inches / target;
    let area = f64::from(pixels.w) * f64::from(pixels.h);
    let scales = (4..=16).map(|step| f64::from(step) / 4.0);
    scales
        .filter(|scale| area / scale / scale >= MIN_LOGICAL_AREA)
        .min_by(|a, b| (a - perfect).abs().total_cmp(&(b - perfect).abs()))
        .unwrap_or(1.0)
}

/// The settings of the touchpad. They are fixed, and there is no option for them.
fn configure(device: &mut Device) {
    // Only a touchpad can tap.
    if device.config_tap_finger_count() == 0 {
        return;
    }
    let results = [
        device.config_tap_set_enabled(true),
        device.config_tap_set_drag_enabled(true),
        device.config_tap_set_drag_lock_enabled(DragLockState::EnabledTimeout),
        device.config_scroll_set_natural_scroll_enabled(true),
    ];
    for error in results.into_iter().filter_map(Result::err) {
        tracing::warn!("cannot change a setting of the touchpad: {error:?}");
    }
}

pub fn listen(events: &LoopHandle<'static, State>, tty: &mut Tty, sources: Sources) -> Result<()> {
    let input = LibinputInputBackend::new(tty.libinput.clone());
    let input = events.insert_source(input, |event, (), state| state.tty_input(event));
    input.map_err(|error| error.error)?;

    let session = events.insert_source(sources.session, |event, (), state| match event {
        SessionEvent::PauseSession => state.pause(),
        SessionEvent::ActivateSession => state.resume(),
    });
    session.map_err(|error| error.error)?;

    let gpu = tty.device.device().device_id();
    let udev = events.insert_source(sources.udev, move |event, _, state| match event {
        UdevEvent::Changed { device_id } if device_id == gpu => state.scan_displays(),
        UdevEvent::Added { path, .. } => warn_about_gpu(&path),
        UdevEvent::Changed { .. } | UdevEvent::Removed { .. } => {}
    });
    udev.map_err(|error| error.error)?;

    let device = events.insert_source(sources.device, |event, about, state| match event {
        DrmEvent::VBlank(crtc) => {
            if let Backend::Tty(tty) = &mut state.backend
                && let Some(surface) = tty.surface(crtc)
            {
                let time = about.as_ref().map(|about| about.time);
                surface.shown = match time {
                    Some(DrmEventTime::Monotonic(time)) => time,
                    _ => Duration::ZERO,
                };
                match surface.drm.frame_submitted() {
                    Ok(Some(mut feedback)) => {
                        let sequence = about.as_ref().map_or(0, |about| about.sequence);
                        let mut kind = Kind::Vsync | Kind::HwCompletion;
                        // Some drivers do not tell the time.
                        let time = if surface.shown.is_zero() {
                            state.clock.now().into()
                        } else {
                            kind |= Kind::HwClock;
                            surface.shown
                        };
                        let refresh = Refresh::Fixed(surface.interval());
                        feedback.presented::<_, Monotonic>(time, refresh, sequence.into(), kind);
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!("the display did not show a frame: {error}"),
                }
                surface.wait = Wait::Nothing;
            }
        }
        DrmEvent::Error(error) => tracing::warn!("error of the GPU: {error}"),
    });
    tty.device_events = Some(device.map_err(|error| error.error)?);
    Ok(())
}

fn warn_about_gpu(path: &Path) {
    tracing::warn!("Tatami uses only one GPU, and not {}", path.display());
}

impl State {
    /// Finds the displays that the user connected or removed.
    pub fn scan_displays(&mut self) {
        let Backend::Tty(tty) = &mut self.backend else {
            return;
        };
        let result = match tty.scanner.scan_connectors(tty.device.device()) {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!("cannot look for displays: {error}");
                return;
            }
        };
        for event in result {
            let Backend::Tty(tty) = &mut self.backend else {
                return;
            };
            match event {
                DrmScanEvent::Connected {
                    connector,
                    crtc: Some(crtc),
                } => match tty.connect(&connector, crtc, None) {
                    Ok(output) => {
                        tracing::info!("connected {}", output.name());
                        self.add_screen(output);
                    }
                    Err(error) => tracing::warn!("cannot use a display: {error:#}"),
                },
                DrmScanEvent::Disconnected {
                    crtc: Some(crtc), ..
                } => {
                    if let Some(output) = tty.disconnect(crtc) {
                        tracing::info!("disconnected {}", output.name());
                        self.remove_screen(&output);
                    }
                }
                DrmScanEvent::Connected { .. }
                | DrmScanEvent::Disconnected { .. }
                | DrmScanEvent::Changed { .. } => {}
            }
        }
        // The user must always have a screen.
        let Backend::Tty(tty) = &self.backend else {
            return;
        };
        let name = tty.disabled.first().map(|disabled| disabled.output.name());
        if let Some(name) = name.filter(|_| tty.surfaces.is_empty())
            && let Err(error) = self.enable_output(&name, true)
        {
            tracing::warn!("cannot turn on {name}: {error:#}");
        }
        self.follow_lid();
    }

    fn set_lid(&mut self, is_closed: bool) {
        if let Backend::Tty(tty) = &mut self.backend
            && std::mem::replace(&mut tty.is_lid_closed, is_closed) != is_closed
        {
            tracing::info!("the lid is {}", if is_closed { "closed" } else { "open" });
            self.follow_lid();
        }
    }

    /// Nobody sees the display of the laptop while its lid is closed. It stays on if it is the only
    /// one.
    fn follow_lid(&mut self) {
        let Backend::Tty(tty) = &self.backend else {
            return;
        };
        let result = if tty.hides_laptop() {
            let mut names = tty.surfaces.iter().map(|surface| surface.output.name());
            names
                .find(|name| is_laptop(name))
                .map(|name| self.turn_off(&name, true))
        } else {
            let mut disabled = tty.disabled.iter();
            let laptop = disabled.find(|disabled| disabled.by_lid);
            laptop
                .map(|laptop| laptop.output.name())
                .map(|name| self.enable_output(&name, true))
        };
        if let Some(Err(error)) = result {
            tracing::warn!("cannot follow the lid: {error:#}");
        }
    }

    pub fn enable_output(&mut self, name: &str, on: bool) -> Result<()> {
        let Backend::Tty(tty) = &mut self.backend else {
            ensure!(on, "The window of the compositor is always on");
            return Ok(());
        };
        if tty.surfaces.iter().any(|one| one.output.name() == name) {
            return if on {
                Ok(())
            } else {
                self.turn_off(name, false)
            };
        }
        let mut disabled = tty.disabled.iter();
        let index = disabled.position(|disabled| disabled.output.name() == name);
        let index = index.context("The display is not connected")?;
        if !on || (is_laptop(name) && tty.hides_laptop()) {
            tty.disabled[index].by_lid = on;
            return Ok(());
        }
        let old = tty.disabled.remove(index);
        match tty.connect(&old.connector, old.crtc, Some(&old.output)) {
            Ok(output) => self.add_screen(output),
            Err(error) => {
                tty.disabled.push(old);
                return Err(error);
            }
        }
        // This can be the display that replaces the one of the laptop.
        self.follow_lid();
        Ok(())
    }

    fn turn_off(&mut self, name: &str, by_lid: bool) -> Result<()> {
        // The user must always have a screen, also with a closed lid.
        if let Backend::Tty(tty) = &mut self.backend
            && tty.surfaces.len() == 1
            && let Some(laptop) = tty.disabled.iter().position(|disabled| disabled.by_lid)
        {
            let laptop = tty.disabled.remove(laptop);
            let output = tty.connect(&laptop.connector, laptop.crtc, Some(&laptop.output))?;
            self.add_screen(output);
        }
        let Backend::Tty(tty) = &mut self.backend else {
            return Ok(());
        };
        ensure!(tty.surfaces.len() > 1, "One screen must be on");
        let mut surfaces = tty.surfaces.iter();
        let surface = surfaces.find(|surface| surface.output.name() == name);
        let surface = surface.context("The display is not connected")?;
        let (crtc, connector) = (surface.crtc, surface.connector.clone());
        if let Err(error) = surface.drm.with_compositor(|display| display.clear()) {
            tracing::warn!("cannot turn off {name}: {error}");
        }
        let output = tty.disconnect(crtc).context("the display is gone")?;
        tty.disabled.push(Disabled {
            crtc,
            connector,
            output: output.clone(),
            by_lid,
        });
        self.remove_screen(&output);
        Ok(())
    }

    pub fn set_resolution(&mut self, name: &str, resolution: Resolution) -> Result<()> {
        let Backend::Tty(tty) = &mut self.backend else {
            bail!("The window decides the resolution");
        };
        let mut surfaces = tty.surfaces.iter_mut();
        let surface = surfaces.find(|surface| surface.output.name() == name);
        let surface = surface.context("The display is not on")?;
        let mut modes = surface.connector.modes().iter();
        let mode = modes.find(|mode| resolution_of(Mode::from(**mode)) == resolution);
        let mode = *mode.context("The display does not have this resolution")?;
        let result = surface.drm.use_mode::<_, Part>(
            mode,
            &mut tty.renderer,
            &DrmOutputRenderElements::default(),
        );
        result.map_err(|error| anyhow!("cannot change the resolution: {error}"))?;
        let output = surface.output.clone();
        output.change_current_state(Some(Mode::from(mode)), None, None, None);
        self.arrange_screens();
        Ok(())
    }

    /// The user went to a different console, or the computer goes to sleep.
    fn pause(&mut self) {
        tracing::info!("the console is not active");
        self.stop_repeat();
        self.end_gesture(0);
        if let Backend::Tty(tty) = &mut self.backend {
            tty.libinput.suspend();
            tty.device.pause();
        }
    }

    fn resume(&mut self) {
        tracing::info!("the console is active");
        let Backend::Tty(tty) = &mut self.backend else {
            return;
        };
        // The lid could open in the meantime. If not, libinput sends its event again.
        tty.is_lid_closed = false;
        if tty.libinput.resume().is_err() {
            tracing::warn!("cannot use the input devices");
        }
        if let Err(error) = tty.device.lock().activate(false) {
            tracing::warn!("cannot use the GPU: {error}");
        }
        for surface in &mut tty.surfaces {
            if let Wait::Timer(token) = std::mem::replace(&mut surface.wait, Wait::Nothing) {
                tty.events.remove(token);
            }
            surface.needs_frame = true;
        }
        self.wake();
        self.scan_displays();
    }

    /// Draws the displays that need a new frame and are ready for it.
    pub fn draw_displays(&mut self) {
        let mut index = 0;
        while let Backend::Tty(tty) = &self.backend
            && let Some(surface) = tty.surfaces.get(index)
        {
            if surface.needs_frame && matches!(surface.wait, Wait::Nothing) && tty.is_visible() {
                self.draw_display(index);
            }
            index += 1;
        }
    }

    fn draw_display(&mut self, index: usize) {
        let Backend::Tty(tty) = &self.backend else {
            return;
        };
        let output = &tty.surfaces[index].output;
        let screen = self
            .screens
            .iter()
            .position(|other| other.output == *output);
        let Some(screen) = screen else {
            return;
        };
        let scene = self.scene(screen);
        let source = self.mirror_source(screen).map(|source| self.scene(source));
        let Backend::Tty(tty) = &mut self.backend else {
            return;
        };
        let mut parts = |renderer: &mut GlesRenderer, scene: &Scene| {
            let (cursor, shapes) = (&mut self.cursor, &mut self.shapes);
            render::parts(renderer, scene, cursor, shapes, &self.theme)
        };
        let source_parts = source
            .as_ref()
            .map(|source| parts(&mut tty.renderer, source));
        let mut parts = parts(&mut tty.renderer, &scene);
        if scene.is_mirror
            && let Some(mirror) = &mut self.mirror
        {
            if let Some((source, source_parts)) = source.as_ref().zip(source_parts) {
                let background = render::background(source, &self.theme);
                let result = mirror.draw(&mut tty.renderer, &source_parts, background);
                if let Err(error) = result {
                    tracing::warn!("cannot draw the mirror: {error:#}");
                }
            }
            parts.extend(mirror.part());
        }
        let surface = &mut tty.surfaces[index];
        let time = next_time(surface.shown, self.clock.now().into(), surface.interval());
        surface.needs_frame = scene.moves || source.is_some_and(|source| source.moves);
        let background = render::background(&scene, &self.theme);
        let (output, cursor) = (&surface.output, self.cursor.image());
        let feedback = |states: &RenderElementStates| take_feedback(output, &scene, cursor, states);
        let result = draw(
            &mut surface.drm,
            &mut tty.renderer,
            &parts,
            background,
            feedback,
        );
        if result.is_ok() {
            self.screens[screen].shows_lock = scene.is_locked;
        }
        match result {
            Ok(true) => surface.wait = Wait::Display,
            Ok(false) => tty.wait_for_timer(index),
            Err(error) => {
                tracing::warn!("cannot draw on {}: {error:#}", surface.output.name());
                surface.needs_frame = true;
                // A different program can leave the GPU in a state that does not fit.
                if let Err(error) = tty.device.device_mut().reset_state() {
                    tracing::warn!("cannot reset the GPU: {error}");
                }
                tty.wait_for_timer(index);
            }
        }
        self.send_frames(screen, &scene);
        self.copy_changes(screen);
        self.draw_casts(screen, time);
    }

    fn tty_input(&mut self, event: InputEvent<LibinputInputBackend>) {
        self.note_input(&event);
        match event {
            InputEvent::DeviceAdded { mut device } => {
                configure(&mut device);
                if device.has_capability(DeviceCapability::Keyboard) {
                    let keyboard = self.people[0].seat.get_keyboard();
                    let leds = keyboard.map(|keyboard| keyboard.led_state());
                    device.led_update(leds.unwrap_or_default().into());
                    if let Backend::Tty(tty) = &mut self.backend {
                        tty.keyboards.push(device);
                    }
                }
            }
            InputEvent::DeviceRemoved { device } => {
                if let Backend::Tty(tty) = &mut self.backend {
                    tty.keyboards.retain(|keyboard| *keyboard != device);
                }
            }
            // A lid that is closed at the start also sends this event.
            InputEvent::SwitchToggle { event } => {
                if SwitchToggleEvent::switch(&event) == Some(Switch::Lid) {
                    let state = SwitchToggleEvent::state(&event);
                    self.set_lid(state == SwitchState::On);
                }
            }
            InputEvent::GestureSwipeUpdate { event } => {
                // The speed of the pointer has no effect on the gestures.
                let movement = (event.dx_unaccelerated(), event.dy_unaccelerated());
                self.swipe_update(0, movement, &event);
            }
            event => self.input(0, event),
        }
    }
}

/// Returns whether there is something new to show.
fn draw(
    display: &mut DrmOutput<Allocator, Exporter, Feedback, DrmDeviceFd>,
    renderer: &mut GlesRenderer,
    parts: &[Part],
    background: smithay::backend::renderer::Color32F,
    feedback: impl FnOnce(&RenderElementStates) -> Feedback,
) -> Result<bool> {
    let flags = FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    let frame = display
        .render_frame(renderer, parts, background, flags)
        .map_err(|error| anyhow!("{error}"))?;
    if frame.needs_sync()
        && let PrimaryPlaneElement::Swapchain(element) = &frame.primary_element
        && element.sync.wait().is_err()
    {
        tracing::warn!("the GPU did not finish a frame");
    }
    if frame.is_empty {
        return Ok(false);
    }
    let feedback = feedback(&frame.states);
    drop(frame);
    display
        .queue_frame(feedback)
        .map_err(|error| anyhow!("{error}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_depends_on_the_size_of_the_display() {
        let scale = |millimeters: (i32, i32), pixels: (i32, i32)| {
            guess_scale(millimeters.into(), pixels.into())
        };
        assert_eq!(scale((280, 190), (2256, 1504)), 1.5);
        assert_eq!(scale((600, 340), (1920, 1080)), 1.0);
        assert_eq!(scale((600, 340), (3840, 2160)), 1.5);
        assert_eq!(scale((0, 0), (3840, 2160)), 1.0);
    }

    #[test]
    fn a_frame_is_visible_at_the_next_step_of_the_display() {
        let ms = Duration::from_millis;
        let next = |shown, now| next_time(ms(shown), ms(now), ms(10));
        assert_eq!(next(100, 101), ms(110));
        assert_eq!(next(100, 135), ms(140));
        assert_eq!((next(0, 135), next(200, 135)), (ms(135), ms(135)));
    }
}
