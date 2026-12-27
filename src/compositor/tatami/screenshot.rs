//! The screenshots of an area, a screen, or a window.
//!
//! There is no own window for the selection: `slurp` selects an area, and `grim` copies the screens.
//! The name of the file and the notification are the same as in niri.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail, ensure};
use image::codecs::png::PngEncoder;
use image::imageops::{FilterType, resize};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Sender};
use smithay::reexports::rustix::fs::{OFlags, fcntl_setfl};
use smithay::wayland::selection::data_device::set_data_device_selection;

use super::State;
use super::bus::Notice;
use super::picture::Pixels;

const PNG: &str = "image/png";
/// The directory in the home directory.
const DIRECTORY: &str = "Pictures/Screenshots";
const NAME: &str = "Screenshot from %Y-%m-%d %H-%M-%S";

/// The data of an image file.
pub type Image = Arc<[u8]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shot {
    /// The user selects an area.
    Area,
    /// The same, and then the user draws on the picture before it is saved.
    Edit,
    /// The screen with the keyboard, together with the pointer.
    Screen,
    /// The focused window.
    Window,
}

/// The programs for a screenshot.
#[derive(Clone)]
pub struct Tools {
    /// The name of the Wayland socket.
    pub socket: String,
}

impl Tools {
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("WAYLAND_DISPLAY", &self.socket)
            .stdin(Stdio::null());
        command
    }

    /// The area that the user selects, or `None` if the user cancels.
    fn select(&self) -> Result<Option<String>> {
        static IS_OPEN: AtomicBool = AtomicBool::new(false);
        if IS_OPEN.swap(true, Ordering::Relaxed) {
            return Ok(None);
        }
        let output = self.command("slurp").output();
        IS_OPEN.store(false, Ordering::Relaxed);
        let output = output.context("cannot start slurp")?;
        let errors = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            ensure!(errors.contains("cancelled"), "slurp: {}", errors.trim());
            return Ok(None);
        }
        let area = String::from_utf8(output.stdout)?.trim().to_owned();
        Ok(Some(area).filter(|area| is_drag(area)))
    }

    /// Copies all screens, or a part of them.
    pub fn copy(&self, arguments: &[&str]) -> Result<Vec<u8>> {
        let output = self.command("grim").args(arguments).arg("-").output();
        let output = output.context("cannot start grim")?;
        let errors = String::from_utf8_lossy(&output.stderr);
        ensure!(output.status.success(), "grim: {}", errors.trim());
        Ok(output.stdout)
    }

    /// Returns `None` if the user cancels.
    pub fn copy_area(&self) -> Result<Option<Vec<u8>>> {
        let area = self.select()?;
        area.map(|area| self.copy(&["-g", &area])).transpose()
    }

    /// The program for the changes also saves the picture.
    fn edit(&self) -> Result<()> {
        let Some(png) = self.copy_area()? else {
            return Ok(());
        };
        let mut editor = self.command("swappy");
        let editor = editor.args(["-f", "-"]).stdin(Stdio::piped()).spawn();
        let mut editor = editor.context("cannot start swappy")?;
        let input = editor.stdin.take().context("swappy has no input")?;
        write_all(input, &png).context("cannot send the picture to swappy")?;
        editor.wait()?;
        Ok(())
    }
}

fn write_all(mut input: impl Write, data: &[u8]) -> std::io::Result<()> {
    input.write_all(data)
}

/// Whether the user selected more than one point. `slurp` writes `x,y widthxheight`.
fn is_drag(area: &str) -> bool {
    let size = area.split_once(' ').and_then(|(_, size)| {
        let (width, height) = size.split_once('x')?;
        Some((width.parse::<i32>().ok()?, height.parse::<i32>().ok()?))
    });
    size.is_some_and(|(width, height)| width > 1 && height > 1)
}

/// Writes the picture to a new file.
pub fn save(png: &[u8]) -> Result<PathBuf> {
    let home = std::env::home_dir().context("there is no home directory")?;
    let name = chrono::Local::now().format(NAME).to_string();
    save_in(&home.join(DIRECTORY), &name, png)
}

fn save_in(directory: &Path, name: &str, png: &[u8]) -> Result<PathBuf> {
    let context = || format!("cannot save the picture in {}", directory.display());
    std::fs::create_dir_all(directory).with_context(context)?;
    for number in 1..100 {
        let name = match number {
            1 => format!("{name}.png"),
            number => format!("{name} ({number}).png"),
        };
        let path = directory.join(name);
        match File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(png).with_context(context)?;
                return Ok(path);
            }
            // Two screenshots can have the same time.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(context),
        }
    }
    bail!("there are too many pictures with the name {name}")
}

/// Claude does not accept pictures with a longer edge from tools.
const LONGEST_EDGE: u32 = 1568;

/// A PNG file that is small enough for an AI agent.
pub fn small(pixels: Pixels) -> Result<Vec<u8>> {
    let (width, height) = pixels.size;
    let longest = width.max(height);
    if longest <= LONGEST_EDGE {
        return encode(pixels.data, width, height);
    }
    let size = |edge: u32| (edge * LONGEST_EDGE / longest).max(1);
    let image = RgbaImage::from_raw(width, height, pixels.data).context("the picture is broken")?;
    let image = resize(&image, size(width), size(height), FilterType::Triangle);
    let (width, height) = image.dimensions();
    encode(image.into_raw(), width, height)
}

/// The pixels have the color multiplied with the alpha value, and a PNG file does not.
pub fn encode(mut pixels: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for color in &mut pixel[..3] {
                *color = (u32::from(*color) * 255 / alpha).min(255) as u8;
            }
        }
    }
    let mut png = Vec::new();
    let encoder = PngEncoder::new(&mut png);
    encoder.write_image(&pixels, width, height, ExtendedColorType::Rgba8)?;
    Ok(png)
}

/// Sends the content of the clipboard to an app.
pub fn send(image: Image, file: OwnedFd) {
    std::thread::spawn(move || {
        // Without this, the write stops when the pipe is full.
        let result = fcntl_setfl(&file, OFlags::empty()).map_err(std::io::Error::from);
        let result = result.and_then(|()| write_all(File::from(file), &image));
        if let Err(error) = result {
            tracing::debug!("an app did not read all of the clipboard: {error}");
        }
    });
}

/// The channel puts the pictures into the clipboard.
pub fn listen(events: &LoopHandle<'static, State>) -> Result<Sender<Image>> {
    let (sender, images) = channel::channel();
    let source = events.insert_source(images, |event, (), state| {
        if let channel::Event::Msg(image) = event {
            let types = vec![PNG.to_owned()];
            set_data_device_selection(&state.display, &state.people[0].seat, types, image);
        }
    });
    source.map_err(|error| anyhow!("{error}"))?;
    Ok(sender)
}

impl State {
    pub fn take_screenshot(&mut self, person: usize, shot: Shot) {
        let screen = self.people[person].screen;
        let mut window = None;
        match shot {
            // A menu gets the first click, so the user could not select an area.
            Shot::Area | Shot::Edit => self.close_menus(),
            Shot::Screen => {}
            Shot::Window => {
                let focused = self.screens[screen].monitor.focused().cloned();
                let Some(focused) = focused else {
                    return;
                };
                window = Some(self.window_pixels(screen, &focused));
            }
        }
        let output = self.screens[screen].output.name();
        let tools = Tools {
            socket: self.socket.clone(),
        };
        let clipboard = self.clipboard.clone();
        let to_bus = self.casts.to_bus.clone();
        std::thread::spawn(move || {
            let take = || match shot {
                Shot::Area => tools.copy_area(),
                Shot::Edit => tools.edit().map(|()| None),
                Shot::Screen => tools.copy(&["-c", "-o", &output]).map(Some),
                Shot::Window => {
                    let pixels = window.context("there is no window")??;
                    let (width, height) = pixels.size;
                    encode(pixels.data, width, height).map(Some)
                }
            };
            let result = match take() {
                Ok(None) => return,
                Ok(Some(png)) => {
                    let png = Image::from(png);
                    let _ = clipboard.send(png.clone());
                    save(&png)
                }
                Err(error) => Err(error),
            };
            if let Err(error) = &result {
                tracing::warn!("cannot take a screenshot: {error:#}");
            }
            let result = result.map_err(|error| format!("{error:#}"));
            let _ = to_bus.send(Notice::Screenshot(result));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_is_not_an_area() {
        assert!(is_drag("10,20 300x200"));
        assert!(is_drag("-10,0 2x2"));
        assert!(!is_drag("10,20 1x1"));
        assert!(!is_drag("10,20 0x0"));
        assert!(!is_drag(""));
    }

    #[test]
    fn a_new_picture_does_not_replace_an_old_one() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("a/b");
        let save = |png| save_in(&directory, "now", png).unwrap();
        let (first, second) = (save(b"1"), save(b"2"));
        assert_eq!(first, directory.join("now.png"));
        assert_eq!(second, directory.join("now (2).png"));
        assert_eq!(std::fs::read(first).unwrap(), b"1");
    }

    #[test]
    fn a_transparent_picture_keeps_its_colors() {
        let pixels = vec![100, 0, 50, 128, 7, 8, 9, 255, 0, 0, 0, 0];
        let png = encode(pixels, 3, 1).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(
            image.into_raw(),
            [199, 0, 99, 128, 7, 8, 9, 255, 0, 0, 0, 0]
        );
    }
}
