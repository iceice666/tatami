//! The parts of the picture on a screen. The first part is in front of the others.

use std::collections::HashMap;
use std::ops::Range;

use anyhow::{Context, Result};
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::{CropRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ImportDma};
use smithay::desktop::{PopupManager, Window};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as WindowState;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState};

use super::agent::View;
use super::blur::{self, Blurs, Glass};
use super::cursor::Cursor;
use super::layer::LayerPlace;
use super::monitor::{Placement, Rect};
use super::wallpaper::Image;
use super::{Scene, State};
use crate::compositor::AgentState;
use crate::theme::Theme;

/// The width of the line around the focused window.
const RING: f64 = 3.0;

smithay::backend::renderer::element::render_elements! {
    pub Part<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Window = CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    SmallSurface = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    SmallWindow = RescaleRenderElement<CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    Line = SolidColorRenderElement,
    Image = MemoryRenderBufferRenderElement<GlesRenderer>,
    Mirror = TextureRenderElement<GlesTexture>,
    Glass = Glass,
    Picture = Image,
}

/// The IDs of the four lines around a window. The renderer uses them to find changes.
struct Ring([Id; 4]);

impl Default for Ring {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Id::new()))
    }
}

/// The ID of the black area behind a window that fills the screen.
struct Backdrop(Id);

/// The IDs of the shapes that are not windows.
#[derive(Default)]
pub struct Shapes {
    rows: HashMap<u64, Id>,
    mark: Option<Id>,
    /// The background of each agent, and the lines around it.
    agents: HashMap<u64, (Id, Ring)>,
    blurs: Blurs,
}

impl Shapes {
    pub fn new(renderer: &mut GlesRenderer) -> Self {
        Self {
            blurs: Blurs::new(renderer),
            ..Self::default()
        }
    }

    /// Whether the compositor can blur the things behind a surface.
    pub fn has_blur(&self) -> bool {
        self.blurs.is_possible()
    }
}

/// How much of the dragged window hides the things behind it.
const DRAG_ALPHA: f32 = 0.75;
const MARK_ALPHA: f32 = 0.5;
/// The size of a window when it starts to open, as a part of its full size. It is the same as in
/// niri.
const OPEN_SIZE: f64 = 0.5;
/// The user sees this dark red if the lock screen stopped, and the session is still locked. It is
/// the same color as in niri.
const LOCKED: Color32F = Color32F::new(0.3, 0.1, 0.1, 1.0);

/// Lets the apps draw with the GPU.
pub fn share_gpu_buffers(
    renderer: &GlesRenderer,
    display: &DisplayHandle,
) -> Result<(DmabufState, DmabufGlobal)> {
    let mut state = DmabufState::new();
    let formats = renderer.dmabuf_formats();
    let device = EGLDevice::device_for_display(renderer.egl_context().display());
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

pub fn parts(
    renderer: &mut GlesRenderer,
    scene: &Scene,
    cursor: &mut Cursor,
    shapes: &mut Shapes,
    theme: &Theme,
) -> Vec<Part> {
    let scale = scene.scale;
    let mut parts = Vec::new();
    if let Some(pointer) = scene.pointer {
        cursor.add(&mut parts, renderer, pointer, scale);
    }
    if let Some((surface, corner)) = &scene.drag_image {
        let corner = corner.to_physical(scale).to_i32_round();
        add_surface(&mut parts, renderer, surface, corner, corner, scale, 1.0);
    }
    if let Some(surface) = &scene.lock {
        let corner = Point::default();
        add_popups_of(&mut parts, renderer, surface, corner, scale, 1.0);
        add_surface(&mut parts, renderer, surface, corner, corner, scale, 1.0);
    }
    // The surfaces that can have a blur behind them, with the positions of their parts.
    let mut panes = Vec::new();
    for place in &scene.front {
        let own = add_layer(&mut parts, renderer, place, Point::default(), scale, 1.0);
        panes.push((place.surface.wl_surface().clone(), own));
    }
    let windows: Vec<_> = scene.placements.iter().map(Shown::new).collect();
    for shown in &windows {
        add_popups(&mut parts, renderer, shown, scale);
    }
    for shown in windows.iter().filter(|shown| shown.place.dragged) {
        add_window(&mut parts, renderer, shown, scale);
    }
    if let Some(mark) = scene.mark {
        let id = shapes.mark.get_or_insert_with(Id::new).clone();
        add_rect(
            &mut parts,
            id,
            mark,
            scale,
            color(theme.accent) * MARK_ALPHA,
        );
    }
    // The floating windows are in front of the others.
    for floating in [true, false] {
        // A closed window is in front of the windows that take its place.
        let closing = scene.closing.iter();
        for view in closing.filter(|view| view.floating == floating) {
            parts.push(Part::Picture(Image {
                id: view.id.clone(),
                texture: view.texture.clone(),
                area: physical(view.rect, scale),
                alpha: view.alpha,
                is_solid: false,
            }));
        }
        let windows = windows.iter().filter(|shown| !shown.place.dragged);
        for shown in windows.filter(|shown| shown.place.floating == floating) {
            add_window(&mut parts, renderer, shown, scale);
            if shown.place.focused {
                let color = color(theme.accent);
                add_ring(&mut parts, shown, scale, color);
            }
        }
    }
    shapes
        .agents
        .retain(|id, _| scene.agents.iter().any(|view| view.agent == *id));
    for view in &scene.agents {
        add_view(&mut parts, renderer, view, cursor, shapes, theme, scale);
    }
    shapes
        .rows
        .retain(|id, _| scene.rows.iter().any(|(row, _)| row == id));
    if scene.rows.is_empty() {
        for place in &scene.back {
            add_layer(&mut parts, renderer, place, Point::default(), scale, 1.0);
        }
        if let Some(wallpaper) = &scene.wallpaper {
            let all = Rectangle::from_size(scene.size);
            parts.extend(wallpaper.parts(all).map(Part::from));
        }
    }
    for (row, rect) in &scene.rows {
        // In the overview, each workspace shows the wallpaper.
        for place in &scene.back {
            let corner = physical(*rect, scale).loc;
            add_layer(&mut parts, renderer, place, corner, scale, scene.zoom);
        }
        if let Some(wallpaper) = &scene.wallpaper {
            let area = physical(*rect, scale);
            parts.extend(wallpaper.parts(area).map(Part::from));
        }
        let id = shapes.rows.entry(*row).or_insert_with(Id::new).clone();
        add_rect(&mut parts, id, *rect, scale, color(theme.ground));
    }
    let view = blur::View {
        background: background(scene, theme),
        screen: scene.size,
        scale,
        is_dark: theme.is_dark(),
    };
    shapes.blurs.add(&mut parts, renderer, panes, view);
    parts
}

/// The screen of an agent. The line around it has a different color from the line around a window.
pub fn add_view(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    view: &View,
    cursor: &mut Cursor,
    shapes: &mut Shapes,
    theme: &Theme,
    scale: f64,
) {
    cursor.add_image(parts, renderer, view.cursor.clone(), view.pointer, scale);
    let windows: Vec<_> = view.placements.iter().map(Shown::new).collect();
    for shown in &windows {
        add_popups(parts, renderer, shown, scale);
    }
    for shown in &windows {
        add_window(parts, renderer, shown, scale);
        if shown.place.focused {
            add_ring(parts, shown, scale, color(theme.accent));
        }
    }
    let (background, ring) = shapes.agents.entry(view.agent).or_insert_with(|| {
        let ring = Ring::default();
        (Id::new(), ring)
    });
    add_rect(
        parts,
        background.clone(),
        view.rect,
        scale,
        color(theme.ground),
    );
    let line = match view.state {
        AgentState::Running => theme.purple,
        AgentState::Paused => theme.label_dim,
        AgentState::Waiting(_) | AgentState::WantsWindow(_) => theme.red,
    };
    add_lines(parts, ring, view.rect, RING, scale, color(line));
}

/// The color behind everything. In the overview, it is darker than the workspaces.
pub fn background(scene: &Scene, theme: &Theme) -> Color32F {
    if scene.is_login {
        return Color32F::BLACK;
    }
    if scene.is_locked {
        return LOCKED;
    }
    if scene.is_mirror {
        return Color32F::BLACK;
    }
    let color = color(theme.ground);
    if scene.rows.is_empty() {
        return color;
    }
    let [red, green, blue, _] = color.components();
    Color32F::new(red * 0.5, green * 0.5, blue * 0.5, 1.0)
}

fn add_rect(parts: &mut Vec<Part>, id: Id, rect: Rect, scale: f64, color: Color32F) {
    let commit = CommitCounter::default();
    let rect = physical(rect, scale);
    parts.push(SolidColorRenderElement::new(id, rect, commit, color, Kind::Unspecified).into());
}

pub fn color(color: iced::Color) -> Color32F {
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

/// What the user sees of a window now. The layout already has the place at the end of a movement.
struct Shown<'a> {
    place: &'a Placement<Window>,
    rect: Rect,
    /// The size of the lines and the menus.
    zoom: f64,
    /// The size of the content. The width and the height can be different until the app draws its
    /// new size.
    stretch: Scale<f64>,
    /// The distance from the corner of `rect` to the content, in pixels of the window.
    inset: Point<f64, Logical>,
}

impl<'a> Shown<'a> {
    fn new(place: &'a Placement<Window>) -> Self {
        // A window that opens grows from its center.
        let part = OPEN_SIZE + (1.0 - OPEN_SIZE) * place.opening;
        let full = place.rect.larger(place.extra, place.zoom);
        let rect = full.part(part);
        let zoom = place.zoom * part;
        let mut stretch = Scale::from(zoom);
        // An app that does not change its size is not stretched after the end of the movement.
        if place.extra != (0.0, 0.0) {
            let drawn = drawn_size(place);
            stretch.x = stretch_of(place.rect.width / place.zoom, place.extra.0, drawn.w) * zoom;
            stretch.y = stretch_of(place.rect.height / place.zoom, place.extra.1, drawn.h) * zoom;
        }
        let (x, y) = content_corner(place);
        let inset = Point::from((x - place.rect.x, y - place.rect.y)).downscale(place.zoom);
        Self {
            place,
            rect,
            zoom,
            stretch,
            inset,
        }
    }

    fn corner(&self, scale: f64) -> Point<i32, Physical> {
        physical(self.rect, scale).loc
    }
}

/// The size that the app drew its last content for.
fn drawn_size(place: &Placement<Window>) -> Size<f64, Logical> {
    let own = place.window.geometry().size;
    let toplevel = place.window.toplevel().filter(|_| !place.floating);
    // The content of a tile can be a bit smaller than the size that the app got.
    let known = toplevel.and_then(|toplevel| {
        toplevel.with_committed_state(|state| state.and_then(|state| state.size))
    });
    let known = known.filter(|size| size.w > 0 && size.h > 0);
    known.unwrap_or(own).to_f64()
}

/// How much larger the content must be, so that it fills the size that the user sees. `size` is the
/// size at the end, and `drawn` is the size that the app drew.
fn stretch_of(size: f64, extra: f64, drawn: f64) -> f64 {
    // The app gets a size without a fraction.
    let is_new = (drawn - size).abs() < 1.0;
    let drawn = if is_new { size } else { drawn.max(1.0) };
    (size + extra).max(1.0) / drawn
}

/// Whether the app already drew its content for the full screen.
fn fills_screen(place: &Placement<Window>) -> bool {
    let toplevel = place.window.toplevel().filter(|_| place.fullscreen);
    toplevel.is_some_and(|toplevel| {
        toplevel.with_committed_state(|state| {
            state.is_some_and(|state| state.states.contains(WindowState::Fullscreen))
        })
    })
}

/// A window without its menus, as the user sees it in this place, but with its corner at 0. Returns
/// the size of the picture.
pub fn add_only_window(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    place: &Placement<Window>,
    scale: f64,
) -> Size<i32, Physical> {
    let rect = Rect {
        x: 0.0,
        y: 0.0,
        ..place.rect
    };
    let place = Placement {
        rect,
        opening: 1.0,
        ..place.clone()
    };
    let shown = Shown::new(&place);
    add_window(parts, renderer, &shown, scale);
    physical(shown.rect, scale).size
}

/// A window with its menus. Its surface is at 0.
pub fn add_whole_window(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    window: &Window,
    scale: f64,
) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    let surface = toplevel.wl_surface();
    let corner = Point::default();
    let content = window.geometry().loc.to_f64().to_physical(scale);
    add_popups_of(parts, renderer, surface, content.to_i32_round(), scale, 1.0);
    add_surface(parts, renderer, surface, corner, corner, scale, 1.0);
}

/// The corner of the content of a window on the screen. A window can be smaller than the full
/// screen, and is then in the center.
pub fn content_corner(place: &Placement<Window>) -> (f64, f64) {
    let Rect {
        x,
        y,
        width,
        height,
    } = place.rect;
    if !fills_screen(place) {
        return (x, y);
    }
    let size = place.window.geometry().size.to_f64().upscale(place.zoom);
    let space = |full: f64, used: f64| ((full - used) / 2.0).max(0.0).floor();
    (x + space(width, size.w), y + space(height, size.h))
}

fn add_popups(parts: &mut Vec<Part>, renderer: &mut GlesRenderer, shown: &Shown, scale: f64) {
    let Some(toplevel) = shown.place.window.toplevel() else {
        return;
    };
    let inset = shown.inset.to_physical(scale).upscale(shown.stretch);
    let window = shown.corner(scale) + inset.to_i32_round();
    let surface = toplevel.wl_surface();
    add_popups_of(parts, renderer, surface, window, scale, shown.zoom);
}

/// `parent` is the position of the surface that the menus belong to.
fn add_popups_of(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    parent: Point<i32, Physical>,
    scale: f64,
    zoom: f64,
) {
    for (popup, offset) in PopupManager::popups_for_surface(surface) {
        let offset = (offset - popup.geometry().loc).to_f64().to_physical(scale);
        let corner = parent + offset.to_i32_round();
        let surface = popup.wl_surface();
        add_surface(parts, renderer, surface, corner, parent, scale, zoom);
    }
}

/// Everything becomes smaller toward the point `origin`.
fn add_surface(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    corner: Point<i32, Physical>,
    origin: Point<i32, Physical>,
    scale: f64,
    zoom: f64,
) {
    let kind = Kind::Unspecified;
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, corner, scale, 1.0, kind);
    parts.extend(
        surfaces
            .into_iter()
            .map(|part| resized(part, origin, zoom.into())),
    );
}

fn resized(
    part: WaylandSurfaceRenderElement<GlesRenderer>,
    origin: Point<i32, Physical>,
    zoom: Scale<f64>,
) -> Part {
    if zoom == Scale::from(1.0) {
        part.into()
    } else {
        RescaleRenderElement::from_element(part, origin, zoom).into()
    }
}

/// `origin` is the corner of the screen, or of a workspace in the overview. The result has the
/// positions of the parts of the surface without its menus.
fn add_layer(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    place: &LayerPlace,
    origin: Point<i32, Physical>,
    scale: f64,
    zoom: f64,
) -> Range<usize> {
    let surface = place.surface.wl_surface();
    let corner = origin + place.corner.to_f64().to_physical_precise_round(scale);
    add_popups_of(parts, renderer, surface, corner, scale, zoom);
    let start = parts.len();
    add_surface(parts, renderer, surface, corner, origin, scale, zoom);
    start..parts.len()
}

/// A window can be larger than its tile until the app draws the new size. A floating window can also
/// have a shadow around it.
fn add_window(parts: &mut Vec<Part>, renderer: &mut GlesRenderer, shown: &Shown, scale: f64) {
    let (place, stretch) = (shown.place, shown.stretch);
    let Some(toplevel) = place.window.toplevel() else {
        return;
    };
    // The parts have the full size first, and then the same corner with the size that the user sees.
    let small = physical(shown.rect, scale);
    let size = small.size.to_f64().downscale(stretch).to_i32_ceil();
    let tile = Rectangle::new(small.loc, size);
    let opening = place.opening as f32;
    let alpha = if place.dragged && !place.floating {
        DRAG_ALPHA * opening
    } else {
        opening
    };
    // Some apps draw a shadow outside the window.
    let shadow = place.window.geometry().loc.to_f64().to_physical(scale);
    let inset = shown.inset.to_physical(scale);
    let corner = tile.loc + inset.to_i32_round() - shadow.to_i32_round();
    let surface = toplevel.wl_surface();
    let kind = Kind::Unspecified;
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, corner, scale, alpha, kind);
    if place.floating {
        let surfaces = surfaces.into_iter();
        parts.extend(surfaces.map(|part| resized(part, tile.loc, stretch)));
        return;
    }
    let cropped = surfaces.into_iter().filter_map(|surface| {
        let part = CropRenderElement::from_element(surface, scale, tile)?;
        Some(if stretch == Scale::from(1.0) {
            Part::from(part)
        } else {
            Part::from(RescaleRenderElement::from_element(part, tile.loc, stretch))
        })
    });
    parts.extend(cropped);
    if fills_screen(place) {
        let id = place.window.user_data();
        let id = id.get_or_insert(|| Backdrop(Id::new())).0.clone();
        add_rect(parts, id, shown.rect, scale, Color32F::BLACK * opening);
    }
}

fn add_ring(parts: &mut Vec<Part>, shown: &Shown, scale: f64, color: Color32F) {
    let ring = shown.place.window.user_data();
    let ring = ring.get_or_insert(Ring::default);
    let color = color * shown.place.opening as f32;
    add_lines(parts, ring, shown.rect, RING * shown.zoom, scale, color);
}

/// Four lines around an area.
fn add_lines(
    parts: &mut Vec<Part>,
    ring: &Ring,
    area: Rect,
    line: f64,
    scale: f64,
    color: Color32F,
) {
    let Rect {
        x,
        y,
        width,
        height,
    } = area;
    let lines = [
        (x - line, y - line, width + 2.0 * line, line),
        (x - line, y + height, width + 2.0 * line, line),
        (x - line, y, line, height),
        (x + width, y, line, height),
    ];
    for (id, (x, y, width, height)) in ring.0.iter().zip(lines) {
        let line = Rect {
            x,
            y,
            width,
            height,
        };
        add_rect(parts, id.clone(), line, scale, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_content_fills_a_window_that_changes_its_size() {
        // The app has its old size at the start of the movement, so the content looks the same.
        assert_eq!(stretch_of(300.0, 200.0, 500.0), 1.0);
        assert_eq!(stretch_of(300.0, 100.0, 500.0), 0.8);
        // Then it draws the new size.
        assert_eq!(stretch_of(300.0, 75.0, 300.0), 1.25);
        // The app cannot get a half of a pixel.
        assert_eq!(stretch_of(300.5, 0.0, 301.0), 1.0);
    }
}
