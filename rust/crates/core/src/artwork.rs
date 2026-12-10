// SPDX-License-Identifier: GPL-3.0-or-later
//! Artwork (03, R9): the original image kept untouched, plus three sizes derived from it for
//! now playing (1080 px), the notification and Android Auto (512 px) and lists (192 px).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageReader, codecs::jpeg::JpegEncoder};

/// The sizes derived from an original, by their long edge in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// The original, untouched (now playing at full resolution, R9).
    Original,
    /// 1080 px.
    Large,
    /// 512 px: the notification and Android Auto.
    Medium,
    /// 192 px: lists.
    Small,
}

impl Size {
    const fn long_edge(self) -> Option<u32> {
        match self {
            Self::Original => None,
            Self::Large => Some(1080),
            Self::Medium => Some(512),
            Self::Small => Some(192),
        }
    }
}

/// The files of one image: the original and the derived sizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub original: PathBuf,
    pub large: PathBuf,
    pub medium: PathBuf,
    pub small: PathBuf,
    pub width: u32,
    pub height: u32,
}

impl Stored {
    #[must_use]
    pub fn path(&self, size: Size) -> &Path {
        match size {
            Size::Original => &self.original,
            Size::Large => &self.large,
            Size::Medium => &self.medium,
            Size::Small => &self.small,
        }
    }

    /// Whether every file is still there (a cleared directory means fetching again).
    #[must_use]
    pub fn exists(&self) -> bool {
        [&self.original, &self.large, &self.medium, &self.small]
            .iter()
            .all(|p| p.is_file())
    }
}

/// Why artwork couldn't be stored.
#[derive(Debug, thiserror::Error)]
pub enum ArtworkError {
    #[error("artwork isn't an image we can read: {0}")]
    Unreadable(String),
    #[error("can't store artwork: {0}")]
    Io(#[from] std::io::Error),
}

/// Stores `bytes` (an image) in `dir` as `<name>.<ext>` plus `<name>-1080.jpg`,
/// `<name>-512.jpg` and `<name>-192.jpg`. A size is never larger than the original: a small
/// original's derived files are the original re-encoded at its own size. Runs on a blocking
/// thread (decoding a large image takes a while).
///
/// # Errors
/// If the bytes aren't an image we can decode, or the files can't be written.
pub fn store(bytes: &[u8], dir: &Path, name: &str) -> Result<Stored, ArtworkError> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ArtworkError::Unreadable(e.to_string()))?;
    let format = reader
        .format()
        .ok_or_else(|| ArtworkError::Unreadable("unknown format".into()))?;
    let image = reader
        .decode()
        .map_err(|e| ArtworkError::Unreadable(e.to_string()))?;
    std::fs::create_dir_all(dir)?;
    let ext = format.extensions_str().first().copied().unwrap_or("img");
    let original = dir.join(format!("{name}.{ext}"));
    write_atomically(&original, bytes)?;
    let derive = |size: Size| -> Result<PathBuf, ArtworkError> {
        let edge = size.long_edge().unwrap_or(u32::MAX);
        let path = dir.join(format!("{name}-{edge}.jpg"));
        write_atomically(&path, &jpeg(&scaled(&image, edge))?)?;
        Ok(path)
    };
    Ok(Stored {
        large: derive(Size::Large)?,
        medium: derive(Size::Medium)?,
        small: derive(Size::Small)?,
        original,
        width: image.width(),
        height: image.height(),
    })
}

/// `image` with its long edge at most `edge`, aspect kept.
fn scaled(image: &DynamicImage, edge: u32) -> DynamicImage {
    if image.width().max(image.height()) <= edge {
        image.clone()
    } else {
        image.resize(edge, edge, image::imageops::FilterType::Lanczos3)
    }
}

/// JPEG at quality 90 (03). JPEG has no alpha: transparent areas become black.
fn jpeg(image: &DynamicImage) -> Result<Vec<u8>, ArtworkError> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(&DynamicImage::ImageRgb8(image.to_rgb8()))
        .map_err(|e| ArtworkError::Unreadable(e.to_string()))?;
    Ok(out)
}

/// Writes `bytes` to `path` through a temporary file, so a reader never sees half a file.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([200, 30, 90]),
        ));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("podist-art-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn dims(path: &Path) -> (u32, u32) {
        image::image_dimensions(path).unwrap()
    }

    #[test]
    fn a_large_original_is_kept_and_scaled_down() {
        let dir = dir("large");
        let bytes = png(3000, 1500);
        let stored = store(&bytes, &dir, "a").unwrap();
        assert_eq!(std::fs::read(&stored.original).unwrap(), bytes, "untouched");
        assert_eq!(stored.original, dir.join("a.png"));
        assert_eq!((stored.width, stored.height), (3000, 1500));
        assert_eq!(dims(stored.path(Size::Large)), (1080, 540));
        assert_eq!(dims(stored.path(Size::Medium)), (512, 256));
        assert_eq!(dims(stored.path(Size::Small)), (192, 96));
        assert_eq!(stored.path(Size::Original), stored.original);
        assert!(stored.exists());
        std::fs::remove_file(&stored.small).unwrap();
        assert!(!stored.exists(), "a missing file means fetching again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_small_original_is_never_scaled_up() {
        let dir = dir("small");
        let stored = store(&png(300, 300), &dir, "b").unwrap();
        assert_eq!(dims(stored.path(Size::Large)), (300, 300));
        assert_eq!(dims(stored.path(Size::Medium)), (300, 300));
        assert_eq!(dims(stored.path(Size::Small)), (192, 192));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn not_an_image_is_refused() {
        let dir = dir("bad");
        assert!(matches!(
            store(b"<html>nope</html>", &dir, "c"),
            Err(ArtworkError::Unreadable(_))
        ));
        assert!(matches!(
            store(&png(10, 10)[..20], &dir, "d"),
            Err(ArtworkError::Unreadable(_))
        ));
    }
}
