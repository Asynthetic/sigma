//! The calls into ImageIO and CoreGraphics.

use std::{ffi::c_void, ptr::NonNull, sync::Arc};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGContext, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyHasAlpha, kCGImagePropertyOrientation,
    kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceShouldCache, kCGImageSourceThumbnailMaxPixelSize,
};

use crate::{Format, MAX_SOURCE_PIXELS, MediaError};

type Dictionary = CFDictionary<CFString, CFType>;

pub struct Header {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub has_alpha: bool,
    pub interlaced: bool,
}

/// Encoded bytes and the ImageIO source that reads them.
pub struct Source {
    source: CFRetained<CGImageSource>,
    bytes: Arc<Vec<u8>>,
}

impl Source {
    pub fn new(bytes: Vec<u8>) -> Result<Self, MediaError> {
        if bytes.is_empty() {
            return Err(MediaError::Corrupt);
        }
        let bytes = Arc::new(bytes);
        let owner = Arc::into_raw(bytes.clone());
        // SAFETY: the provider owns one reference to the bytes, which nothing
        // mutates, and `release` gives it back exactly once.
        let provider = unsafe {
            CGDataProvider::with_data(
                owner.cast_mut().cast(),
                bytes.as_ptr().cast(),
                bytes.len(),
                Some(release),
            )
        }
        .ok_or(MediaError::Corrupt)?;
        // SAFETY: the option has the boolean value ImageIO documents.
        let source = unsafe {
            let options =
                Dictionary::from_slices(&[kCGImageSourceShouldCache], &[CFBoolean::new(false)]);
            CGImageSource::with_data_provider(&provider, Some(options.as_opaque()))
        }
        .ok_or(MediaError::Unsupported)?;
        Ok(Self { source, bytes })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reads the format and the oriented size, and rejects images over
    /// [`MAX_SOURCE_PIXELS`]. Pixels are not decoded.
    pub fn header(&self) -> Result<Header, MediaError> {
        let format = self.format().ok_or(MediaError::Unsupported)?;
        // SAFETY: ImageIO documents string keys, and every value is a CFType.
        let properties = unsafe {
            self.source
                .properties_at_index(self.source.primary_image_index(), None)
                .map(|properties| CFRetained::cast_unchecked::<Dictionary>(properties))
        }
        .ok_or(MediaError::Corrupt)?;
        // SAFETY: the keys are immutable strings exported by ImageIO.
        let (width, height, orientation, has_alpha) = unsafe {
            (
                integer(&properties, kCGImagePropertyPixelWidth),
                integer(&properties, kCGImagePropertyPixelHeight),
                integer(&properties, kCGImagePropertyOrientation),
                properties
                    .get(kCGImagePropertyHasAlpha)
                    .and_then(|value| Some(value.downcast_ref::<CFBoolean>()?.as_bool())),
            )
        };
        let side = |value: Option<i64>| match value {
            Some(value @ 1..) => u32::try_from(value).map_err(|_| MediaError::TooLarge),
            _ => Err(MediaError::Corrupt),
        };
        let (width, height) = (side(width)?, side(height)?);
        if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
            return Err(MediaError::TooLarge);
        }
        // EXIF orientations 5 to 8 swap the axes.
        let (width, height) = match orientation {
            Some(5..=8) => (height, width),
            _ => (width, height),
        };
        Ok(Header {
            width,
            height,
            format,
            has_alpha: has_alpha.unwrap_or(false),
            // The last byte of the PNG header.
            interlaced: format == Format::Png && self.bytes.get(28) == Some(&1),
        })
    }

    fn format(&self) -> Option<Format> {
        // SAFETY: the source is valid, and the returned string is retained.
        let kind = unsafe { self.source.r#type() }?;
        match kind.to_string().as_str() {
            "public.jpeg" => Some(Format::Jpeg),
            "public.png" => Some(Format::Png),
            "public.tiff" => Some(Format::Tiff),
            "public.heic" | "public.heif" => Some(Format::Heic),
            "public.avif" => Some(Format::Avif),
            "com.compuserve.gif" => Some(Format::Gif),
            "org.webmproject.webp" => Some(Format::WebP),
            "com.microsoft.bmp" => Some(Format::Bmp),
            _ => None,
        }
    }

    /// Decodes the primary image, oriented, with its longest side at most
    /// `max_pixel`. An embedded thumbnail is never used: it may be smaller than
    /// requested, stale or cropped.
    pub fn thumbnail(&self, max_pixel: u32) -> Result<CFRetained<CGImage>, MediaError> {
        let max_pixel = CFNumber::new_i64(max_pixel.into());
        let yes = CFBoolean::new(true);
        // SAFETY: the options have the boolean and number values ImageIO
        // documents.
        unsafe {
            let options = Dictionary::from_slices(
                &[
                    kCGImageSourceShouldCache,
                    kCGImageSourceCreateThumbnailFromImageAlways,
                    kCGImageSourceCreateThumbnailWithTransform,
                    kCGImageSourceThumbnailMaxPixelSize,
                ],
                &[CFBoolean::new(false), yes, yes, &max_pixel],
            );
            self.source
                .thumbnail_at_index(self.source.primary_image_index(), Some(options.as_opaque()))
        }
        .ok_or(MediaError::Corrupt)
    }
}

/// Gives back the provider's reference to the encoded bytes.
unsafe extern "C-unwind" fn release(owner: *mut c_void, _: NonNull<c_void>, _: usize) {
    // SAFETY: `owner` came from `Arc::into_raw` in `Source::new`, and
    // CoreGraphics calls this once, when it no longer reads the bytes.
    drop(unsafe { Arc::from_raw(owner.cast_const().cast::<Vec<u8>>()) });
}

fn integer(properties: &Dictionary, key: &CFString) -> Option<i64> {
    properties.get(key)?.downcast_ref::<CFNumber>()?.as_i64()
}

/// Draws into tight sRGB rows and undoes the premultiplication that a bitmap
/// context requires.
pub fn straight_srgb(image: &CGImage) -> Result<(u32, u32, Vec<u8>), MediaError> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let mut bgra = vec![0; width * height * 4];
    // SAFETY: the name is an immutable string exported by CoreGraphics.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    // SAFETY: `bgra` holds `height` rows of `width * 4` bytes, and the context
    // is dropped before `bgra` is used again.
    let context = unsafe {
        CGBitmapContextCreate(
            bgra.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            srgb.as_deref(),
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        )
    }
    .ok_or(MediaError::Corrupt)?;
    CGContext::set_blend_mode(Some(&context), CGBlendMode::Copy);
    let bounds = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
    CGContext::draw_image(Some(&context), bounds, Some(image));
    drop(context);

    for pixel in bgra.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 255 && alpha != 0 {
            for color in &mut pixel[..3] {
                *color = ((u32::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Ok((width as u32, height as u32, bgra))
}
