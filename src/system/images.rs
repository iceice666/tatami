//! Small image files. The state of the core has only their paths, so it stays small.

use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, RgbaImage};

/// The largest image file that Tatami reads, in bytes.
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// A new file can belong to a notification that is not in the list until now.
const MIN_AGE: Duration = Duration::from_secs(60);

/// Writes the image as PNG, with at most `size` pixels on each side. The same image always gets
/// the same path.
pub fn store(dir: &Path, image: DynamicImage, size: u32) -> Result<PathBuf> {
    let image = if image.width().max(image.height()) > size {
        image.thumbnail(size, size)
    } else {
        image
    }
    .into_rgba8();
    let mut hasher = DefaultHasher::new();
    (image.dimensions(), image.as_raw()).hash(&mut hasher);
    let path = dir.join(format!("{:016x}.png", hasher.finish()));
    if !path.is_file() {
        fs::create_dir_all(dir)?;
        // The shell must not read a file that is not complete.
        let new = path.with_extension("new");
        image.save_with_format(&new, image::ImageFormat::Png)?;
        fs::rename(new, &path)?;
    }
    Ok(path)
}

/// Reads an image file in a format that iced possibly does not find from the file name.
pub fn read(path: &Path) -> Result<DynamicImage> {
    let file = fs::metadata(path)?;
    ensure!(file.is_file() && file.len() <= MAX_FILE, "not an image");
    Ok(image::load_from_memory(&fs::read(path)?)?)
}

/// The pixels of a tray icon: ARGB in network byte order.
pub fn from_argb(width: i32, height: i32, mut pixels: Vec<u8>) -> Result<DynamicImage> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_left(1);
    }
    let image = RgbaImage::from_raw(width.try_into()?, height.try_into()?, pixels);
    Ok(image.context("the icon has too few pixels")?.into())
}

/// The pixels of a notification: RGB or RGBA, with extra bytes at the end of each row.
pub fn from_rows(
    width: i32,
    height: i32,
    row_length: i32,
    has_alpha: bool,
    data: &[u8],
) -> Result<DynamicImage> {
    let (width, height) = (u32::try_from(width)?, u32::try_from(height)?);
    let channels = if has_alpha { 4 } else { 3 };
    let used = width as usize * channels;
    let row_length = usize::try_from(row_length)?;
    ensure!(used > 0 && row_length >= used, "the image has a wrong size");
    let mut pixels = Vec::with_capacity(data.len());
    for row in data.chunks(row_length).take(height as usize) {
        for pixel in row.get(..used).context("short image")?.chunks(channels) {
            pixels.extend_from_slice(pixel);
            if !has_alpha {
                pixels.push(255);
            }
        }
    }
    let image = RgbaImage::from_raw(width, height, pixels);
    Ok(image.context("the image has too few pixels")?.into())
}

/// Removes the old files that no notification uses.
pub fn clean(dir: &Path, used: &[&Path]) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let age = entry
            .metadata()
            .and_then(|file| file.modified())
            .ok()
            .and_then(|time| time.elapsed().ok());
        if !used.contains(&&*path) && age.is_some_and(|age| age > MIN_AGE) {
            let _ = fs::remove_file(path);
        }
    }
}

/// The `file:` URL of a path. Its special letters are escaped.
pub fn file_url(path: &Path) -> String {
    let mut url = "file://".to_owned();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(byte) {
            url.push(char::from(*byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The path in a `file:` URL. The other types need a download.
pub fn local_file(url: &str) -> Option<PathBuf> {
    let path = url.strip_prefix("file://")?;
    let mut bytes = Vec::new();
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        let escaped = (*first == b'%')
            .then(|| std::str::from_utf8(tail.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    let path = PathBuf::from(OsString::from_vec(bytes));
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pixels() {
        // One opaque red pixel in each format.
        let icon = from_argb(1, 1, vec![255, 200, 10, 20]).unwrap();
        assert_eq!(icon.into_rgba8().as_raw(), &[200, 10, 20, 255]);
        assert!(from_argb(2, 2, vec![0; 4]).is_err());
        assert!(from_argb(-1, 1, vec![0; 4]).is_err());

        let rows = [1, 2, 3, 0, 4, 5, 6, 0];
        let image = from_rows(1, 2, 4, false, &rows).unwrap().into_rgba8();
        assert_eq!(image.as_raw(), &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(from_rows(9, 9, 36, true, &rows).is_err());
        assert!(from_rows(1, 1, 0, true, &rows).is_err());
    }

    #[test]
    fn stores_the_same_image_once() {
        let dir = tempfile::tempdir().unwrap();
        let image = || DynamicImage::from(RgbaImage::from_pixel(300, 100, [9, 9, 9, 255].into()));
        let path = store(dir.path(), image(), 64).unwrap();
        assert_eq!(store(dir.path(), image(), 64).unwrap(), path);
        let small = read(&path).unwrap();
        assert!(small.width() == 64 && small.height() < 64);
        // The file is new, so it stays.
        clean(dir.path(), &[]);
        assert!(path.is_file());
    }

    #[test]
    fn reads_the_path_of_a_file_url() {
        let path = local_file("file:///tmp/a%20b.png");
        assert_eq!(path, Some("/tmp/a b.png".into()));
        assert_eq!(local_file("https://example.com/a.png"), None);
        assert_eq!(local_file("file:///100%"), Some("/100%".into()));
        // The name of a file can have any bytes.
        let path = PathBuf::from(OsString::from_vec(b"/a \xff%".to_vec()));
        assert_eq!(file_url(&path), "file:///a%20%FF%25");
        assert_eq!(local_file(&file_url(&path)), Some(path));
    }
}
