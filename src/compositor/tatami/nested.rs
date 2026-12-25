//! Shows a screen in a window of a different compositor.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::utils::CropRenderElement;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ImportDma, ImportMemWl};
use smithay::backend::winit::{self, WinitEvent, WinitEventLoop, WinitGraphicsBackend};
use smithay::desktop::space::SpaceElement;
use smithay::desktop::{PopupManager, Window};
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_shm::Format;
use smithay::reexports::winit::window::Window as HostWindow;
use smithay::utils::{IsAlive, Physical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::with_states;
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState};

use super::monitor::{Placement, Rect};
use super::{Ring, State, logical_size};

/// The width of the line around the focused window.
const RING: f64 = 3.0;

smithay::backend::renderer::element::render_elements! {
    Part<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Window = CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Line = SolidColorRenderElement,
}

pub struct Nested {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage: OutputDamageTracker,
    dmabuf: DmabufState,
    _dmabuf_global: DmabufGlobal,
}

impl Nested {
    pub fn open(display: &DisplayHandle) -> Result<(Self, WinitEventLoop)> {
        let attributes = HostWindow::default_attributes().with_title("Tatami");
        let (mut backend, events) = winit::init_from_attributes::<GlesRenderer>(attributes)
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
        output.create_global::<State>(display);
        set_mode(&output, backend.window_size(), backend.scale_factor());

        let (dmabuf, global) = share_gpu_buffers(&mut backend, display)?;
        let nested = Self {
            damage: OutputDamageTracker::from_output(&output),
            backend,
            output,
            dmabuf,
            _dmabuf_global: global,
        };
        Ok((nested, events))
    }

    pub fn output(&self) -> &Output {
        &self.output
    }

    pub fn shm_formats(&mut self) -> Vec<Format> {
        self.backend.renderer().shm_formats().collect()
    }

    pub fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    pub fn can_import(&mut self, buffer: &Dmabuf) -> bool {
        self.backend.renderer().import_dmabuf(buffer, None).is_ok()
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
    output.change_current_state(Some(mode), transform, scale, Some((0, 0).into()));
    output.set_preferred(mode);
}

/// Lets the apps draw with the GPU.
fn share_gpu_buffers(
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    display: &DisplayHandle,
) -> Result<(DmabufState, DmabufGlobal)> {
    let mut state = DmabufState::new();
    let formats = backend.renderer().dmabuf_formats();
    let device = EGLDevice::device_for_display(backend.renderer().egl_context().display());
    let node = device.and_then(|device| device.try_get_render_node());
    let global = match node {
        Ok(Some(node)) => {
            let feedback = DmabufFeedbackBuilder::new(node.dev_id(), formats).build();
            let feedback = feedback.context("cannot describe the GPU to the apps")?;
            state.create_global_with_default_feedback::<State>(display, &feedback)
        }
        _ => state.create_global::<State>(display, formats),
    };
    Ok((state, global))
}

pub fn listen(events: &EventLoop<State>, host: WinitEventLoop) -> Result<()> {
    let source = events
        .handle()
        .insert_source(host, |event, (), state| match event {
            WinitEvent::Resized { size, scale_factor } => {
                set_mode(&state.nested.output, size, scale_factor);
                let size = logical_size(&state.nested.output);
                let now = state.now();
                state.screens[0].monitor.resize(size.w, size.h, now);
                state.update_windows();
            }
            WinitEvent::Input(event) => state.input(0, event),
            WinitEvent::Redraw => {
                if let Err(error) = state.redraw() {
                    tracing::warn!("cannot draw: {error:#}");
                }
            }
            WinitEvent::CloseRequested => state.signal.stop(),
            WinitEvent::Focus(_) => {}
        });
    source.map_err(|error| error.error)?;
    Ok(())
}

impl State {
    fn redraw(&mut self) -> Result<()> {
        let now = self.now();
        let screen = &mut self.screens[0];
        let moves = screen.monitor.settle(now);
        let placements = screen.monitor.placements(now);
        let scale = screen.output.current_scale().fractional_scale();
        let bounds = Rectangle::from_size(logical_size(&screen.output).to_i32_round());
        for place in &placements {
            // The app gets the name of its output and the scale.
            place.window.output_enter(&screen.output, bounds);
        }

        if let CursorImageStatus::Surface(surface) = &self.cursor
            && !surface.alive()
        {
            self.cursor = CursorImageStatus::default_named();
            self.nested.show_cursor(&self.cursor);
        }
        let pointer = self.people[0].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer").current_location();

        // The age of the buffer is not available here, so each frame is complete.
        let age = 0;
        let (renderer, mut target) = self.nested.backend.bind()?;
        let mut parts = Vec::new();
        if let CursorImageStatus::Surface(surface) = &self.cursor {
            let hotspot = with_states(surface, |data| {
                let data = data.data_map.get::<CursorImageSurfaceData>();
                data.map(|data| data.lock().unwrap().hotspot)
            });
            let place = (pointer - hotspot.unwrap_or_default().to_f64()).to_physical(scale);
            let place = place.to_i32_round();
            let kind = Kind::Cursor;
            let cursor: Vec<Part> =
                render_elements_from_surface_tree(renderer, surface, place, scale, 1.0, kind);
            parts.extend(cursor);
        }
        for place in &placements {
            add_popups(&mut parts, renderer, place, scale);
        }
        for place in &placements {
            add_window(&mut parts, renderer, place, scale);
            if place.focused {
                let color = color(self.theme.primary);
                add_ring(&mut parts, &place.window, place.rect, scale, color);
            }
        }

        let background = color(self.theme.surface);
        let result = self
            .nested
            .damage
            .render_output(renderer, &mut target, age, &parts, background)
            .map_err(|error| anyhow!("{error}"))?;
        let damage = result.damage.cloned();
        drop(target);
        if let Some(damage) = damage {
            self.nested.backend.submit(Some(&damage))?;
        }

        for place in &placements {
            let output = &self.nested.output;
            let on_screen = |_: &_, _: &_| Some(output.clone());
            place
                .window
                .send_frame(output, now, Some(Duration::ZERO), on_screen);
        }
        if moves {
            self.nested.request_redraw();
        }
        Ok(())
    }
}

fn color(color: iced::Color) -> Color32F {
    Color32F::new(color.r, color.g, color.b, 1.0)
}

/// The edges are on full pixels, so there is no space between things that touch.
fn physical(rect: Rect, scale: f64) -> Rectangle<i32, Physical> {
    let point = |x: f64, y: f64| -> Point<i32, Physical> {
        ((x * scale).round() as i32, (y * scale).round() as i32).into()
    };
    let start = point(rect.x, rect.y);
    let end = point(rect.x + rect.width, rect.y + rect.height);
    Rectangle::from_extremities(start, end)
}

/// The position of the buffer of a window. Some apps draw a shadow outside the window.
fn buffer_place(place: &Placement<Window>, scale: f64) -> Point<i32, Physical> {
    let shadow = place.window.geometry().loc.to_f64().to_physical(scale);
    physical(place.rect, scale).loc - shadow.to_i32_round()
}

fn add_popups(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    place: &Placement<Window>,
    scale: f64,
) {
    let Some(toplevel) = place.window.toplevel() else {
        return;
    };
    let window = physical(place.rect, scale).loc;
    for (popup, offset) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
        let offset = (offset - popup.geometry().loc).to_f64().to_physical(scale);
        let place = window + offset.to_i32_round();
        let surface = popup.wl_surface();
        let kind = Kind::Unspecified;
        let popup: Vec<Part> =
            render_elements_from_surface_tree(renderer, surface, place, scale, 1.0, kind);
        parts.extend(popup);
    }
}

/// A window can be larger than its tile until the app draws the new size.
fn add_window(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    place: &Placement<Window>,
    scale: f64,
) {
    let Some(toplevel) = place.window.toplevel() else {
        return;
    };
    let tile = physical(place.rect, scale);
    let corner = buffer_place(place, scale);
    let surface = toplevel.wl_surface();
    let kind = Kind::Unspecified;
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, corner, scale, 1.0, kind);
    let cropped = surfaces.into_iter().filter_map(|surface| {
        CropRenderElement::from_element(surface, scale, tile).map(Part::from)
    });
    parts.extend(cropped);
}

fn add_ring(parts: &mut Vec<Part>, window: &Window, rect: Rect, scale: f64, color: Color32F) {
    let Rect {
        x,
        y,
        width,
        height,
    } = rect;
    let lines = [
        (x - RING, y - RING, width + 2.0 * RING, RING),
        (x - RING, y + height, width + 2.0 * RING, RING),
        (x - RING, y, RING, height),
        (x + width, y, RING, height),
    ];
    let ring = window.user_data().get_or_insert(Ring::default);
    for (id, (x, y, width, height)) in ring.0.iter().zip(lines) {
        let line = Rect {
            x,
            y,
            width,
            height,
        };
        let (id, line) = (id.clone(), physical(line, scale));
        let commit = CommitCounter::default();
        let kind = Kind::Unspecified;
        parts.push(SolidColorRenderElement::new(id, line, commit, color, kind).into());
    }
}
