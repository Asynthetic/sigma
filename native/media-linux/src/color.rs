//! Converts pixels to sRGB.

use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

/// Converts tight RGBA in place. A profile that is damaged or does not describe
/// RGB is ignored, so its pixels are shown as if they were sRGB.
pub fn to_srgb(rgba: &mut [u8], width: usize, profile: &[u8]) {
    let Ok(profile) = ColorProfile::new_from_slice(profile) else {
        return;
    };
    if profile.color_space != DataColorSpace::Rgb {
        return;
    }
    let (srgb, options) = (ColorProfile::new_srgb(), TransformOptions::default());
    let transform = profile.create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, options);
    let Ok(transform) = transform else { return };
    let mut row = vec![0; width * 4];
    for pixels in rgba.chunks_exact_mut(width * 4) {
        if transform.transform(pixels, &mut row).is_ok() {
            pixels.copy_from_slice(&row);
        }
    }
}
