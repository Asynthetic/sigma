//! One picture of a file, whatever it is: the image itself, the preview that a
//! camera stored in a RAW file, or a frame of a video.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::atomic::AtomicBool,
};

use visual_manager_core::{
    details::Details,
    previews::{Source, TIERS},
};
use visual_manager_media as media;
#[cfg(target_os = "macos")]
use visual_manager_video as video;

pub use media::{MediaError, Pixels, fingerprint};

/// Whether the extension belongs to a file that may have a picture. No I/O.
pub fn supported(path: &Path) -> bool {
    media::supported(path) || is_video(path)
}

/// Whether [`probe`] and [`decode`] show a frame of a video.
#[cfg(target_os = "macos")]
pub fn is_video(path: &Path) -> bool {
    video::supported(path)
}

/// There is no video decoder for this platform yet.
#[cfg(not(target_os = "macos"))]
pub fn is_video(_: &Path) -> bool {
    false
}

/// Whether [`probe`] and [`decode`] show the preview in a RAW file, if any.
#[cfg(target_os = "macos")]
pub fn is_raw(path: &Path) -> bool {
    media::is_raw(path)
}

/// RAW files are not read on this platform yet.
#[cfg(not(target_os = "macos"))]
pub fn is_raw(_: &Path) -> bool {
    false
}

/// Reads what there is to tell about a file, without decoding it. A panic of a
/// library counts as damage, because one on a system thread ends the app.
pub fn details(path: &Path, cancelled: &AtomicBool) -> Result<Details, MediaError> {
    let read = AssertUnwindSafe(|| {
        #[cfg(target_os = "macos")]
        if is_video(path) {
            return video::details(path, cancelled);
        }
        media::details(path, cancelled)
    });
    catch_unwind(read).unwrap_or(Err(MediaError::Corrupt))
}

/// Reads the size without decoding. `side` is the smallest that will be asked of
/// [`decode`], and decides the estimates of its memory.
pub fn probe(path: &Path, side: u32, cancelled: &AtomicBool) -> Result<Source, MediaError> {
    // Rounded up. The largest is far below the limit of the type.
    let mib = |bytes: u64| bytes.div_ceil(1 << 20).try_into().unwrap_or(u16::MAX);
    #[cfg(target_os = "macos")]
    if is_video(path) {
        let probe = video::probe(path, cancelled)?;
        return Ok(Source {
            width: probe.width,
            height: probe.height,
            fingerprint: probe.fingerprint,
            decode_mib: TIERS.map(|tier| mib(video::working_bytes(&probe, tier.max(side)))),
        });
    }
    let probe = media::probe(path, cancelled)?;
    Ok(Source {
        width: probe.width,
        height: probe.height,
        fingerprint: probe.fingerprint,
        decode_mib: TIERS.map(|tier| mib(media::working_bytes(&probe, tier.max(side)))),
    })
}

/// Decodes the picture with its longest side at most `side`.
pub fn decode(path: &Path, side: u32, cancelled: &AtomicBool) -> Result<Pixels, MediaError> {
    #[cfg(target_os = "macos")]
    if is_video(path) {
        return video::poster(path, side, cancelled);
    }
    media::decode(path, side, cancelled)
}
