//! Fixtures encoded with ImageIO at run time, so no binary media is committed.

#[allow(dead_code)]
pub mod raw;

use std::{
    ffi::c_void,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use objc2_core_foundation::{CFDictionary, CFMutableData, CFNumber, CFString};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImageAlphaInfo,
    kCGColorSpaceSRGB,
};
use objc2_image_io::{
    CGImageDestination, kCGImageDestinationLossyCompressionQuality, kCGImagePropertyOrientation,
};

/// A directory removed on drop.
pub struct Directory(PathBuf);

impl Directory {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-media-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn file(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An image to encode. `rgba` holds tight rows, premultiplied when `alpha`.
pub struct Source<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub alpha: bool,
    /// Tagged and interpreted in this color space, sRGB when absent.
    pub space: Option<&'static CFString>,
    /// An EXIF orientation, 1 to 8. The pixels are stored as given.
    pub orientation: Option<i32>,
}

impl<'a> Source<'a> {
    pub fn opaque(width: u32, height: u32, rgba: &'a [u8]) -> Self {
        Self {
            width,
            height,
            rgba,
            alpha: false,
            space: None,
            orientation: None,
        }
    }
}

/// Encodes to the uniform type `kind`, such as `public.heic`.
pub fn encode(kind: &str, source: &Source) -> Vec<u8> {
    let (width, height) = (source.width as usize, source.height as usize);
    assert_eq!(source.rgba.len(), width * height * 4);
    let mut pixels = source.rgba.to_vec();
    // SAFETY: the constant is an immutable string exported by CoreGraphics.
    let space = CGColorSpace::with_name(Some(source.space.unwrap_or(unsafe { kCGColorSpaceSRGB })));
    let alpha = if source.alpha {
        CGImageAlphaInfo::PremultipliedLast
    } else {
        CGImageAlphaInfo::NoneSkipLast
    };
    // SAFETY: `pixels` holds `height` rows of `width * 4` bytes and outlives
    // the context. The image made from it is a copy.
    let image = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast::<c_void>(),
            width,
            height,
            8,
            width * 4,
            space.as_deref(),
            alpha.0,
        )
    };
    let image = CGBitmapContextCreateImage(image.as_deref()).unwrap();

    let quality = CFNumber::new_f64(0.9);
    let orientation = CFNumber::new_i32(source.orientation.unwrap_or(1));
    let count = 1 + usize::from(source.orientation.is_some());
    let data = CFMutableData::new(None, 0).unwrap();
    // SAFETY: the dictionary holds the key and value types ImageIO documents.
    unsafe {
        let properties = CFDictionary::<CFString, CFNumber>::from_slices(
            &[
                kCGImageDestinationLossyCompressionQuality,
                kCGImagePropertyOrientation,
            ][..count],
            &[&*quality, &*orientation][..count],
        );
        let destination =
            CGImageDestination::with_data(&data, &CFString::from_str(kind), 1, None).unwrap();
        destination.add_image(&image, Some(properties.as_opaque()));
        assert!(destination.finalize(), "ImageIO cannot encode {kind}");
    }
    data.to_vec()
}

/// The current and the highest physical footprint of this process in bytes.
#[allow(dead_code)]
pub fn footprint() -> (u64, u64) {
    // SAFETY: the structure is plain integers, for which zero is valid, and
    // its version matches the requested flavor.
    unsafe {
        let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
        let status = libc::proc_pid_rusage(
            std::process::id() as i32,
            libc::RUSAGE_INFO_V4,
            (&raw mut usage).cast(),
        );
        assert_eq!(status, 0);
        (
            usage.ri_phys_footprint,
            usage.ri_lifetime_max_phys_footprint,
        )
    }
}
