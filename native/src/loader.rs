//! Runs preview jobs with the media crate and prepares the result for GPUI.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::Arc,
    time::Duration,
};

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use visual_manager_core::cache::Cache;
use visual_manager_core::previews::{Failure, Job, Limits, Outcome, Source, TIERS, Work};
use visual_manager_media::{self as media, MediaError};

const MIB: u64 = 1 << 20;

pub const LIMITS: Limits = Limits {
    // A 5K display shows 56 MiB of pixels. Tiers can double each side of that.
    held_bytes: 256 * MIB,
    working_bytes: 256 * MIB,
    jobs: 6,
    threads: 12,
    // About 2 ms of copying on the main thread.
    upload_bytes: 8 * MIB,
    // GPUI 0.3 keeps 64 MiB of images that have left the screen.
    parked_bytes: 48 * MIB,
    patience: Duration::from_secs(3),
};

pub type Image = Arc<RenderImage>;

/// The previews that this user's earlier sessions stored.
pub fn cache() -> Cache {
    Cache::disabled()
}

/// Does the work of a job. Blocks, so never call it on the main thread. A panic
/// becomes a failure of that file, because one on a system thread ends the app.
pub fn run(job: &Job, path: &Path, _: &Cache) -> Outcome<Image> {
    #[cfg(feature = "workloads")]
    if path.starts_with(crate::workload::SYNTHETIC) {
        return crate::workload::synthetic(job, path);
    }
    let work = AssertUnwindSafe(|| match job.work {
        Work::Probe => {
            media::probe(path, &job.cancelled).map(|probe| Outcome::Probed(source(&probe)))
        }
        Work::Load(_) => Ok(Outcome::Missing),
        Work::Decode(side) => media::decode(path, side, &job.cancelled).map(|pixels| {
            let fingerprint = pixels.fingerprint;
            decoded(pixels.width, pixels.height, pixels.bgra, fingerprint)
        }),
    });
    match catch_unwind(work) {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(MediaError::Cancelled)) => Outcome::Cancelled,
        Ok(Err(error)) => Outcome::Failed(match error {
            MediaError::Unavailable(_) => Failure::Unavailable,
            MediaError::ChangedWhileReading => Failure::Changing,
            MediaError::Unsupported => Failure::Unsupported,
            MediaError::TooLarge => Failure::TooLarge,
            MediaError::Corrupt | MediaError::Cancelled => Failure::Corrupt,
        }),
        Err(_) => Outcome::Failed(Failure::Crashed),
    }
}

pub fn decoded(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    fingerprint: visual_manager_core::identity::Fingerprint,
) -> Outcome<Image> {
    let bytes = bgra.len() as u64;
    // Named for RGBA, but GPUI reads the bytes as BGRA.
    let Some(pixels) = RgbaImage::from_raw(width, height, bgra) else {
        return Outcome::Failed(Failure::Corrupt);
    };
    Outcome::Decoded {
        fingerprint,
        bytes,
        preview: Arc::new(RenderImage::new([Frame::new(pixels)])),
    }
}

fn source(probe: &media::Probe) -> Source {
    let mib = |side| media::working_bytes(probe, side).div_ceil(MIB);
    Source {
        width: probe.width,
        height: probe.height,
        fingerprint: probe.fingerprint,
        decode_mib: TIERS.map(|side| mib(side).try_into().unwrap_or(u16::MAX)),
    }
}

/// What to tell the user about a file that has no preview.
pub fn describe(failure: Failure) -> &'static str {
    match failure {
        Failure::Unavailable => "unavailable",
        Failure::Changing => "being written",
        Failure::Unsupported => "no preview",
        Failure::Corrupt | Failure::Crashed => "damaged",
        Failure::TooLarge => "too large",
    }
}
