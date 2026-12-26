//! What happens after some time without input. A different program, for example `swayidle`, decides
//! about the times. An app that shows a video can stop this.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use smithay::backend::input::{
    ButtonState, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent,
};
use smithay::desktop::find_popup_root_surface;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use zbus::fdo::{self, DBusProxy, RequestNameFlags};
use zbus::message::Header;
use zbus::names::{OwnedUniqueName, UniqueName};
use zbus::zvariant::NoneValue;

use super::layer::root_of;
use super::{Backend, State, find};

/// The things that keep the computer awake.
#[derive(Default)]
pub struct Awake {
    /// The windows that ask for this. They count only while they are visible.
    surfaces: Vec<WlSurface>,
    /// Whether an app asks for this on D-Bus.
    on_bus: Arc<AtomicBool>,
}

/// Whether the user did something that turns on the screens. The end of a key press does not,
/// because it can belong to the key that turned them off.
fn is_start<B: InputBackend>(event: &InputEvent<B>) -> bool {
    match event {
        InputEvent::Keyboard { event } => event.state() == KeyState::Pressed,
        InputEvent::PointerButton { event } => event.state() == ButtonState::Pressed,
        InputEvent::PointerMotion { .. }
        | InputEvent::PointerMotionAbsolute { .. }
        | InputEvent::PointerAxis { .. }
        | InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GestureHoldBegin { .. } => true,
        _ => false,
    }
}

impl State {
    /// The user touched an input device.
    pub fn note_input<B: InputBackend>(&mut self, event: &InputEvent<B>) {
        let is_device = matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        );
        if is_device || (!self.backend.is_visible() && !is_start(event)) {
            return;
        }
        self.wake();
    }

    /// Turns on the screens, and starts the time without input again.
    pub fn wake(&mut self) {
        if let Backend::Tty(tty) = &mut self.backend {
            tty.turn_on_screens();
        }
        for person in &self.people {
            self.protocols.idle_notifier.notify_activity(&person.seat);
        }
    }

    pub fn turn_off_screens(&mut self) {
        match &mut self.backend {
            Backend::Tty(tty) => tty.turn_off_screens(),
            Backend::Nested(_) => tracing::info!("a window cannot turn off the screens"),
        }
    }

    /// Finds out whether an app keeps the computer awake.
    pub fn refresh_awake(&mut self) {
        self.awake.surfaces.retain(Resource::is_alive);
        let is_awake = self.awake.on_bus.load(Ordering::Relaxed)
            || self.awake.surfaces.iter().any(|one| self.is_visible(one));
        self.protocols.idle_notifier.set_is_inhibited(is_awake);
    }

    fn is_visible(&self, surface: &WlSurface) -> bool {
        if self.is_locked() {
            return false;
        }
        let mut root = root_of(surface);
        if let Some(popup) = self.popups.find_popup(&root)
            && let Ok(window) = find_popup_root_surface(&popup)
        {
            root = window;
        }
        let now = self.now();
        let is_window = self.screens.iter().any(|screen| {
            let places = screen.monitor.placements(now);
            find(places.iter().map(|place| &place.window), &root).is_some()
        });
        is_window || self.layer(&root).is_some()
    }

    /// Lets the apps use D-Bus to keep the computer awake. Browsers and the core do this.
    pub fn listen_on_bus(&self) {
        let is_awake = self.awake.on_bus.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let result = runtime
                .map_err(Into::into)
                .and_then(|runtime| runtime.block_on(serve(&is_awake)));
            is_awake.store(false, Ordering::Relaxed);
            if let Err(error) = result {
                tracing::info!("the apps cannot use {NAME}: {error:#}");
            }
        });
    }
}

impl IdleNotifierHandler for State {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.protocols.idle_notifier
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        self.awake.surfaces.push(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        let mut surfaces = self.awake.surfaces.iter();
        if let Some(index) = surfaces.position(|one| *one == surface) {
            self.awake.surfaces.remove(index);
        }
    }
}

smithay::delegate_idle_notify!(State);
smithay::delegate_idle_inhibit!(State);

const NAME: &str = "org.freedesktop.ScreenSaver";

/// The requests of the apps: the number of each request, and the D-Bus name of the app.
#[derive(Default)]
struct Requests {
    last: u32,
    apps: HashMap<u32, OwnedUniqueName>,
}

/// The D-Bus service. The part for apps that disappear comes from niri 26.04
/// (`dbus/freedesktop_screensaver.rs`). Copyright: Ivan Molodetskikh and the niri contributors,
/// GPL-3.0-or-later.
#[derive(Clone)]
struct ScreenSaver {
    requests: Arc<Mutex<Requests>>,
    is_awake: Arc<AtomicBool>,
}

impl ScreenSaver {
    fn change<T>(&self, change: impl FnOnce(&mut Requests) -> T) -> T {
        let requests = self.requests.lock();
        let mut requests = requests.unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut requests);
        self.is_awake
            .store(!requests.apps.is_empty(), Ordering::Relaxed);
        result
    }
}

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    async fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        application: &str,
        reason: &str,
    ) -> fdo::Result<u32> {
        let sender = header.sender();
        let sender = sender.ok_or_else(|| fdo::Error::Failed("no sender".into()))?;
        let sender = OwnedUniqueName::from(sender.to_owned());
        tracing::debug!("{application} keeps the computer awake: {reason}");
        Ok(self.change(|requests| {
            // Some apps do not accept the number 0.
            requests.last = requests.last.wrapping_add(1).max(1);
            requests.apps.insert(requests.last, sender);
            requests.last
        }))
    }

    async fn un_inhibit(&self, cookie: u32) -> fdo::Result<()> {
        let removed = self.change(|requests| requests.apps.remove(&cookie));
        let unknown = || fdo::Error::Failed("no request has this number".into());
        removed.map(drop).ok_or_else(unknown)
    }
}

/// Runs until the connection to D-Bus closes.
async fn serve(is_awake: &Arc<AtomicBool>) -> Result<()> {
    let service = ScreenSaver {
        requests: Arc::default(),
        is_awake: is_awake.clone(),
    };
    let bus = zbus::Connection::session().await?;
    for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
        bus.object_server().at(path, service.clone()).await?;
    }
    let proxy = DBusProxy::new(&bus).await?;
    let gone = [(2, UniqueName::null_value())];
    let mut changes = proxy.receive_name_owner_changed_with_args(&gone).await?;
    // In a window of niri, niri has this name.
    bus.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into())
        .await
        .context("a different program has the name")?;
    while let Some(change) = changes.next().await {
        let change = change.args()?;
        if let Some(old) = change.old_owner().as_ref() {
            service.change(|requests| requests.apps.retain(|_, app| app.as_str() != old.as_str()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_computer_stays_awake_until_the_last_app_ends() {
        let service = ScreenSaver {
            requests: Arc::default(),
            is_awake: Arc::default(),
        };
        let is_awake = || service.is_awake.load(Ordering::Relaxed);
        let app = |name: &str| OwnedUniqueName::try_from(name).unwrap();
        service.change(|requests| requests.apps.insert(1, app(":1.5")));
        service.change(|requests| requests.apps.insert(2, app(":1.6")));
        service.change(|requests| requests.apps.remove(&1));
        assert!(is_awake());
        service.change(|requests| requests.apps.remove(&2));
        assert!(!is_awake());
    }
}
