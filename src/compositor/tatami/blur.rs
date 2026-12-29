//! Blurs the things behind a surface, so that the surface looks like glass.
//!
//! A surface asks for the blur with the protocol `ext-background-effect-v1`. The blur shows only
//! where the surface itself has content, so the round corners of a panel need no special region.
//!
//! The compositor draws the things behind the surface a second time, into a texture, and blurs this
//! texture in some steps. Each step has half the size of the step before it, which makes a large
//! blur fast.

use std::collections::HashMap;
use std::ops::Range;

use anyhow::{Result, anyhow};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::{Element, Id, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType, ffi,
};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Bind, Color32F, Frame, Offscreen, Renderer, Texture};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, IsAlive, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::background_effect::{
    BackgroundEffectSurfaceCachedState, Capability, ExtBackgroundEffectHandler,
};
use smithay::wayland::compositor::{RectangleKind, with_states};

use super::State;
use super::render::Part;

/// The number of steps on a screen with the scale 1. One more step makes the blur two times as
/// large.
const STEPS: usize = 4;
/// The colors behind the glass are stronger, because the tint of the glass makes them weaker.
const SATURATION: f32 = 1.7;
/// How much darker the things behind dark glass are. White gets the brightness `1 / (1 + DIM)`, and
/// dark colors change little. Without this, a bright wallpaper makes the glass gray.
const DIM: f32 = 0.8;
/// The surface covers a pixel fully if its alpha is one part in this number or more.
const COVER: f32 = 4.0;

const HEADER: &str = "#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
uniform vec2 half_pixel;
varying vec2 v_coords;
";

/// Makes the picture smaller. This is the first half of the dual Kawase blur.
const DOWN: &str = "
void main() {
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords - half_pixel);
    sum += texture2D(tex, v_coords + half_pixel);
    sum += texture2D(tex, v_coords + vec2(half_pixel.x, -half_pixel.y));
    sum += texture2D(tex, v_coords - vec2(half_pixel.x, -half_pixel.y));
    gl_FragColor = sum / 8.0;
}
";

/// The samples of the second half. The picture becomes larger again.
const UP: &str = "
vec4 blurred() {
    vec4 sum = texture2D(tex, v_coords + vec2(-half_pixel.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(-half_pixel.x, half_pixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, half_pixel.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(half_pixel.x, half_pixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(half_pixel.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(half_pixel.x, -half_pixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, -half_pixel.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(-half_pixel.x, -half_pixel.y)) * 2.0;
    return sum / 12.0;
}
";

/// Writes zero for the color, and for alpha the part of the pixel that the surface covers.
const COVER_BODY: &str = "
void main() {
#if defined(NO_ALPHA)
    float cover = 1.0;
#else
    float cover = clamp(texture2D(tex, v_coords).a * COVER, 0.0, 1.0);
#endif
    gl_FragColor = vec4(0.0, 0.0, 0.0, cover);
}
";

/// Shows a picture that has the cover in its alpha channel.
const GLASS: &str = "
void main() {
    vec4 color = texture2D(tex, v_coords);
    gl_FragColor = vec4(color.rgb * color.a, color.a) * alpha;
}
";

#[derive(Clone)]
struct Programs {
    down: GlesTexProgram,
    up: GlesTexProgram,
    /// The last step up. It adds the color to the picture and keeps the alpha of the picture.
    last: GlesTexProgram,
    cover: GlesTexProgram,
    glass: GlesTexProgram,
}

impl Programs {
    fn new(renderer: &mut GlesRenderer) -> Result<Self> {
        let up = format!("{HEADER}{UP}\nvoid main() {{ gl_FragColor = blurred(); }}\n");
        let last = format!(
            "{HEADER}uniform float dim;
{UP}
void main() {{
    vec3 color = blurred().rgb;
    float gray = dot(color, vec3(0.2126, 0.7152, 0.0722));
    color = clamp(mix(vec3(gray), color, {SATURATION:.2}), 0.0, 1.0);
    color /= 1.0 + dim * gray;
    gl_FragColor = vec4(color, 0.0);
}}
"
        );
        let cover = COVER_BODY.replace("COVER", &format!("{COVER:.1}"));
        let mut compile = |body: &str| {
            let uniforms = [
                UniformName::new("half_pixel", UniformType::_2f),
                UniformName::new("dim", UniformType::_1f),
            ];
            renderer.compile_custom_texture_shader(body, &uniforms)
        };
        Ok(Self {
            down: compile(&format!("{HEADER}{DOWN}"))?,
            up: compile(&up)?,
            last: compile(&last)?,
            cover: compile(&format!("{HEADER}{cover}"))?,
            glass: compile(&format!("{HEADER}{GLASS}"))?,
        })
    }
}

/// The blurred pictures for the surfaces that ask for them.
#[derive(Default)]
pub struct Blurs {
    programs: Option<Programs>,
    /// The GPU cannot blur, so the compositor does not try again.
    is_broken: bool,
    panes: HashMap<WlSurface, Pane>,
}

/// The textures for one surface.
struct Pane {
    /// The visible area of the surface on the screen.
    bounds: Rectangle<i32, Physical>,
    /// The area that the blur reads. It is larger than `bounds`, because the blur of a pixel uses
    /// the pixels around it.
    area: Rectangle<i32, Physical>,
    changes: OutputDamageTracker,
    behind: GlesTexture,
    /// Each texture has half the size of the texture before it.
    steps: Vec<GlesTexture>,
    /// The distance between the samples of a step, in pixels of the texture that the step reads.
    spread: f32,
    /// The blurred color, and in the alpha channel the part of each pixel that the surface covers.
    picture: GlesTexture,
    /// The parts of the surface, the regions, and the value of `dim` that `picture` shows.
    shown: Shown,
    id: Id,
    commit: CommitCounter,
    is_ready: bool,
}

type Shown = (
    Vec<(Id, CommitCounter, Rectangle<i32, Physical>)>,
    Vec<Rectangle<i32, Physical>>,
    f32,
);

impl Blurs {
    /// Prepares the programs for the GPU, so that the compositor knows immediately if a blur is
    /// possible.
    pub fn new(renderer: &mut GlesRenderer) -> Self {
        let programs = Programs::new(renderer);
        let programs = programs.inspect_err(|error| {
            tracing::warn!("cannot blur, so the glass has no blur: {error:#}");
        });
        Self {
            is_broken: programs.is_err(),
            programs: programs.ok(),
            panes: HashMap::new(),
        }
    }

    pub fn is_possible(&self) -> bool {
        !self.is_broken
    }

    /// Adds a blurred picture behind each of these surfaces that asks for it. `panes` has each
    /// surface with the positions of its own parts in `parts`, from front to back.
    pub fn add(
        &mut self,
        parts: &mut Vec<Part>,
        renderer: &mut GlesRenderer,
        panes: Vec<(WlSurface, Range<usize>)>,
        view: View,
    ) {
        self.panes.retain(|surface, _| surface.alive());
        // The blur of a surface is a part of the things behind the surfaces in front of it.
        for (surface, own) in panes.into_iter().rev() {
            let Some(regions) = regions(&surface, view.scale).filter(|_| !self.is_broken) else {
                self.panes.remove(&surface);
                continue;
            };
            let (front, behind) = parts.split_at(own.end);
            let own_parts = &front[own.start..];
            match self.glass(renderer, &surface, own_parts, behind, &regions, view) {
                Ok(Some(glass)) => parts.insert(own.end, glass.into()),
                Ok(None) => {
                    self.panes.remove(&surface);
                }
                Err(error) => {
                    tracing::warn!("cannot blur, so the glass has no blur now: {error:#}");
                    self.is_broken = true;
                    self.panes.clear();
                }
            }
        }
    }

    fn glass(
        &mut self,
        renderer: &mut GlesRenderer,
        surface: &WlSurface,
        own: &[Part],
        behind: &[Part],
        regions: &[Rectangle<i32, Physical>],
        view: View,
    ) -> Result<Option<Glass>> {
        let programs = match &self.programs {
            Some(programs) => programs.clone(),
            None => self.programs.insert(Programs::new(renderer)?).clone(),
        };
        let scale = Scale::from(view.scale);
        let places: Vec<_> = own.iter().map(|part| part.geometry(scale)).collect();
        let screen = Rectangle::from_size(view.screen);
        let whole = places.iter().copied().reduce(|one, other| one.merge(other));
        let Some(bounds) = whole.and_then(|whole| whole.intersection(screen)) else {
            return Ok(None);
        };
        // The regions are positions on the first surface of the tree.
        let root = Id::from_wayland_resource(surface);
        let root = own.iter().zip(&places).find(|(part, _)| *part.id() == root);
        let corner = root.map_or(bounds.loc, |(_, place)| place.loc);
        let regions = regions.iter().filter_map(|region| {
            let mut region = *region;
            region.loc += corner;
            let mut region = region.intersection(bounds)?;
            region.loc -= bounds.loc;
            Some(region)
        });
        let regions: Vec<_> = regions.collect();
        if regions.is_empty() {
            return Ok(None);
        }

        // A screen with a larger scale has more pixels for the same size. A step makes the blur two
        // times as large, and the distance between the samples does the remainder.
        let more = view.scale.max(1.0).log2().floor();
        let steps = STEPS + more as usize;
        let spread = (view.scale.max(1.0) / more.exp2()) as f32;
        let space = 4 << steps;
        let area = Rectangle::new(
            bounds.loc - Point::from((space, space)),
            bounds.size + Size::from((2 * space, 2 * space)),
        );
        let area = area.intersection(screen).unwrap_or(bounds);
        let old = self.panes.remove(surface);
        let old = old.filter(|old| {
            (old.bounds, old.area, old.steps.len(), old.spread) == (bounds, area, steps, spread)
        });
        let pane = match old {
            Some(pane) => pane,
            None => Pane::new(renderer, bounds, area, (steps, spread), view.scale)?,
        };
        let pane = self.panes.entry(surface.clone()).or_insert(pane);

        let corner = area.loc.upscale(-1);
        let moved = behind
            .iter()
            .map(|part| RelocateRenderElement::from_element(part, corner, Relocate::Relative));
        let moved: Vec<_> = moved.collect();
        let age = usize::from(pane.is_ready);
        let is_new = {
            let mut target = renderer.bind(&mut pane.behind)?;
            let background = view.background;
            let result = pane
                .changes
                .render_output(renderer, &mut target, age, &moved, background);
            let result = result.map_err(|error| anyhow!("{error}"))?;
            result.damage.is_some()
        };
        if is_new || !pane.is_ready {
            pane.blur(renderer, &programs)?;
        }
        let parts = own.iter().zip(&places);
        let parts = parts.map(|(part, place)| (part.id().clone(), part.current_commit(), *place));
        let dim = if view.is_dark { DIM } else { 0.0 };
        let shown = (parts.collect(), regions, dim);
        if is_new || !pane.is_ready || pane.shown != shown {
            pane.shown = shown;
            pane.compose(renderer, &programs, own)?;
            pane.commit.increment();
            pane.is_ready = true;
        }
        Ok(Some(Glass {
            id: pane.id.clone(),
            commit: pane.commit,
            picture: pane.picture.clone(),
            area: pane.bounds,
            program: programs.glass,
        }))
    }
}

/// The screen that a surface is on.
#[derive(Clone, Copy)]
pub struct View {
    /// The color behind all things.
    pub background: Color32F,
    pub screen: Size<i32, Physical>,
    pub scale: f64,
    /// Whether the glass is dark.
    pub is_dark: bool,
}

impl Pane {
    fn new(
        renderer: &mut GlesRenderer,
        bounds: Rectangle<i32, Physical>,
        area: Rectangle<i32, Physical>,
        (steps, spread): (usize, f32),
        scale: f64,
    ) -> Result<Self> {
        let mut texture = |size: Size<i32, Physical>| -> Result<GlesTexture> {
            let size = size.to_logical(1).to_buffer(1, Transform::Normal);
            let texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size)?;
            stop_at_edges(renderer, &texture)?;
            Ok(texture)
        };
        let mut size = area.size;
        let mut smaller = Vec::new();
        for _ in 0..steps {
            size = ((size.w + 1) / 2, (size.h + 1) / 2).into();
            smaller.push(texture(size)?);
        }
        Ok(Self {
            bounds,
            area,
            changes: OutputDamageTracker::new(area.size, scale, Transform::Normal),
            behind: texture(area.size)?,
            steps: smaller,
            spread,
            picture: texture(bounds.size)?,
            shown: Shown::default(),
            id: Id::new(),
            commit: CommitCounter::default(),
            is_ready: false,
        })
    }

    /// Blurs `behind`. The result is in the first step, with half the size.
    fn blur(&mut self, renderer: &mut GlesRenderer, programs: &Programs) -> Result<()> {
        let mut from = self.behind.clone();
        for step in &mut self.steps {
            pass(renderer, &from, step, &programs.down, self.spread)?;
            from = step.clone();
        }
        for index in (1..self.steps.len()).rev() {
            let from = self.steps[index].clone();
            let to = &mut self.steps[index - 1];
            pass(renderer, &from, to, &programs.up, self.spread)?;
        }
        Ok(())
    }

    /// Makes the picture from the blurred color and the shape of the surface.
    fn compose(
        &mut self,
        renderer: &mut GlesRenderer,
        programs: &Programs,
        own: &[Part],
    ) -> Result<()> {
        let (parts, regions, dim) = &self.shown;
        let all = Rectangle::from_size(self.bounds.size);
        let blurred = self.steps[0].clone();
        let space = (self.bounds.loc - self.area.loc).to_f64();
        let ratio = |small: i32, large: i32| f64::from(small) / f64::from(large);
        let ratio = (
            ratio(blurred.size().w, self.area.size.w),
            ratio(blurred.size().h, self.area.size.h),
        );
        let mut target = renderer.bind(&mut self.picture)?;
        let mut frame = renderer.render(&mut target, self.bounds.size, Transform::Normal)?;
        frame.clear(Color32F::TRANSPARENT, &[all])?;
        frame.override_default_tex_program(programs.cover.clone(), Vec::new());
        for (part, (_, _, place)) in own.iter().zip(parts) {
            let mut place = *place;
            place.loc -= self.bounds.loc;
            let inside = regions.iter().filter_map(|region| {
                let mut region = region.intersection(place)?;
                region.loc -= place.loc;
                Some(region)
            });
            let inside: Vec<_> = inside.collect();
            if !inside.is_empty() {
                part.draw(&mut frame, part.src(), place, &inside, &[], None)?;
            }
        }
        frame.clear_tex_program_override();
        for region in regions {
            let corner = region.loc.to_f64() + space;
            let source = Rectangle::<f64, Buffer>::new(
                (corner.x * ratio.0, corner.y * ratio.1).into(),
                (
                    f64::from(region.size.w) * ratio.0,
                    f64::from(region.size.h) * ratio.1,
                )
                    .into(),
            );
            let inside = [Rectangle::from_size(region.size)];
            frame.render_texture_from_to(
                &blurred,
                source,
                *region,
                &inside,
                &[],
                Transform::Normal,
                1.0,
                Some(&programs.last),
                &[distance(&blurred, self.spread), Uniform::new("dim", *dim)],
            )?;
        }
        // The same context reads the texture later, so there is no need to wait.
        let _sync = frame.finish()?;
        Ok(())
    }
}

/// Draws one texture into a different one with a program.
fn pass(
    renderer: &mut GlesRenderer,
    from: &GlesTexture,
    to: &mut GlesTexture,
    program: &GlesTexProgram,
    spread: f32,
) -> Result<()> {
    let size = to.size();
    let size = Size::<i32, Physical>::from((size.w, size.h));
    let all = Rectangle::from_size(size);
    let source = Rectangle::from_size(from.size().to_f64());
    let mut target = renderer.bind(to)?;
    let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
    frame.render_texture_from_to(
        from,
        source,
        all,
        &[all],
        &[],
        Transform::Normal,
        1.0,
        Some(program),
        &[distance(from, spread)],
    )?;
    let _sync = frame.finish()?;
    Ok(())
}

/// The distance between the samples, as a part of the size of the texture.
fn distance(texture: &GlesTexture, spread: f32) -> Uniform<'static> {
    let size = texture.size();
    let part = |size: i32| spread * 0.5 / size.max(1) as f32;
    Uniform::new("half_pixel", [part(size.w), part(size.h)])
}

/// A sample outside the texture gets the color of the nearest edge. The default is the color from
/// the opposite edge, which is wrong at the edges of the screen.
fn stop_at_edges(renderer: &mut GlesRenderer, texture: &GlesTexture) -> Result<()> {
    let id = texture.tex_id();
    renderer.with_context(|gl| {
        let edge = ffi::CLAMP_TO_EDGE as i32;
        // SAFETY: The texture belongs to this context, and the renderer binds the texture that it
        // needs before each use.
        unsafe {
            gl.BindTexture(ffi::TEXTURE_2D, id);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, edge);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, edge);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        }
    })?;
    Ok(())
}

/// The regions of a surface that have a blur behind them. The positions are from the corner of the
/// surface. The compositor does not use the rectangles that a region removes.
fn regions(surface: &WlSurface, scale: f64) -> Option<Vec<Rectangle<i32, Physical>>> {
    let region = with_states(surface, |states| {
        let mut state = states
            .cached_state
            .get::<BackgroundEffectSurfaceCachedState>();
        state.current().blur_region.clone()
    })?;
    let added = region.rects.iter().filter_map(|(kind, rect)| {
        let is_added = matches!(kind, RectangleKind::Add);
        is_added.then(|| rect.to_physical_precise_round(scale))
    });
    let added: Vec<_> = added.collect();
    (!added.is_empty()).then_some(added)
}

/// The blurred picture behind a surface.
pub struct Glass {
    id: Id,
    commit: CommitCounter,
    picture: GlesTexture,
    area: Rectangle<i32, Physical>,
    program: GlesTexProgram,
}

impl Element for Glass {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.picture.size().to_f64())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }
}

impl RenderElement<GlesRenderer> for Glass {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        source: Rectangle<f64, Buffer>,
        place: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.picture,
            source,
            place,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            Some(&self.program),
            &[],
        )
    }
}

impl ExtBackgroundEffectHandler for State {
    /// The shell makes its glass more opaque if there is no blur.
    fn capabilities(&self) -> Capability {
        if self.shapes.has_blur() {
            Capability::Blur
        } else {
            Capability::empty()
        }
    }
}

smithay::delegate_background_effect!(State);
