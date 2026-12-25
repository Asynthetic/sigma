//! Runs preview jobs with the media crate and the cache on disk, and prepares the
//! result for GPUI.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant, SystemTime},
};

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use visual_manager_core::{
    cache::{self, Cache, LARGEST_SIDE, OVERVIEW_SIDE, Picture},
    identity::{AssetId, Fingerprint, Locator},
    previews::{Failure, Job, JobId, Limits, Outcome, Source, TIERS, Work},
};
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

/// Raise this with any change to the pixels that the media crate makes from the
/// same file, or to its estimates: decoder, color conversion, orientation. What
/// was stored before is then decoded again.
const REPRESENTATION: u32 = 1;

const CACHE_LIMITS: cache::Limits = cache::Limits {
    // An overview entry takes about 40 KiB, so half of this holds 13,000.
    bytes: 1024 * MIB,
    large_bytes: 512 * MIB,
    queued_bytes: 16 * MIB,
};

pub type Image = Arc<RenderImage>;

/// The previews that this user's earlier sessions stored.
pub fn cache() -> Cache {
    #[cfg(feature = "workloads")]
    if let Some(folder) = std::env::var_os("VISUAL_MANAGER_CACHE") {
        let limits = crate::workload::limits(CACHE_LIMITS);
        return match folder == "off" {
            true => Cache::disabled(),
            false => Cache::open(folder.into(), REPRESENTATION, limits),
        };
    }
    // A test must not depend on the user's files, or leave any there.
    match cache::default_folder().filter(|_| !cfg!(test)) {
        Some(folder) => Cache::open(folder, REPRESENTATION, CACHE_LIMITS),
        None => Cache::disabled(),
    }
}

/// How long a thread takes up further jobs of its batch, which delays the results
/// of the first ones.
const BATCH_TIME: Duration = Duration::from_millis(4);

/// Does the work of jobs that share a thread, as [`run`] does.
pub fn run_batch(
    jobs: Vec<(Job, Locator)>,
    cache: &Cache,
) -> Vec<(JobId, AssetId, Outcome<Image>)> {
    let start = Instant::now();
    let run = |(job, locator): (Job, Locator)| {
        let outcome = match start.elapsed() < BATCH_TIME {
            true => run(&job, locator.as_path(), cache),
            false => Outcome::Skipped,
        };
        (job.id, job.asset, outcome)
    };
    jobs.into_iter().map(run).collect()
}

/// Does the work of a job. Blocks, so never call it on the main thread. A panic
/// becomes a failure of that file, because one on a system thread ends the app.
pub fn run(job: &Job, path: &Path, cache: &Cache) -> Outcome<Image> {
    #[cfg(feature = "workloads")]
    if path.starts_with(crate::workload::SYNTHETIC) {
        return crate::workload::synthetic(job, path);
    }
    let work = AssertUnwindSafe(|| match job.work {
        Work::Probe => probe(job, path, cache),
        Work::Load(side) => {
            let fingerprint = media::fingerprint(path)?;
            proceed(job)?;
            let stored = cache.picture(path, fingerprint, side);
            Ok(stored.map_or(Outcome::Missing, |picture| decoded(picture, fingerprint)))
        }
        Work::Decode(side) => decode(job, path, side, cache),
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

/// Finds out as little as necessary about a file: that it is the same as before,
/// or what an earlier session knew about it, or what its header says.
fn probe(job: &Job, path: &Path, cache: &Cache) -> Result<Outcome<Image>, MediaError> {
    let fingerprint = media::fingerprint(path)?;
    if job.source.is_some_and(|s| s.fingerprint == fingerprint) {
        return Ok(Outcome::Unchanged);
    }
    proceed(job)?;
    let side = job.side.min(OVERVIEW_SIDE);
    if let Some((source, picture)) = cache.overview(path, fingerprint, side)
        && let Outcome::Decoded { bytes, preview, .. } = decoded(picture, fingerprint)
    {
        return Ok(Outcome::Found {
            source,
            side,
            bytes,
            preview,
        });
    }
    media::probe(path, &job.cancelled).map(|probe| Outcome::Probed(source(&probe)))
}

/// Decodes the file, at no less than what makes a complete overview entry.
fn decode(job: &Job, path: &Path, side: u32, cache: &Cache) -> Result<Outcome<Image>, MediaError> {
    let began = SystemTime::now();
    let decoded_side = side.max(OVERVIEW_SIDE);
    let pixels = media::decode(path, decoded_side, &job.cancelled)?;
    let fingerprint = pixels.fingerprint;
    let mut picture = Picture {
        width: pixels.width,
        height: pixels.height,
        bgra: pixels.bgra,
    };
    if let Some(source) = job.source.filter(|s| s.fingerprint == fingerprint) {
        if decoded_side <= LARGEST_SIDE {
            cache.store(path, &source, decoded_side, &picture, began);
        } else if !cache.has_overview(path, fingerprint) {
            let overview = picture.reduced(OVERVIEW_SIDE);
            cache.store(path, &source, OVERVIEW_SIDE, &overview, began);
        }
    }
    if side < decoded_side {
        picture = picture.reduced(side);
    }
    Ok(decoded(picture, fingerprint))
}

fn proceed(job: &Job) -> Result<(), MediaError> {
    match job.cancelled.load(Ordering::Relaxed) {
        true => Err(MediaError::Cancelled),
        false => Ok(()),
    }
}

pub fn decoded(picture: Picture, fingerprint: Fingerprint) -> Outcome<Image> {
    let bytes = picture.bgra.len() as u64;
    // Named for RGBA, but GPUI reads the bytes as BGRA.
    let Some(pixels) = RgbaImage::from_raw(picture.width, picture.height, picture.bgra) else {
        return Outcome::Failed(Failure::Corrupt);
    };
    Outcome::Decoded {
        fingerprint,
        bytes,
        preview: Arc::new(RenderImage::new([Frame::new(pixels)])),
    }
}

fn source(probe: &media::Probe) -> Source {
    // See `decode`.
    let mib = |side: u32| media::working_bytes(probe, side.max(OVERVIEW_SIDE)).div_ceil(MIB);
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
