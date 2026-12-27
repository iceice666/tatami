//! Shows a screen in a window of a different compositor.

use anyhow::{Result, anyhow};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::wayland::presentation::Refresh;
use smithay::backend::winit::{self, WinitEvent, WinitEventLoop, WinitGraphicsBackend};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::winit::window::Window as HostWindow;
use smithay::utils::{Monotonic, Physical, Size, Transform};

use super::{Backend, State, render, take_feedback};

pub struct Nested {
    backend: WinitGraphicsBackend<GlesRenderer>,
    pub output: Output,
    damage: OutputDamageTracker,
}

impl Nested {
    pub fn open() -> Result<(Self, WinitEventLoop)> {
        let attributes = HostWindow::default_attributes().with_title("Tatami");
        let (backend, events) = winit::init_from_attributes::<GlesRenderer>(attributes)
            .map_err(|error| anyhow!("cannot open a window: {error}"))?;

        let output = Output::new(
            "window".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Tatami".into(),
                model: "Window".into(),
                serial_number: String::new(),
            },
        );
        set_mode(&output, backend.window_size(), backend.scale_factor());
        let nested = Self {
            damage: OutputDamageTracker::from_output(&output),
            backend,
            output,
        };
        Ok((nested, events))
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.backend.renderer()
    }

    pub fn request_redraw(&self) {
        self.backend.window().request_redraw();
    }

    pub fn show_cursor(&self, image: &CursorImageStatus) {
        let window = self.backend.window();
        if let CursorImageStatus::Named(icon) = image {
            window.set_cursor(*icon);
        }
        window.set_cursor_visible(matches!(image, CursorImageStatus::Named(_)));
    }
}

fn set_mode(output: &Output, size: Size<i32, Physical>, scale: f64) {
    let mode = Mode {
        size,
        refresh: 60_000,
    };
    let scale = Some(Scale::Fractional(scale));
    // The window has its first line at the bottom.
    let transform = Some(Transform::Flipped180);
    output.change_current_state(Some(mode), transform, scale, None);
    output.set_preferred(mode);
}

pub fn listen(events: &LoopHandle<'static, State>, host: WinitEventLoop) -> Result<()> {
    let source = events.insert_source(host, |event, (), state| match event {
        WinitEvent::Resized { size, scale_factor } => {
            if let Backend::Nested(nested) = &state.backend {
                set_mode(&nested.output, size, scale_factor);
                state.arrange_screens();
            }
        }
        WinitEvent::Input(event) => {
            state.note_input(&event);
            state.input(0, event);
        }
        WinitEvent::Redraw => {
            if let Err(error) = state.draw_window() {
                tracing::warn!("cannot draw: {error:#}");
            }
        }
        WinitEvent::CloseRequested => state.signal.stop(),
        WinitEvent::Focus(_) => state.stop_repeat(),
    });
    source.map_err(|error| error.error)?;
    Ok(())
}

impl State {
    fn draw_window(&mut self) -> Result<()> {
        let scene = self.scene(0);
        let Backend::Nested(nested) = &mut self.backend else {
            return Ok(());
        };
        nested.show_cursor(self.cursor.image());
        let (renderer, mut target) = nested.backend.bind()?;
        let parts = render::parts(
            renderer,
            &scene,
            &mut self.cursor,
            &mut self.shapes,
            &self.theme,
        );
        let background = render::background(&scene, &self.theme);
        // The age of the buffer is not available here, so each frame is complete.
        let result = nested
            .damage
            .render_output(renderer, &mut target, 0, &parts, background)
            .map_err(|error| anyhow!("{error}"))?;
        let (damage, states) = (result.damage.cloned(), result.states);
        drop(target);
        if let Some(damage) = damage {
            nested.backend.submit(Some(&damage))?;
            // The outer compositor does not tell when it shows the frame.
            let output = &self.screens[0].output;
            let mut feedback = take_feedback(output, &scene, self.cursor.image(), &states);
            let now = self.clock.now();
            feedback.presented::<_, Monotonic>(now, Refresh::Unknown, 0, Kind::empty());
        }
        self.screens[0].shows_lock = scene.is_locked;
        if scene.moves {
            nested.request_redraw();
        }
        self.send_frames(0, &scene);
        self.copy_changes(0);
        Ok(())
    }
}
