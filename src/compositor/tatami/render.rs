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
use smithay::utils::{Physical, Point, Rectangle};
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState};

use super::agent::View;
use super::blur::{Blurs, Glass};
use super::cursor::Cursor;
use super::layer::LayerPlace;
use super::monitor::{Placement, Rect};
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
    Wallpaper = super::wallpaper::Image,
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
    let placements: Vec<_> = scene.placements.iter().map(growing).collect();
    for place in &placements {
        add_popups(&mut parts, renderer, place, scale);
    }
    let is_dragged = |place: &&Placement<Window>| place.dragged;
    for place in placements.iter().filter(is_dragged) {
        add_window(&mut parts, renderer, place, scale);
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
    for place in placements.iter().filter(|place| !place.dragged) {
        add_window(&mut parts, renderer, place, scale);
        if place.focused {
            let color = color(theme.accent);
            add_ring(&mut parts, place, scale, color);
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
    let background = background(scene, theme);
    let blurs = &mut shapes.blurs;
    blurs.add(&mut parts, renderer, panes, background, scene.size, scale);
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
    let placements: Vec<_> = view.placements.iter().map(growing).collect();
    for place in &placements {
        add_popups(parts, renderer, place, scale);
    }
    for place in &placements {
        add_window(parts, renderer, place, scale);
        if place.focused {
            add_ring(parts, place, scale, color(theme.accent));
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
        AgentState::Paused => theme.gray(),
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

/// The place of a window on the screen now. A window that opens grows from its center.
fn growing(place: &Placement<Window>) -> Placement<Window> {
    let mut place = place.clone();
    let part = OPEN_SIZE + (1.0 - OPEN_SIZE) * place.opening;
    let Rect { width, height, .. } = place.rect;
    place.rect = Rect {
        x: place.rect.x + width * (1.0 - part) / 2.0,
        y: place.rect.y + height * (1.0 - part) / 2.0,
        width: width * part,
        height: height * part,
    };
    place.zoom *= part;
    place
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

/// The position of the buffer of a window. Some apps draw a shadow outside the window.
fn buffer_place(place: &Placement<Window>, scale: f64) -> Point<i32, Physical> {
    let shadow = place.window.geometry().loc.to_f64().to_physical(scale);
    content_place(place, scale) - shadow.to_i32_round()
}

fn content_place(place: &Placement<Window>, scale: f64) -> Point<i32, Physical> {
    let (x, y) = content_corner(place);
    physical(Rect { x, y, ..place.rect }, scale).loc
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
    let window = content_place(place, scale);
    add_popups_of(
        parts,
        renderer,
        toplevel.wl_surface(),
        window,
        scale,
        place.zoom,
    );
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
    parts.extend(surfaces.into_iter().map(|part| smaller(part, origin, zoom)));
}

fn smaller(
    part: WaylandSurfaceRenderElement<GlesRenderer>,
    origin: Point<i32, Physical>,
    zoom: f64,
) -> Part {
    if zoom == 1.0 {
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
fn add_window(
    parts: &mut Vec<Part>,
    renderer: &mut GlesRenderer,
    place: &Placement<Window>,
    scale: f64,
) {
    let Some(toplevel) = place.window.toplevel() else {
        return;
    };
    // The parts have the full size first, and then the same corner with the size of the overview.
    let small = physical(place.rect, scale);
    let size = small.size.to_f64().downscale(place.zoom).to_i32_ceil();
    let tile = Rectangle::new(small.loc, size);
    let opening = place.opening as f32;
    let alpha = if place.dragged && !place.floating {
        DRAG_ALPHA * opening
    } else {
        opening
    };
    let corner = buffer_place(place, scale);
    let surface = toplevel.wl_surface();
    let kind = Kind::Unspecified;
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, corner, scale, alpha, kind);
    if place.floating {
        let surfaces = surfaces.into_iter();
        parts.extend(surfaces.map(|part| smaller(part, tile.loc, place.zoom)));
        return;
    }
    let cropped = surfaces.into_iter().filter_map(|surface| {
        let part = CropRenderElement::from_element(surface, scale, tile)?;
        Some(if place.zoom == 1.0 {
            Part::from(part)
        } else {
            Part::from(RescaleRenderElement::from_element(
                part, tile.loc, place.zoom,
            ))
        })
    });
    parts.extend(cropped);
    if fills_screen(place) {
        let id = place.window.user_data();
        let id = id.get_or_insert(|| Backdrop(Id::new())).0.clone();
        add_rect(parts, id, place.rect, scale, Color32F::BLACK * opening);
    }
}

fn add_ring(parts: &mut Vec<Part>, place: &Placement<Window>, scale: f64, color: Color32F) {
    let ring = place.window.user_data().get_or_insert(Ring::default);
    let color = color * place.opening as f32;
    add_lines(parts, ring, place.rect, RING * place.zoom, scale, color);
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
