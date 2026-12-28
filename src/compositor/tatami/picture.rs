//! The picture of a screen, or of one window, for a different program.

use anyhow::{Result, anyhow};
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::{Element, RenderElementStates};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::desktop::Window;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size, Transform};

use super::agent::View;
use super::monitor::Placement;
use super::render::{self, Part};
use super::{State, mirror};

pub struct Picture {
    /// The first parts are the image of the pointer.
    pub parts: Vec<RelocateRenderElement<Part>>,
    pub pointer_parts: usize,
    /// The position of the pointer on the picture.
    location: Point<i32, Physical>,
    pub background: Color32F,
    pub size: Size<i32, Physical>,
    pub scale: f64,
}

/// The image of the pointer, for an app that draws it.
pub struct Pointer<'a> {
    /// The corner of the image is at 0.
    pub parts: Vec<RelocateRenderElement<&'a RelocateRenderElement<Part>>>,
    pub location: Point<i32, Physical>,
    /// The pixel of the image that is at the position of the pointer.
    pub hotspot: Point<i32, Physical>,
    pub size: Size<i32, Physical>,
}

impl Picture {
    pub fn pointer(&self) -> Pointer<'_> {
        let parts = &self.parts[..self.pointer_parts];
        let area = parts.iter().map(|part| part.geometry(self.scale.into()));
        let area = area
            .reduce(|one, other| one.merge(other))
            .unwrap_or_default();
        let corner = area.loc.upscale(-1);
        let parts = parts
            .iter()
            .map(|part| RelocateRenderElement::from_element(part, corner, Relocate::Relative));
        Pointer {
            parts: parts.collect(),
            location: self.location,
            hotspot: self.location - area.loc,
            size: area.size,
        }
    }
}

impl State {
    /// The part of a screen from this corner.
    pub fn screen_picture(&mut self, index: usize, corner: Point<i32, Physical>) -> Picture {
        let mut scene = self.scene(index);
        let output = &self.screens[index].output;
        let size = output.current_mode().map(|mode| mode.size);
        let size = output
            .current_transform()
            .transform_size(size.unwrap_or_default());
        let scale = scene.scale;
        let pointer = scene.pointer.take();
        let mut parts = self.pointer_parts(pointer, scale);
        let pointer_parts = parts.len();
        let renderer = self.backend.renderer();
        let (cursor, shapes) = (&mut self.cursor, &mut self.shapes);
        parts.extend(render::parts(renderer, &scene, cursor, shapes, &self.theme));
        if scene.is_mirror {
            parts.extend(self.mirror.as_ref().and_then(mirror::Running::part));
        }
        Picture {
            parts: move_parts(parts, corner),
            pointer_parts,
            location: place(pointer, scale) - corner,
            background: render::background(&scene, &self.theme),
            size,
            scale,
        }
    }

    /// A window with its menus. The things in front of the window are not in the picture.
    pub fn window_picture(&mut self, index: usize, window: &Window) -> Picture {
        let scale = self.screens[index].scale();
        let area = window_area(window, scale);
        let pointer = self.pointer_on_window(index, window);
        let mut parts = self.pointer_parts(pointer, scale);
        let pointer_parts = parts.len();
        render::add_whole_window(&mut parts, self.backend.renderer(), window, scale);
        Picture {
            parts: move_parts(parts, area.loc),
            pointer_parts,
            location: place(pointer, scale) - area.loc,
            background: Color32F::TRANSPARENT,
            size: area.size,
            scale,
        }
    }

    /// The pixels of a window without the pointer.
    pub fn window_pixels(&mut self, index: usize, window: &Window) -> Result<Pixels> {
        let mut picture = self.window_picture(index, window);
        picture.parts.drain(..picture.pointer_parts);
        self.pixels(&picture)
    }

    /// The pixels of the screen of an agent, together with its pointer.
    pub fn view_pixels(&mut self, view: &View, size: Size<i32, Physical>) -> Result<Pixels> {
        let mut parts = Vec::new();
        let renderer = self.backend.renderer();
        let (cursor, shapes) = (&mut self.cursor, &mut self.shapes);
        render::add_view(&mut parts, renderer, view, cursor, shapes, &self.theme, 1.0);
        self.pixels(&Picture {
            parts: move_parts(parts, Point::default()),
            pointer_parts: 0,
            location: Point::default(),
            background: render::color(self.theme.ground),
            size,
            scale: 1.0,
        })
    }

    pub fn pixels(&mut self, picture: &Picture) -> Result<Pixels> {
        let size = picture.size.to_logical(1).to_buffer(1, Transform::Normal);
        let format = Fourcc::Abgr8888;
        let renderer = self.backend.renderer();
        let mut texture: GlesTexture = renderer.create_buffer(format, size)?;
        let mut target = renderer.bind(&mut texture)?;
        let mut changes = OutputDamageTracker::new(picture.size, picture.scale, Transform::Normal);
        let background = picture.background;
        changes
            .render_output(renderer, &mut target, 0, &picture.parts, background)
            .map_err(|error| anyhow!("{error}"))?;
        let all = Rectangle::from_size(size);
        let copy = renderer.copy_framebuffer(&target, all, format)?;
        Ok(Pixels {
            data: renderer.map_texture(&copy)?.to_vec(),
            size: (size.w as u32, size.h as u32),
        })
    }

    fn pointer_parts(&mut self, pointer: Option<Point<f64, Logical>>, scale: f64) -> Vec<Part> {
        let mut parts = Vec::new();
        if let Some(pointer) = pointer {
            let renderer = self.backend.renderer();
            self.cursor.add(&mut parts, renderer, pointer, scale);
        }
        parts
    }

    /// The position of the pointer in the coordinates of the surface, if it is on this window.
    fn pointer_on_window(&self, index: usize, window: &Window) -> Option<Point<f64, Logical>> {
        let pointer = self.people[0].seat.get_pointer()?.current_location();
        let place = self.window_at(pointer);
        let is_here = |place: &Placement<Window>| place.window == *window && place.zoom == 1.0;
        let place = place.filter(is_here)?;
        let corner = Point::<f64, Logical>::from(render::content_corner(&place));
        let content = pointer - self.screens[index].position - corner;
        Some(content + window.geometry().loc.to_f64())
    }
}

/// The pixels of a picture. Each one has the bytes red, green, blue, and alpha.
pub struct Pixels {
    pub data: Vec<u8>,
    pub size: (u32, u32),
}

/// The size of the picture of a window. The corner is a position in the coordinates of the surface.
pub fn window_area(window: &Window, scale: f64) -> Rectangle<i32, Physical> {
    window.bbox_with_popups().to_physical_precise_up(scale)
}

fn place(pointer: Option<Point<f64, Logical>>, scale: f64) -> Point<i32, Physical> {
    let pointer = pointer.unwrap_or_default();
    pointer.to_physical_precise_round(scale)
}

fn move_parts(parts: Vec<Part>, corner: Point<i32, Physical>) -> Vec<RelocateRenderElement<Part>> {
    let corner = corner.upscale(-1);
    let parts = parts.into_iter();
    let parts =
        parts.map(|part| RelocateRenderElement::from_element(part, corner, Relocate::Relative));
    parts.collect()
}

/// Draws to a buffer of the GPU that a different program uses.
pub fn draw_to_buffer(
    renderer: &mut GlesRenderer,
    changes: &mut OutputDamageTracker,
    buffer: &Dmabuf,
    parts: &[RelocateRenderElement<Part>],
    background: Color32F,
    states: RenderElementStates,
) -> Result<SyncPoint> {
    let mut buffer = buffer.clone();
    let mut target = renderer.bind(&mut buffer)?;
    let result = changes
        .render_output_with_states(renderer, &mut target, 0, parts, background, states)
        .map_err(|error| anyhow!("{error}"))?;
    Ok(result.sync)
}
