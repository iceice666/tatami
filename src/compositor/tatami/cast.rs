//! The streams of screens and windows. The portal of GNOME asks for them on D-Bus, and PipeWire
//! sends the pictures.
//!
//! The steps are the same as in niri 26.04 (`screencasting/mod.rs`). Copyright: Ivan Molodetskikh
//! and the niri contributors, GPL-3.0-or-later.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Sender};
use tokio::sync::mpsc::UnboundedSender;

use super::bus::{CursorMode, Notice, Source};
use super::control::window_id;
use super::picture::{Picture, window_area};
use super::stream::{Cast, CastSizeChange, Event, PipeWire};
use super::{Backend, Screen, State};
use crate::compositor::Share;

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Output(Output),
    Window(u64),
}

pub struct Casts {
    list: Vec<Cast>,
    to_state: Sender<Event>,
    pub to_bus: UnboundedSender<Notice>,
    /// This must be the last field, because the streams use the connection.
    pipewire: Option<PipeWire>,
}

impl Casts {
    pub fn new(
        events: &LoopHandle<'static, State>,
        to_bus: UnboundedSender<Notice>,
    ) -> Result<Self> {
        let (to_state, messages) = channel::channel();
        let source = events.insert_source(messages, |event, (), state| {
            if let channel::Event::Msg(event) = event {
                state.handle_pipewire(event);
            }
        });
        source.map_err(|error| anyhow!("{error}"))?;
        Ok(Self {
            list: Vec::new(),
            to_state,
            to_bus,
            pipewire: None,
        })
    }

    /// The current streams. An app can also stop to read a stream for some time.
    pub fn shares(&self) -> Vec<Share> {
        let shares = self.list.iter().map(|cast| Share {
            session: cast.session,
            window: match cast.target {
                Target::Output(_) => None,
                Target::Window(id) => Some(id),
            },
        });
        let mut shares: Vec<_> = shares.collect();
        shares.sort_by_key(|share| (share.session, share.window));
        shares.dedup_by_key(|share| share.session);
        shares
    }

    pub fn find(&mut self, id: u64) -> Option<&mut Cast> {
        self.list.iter_mut().find(|cast| cast.id == id)
    }
}

impl State {
    /// The window with this ID, and the index of its screen.
    fn cast_window(&self, id: u64) -> Option<(usize, Window)> {
        let screens = self.screens.iter().enumerate();
        let mut windows = screens.flat_map(|(index, screen)| {
            let windows = screen.monitor.windows();
            windows.map(move |(window, _)| (index, window))
        });
        let (index, window) = windows.find(|(_, window)| window_id(window) == id)?;
        Some((index, window.clone()))
    }

    /// The screen that shows this, or that has the window on one of its workspaces.
    fn cast_screen(&self, target: &Target) -> Option<usize> {
        let index = match target {
            Target::Output(output) => {
                let mut screens = self.screens.iter();
                screens.position(|screen| screen.output == *output)
            }
            Target::Window(id) => self.cast_window(*id).map(|(index, _)| index),
        };
        index.filter(|index| self.screens[*index].is_connected)
    }

    pub fn start_cast(&mut self, ids: (u64, u64), source: Source, cursor: CursorMode) {
        if let Err(error) = self.try_start_cast(ids, source, cursor) {
            tracing::warn!("cannot share the screen: {error:#}");
            self.stop_cast(ids.0);
        }
    }

    fn try_start_cast(
        &mut self,
        ids: (u64, u64),
        source: Source,
        cursor: CursorMode,
    ) -> Result<()> {
        let target = match source {
            Source::Output(name) => {
                let mut screens = self.screens.iter();
                let screen = screens.find(|screen| screen.output.name() == name);
                Target::Output(screen.context("the display is not on")?.output.clone())
            }
            Source::Window(id) => Target::Window(id),
        };
        let index = self.cast_screen(&target).context("the source is gone")?;
        let screen = &self.screens[index];
        let mode = screen.output.current_mode().context("the display is off")?;
        let size = match &target {
            Target::Output(output) => output.current_transform().transform_size(mode.size),
            Target::Window(id) => {
                let (_, window) = self.cast_window(*id).context("the window is gone")?;
                window_area(&window, screen.scale()).size
            }
        };
        if self.casts.pipewire.is_none() {
            let Backend::Tty(tty) = &mut self.backend else {
                return Err(anyhow!("this works only on a console"));
            };
            let formats = tty.renderer().egl_context().dmabuf_render_formats().clone();
            let pipewire = PipeWire::new(
                self.events.clone(),
                self.casts.to_state.clone(),
                self.casts.to_bus.clone(),
                tty.gbm.clone(),
                formats,
            );
            self.casts.pipewire = Some(pipewire?);
        }
        if let Some(pipewire) = &self.casts.pipewire {
            let cast = pipewire.start_cast(ids, target, size, mode.refresh as u32, cursor)?;
            self.casts.list.push(cast);
        }
        Ok(())
    }

    /// Ends all streams of a session.
    pub fn stop_cast(&mut self, session: u64) {
        let is_ended = |cast: &mut Cast| cast.session == session;
        for cast in self.casts.list.extract_if(.., is_ended) {
            cast.stop();
        }
        let _ = self.casts.to_bus.send(Notice::Stopped(session));
    }

    fn handle_pipewire(&mut self, event: Event) {
        match event {
            Event::Stop(session) => self.stop_cast(session),
            Event::Redraw(id) => {
                let target = self.casts.find(id).map(|cast| cast.target.clone());
                if let Some(index) = target.and_then(|target| self.cast_screen(&target)) {
                    let output = &self.screens[index].output;
                    self.backend.request_redraw(Some(output));
                }
            }
            Event::Disconnected => {
                while let Some(cast) = self.casts.list.first() {
                    let session = cast.session;
                    self.stop_cast(session);
                }
                if let Some(pipewire) = self.casts.pipewire.take() {
                    self.events.remove(pipewire.token);
                }
            }
        }
    }

    /// Ends the streams of windows that closed, and of displays that are off.
    pub fn refresh_casts(&mut self) {
        let casts = self.casts.list.iter();
        let ended = casts.filter(|cast| self.cast_screen(&cast.target).is_none());
        let ended: Vec<_> = ended.map(|cast| cast.session).collect();
        for session in ended {
            self.stop_cast(session);
        }
    }

    /// Sends the new pictures of a screen and its windows. `time` is the time when the screen shows
    /// them.
    pub fn draw_casts(&mut self, index: usize, time: Duration) {
        if self.casts.list.is_empty() {
            return;
        }
        let mut casts = std::mem::take(&mut self.casts.list);
        let mut picture = None;
        let mut failed = Vec::new();
        for cast in &mut casts {
            if !cast.is_active() || self.cast_screen(&cast.target) != Some(index) {
                continue;
            }
            if let Err(error) = self.draw_cast(cast, index, time, &mut picture) {
                tracing::warn!("cannot continue a stream: {error:#}");
                failed.push(cast.session);
            }
        }
        self.casts.list = casts;
        for session in failed {
            self.stop_cast(session);
        }
    }

    /// `screen_picture` is the picture of the screen, after the first stream that needs it.
    fn draw_cast(
        &mut self,
        cast: &mut Cast,
        index: usize,
        time: Duration,
        screen_picture: &mut Option<Picture>,
    ) -> Result<()> {
        let window = match &cast.target {
            Target::Output(_) => None,
            // Nobody can use the windows while the session is locked, so the last picture stays.
            Target::Window(_) if self.is_locked() => return Ok(()),
            Target::Window(id) => self.cast_window(*id),
        };
        let Screen { output, .. } = &self.screens[index];
        let output = output.clone();
        let mode = output.current_mode().context("the display is off")?;
        let size = match &window {
            Some((_, window)) => window_area(window, self.screens[index].scale()).size,
            None => output.current_transform().transform_size(mode.size),
        };
        cast.set_refresh(mode.refresh as u32)?;
        if size.is_empty() || cast.ensure_size(size)? == CastSizeChange::Pending {
            return Ok(());
        }
        if !cast.must_wait(&output, time) {
            let picture = match &window {
                Some((_, window)) => &self.window_picture(index, window),
                None => &*screen_picture
                    .get_or_insert_with(|| self.screen_picture(index, (0, 0).into())),
            };
            cast.draw(self.backend.renderer(), picture, time);
        }
        if let Some((_, window)) = window {
            // The app must also draw while the window is not visible.
            let on_screen = |_: &_, _: &_| Some(output.clone());
            window.send_frame(&output, self.now(), Some(Duration::ZERO), on_screen);
        }
        Ok(())
    }
}
