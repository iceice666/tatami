//! The image of the pointer.

use std::collections::HashMap;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::surface::render_elements_from_surface_tree;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::utils::{IsAlive, Logical, Point, Transform};
use smithay::wayland::compositor::with_states;
use xcursor::CursorTheme;

use super::render::Part;

const DEFAULT_SIZE: i32 = 24;

struct Icon {
    buffer: MemoryRenderBuffer,
    /// The pixel that is at the position of the pointer.
    hotspot: Point<f64, Logical>,
}

pub struct Cursor {
    image: CursorImageStatus,
    /// Whether the outer compositor draws the standard icons.
    is_nested: bool,
    theme: CursorTheme,
    size: i32,
    /// The value is `None` if the theme does not have the icon.
    icons: HashMap<(CursorIcon, i32), Option<Icon>>,
}

impl Cursor {
    /// The theme and the size come from the usual environment variables.
    pub fn new(is_nested: bool) -> Self {
        let theme = std::env::var("XCURSOR_THEME");
        let size = std::env::var("XCURSOR_SIZE").ok();
        let size = size.and_then(|size| size.parse().ok());
        Self {
            image: CursorImageStatus::default_named(),
            is_nested,
            theme: CursorTheme::load(theme.as_deref().unwrap_or("default")),
            size: size.filter(|size| *size > 0).unwrap_or(DEFAULT_SIZE),
            icons: HashMap::new(),
        }
    }

    pub fn set(&mut self, image: CursorImageStatus) {
        self.image = image;
    }

    /// Goes back to the standard icon if the app with the image closed.
    pub fn image(&mut self) -> &CursorImageStatus {
        if let CursorImageStatus::Surface(surface) = &self.image
            && !surface.alive()
        {
            self.image = CursorImageStatus::default_named();
        }
        &self.image
    }

    pub fn add(
        &mut self,
        parts: &mut Vec<Part>,
        renderer: &mut GlesRenderer,
        pointer: Point<f64, Logical>,
        scale: f64,
    ) {
        let image = self.image().clone();
        if !self.is_nested || !matches!(image, CursorImageStatus::Named(_)) {
            self.add_image(parts, renderer, image, pointer, scale);
        }
    }

    /// Draws an image that can belong to a different pointer.
    pub fn add_image(
        &mut self,
        parts: &mut Vec<Part>,
        renderer: &mut GlesRenderer,
        image: CursorImageStatus,
        pointer: Point<f64, Logical>,
        scale: f64,
    ) {
        match image {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(&surface, |data| {
                    let data = data.data_map.get::<CursorImageSurfaceData>();
                    data.map(|data| data.lock().unwrap().hotspot)
                });
                let place = pointer - hotspot.unwrap_or_default().to_f64();
                let place = place.to_physical(scale).to_i32_round();
                let kind = Kind::Cursor;
                let image: Vec<Part> =
                    render_elements_from_surface_tree(renderer, &surface, place, scale, 1.0, kind);
                parts.extend(image);
            }
            CursorImageStatus::Named(name) => {
                let Some(icon) = self.icon(name, scale.ceil() as i32) else {
                    return;
                };
                let place = (pointer - icon.hotspot).to_physical(scale).to_i32_round();
                let place: Point<i32, _> = place;
                let image = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    place.to_f64(),
                    &icon.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                );
                match image {
                    Ok(image) => parts.push(image.into()),
                    Err(error) => tracing::warn!("cannot draw the pointer: {error}"),
                }
            }
        }
    }

    fn icon(&mut self, name: CursorIcon, scale: i32) -> Option<&Icon> {
        let has_icon = |icons: &HashMap<_, Option<Icon>>, name| {
            icons.get(&(name, scale)).is_some_and(Option::is_some)
        };
        for name in [name, CursorIcon::Default] {
            if !self.icons.contains_key(&(name, scale)) {
                let icon = load(&self.theme, name, self.size, scale);
                self.icons.insert((name, scale), icon);
            }
        }
        let name = if has_icon(&self.icons, name) {
            name
        } else {
            CursorIcon::Default
        };
        self.icons.get(&(name, scale))?.as_ref()
    }
}

/// Without a theme, the default icon is a white square with a black edge.
fn load(theme: &CursorTheme, name: CursorIcon, size: i32, scale: i32) -> Option<Icon> {
    let mut names = std::iter::once(name.name()).chain(name.alt_names().iter().copied());
    let images = names.find_map(|name| {
        let file = std::fs::read(theme.load_icon(name)?).ok()?;
        xcursor::parser::parse_xcursor(&file)
    });
    // The first image is enough. The other ones are for a moving icon.
    let image = images.and_then(|images| {
        let distance = |image: &xcursor::parser::Image| (image.size as i32 - size * scale).abs();
        images.into_iter().min_by_key(distance)
    });
    let (pixels, width, hotspot) = match image {
        Some(image) => {
            let hotspot = (image.xhot as i32, image.yhot as i32);
            (image.pixels_rgba, image.width as i32, hotspot)
        }
        None if name == CursorIcon::Default => {
            tracing::warn!("the theme of the pointer has no default icon");
            let width = 10 * scale;
            (square(width), width, (0, 0))
        }
        None => return None,
    };
    let height = pixels.len() as i32 / 4 / width.max(1);
    let size = (width, height);
    let transform = Transform::Normal;
    let buffer =
        MemoryRenderBuffer::from_slice(&pixels, Fourcc::Abgr8888, size, scale, transform, None);
    let hotspot = Point::<i32, Logical>::from(hotspot).to_f64();
    Some(Icon {
        buffer,
        hotspot: hotspot.downscale(f64::from(scale)),
    })
}

fn square(width: i32) -> Vec<u8> {
    let is_edge = |place: i32| place < 2 || place >= width - 2;
    let pixels = (0..width * width).map(|index| is_edge(index % width) || is_edge(index / width));
    pixels
        .flat_map(|is_edge| if is_edge { [0, 0, 0, 255] } else { [255; 4] })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_without_icons_has_a_default_icon() {
        let theme = CursorTheme::load("tatami-test-theme-that-does-not-exist");
        assert_eq!(square(20).len(), 20 * 20 * 4);
        assert!(load(&theme, CursorIcon::ZoomIn, 24, 2).is_none());
        assert!(load(&theme, CursorIcon::Default, 24, 2).is_some());
    }
}
