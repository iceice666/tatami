//! One screen shows the picture of a different one, for example on a projector.

use anyhow::{Context, Result, anyhow, ensure};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::texture::{TextureRenderBuffer, TextureRenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, Offscreen};
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size, Transform};

use super::monitor::Monitor;
use super::render::Part;
use super::{Backend, Screen, State};
use crate::compositor::{Mirror, Region};

pub struct Running {
    source: Output,
    target: Output,
    region: Option<Region>,
    frozen: bool,
    picture: Option<Picture>,
}

/// A copy of the source screen. It stays the same while the mirror is frozen.
struct Picture {
    buffer: TextureRenderBuffer<GlesTexture>,
    changes: OutputDamageTracker,
    size: Size<i32, Physical>,
    scale: f64,
    /// Whether the texture has content.
    is_ready: bool,
}

impl Picture {
    fn new(renderer: &mut GlesRenderer, size: Size<i32, Physical>, scale: f64) -> Result<Self> {
        let buffer_size = size.to_logical(1).to_buffer(1, Transform::Normal);
        let texture = renderer.create_buffer(Fourcc::Xbgr8888, buffer_size)?;
        Ok(Self {
            buffer: TextureRenderBuffer::from_texture(
                renderer,
                texture,
                1,
                Transform::Normal,
                None,
            ),
            changes: OutputDamageTracker::new(size, scale, Transform::Normal),
            size,
            scale,
            is_ready: false,
        })
    }

    fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        parts: &[Part],
        background: Color32F,
    ) -> Result<()> {
        let age = usize::from(self.is_ready);
        let (changes, size) = (&mut self.changes, self.size.to_logical(1));
        self.buffer.render().draw(|texture| {
            let mut target = renderer.bind(texture)?;
            let result = changes.render_output(renderer, &mut target, age, parts, background);
            let result = result.map_err(|error| anyhow!("{error}"))?;
            let changes = result.damage.into_iter().flatten();
            let changes =
                changes.map(|rect| rect.to_logical(1).to_buffer(1, Transform::Normal, &size));
            anyhow::Ok(changes.collect())
        })?;
        self.is_ready = true;
        Ok(())
    }
}

impl Running {
    pub fn is_on(&self, output: &Output) -> bool {
        self.target == *output
    }

    pub fn uses(&self, output: &Output) -> bool {
        self.source == *output || self.is_on(output)
    }

    /// Whether the picture must follow the source now.
    fn must_draw(&self) -> bool {
        !self.frozen || self.picture.is_none()
    }

    /// Copies the source screen.
    pub fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        parts: &[Part],
        background: Color32F,
    ) -> Result<()> {
        let size = self.source.current_mode().context("the screen is off")?;
        let (size, scale) = (size.size, self.source.current_scale().fractional_scale());
        let picture = self.picture.take();
        let picture = picture.filter(|old| (old.size, old.scale) == (size, scale));
        let picture = match picture {
            Some(picture) => picture,
            None => Picture::new(renderer, size, scale)?,
        };
        self.picture
            .insert(picture)
            .draw(renderer, parts, background)
    }

    /// The picture on the target, in the center.
    pub fn part(&self) -> Option<Part> {
        let picture = self.picture.as_ref().filter(|picture| picture.is_ready)?;
        let size = self.target.current_mode()?.size;
        let scale = self.target.current_scale().fractional_scale();
        let place = self.source.current_location().to_f64();
        let source = self
            .region
            .map(|region| pixels(region, place, picture.scale));
        let source = visible_part(source, picture.size);
        let rect = fit(source.size, size.to_f64());
        // The size has whole logical pixels. The screen cuts off the rest.
        let logical = rect.size.to_logical(scale).to_i32_ceil();
        let source = Rectangle::new(
            Point::from((source.loc.x, source.loc.y)),
            Size::from((source.size.w, source.size.h)),
        );
        let part = TextureRenderElement::from_texture_render_buffer(
            rect.loc,
            &picture.buffer,
            None,
            Some(source),
            Some(logical),
            Kind::Unspecified,
        );
        Some(part.into())
    }
}

/// The position of a region on the picture. `place` is the corner of the source screen.
fn pixels(region: Region, place: Point<f64, Logical>, scale: f64) -> Rectangle<f64, Physical> {
    let corner = Point::from((f64::from(region.x), f64::from(region.y)));
    let size = Size::from((f64::from(region.width), f64::from(region.height)));
    Rectangle::new(corner - place, size).to_physical(scale)
}

/// The whole picture, if the region is on a different screen.
fn visible_part(
    region: Option<Rectangle<f64, Physical>>,
    size: Size<i32, Physical>,
) -> Rectangle<f64, Physical> {
    let all = Rectangle::from_size(size.to_f64());
    let part = region.and_then(|region| region.intersection(all));
    let part = part.filter(|part| part.size.w >= 1.0 && part.size.h >= 1.0);
    part.unwrap_or(all)
}

/// The largest place on the target for a picture of this size.
fn fit(picture: Size<f64, Physical>, target: Size<f64, Physical>) -> Rectangle<f64, Physical> {
    let zoom = (target.w / picture.w).min(target.h / picture.h);
    let size = Size::<f64, Physical>::from((picture.w * zoom, picture.h * zoom));
    let corner = ((target.w - size.w) / 2.0, (target.h - size.h) / 2.0);
    let corner = Point::<f64, Physical>::from((corner.0.floor(), corner.1.floor()));
    Rectangle::new(corner, size)
}

impl State {
    /// Whether this screen shows the picture of a different one. The user cannot go there.
    pub fn is_mirror(&self, screen: &Screen) -> bool {
        let mirror = self.mirror.as_ref();
        mirror.is_some_and(|mirror| mirror.is_on(&screen.output))
    }

    /// The screen that this one shows, if there must be a new picture.
    pub fn mirror_source(&self, target: usize) -> Option<usize> {
        let mirror = self.mirror.as_ref()?;
        if self.screens[target].output != mirror.target || self.is_locked() || !mirror.must_draw() {
            return None;
        }
        let mut screens = self.screens.iter();
        screens.position(|screen| screen.output == mirror.source)
    }

    /// Starts, changes, or stops the mirror.
    pub fn show_mirror(&mut self, new: Option<Mirror>) -> Result<()> {
        let Some(new) = new else {
            self.stop_mirror();
            return Ok(());
        };
        ensure!(
            !self.backend.is_nested(),
            "The compositor has only one window"
        );
        let find = |name: &str| {
            let mut screens = self.screens.iter();
            let index = screens.position(|screen| screen.output.name() == name);
            index.with_context(|| format!("{name} is not on"))
        };
        let (source, target) = (find(&new.source)?, find(&new.target)?);
        ensure!(source != target, "A screen cannot mirror itself");
        let outputs = [source, target].map(|index| self.screens[index].output.clone());
        let is_same = |old: &Running| [&old.source, &old.target] == [&outputs[0], &outputs[1]];
        if !self.mirror.as_ref().is_some_and(is_same) {
            self.stop_mirror();
            self.empty_screen(target, source);
            let [source, target] = outputs;
            self.mirror = Some(Running {
                source,
                target,
                region: None,
                frozen: false,
                picture: None,
            });
            self.follow_mirror();
            self.arrange_screens();
        }
        if let Some(mirror) = &mut self.mirror {
            mirror.region = new.region;
            mirror.frozen = new.frozen;
        }
        self.backend.request_redraw(None);
        Ok(())
    }

    /// The windows go to the source while the target shows the mirror.
    fn empty_screen(&mut self, target: usize, source: usize) {
        self.stop_drag(false);
        let now = self.now();
        let name = self.screens[target].output.name();
        let old = std::mem::replace(&mut self.screens[target].monitor, Monitor::new(1.0, 1.0));
        self.screens[source].monitor.adopt(old, &name, now);
        for person in 0..self.people.len() {
            if self.people[person].screen == target {
                self.end_gesture(person);
                self.people[person].press = None;
                self.people[person].layer = None;
                self.people[person].screen = source;
            }
        }
    }

    pub fn stop_mirror(&mut self) {
        let Some(mirror) = self.mirror.take() else {
            return;
        };
        self.follow_mirror();
        let mut screens = self.screens.iter();
        if let Some(target) = screens.position(|screen| screen.output == mirror.target) {
            self.bring_back(target);
        }
        self.arrange_screens();
    }

    /// Takes the windows that were on this screen before.
    pub fn bring_back(&mut self, target: usize) {
        let now = self.now();
        let name = self.screens[target].output.name();
        let mut rows = Vec::new();
        for (index, screen) in self.screens.iter_mut().enumerate() {
            if index != target {
                rows.extend(screen.monitor.give_back(&name, now));
            }
        }
        self.screens[target].monitor.receive(rows, now);
    }

    /// Tells the backend which screen changes together with a different one.
    fn follow_mirror(&mut self) {
        if let Backend::Tty(tty) = &mut self.backend {
            let mirror = self.mirror.as_ref();
            tty.mirror = mirror.map(|mirror| (mirror.source.clone(), mirror.target.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn the_picture_is_in_the_center() {
        let wide = fit((2256.0, 1504.0).into(), (1920.0, 1080.0).into());
        assert_eq!(wide, rect(150.0, 0.0, 1620.0, 1080.0));
        let small = fit((400.0, 100.0).into(), (1000.0, 1000.0).into());
        assert_eq!(small, rect(0.0, 375.0, 1000.0, 250.0));
    }

    #[test]
    fn a_region_has_the_pixels_of_the_source() {
        let region = |x, y, width, height| Region {
            x,
            y,
            width,
            height,
        };
        let size = Size::from((2256, 1504));
        let part = |region| visible_part(Some(pixels(region, (100.0, 0.0).into(), 1.5)), size);
        assert_eq!(
            part(region(300, 100, 200, 100)),
            rect(300.0, 150.0, 300.0, 150.0)
        );
        // The region is partly, or fully, on a different screen.
        assert_eq!(part(region(0, 0, 200, 100)), rect(0.0, 0.0, 150.0, 150.0));
        assert_eq!(part(region(9000, 0, 5, 5)), rect(0.0, 0.0, 2256.0, 1504.0));
    }
}
