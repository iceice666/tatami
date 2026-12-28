//! Screens without a display, for the tests. The GPU or the processor draws the same pictures as for
//! a real display.

use anyhow::Result;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::Transform;

use super::agent::is_user;
use super::picture::Pixels;
use super::{Backend, State};

pub struct Headless {
    renderer: GlesRenderer,
    needs_frame: bool,
    /// Whether the displays still show the last picture, and cannot take the next one.
    is_busy: bool,
    displays: Vec<Display>,
}

struct Display {
    output: Output,
    global: GlobalId,
    /// The last picture on the display.
    pixels: Option<Pixels>,
}

impl Headless {
    pub fn open() -> Result<Self> {
        // SAFETY: the display has no native window or connection that could close before it.
        let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }?;
        let context = EGLContext::new(&display)?;
        // SAFETY: each test has its own context, and uses it only on its own thread.
        let renderer = unsafe { GlesRenderer::new(context) }?;
        Ok(Self {
            renderer,
            needs_frame: false,
            is_busy: false,
            displays: Vec::new(),
        })
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn request_redraw(&mut self) {
        self.needs_frame = true;
    }
}

impl State {
    fn headless(&mut self) -> &mut Headless {
        match &mut self.backend {
            Backend::Headless(headless) => headless,
            _ => panic!("only a test calls this function"),
        }
    }

    pub fn connect_display(&mut self, name: &str, size: (i32, i32)) {
        let output = Output::new(
            name.into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Tatami".into(),
                model: "Test".into(),
                serial_number: name.into(),
            },
        );
        let mode = Mode {
            size: size.into(),
            refresh: 60_000,
        };
        let (transform, scale) = (Transform::Normal, Scale::Integer(1));
        output.change_current_state(Some(mode), Some(transform), Some(scale), None);
        output.set_preferred(mode);
        let global = output.create_global_with_filter::<Self, _>(&self.display, is_user);
        self.headless().displays.push(Display {
            output: output.clone(),
            global,
            pixels: None,
        });
        self.add_screen(output);
    }

    pub fn disconnect_display(&mut self, name: &str) {
        let displays = &mut self.headless().displays;
        let index = displays.iter().position(|one| one.output.name() == name);
        let display = displays.remove(index.expect("the display is connected"));
        self.display.remove_global::<Self>(display.global);
        self.remove_screen(&display.output);
    }

    pub fn set_busy(&mut self, is_busy: bool) {
        self.headless().is_busy = is_busy;
    }

    /// Whether the picture on the displays is still going to change without a new event.
    pub fn needs_frame(&mut self) -> bool {
        self.headless().needs_frame
    }

    /// The color of a pixel on the display: red, green, and blue.
    pub fn color_at(&mut self, name: &str, (x, y): (u32, u32)) -> [u8; 3] {
        let mut displays = self.headless().displays.iter();
        let display = displays.find(|one| one.output.name() == name);
        let pixels = display.and_then(|display| display.pixels.as_ref());
        let pixels = pixels.expect("the display has a picture");
        let start = ((y * pixels.size.0 + x) * 4) as usize;
        pixels.data[start..start + 3]
            .try_into()
            .expect("three bytes")
    }

    /// Draws all displays after a change.
    pub fn draw_headless(&mut self) {
        let headless = self.headless();
        if headless.is_busy || !std::mem::take(&mut headless.needs_frame) {
            return;
        }
        for index in 0..self.headless().displays.len() {
            let output = self.headless().displays[index].output.clone();
            let mut screens = self.screens.iter();
            let Some(screen) = screens.position(|screen| screen.output == output) else {
                continue;
            };
            let scene = self.scene(screen);
            let picture = self.screen_picture(screen, (0, 0).into());
            let pixels = self.pixels(&picture).expect("the picture is possible");
            self.screens[screen].shows_lock = scene.is_locked;
            let headless = self.headless();
            headless.displays[index].pixels = Some(pixels);
            headless.needs_frame |= scene.moves;
            self.send_frames(screen, &scene);
        }
    }
}
