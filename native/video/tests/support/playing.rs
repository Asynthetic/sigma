//! Waiting for a player, and reading the frames it hands out.

use std::{
    thread,
    time::{Duration, Instant},
};

use objc2_core_video::{
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use visual_manager_video::player::{Picture, Player, QUEUE};

pub const MS: Duration = Duration::from_millis(1);

/// Waits for the decoding thread, which works in real time.
pub fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let start = Instant::now();
    while !until() {
        assert!(start.elapsed() < 20_000 * MS, "waited too long: {what}");
        thread::sleep(MS);
    }
}

/// Waits until everything is there that can be decoded without showing a frame.
pub fn settle(player: &Player) {
    wait("a full queue", || {
        player.queued() == QUEUE || player.is_fully_decoded()
    });
}

/// Red, green and blue in the middle of each quarter, as GPUI's shader has it.
pub fn quarters(picture: &Picture) -> [[u8; 3]; 4] {
    let buffer = &picture.surface;
    let (width, height) = (
        CVPixelBufferGetWidth(buffer),
        CVPixelBufferGetHeight(buffer),
    );
    assert_eq!(
        CVPixelBufferGetPixelFormatType(buffer),
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    );
    // SAFETY: the positions are inside the planes, which are locked.
    unsafe {
        CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        let plane = |plane, x: usize, y: usize| {
            let base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
            f64::from(*base.add(y * CVPixelBufferGetBytesPerRowOfPlane(buffer, plane) + x)) / 255.0
        };
        let result = [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| {
            let (x, y) = (width * x / 4, height * y / 4);
            let light = plane(0, x, y);
            let blue = plane(1, x / 2 * 2, y / 2) - 0.5;
            let red = plane(1, x / 2 * 2 + 1, y / 2) - 0.5;
            [
                light + 1.402 * red,
                light - 0.3441 * blue - 0.7141 * red,
                light + 1.772 * blue,
            ]
            .map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8)
        });
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        result
    }
}

pub fn first(player: &mut Player, now: Instant) -> Picture {
    let mut picture = None;
    wait("a frame", || {
        assert_eq!(player.failure(), None);
        picture = player.advance(now).cloned();
        picture.is_some()
    });
    picture.unwrap()
}
