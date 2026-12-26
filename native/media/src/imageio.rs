//! The calls into ImageIO and CoreGraphics.

use std::{ffi::c_void, ptr::NonNull, sync::Arc};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGAffineTransform,
    CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGContext, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceAdobeRGB1998, kCGColorSpaceSRGB,
};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyExifDateTimeOriginal, kCGImagePropertyExifDictionary,
    kCGImagePropertyExifExposureTime, kCGImagePropertyExifFNumber,
    kCGImagePropertyExifFocalLenIn35mmFilm, kCGImagePropertyExifFocalLength,
    kCGImagePropertyExifISOSpeedRatings, kCGImagePropertyExifLensModel,
    kCGImagePropertyExifOffsetTimeOriginal, kCGImagePropertyExifSubsecTimeOriginal,
    kCGImagePropertyGPSDictionary, kCGImagePropertyGPSLatitude, kCGImagePropertyHasAlpha,
    kCGImagePropertyMakerAppleDictionary, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImagePropertyProfileName, kCGImagePropertyTIFFDictionary,
    kCGImagePropertyTIFFMake, kCGImagePropertyTIFFModel,
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceShouldCache, kCGImageSourceThumbnailMaxPixelSize,
};

use visual_manager_core::details::{Shot, clean, measured};

use crate::{Format, MAX_SOURCE_PIXELS, MediaError, companion::Capture};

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

    /// Reads when and with which camera the picture was taken, and the identifier
    /// that Apple gives to both parts of a Live Photo.
    pub fn capture(&self) -> Capture {
        // SAFETY: ImageIO documents string keys, and every value is a CFType.
        let properties = unsafe {
            self.source
                .properties_at_index(self.source.primary_image_index(), None)
                .map(|properties| CFRetained::cast_unchecked::<Dictionary>(properties))
        };
        let text = |group: &CFString, key: &CFString| {
            let group = properties.as_ref()?.get(group)?;
            // SAFETY: as above. The groups are dictionaries with string keys.
            let group = unsafe {
                CFRetained::cast_unchecked::<Dictionary>(group.downcast::<CFDictionary>().ok()?)
            };
            let text = group.get(key)?.downcast_ref::<CFString>()?.to_string();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        };
        // SAFETY: the keys are immutable strings exported by ImageIO.
        unsafe {
            let exif = kCGImagePropertyExifDictionary;
            let camera = kCGImagePropertyTIFFDictionary;
            Capture {
                time: text(exif, kCGImagePropertyExifDateTimeOriginal),
                fraction: text(exif, kCGImagePropertyExifSubsecTimeOriginal),
                make: text(camera, kCGImagePropertyTIFFMake),
                model: text(camera, kCGImagePropertyTIFFModel),
                // Apple does not name this field.
                content_identifier: text(
                    kCGImagePropertyMakerAppleDictionary,
                    &CFString::from_static_str("17"),
                ),
            }
        }
    }

    /// Reads what the camera noted, and the name of the color profile.
    pub fn notes(&self) -> (Shot, Option<String>) {
        // SAFETY: ImageIO documents string keys, and every value is a CFType.
        let properties = unsafe {
            self.source
                .properties_at_index(self.source.primary_image_index(), None)
                .map(|properties| CFRetained::cast_unchecked::<Dictionary>(properties))
        };
        let Some(properties) = properties else {
            return Default::default();
        };
        let group = |key: &CFString| {
            let group = properties.get(key)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: as above. The groups are dictionaries with string keys.
            Some(unsafe { CFRetained::cast_unchecked::<Dictionary>(group) })
        };
        let text = |group: &Option<CFRetained<Dictionary>>, key: &CFString| {
            let value = group.as_ref()?.get(key)?;
            clean(&value.downcast_ref::<CFString>()?.to_string())
        };
        let number = |group: &Option<CFRetained<Dictionary>>, key: &CFString| {
            let value = group.as_ref()?.get(key)?;
            measured(value.downcast_ref::<CFNumber>()?.as_f64()?)
        };
        // SAFETY: the keys are immutable strings exported by ImageIO.
        unsafe {
            let camera = group(kCGImagePropertyTIFFDictionary);
            let exif = group(kCGImagePropertyExifDictionary);
            let place = group(kCGImagePropertyGPSDictionary);
            // One number for each of the ways to measure it.
            let iso = exif.as_ref().and_then(|exif| {
                let all = exif.get(kCGImagePropertyExifISOSpeedRatings)?;
                let all = all.downcast::<CFArray>().ok()?;
                let first = CFRetained::cast_unchecked::<CFArray<CFType>>(all).get(0)?;
                u32::try_from(first.downcast_ref::<CFNumber>()?.as_i64()?).ok()
            });
            let whole = |value: f64| (value <= f64::from(u32::MAX)).then_some(value as u32);
            let orientation = integer(&properties, kCGImagePropertyOrientation);
            let shot = Shot {
                orientation: orientation
                    .filter(|value| (1..=8).contains(value))
                    .map(|value| value as u8),
                taken: text(&exif, kCGImagePropertyExifDateTimeOriginal),
                zone: text(&exif, kCGImagePropertyExifOffsetTimeOriginal),
                make: text(&camera, kCGImagePropertyTIFFMake),
                model: text(&camera, kCGImagePropertyTIFFModel),
                lens: text(&exif, kCGImagePropertyExifLensModel),
                exposure: number(&exif, kCGImagePropertyExifExposureTime),
                f_number: number(&exif, kCGImagePropertyExifFNumber),
                iso: iso.filter(|&iso| iso > 0),
                focal_length: number(&exif, kCGImagePropertyExifFocalLength),
                equivalent: number(&exif, kCGImagePropertyExifFocalLenIn35mmFilm)
                    .and_then(whole)
                    .filter(|&length| length > 0),
                has_location: place.is_some_and(|p| p.get(kCGImagePropertyGPSLatitude).is_some()),
            };
            let profile = properties.get(kCGImagePropertyProfileName);
            let profile =
                profile.and_then(|name| clean(&name.downcast_ref::<CFString>()?.to_string()));
            (shot, profile)
        }
    }

    pub fn format(&self) -> Option<Format> {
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

    /// Decodes the primary image with its longest side at most `max_pixel`, either
    /// oriented for display or as it is stored. An embedded thumbnail is never
    /// used: it may be smaller than requested, stale or cropped.
    pub fn picture(
        &self,
        max_pixel: u32,
        oriented: bool,
    ) -> Result<CFRetained<CGImage>, MediaError> {
        let max_pixel = CFNumber::new_i64(max_pixel.into());
        let flag = |value| CFBoolean::new(value);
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
                &[flag(false), flag(true), flag(oriented), &max_pixel],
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

/// How to draw a decoded picture.
#[derive(Clone, Copy)]
pub struct Drawing {
    /// An EXIF orientation, 1 to 8, that still has to be applied.
    pub orientation: u8,
    /// What colors without a profile mean. They are sRGB otherwise.
    pub adobe_rgb: bool,
}

impl Drawing {
    pub const PLAIN: Self = Self {
        orientation: 1,
        adobe_rgb: false,
    };
}

/// Draws into tight sRGB rows and undoes the premultiplication that a bitmap
/// context requires.
pub fn straight_srgb(image: &CGImage, drawing: Drawing) -> Result<(u32, u32, Vec<u8>), MediaError> {
    let (stored_width, stored_height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let (width, height) = match drawing.orientation {
        5..=8 => (stored_height, stored_width),
        _ => (stored_width, stored_height),
    };
    let tagged = match drawing.adobe_rgb {
        // SAFETY: the name is an immutable string exported by CoreGraphics.
        true => CGColorSpace::with_name(Some(unsafe { kCGColorSpaceAdobeRGB1998 }))
            .and_then(|space| CGImage::new_copy_with_color_space(Some(image), Some(&space))),
        false => None,
    };
    let image = tagged.as_deref().unwrap_or(image);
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
    CGContext::concat_ctm(
        Some(&context),
        upright(
            drawing.orientation,
            stored_width as f64,
            stored_height as f64,
        ),
    );
    let bounds = CGRect::new(
        CGPoint::ZERO,
        CGSize::new(stored_width as f64, stored_height as f64),
    );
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

/// Maps a stored picture of this size to the way it is displayed. The origin of
/// CoreGraphics is at the bottom left.
fn upright(orientation: u8, width: f64, height: f64) -> CGAffineTransform {
    let (a, b, c, d, tx, ty) = match orientation {
        2 => (-1., 0., 0., 1., width, 0.),
        3 => (-1., 0., 0., -1., width, height),
        4 => (1., 0., 0., -1., 0., height),
        5 => (0., -1., -1., 0., height, width),
        6 => (0., -1., 1., 0., 0., width),
        7 => (0., 1., 1., 0., 0., 0.),
        8 => (0., 1., -1., 0., height, 0.),
        _ => (1., 0., 0., 1., 0., 0.),
    };
    CGAffineTransform { a, b, c, d, tx, ty }
}
