use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use objc2::AnyThread;
use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_core_media::CMTime;
use objc2_foundation::NSURL;
use visual_manager_video::{self as video, MediaError};

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Picture {
    /// Red, green and blue in the middle of each quarter: top left, top right,
    /// bottom left, bottom right.
    pub fn quarters(&self) -> [[u8; 3]; 4] {
        [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| {
            let at = (self.height * y / 4 * self.width + self.width * x / 4) as usize * 4;
            let [blue, green, red, alpha] = *self.bgra[at..].first_chunk().unwrap();
            assert_eq!(alpha, 255);
            [red, green, blue]
        })
    }
}

pub fn poster(path: &Path, side: u32) -> Result<Picture, MediaError> {
    let pixels = video::poster(path, side, &AtomicBool::new(false))?;
    assert_eq!(
        pixels.bgra.len(),
        pixels.width as usize * pixels.height as usize * 4
    );
    Ok(Picture {
        width: pixels.width,
        height: pixels.height,
        bgra: pixels.bgra,
    })
}

/// The first frame after 0.7 seconds as AVFoundation and CoreGraphics show it.
#[allow(deprecated)]
pub fn reference(path: &Path) -> Picture {
    let url = NSURL::from_file_path(path).unwrap();
    // SAFETY: the calls get valid objects, and `bgra` holds the rows that the
    // context writes.
    unsafe {
        let asset = AVURLAsset::initWithURL_options(AVURLAsset::alloc(), &url, None);
        let generator =
            AVAssetImageGenerator::initWithAsset(AVAssetImageGenerator::alloc(), &asset);
        generator.setAppliesPreferredTrackTransform(true);
        let time = CMTime::new(7, 10);
        let image = generator
            .copyCGImageAtTime_actualTime_error(time, std::ptr::null_mut())
            .unwrap();
        let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
        let mut bgra = vec![0; width * height * 4];
        let srgb = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
        let context = CGBitmapContextCreate(
            bgra.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            srgb.as_deref(),
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        )
        .unwrap();
        let bounds = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
        CGContext::draw_image(Some(&context), bounds, Some(&image));
        drop(context);
        Picture {
            width: width as u32,
            height: height as u32,
            bgra,
        }
    }
}

/// A file of its own, removed at the end.
pub struct Copy(pub PathBuf);

impl Copy {
    pub fn with(name: &str, bytes: &[u8]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let folder = std::env::temp_dir().join(format!(
            "vm-video-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.parent().unwrap());
    }
}

pub fn repository(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name)
}

pub fn assert_close(picture: &Picture, expected: [[u8; 3]; 4], by: u8, name: &str) {
    let found = picture.quarters();
    let close = found
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .all(|(found, expected)| found.abs_diff(*expected) <= by);
    assert!(close, "{name}: {found:?} instead of {expected:?}");
}
