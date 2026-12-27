//! The picture behind the windows. The compositor draws it, so no other program is necessary.
//!
//! A thread reads the file and makes a picture with the size of the screen. This takes some time
//! for a large file. A new picture replaces the old one slowly.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader};
use serde::{Deserialize, Serialize};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::ImportMem;
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::element::{Element, Id, RenderElement};
use smithay::backend::renderer::gles::{GlesError, GlesFrame, GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::{CommitCounter, OpaqueRegions};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Sender};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Rectangle, Scale, Size, Transform};

use super::State;
use crate::config::{save_json, state_dir};

/// The time in which a new picture replaces the old one.
const FADE: Duration = Duration::from_secs(2);

/// The content of the file that remembers the wallpaper for the next session.
#[derive(Serialize, Deserialize)]
struct Saved {
    path: PathBuf,
}

/// The picture for the screens of one size.
struct Picture {
    size: Size<i32, Physical>,
    /// The file that the picture comes from.
    path: PathBuf,
    texture: GlesTexture,
    id: Id,
    /// The picture before this one, until the new one hides it.
    old: Option<(GlesTexture, Id)>,
    /// The time when the picture came.
    since: Duration,
}

/// The pixels of a picture, from the thread that made them.
struct Loaded {
    path: PathBuf,
    size: Size<i32, Physical>,
    pixels: Result<Vec<u8>>,
}

pub struct Wallpaper {
    path: Option<PathBuf>,
    pictures: Vec<Picture>,
    /// The pictures that the threads make now.
    waits: Vec<(PathBuf, Size<i32, Physical>)>,
    loaded: Sender<Loaded>,
    /// `None` if the session must not change the file, for example in a window for tests.
    file: Option<PathBuf>,
}

/// What a screen shows of the wallpaper at one time.
pub struct View {
    texture: GlesTexture,
    id: Id,
    old: Option<(GlesTexture, Id)>,
    /// How much of the new picture is visible.
    alpha: f32,
}

/// How much of a new picture is visible after this time.
fn alpha_after(time: Duration) -> f32 {
    (time.as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0)
}

/// Makes the pixels of a file for a screen. The picture fills the screen, and the screen cuts off
/// the parts that do not fit.
fn load(path: &Path, size: Size<i32, Physical>) -> Result<Vec<u8>> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    // A photo from a camera can lie on its side.
    let orientation = decoder.orientation()?;
    let mut picture = DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(orientation);
    let (width, height) = (u32::try_from(size.w)?, u32::try_from(size.h)?);
    let picture = picture.resize_to_fill(width, height, FilterType::Lanczos3);
    Ok(picture.into_rgba8().into_raw())
}

/// Finds out whether a program can read the file as a picture. This reads only the start of it.
fn check(path: &Path) -> Result<()> {
    let reader = ImageReader::open(path).with_context(|| format!("Cannot open {}", path.display()));
    let size = reader?.with_guessed_format()?.into_dimensions();
    size.map(drop)
        .map_err(|error| anyhow!("{} is not a picture: {error}", path.display()))
}

/// The wallpaper of the last session.
fn saved(file: &Path) -> Option<PathBuf> {
    let saved: Saved = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
    // The user can remove the picture between two sessions.
    check(&saved.path).is_ok().then_some(saved.path)
}

impl Wallpaper {
    /// `home` is `None` if the compositor must not use the file of the session.
    pub fn new(events: &LoopHandle<'static, State>, home: Option<&Path>) -> Result<Self> {
        let (loaded, pictures) = channel::channel();
        let source = events.insert_source(pictures, |event, (), state| {
            if let channel::Event::Msg(loaded) = event {
                state.show_wallpaper(loaded);
            }
        });
        source.map_err(|error| anyhow!("{error}"))?;
        let file = home.map(|home| state_dir(home).join("wallpaper.json"));
        let saved = file.as_deref().and_then(saved);
        Ok(Self {
            path: saved,
            pictures: Vec::new(),
            waits: Vec::new(),
            loaded,
            file,
        })
    }

    /// Starts a thread for the picture of this size, if it is not there.
    fn prepare(&mut self, size: Size<i32, Physical>) {
        let Some(path) = &self.path else {
            return;
        };
        let has = |picture: &Picture| picture.size == size && picture.path == *path;
        let wait = (path.clone(), size);
        if size.is_empty() || self.pictures.iter().any(has) || self.waits.contains(&wait) {
            return;
        }
        self.waits.push(wait.clone());
        let sender = self.loaded.clone();
        std::thread::spawn(move || {
            let (path, size) = wait;
            let pixels = load(&path, size);
            let _ = sender.send(Loaded { path, size, pixels });
        });
    }

    /// The wallpaper of a screen with this size, and whether the next frame is different.
    pub fn view(&mut self, size: Size<i32, Physical>, now: Duration) -> (Option<View>, bool) {
        self.prepare(size);
        let mut pictures = self.pictures.iter_mut();
        let Some(picture) = pictures.find(|picture| picture.size == size) else {
            return (None, false);
        };
        let alpha = alpha_after(now.saturating_sub(picture.since));
        if alpha >= 1.0 {
            picture.old = None;
        }
        let view = View {
            texture: picture.texture.clone(),
            id: picture.id.clone(),
            old: picture.old.clone(),
            alpha: if picture.old.is_some() { alpha } else { 1.0 },
        };
        (Some(view), picture.old.is_some())
    }
}

impl View {
    /// The parts of the picture, for an area of the screen. The first part is in front.
    pub fn parts(&self, area: Rectangle<i32, Physical>) -> impl Iterator<Item = Image> {
        let part = |(texture, id): (&GlesTexture, &Id), alpha| Image {
            id: id.clone(),
            texture: texture.clone(),
            area,
            alpha,
            is_solid: true,
        };
        let new = part((&self.texture, &self.id), self.alpha);
        let old = self
            .old
            .as_ref()
            .map(|(texture, id)| part((texture, id), 1.0));
        std::iter::once(new).chain(old)
    }
}

impl State {
    /// Shows a different file. The answer comes before the picture is ready.
    pub fn set_wallpaper(&mut self, path: PathBuf) -> Result<()> {
        ensure!(self.login.is_none(), "The session is not open");
        check(&path)?;
        if let Some(file) = &self.wallpaper.file {
            let saved = Saved { path: path.clone() };
            if let Err(error) = save_json(file, &saved) {
                tracing::warn!("cannot remember the wallpaper: {error:#}");
            }
        }
        self.wallpaper.path = Some(path);
        self.backend.request_redraw(None);
        Ok(())
    }

    fn show_wallpaper(&mut self, loaded: Loaded) {
        let Loaded { path, size, pixels } = loaded;
        let wallpaper = &mut self.wallpaper;
        wallpaper.waits.retain(|wait| *wait != (path.clone(), size));
        // The user selected a different file while the thread worked.
        if wallpaper.path.as_ref() != Some(&path) {
            return;
        }
        let renderer = self.backend.renderer();
        let texture = pixels.and_then(|pixels| {
            let texture = renderer.import_memory(
                &pixels,
                Fourcc::Abgr8888,
                size.to_logical(1).to_buffer(1, Transform::Normal),
                false,
            );
            texture.map_err(|error| anyhow!("{error}"))
        });
        let texture = match texture {
            Ok(texture) => texture,
            Err(error) => {
                tracing::warn!("cannot show {}: {error:#}", path.display());
                // Without this, each frame starts a new thread for the same file.
                wallpaper.path = None;
                return;
            }
        };
        let now = self.clock.now().into();
        let mut pictures = wallpaper.pictures.iter();
        let old = pictures.position(|picture| picture.size == size);
        let old = old.map(|index| wallpaper.pictures.swap_remove(index));
        wallpaper.pictures.push(Picture {
            size,
            path,
            texture,
            id: Id::new(),
            old: old.map(|old| (old.texture, old.id)),
            since: now,
        });
        // A display that is not connected now does not need its picture.
        let screens = &self.screens;
        let is_used = |picture: &Picture| screens.iter().any(|one| one.pixels() == picture.size);
        wallpaper.pictures.retain(is_used);
        self.backend.request_redraw(None);
    }
}

/// A picture on the screen: the wallpaper, or a window that closed.
pub struct Image {
    pub id: Id,
    pub texture: GlesTexture,
    pub area: Rectangle<i32, Physical>,
    pub alpha: f32,
    /// Whether the texture has no transparent pixels.
    pub is_solid: bool,
}

impl Element for Image {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        CommitCounter::default()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    // The renderer does not draw the things behind a picture that hides them.
    fn opaque_regions(&self, _: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.alpha < 1.0 || !self.is_solid {
            return OpaqueRegions::default();
        }
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.area.size)])
    }
}

impl RenderElement<GlesRenderer> for Image {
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
            &self.texture,
            source,
            place,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha,
            None,
            &[],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_picture_comes_slowly() {
        assert_eq!(alpha_after(Duration::ZERO), 0.0);
        assert_eq!(alpha_after(FADE / 2), 0.5);
        assert_eq!(alpha_after(FADE), 1.0);
        assert_eq!(alpha_after(FADE * 3), 1.0);
    }

    #[test]
    fn a_picture_fills_the_screen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wide.png");
        // The left half is red, and the right half is blue.
        let wide = image::RgbaImage::from_fn(40, 10, |x, _| {
            image::Rgba(if x < 20 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            })
        });
        wide.save(&path).unwrap();
        check(&path).unwrap();
        let pixels = load(&path, (20, 20).into()).unwrap();
        assert_eq!(pixels.len(), 20 * 20 * 4);
        // The screen shows the center of the picture, so it has both colors.
        assert_eq!(pixels[..4], [255, 0, 0, 255]);
        assert_eq!(pixels[pixels.len() - 4..], [0, 0, 255, 255]);
    }

    #[test]
    fn the_next_session_has_the_same_wallpaper() {
        let directory = tempfile::tempdir().unwrap();
        let (file, path) = (
            directory.path().join("wallpaper.json"),
            directory.path().join("a.png"),
        );
        assert_eq!(saved(&file), None);
        image::RgbaImage::new(2, 2).save(&path).unwrap();
        save_json(&file, &Saved { path: path.clone() }).unwrap();
        assert_eq!(saved(&file), Some(path.clone()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(saved(&file), None);
    }

    #[test]
    fn a_text_file_is_not_a_picture() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.png");
        std::fs::write(&path, "no picture").unwrap();
        assert!(check(&path).is_err());
        assert!(check(&directory.path().join("nothing.png")).is_err());
    }
}
