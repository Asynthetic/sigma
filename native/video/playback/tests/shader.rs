//! What GPUI's own shader makes of a frame, drawn on the GPU without a window.
#![cfg(target_os = "macos")]

use std::{
    path::Path,
    ptr::{self, NonNull},
    thread,
    time::{Duration, Instant},
};

use gpui::{
    Bounds, ContentMask, DevicePixels, PaintSurface, PlatformHeadlessRenderer, ScaledPixels, Scene,
    point, size,
};
use gpui_platform_macos::metal_renderer::MetalHeadlessRenderer;
use objc2_core_foundation::CFRetained;
use objc2_core_video::*;
use visual_manager_video::player::{Options, Output, Player};

type Quarters = [[u8; 3]; 4];

/// The frame of a fixture after 0.7 seconds, when its four quarters are visible.
fn frame(name: &str, output: Output) -> CFRetained<CVPixelBuffer> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures");
    let options = Options {
        output,
        ..Options::default()
    };
    let mut player = Player::open(path.join(name), options);
    player.seek(Duration::from_millis(700));
    let start = Instant::now();
    loop {
        assert_eq!(player.failure(), None, "{name}");
        if let Some(picture) = player.advance(Instant::now()) {
            return picture.surface.clone();
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{name}: no frame"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// Lets GPUI draw the surface at its own size.
fn draw(buffer: &CFRetained<CVPixelBuffer>) -> Option<Quarters> {
    let (width, height) = (
        CVPixelBufferGetWidth(buffer),
        CVPixelBufferGetHeight(buffer),
    );
    let bounds = Bounds::new(
        point(ScaledPixels::from(0.), ScaledPixels::from(0.)),
        size(
            ScaledPixels::from(width as f32),
            ScaledPixels::from(height as f32),
        ),
    );
    let mut scene = Scene::default();
    scene.insert_primitive(PaintSurface {
        order: 0,
        bounds,
        content_mask: ContentMask { bounds },
        image_buffer: buffer.clone(),
    });
    scene.finish();
    let mut renderer = MetalHeadlessRenderer::new().expect("a GPU");
    let target = size(DevicePixels(width as i32), DevicePixels(height as i32));
    let image = renderer.render_scene_to_image(&scene, target).ok()?;
    Some(quarters(width, height, |x, y| {
        let [red, green, blue, _] = image.get_pixel(x as u32, y as u32).0;
        [red, green, blue]
    }))
}

/// The same frame as VideoToolbox converts it to sRGB. The tests of the video
/// crate compare that conversion with AVFoundation.
fn expected(name: &str) -> Quarters {
    let buffer = frame(name, Output::Bgra);
    let (width, height) = (
        CVPixelBufferGetWidth(&buffer),
        CVPixelBufferGetHeight(&buffer),
    );
    // SAFETY: the positions are inside the memory, which is locked.
    unsafe {
        CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let found = quarters(width, height, |x, y| {
            let at = base.add(y * stride + x * 4);
            [*at.add(2), *at.add(1), *at]
        });
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
        found
    }
}

/// The middle of each quarter.
fn quarters(width: usize, height: usize, at: impl Fn(usize, usize) -> [u8; 3]) -> Quarters {
    [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| at(width * x / 4, height * y / 4))
}

/// The largest difference of any channel.
fn difference(one: Quarters, other: Quarters) -> u8 {
    let pairs = one.into_iter().flatten().zip(other.into_iter().flatten());
    pairs.map(|(one, other)| one.abs_diff(other)).max().unwrap()
}

#[test]
fn gpui_shows_the_right_colors() {
    for name in [
        "h264.mp4",
        "full-range.mp4",
        "untagged-wide.mkv",
        "hevc10.mkv",
        "pq.mp4",
        "hlg.mkv",
        "turned-90.mov",
        "turned-270.mov",
    ] {
        let shown = draw(&frame(name, Output::Surface)).expect("GPUI draws this format");
        let by = difference(shown, expected(name));
        println!("{name}: off by {by}");
        assert!(by <= 4, "{name}: {shown:?} instead of {:?}", expected(name));
    }
}

/// Why the player converts at all. If this fails, GPUI has learned about colors.
#[test]
fn gpui_shows_wrong_colors_without_conversion() {
    for name in ["h264.mp4", "pq.mp4", "hlg.mp4"] {
        let shown = draw(&frame(name, Output::Unconverted)).expect("GPUI draws this format");
        let by = difference(shown, expected(name));
        println!("{name}: off by {by}");
        assert!(by > 8, "{name}: only off by {by}");
    }
}

/// A frame with such a surface is not drawn at all, with everything else in it.
#[test]
fn gpui_rejects_the_formats_that_decoders_prefer() {
    for (format, accepted) in [
        (kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, true),
        (kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, false),
        (kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, false),
        (kCVPixelFormatType_420YpCbCr10BiPlanarFullRange, false),
        (kCVPixelFormatType_32BGRA, false),
    ] {
        assert_eq!(draw(&blank(format)).is_some(), accepted, "{format:#x}");
    }
}

fn blank(format: u32) -> CFRetained<CVPixelBuffer> {
    use objc2_core_foundation::{CFDictionary, CFString, CFType};
    let shared = CFDictionary::<CFString, CFType>::empty();
    // SAFETY: the key is a valid string, and a successful call hands over one
    // reference.
    unsafe {
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[kCVPixelBufferIOSurfacePropertiesKey],
            &[shared.as_ref()],
        );
        let mut buffer = ptr::null_mut();
        let out = NonNull::from(&mut buffer);
        let status = CVPixelBufferCreate(None, 64, 64, format, Some(attributes.as_opaque()), out);
        assert_eq!(status, 0);
        CFRetained::from_raw(NonNull::new(buffer).unwrap())
    }
}
