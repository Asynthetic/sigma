//! One picture of a file, whatever it is: the image itself, the preview that a
//! camera stored in a RAW file, or a frame of a video.

use std::{path::Path, sync::atomic::AtomicBool};

use visual_manager_core::previews::{Source, TIERS};
use visual_manager_media as media;
use visual_manager_video as video;

pub use media::{MediaError, Pixels, fingerprint};

/// Whether the extension belongs to a file that may have a picture. No I/O.
pub fn supported(path: &Path) -> bool {
    media::supported(path) || is_video(path)
}

pub fn is_video(path: &Path) -> bool {
    video::supported(path)
}

/// Reads the size without decoding. `side` is the smallest that will be asked of
/// [`decode`], and decides the estimates of its memory.
pub fn probe(path: &Path, side: u32, cancelled: &AtomicBool) -> Result<Source, MediaError> {
    // Rounded up. The largest is far below the limit of the type.
    let mib = |bytes: u64| bytes.div_ceil(1 << 20).try_into().unwrap_or(u16::MAX);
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
    match is_video(path) {
        true => video::poster(path, side, cancelled),
        false => media::decode(path, side, cancelled),
    }
}
