//! Follows the memory of frames from the player to Metal, without a window.
//!
//! GPUI makes two textures of each surface with a CoreVideo texture cache. This
//! does the same with the same arguments and checks that the textures lie in the
//! memory of the surface: they name the same IOSurface, and a byte that the
//! processor writes afterwards is what the texture then holds.

use std::{
    collections::BTreeSet,
    path::Path,
    ptr::{self, NonNull},
    time::{Duration, Instant},
};

use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use objc2_core_video::*;
use objc2_metal::{
    MTLCreateSystemDefaultDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLTexture,
};
use visual_manager_video::player::{Options, Picture, Player};

use crate::measure::own;

const FRAMES: usize = 100;
/// Enough to see whether memory grows while a video plays.
const MANY: usize = 1_000;

/// Opens and closes the file again and again with the same texture cache.
pub fn follow(path: &Path, options: Options) {
    let device = MTLCreateSystemDefaultDevice().expect("a GPU");
    let mut cache = ptr::null_mut();
    // SAFETY: the output pointer is writable, and a successful call hands over one
    // reference.
    let cache = unsafe {
        let out = NonNull::from(&mut cache);
        assert_eq!(
            CVMetalTextureCache::create(None, None, &device, None, out),
            0
        );
        CFRetained::from_raw(NonNull::new(cache).expect("a texture cache"))
    };

    let megabytes = || own().footprint / 1_000_000;
    let before = megabytes();
    play(path, options, &cache, true);
    let mut after = Vec::new();
    for _ in 0..30 {
        play(path, options, &cache, false);
        after.push(megabytes());
    }
    println!("  footprint before {before} MB, after each of 30 closes {after:?}");
    std::thread::sleep(Duration::from_secs(2));
    print!("  2 s later {} MB", megabytes());
    // GPUI has no way to flush its cache. Drawing a tiny surface does instead.
    drop(texture(&cache, &tiny(), 0));
    print!(", after a texture of another surface {} MB", megabytes());
    cache.flush(0);
    println!(", without cached textures {} MB", megabytes());
}

fn play(path: &Path, options: Options, cache: &CVMetalTextureCache, report: bool) {
    let mut player = Player::open(path.to_owned(), options);
    let mut now = Instant::now();
    player.play(now);
    let limit = if report { MANY } else { FRAMES };
    let mut early = 0;
    let (mut frames, mut surfaces) = (0, BTreeSet::new());
    let (mut formats, mut making) = (BTreeSet::new(), Duration::ZERO);
    // GPUI keeps the scenes of the last frames.
    let mut held: Vec<Picture> = Vec::new();
    let opened = Instant::now();
    while frames < limit && !player.has_ended() && opened.elapsed() < Duration::from_secs(20) {
        if let Some(error) = player.failure() {
            println!("failed: {error:?}");
            return;
        }
        let Some(picture) = player.advance(now).cloned() else {
            // Time only passes when the next frame is there.
            if player.queued() > 0 {
                now += Duration::from_millis(4);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            continue;
        };
        frames += 1;
        if frames == FRAMES {
            early = own().footprint;
        }
        let buffer = &picture.surface;
        let surface = CVPixelBufferGetIOSurface(Some(buffer)).expect("shared memory");
        surfaces.insert(surface.id());
        let format = CVPixelBufferGetPixelFormatType(buffer).to_be_bytes();
        formats.insert(String::from_utf8_lossy(&format).into_owned());
        for plane in 0..2 {
            let start = Instant::now();
            let texture = texture(cache, buffer, plane);
            let metal = CVMetalTextureGetTexture(&texture).expect("a texture");
            making += start.elapsed();
            let below = metal.iosurface().expect("a texture on a surface");
            assert_eq!((below.id(), metal.iosurfacePlane()), (surface.id(), plane));
            assert!(!report || shares_memory(buffer, plane, &metal));
        }
        held.push(picture);
        if held.len() > 3 {
            held.remove(0);
        }
    }
    let stats = player.stats();
    if report {
        println!(
            "{frames} frames in {formats:?}: {} surfaces in turn, textures in {:.1} µs per frame, all \
         on the memory of the surface; decoder's own pool {}, converted {:.2} ms per frame, \
         waited {:.1} ms; footprint {} MB after {FRAMES} frames and {} MB at the end",
            surfaces.len(),
            making.as_secs_f64() * 1e6 / frames.max(1) as f64,
            stats.shared_pool,
            stats.converting.as_secs_f64() * 1e3 / stats.decoded.max(1) as f64,
            stats.starved.as_secs_f64() * 1e3,
            early / 1_000_000,
            own().footprint / 1_000_000,
        );
    }
    drop(held);
    if let Some(thread) = player.close() {
        thread.join().expect("the decoding thread panicked");
    }
}

/// The same call as in GPUI's renderer.
fn texture(
    cache: &CVMetalTextureCache,
    buffer: &CVPixelBuffer,
    plane: usize,
) -> CFRetained<CVMetalTexture> {
    let mut texture = ptr::null_mut();
    // SAFETY: the buffer has both planes in these formats, and a successful call
    // hands over one reference.
    unsafe {
        let status = CVMetalTextureCache::create_texture_from_image(
            None,
            cache,
            buffer,
            None,
            [MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm][plane],
            CVPixelBufferGetWidthOfPlane(buffer, plane),
            CVPixelBufferGetHeightOfPlane(buffer, plane),
            plane,
            NonNull::from(&mut texture),
        );
        assert_eq!(status, 0, "GPUI could not draw this format");
        CFRetained::from_raw(NonNull::new(texture).unwrap())
    }
}

/// A black surface of 16 x 16 pixels.
pub fn tiny() -> CFRetained<CVPixelBuffer> {
    let shared = CFDictionary::<CFString, CFType>::empty();
    let mut buffer = ptr::null_mut();
    // SAFETY: the key is a valid string, and a successful call hands over one
    // reference.
    unsafe {
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[kCVPixelBufferIOSurfacePropertiesKey],
            &[shared.as_ref()],
        );
        let format = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
        let out = NonNull::from(&mut buffer);
        let status = CVPixelBufferCreate(None, 16, 16, format, Some(attributes.as_opaque()), out);
        assert_eq!(status, 0);
        CFRetained::from_raw(NonNull::new(buffer).unwrap())
    }
}

/// Changes the first byte of a plane, looks for it in the texture, and puts it
/// back.
fn shares_memory(
    buffer: &CVPixelBuffer,
    plane: usize,
    texture: &ProtocolObject<dyn MTLTexture>,
) -> bool {
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: 1,
            height: 1,
            depth: 1,
        },
    };
    // SAFETY: the byte is inside the plane, which is locked for writing, and one
    // pixel fits into two bytes.
    unsafe {
        let set = |change: &dyn Fn(u8) -> u8| {
            CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::empty());
            let byte = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
            let before = *byte;
            *byte = change(before);
            CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::empty());
            before
        };
        let before = set(&|byte| !byte);
        let mut pixel = [0_u8; 2];
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            NonNull::from(&mut pixel).cast(),
            2,
            region,
            0,
        );
        set(&|_| before);
        pixel[0] == !before
    }
}
