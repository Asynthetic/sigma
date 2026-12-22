use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Cursor, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::RenderImage;
use image::{Frame, ImageFormat, ImageReader, Limits};

const MAX_ENCODED_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;

pub fn format(path: &Path) -> Option<ImageFormat> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        _ => None,
    }
}

pub fn load_batch(
    paths: Vec<PathBuf>,
    cancelled: &AtomicBool,
) -> HashMap<PathBuf, Arc<RenderImage>> {
    paths
        .into_iter()
        .take_while(|_| !cancelled.load(Ordering::Relaxed))
        .filter_map(|path| load(&path).map(|preview| (path, preview)))
        .collect()
}

fn load(path: &Path) -> Option<Arc<RenderImage>> {
    let format = format(path)?;
    // Recheck the opened file, since the entry can change after discovery.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_ENCODED_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_ENCODED_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_ENCODED_BYTES {
        return None;
    }

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut thumbnail = reader.decode().ok()?.thumbnail(128, 56).into_rgba8();
    for pixel in thumbnail.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI's RenderImage expects BGRA bytes.
    }
    Some(Arc::new(RenderImage::new([Frame::new(thumbnail)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_checked_in_png_to_a_bounded_thumbnail() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/fixtures/mock-image.png");
        let image = load(&path).expect("tracked PNG fixture");
        let size = image.size(0);
        assert_eq!(i32::from(size.width), 100);
        assert_eq!(i32::from(size.height), 56);
        assert_eq!(image.as_bytes(0).unwrap().len(), 100 * 56 * 4);
    }

    #[test]
    fn cancelled_batch_does_not_publish_previews() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/fixtures/mock-image.png");
        let cancelled = AtomicBool::new(false);
        assert!(load_batch(vec![fixture.clone()], &cancelled).contains_key(&fixture));
        cancelled.store(true, Ordering::Relaxed);
        assert!(load_batch(vec![fixture], &cancelled).is_empty());
    }

    #[test]
    fn rejects_an_unsupported_path() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/generated-lod-test-1080p.mp4");
        assert!(load(&path).is_none());
    }
}
