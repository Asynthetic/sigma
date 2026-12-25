//! Runs preview jobs and the cache on disk, and prepares the
//! result for GPUI.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError, atomic::Ordering},
    time::{Duration, Instant},
};

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use visual_manager_core::{
    cache::{self, Before, Cache, LARGEST_SIDE, OVERVIEW_SIDE, Picture},
    identity::{AssetId, Fingerprint, Locator},
    previews::{BATCH_TIME, Failure, Job, JobId, Limits, Outcome, Work},
};

use crate::{
    pictures::{self, MediaError},
    platform,
};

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

/// Raise this with any change to the pixels that `pictures` makes from the
/// same file, or to its estimates: decoder, color conversion, orientation. What
/// was stored before is then decoded again.
const REPRESENTATION: u32 = 3;

const CACHE_LIMITS: cache::Limits = cache::Limits {
    // An overview entry takes about 40 KiB, so half of this holds 13,000.
    bytes: 1024 * MIB,
    large_bytes: 512 * MIB,
    queued_bytes: 16 * MIB,
    reserved_bytes: 2048 * MIB,
    available: platform::available_bytes,
};

/// Replaces the size of the preview cache, in MiB. Zero turns it off.
const CACHE_SIZE: &str = "VISUAL_MANAGER_CACHE_MIB";

pub type Image = Arc<RenderImage>;

/// The limits with another size, or none if there is to be no cache. Whatever is
/// not a number changes nothing.
fn resized(limits: cache::Limits, mib: Option<&str>) -> Option<cache::Limits> {
    match mib.and_then(|mib| mib.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(mib) => {
            let bytes = mib.saturating_mul(MIB);
            Some(cache::Limits {
                bytes,
                large_bytes: bytes / 2,
                ..limits
            })
        }
        None => Some(limits),
    }
}

/// The previews that this user's earlier sessions stored.
pub fn cache() -> Cache {
    let size = std::env::var(CACHE_SIZE).ok();
    let Some(limits) = resized(CACHE_LIMITS, size.as_deref()) else {
        return Cache::disabled();
    };
    #[cfg(feature = "workloads")]
    if let Some(folder) = std::env::var_os("VISUAL_MANAGER_CACHE") {
        return match folder == "off" {
            true => Cache::disabled(),
            false => Cache::open(folder.into(), REPRESENTATION, limits),
        };
    }
    // A test must not depend on the user's files, or leave any there.
    match cache::default_folder().filter(|_| !cfg!(test)) {
        Some(folder) => Cache::open(folder, REPRESENTATION, limits),
        None => Cache::disabled(),
    }
}

/// Removes the stored previews of this user and says how many there were. Works
/// whatever size is set, and while other windows use them. Blocks.
pub fn clear_cache() -> std::io::Result<cache::Usage> {
    match cache::default_folder() {
        Some(folder) => Cache::open(folder, REPRESENTATION, CACHE_LIMITS).clear(),
        None => Ok(cache::Usage::default()),
    }
}

/// After this time a batch gives back what it has not begun. Something in it is
/// slow, or will never return.
pub const BATCH_PATIENCE: Duration = Duration::from_millis(100);

type Finished = (JobId, AssetId, Outcome<Image>);

/// Jobs that share a thread. Results can be collected while one is running.
pub struct Batch {
    waiting: Mutex<VecDeque<(Job, Locator)>>,
    finished: Mutex<Vec<Finished>>,
    begun: Instant,
}

impl Batch {
    pub fn new(jobs: Vec<(Job, Locator)>) -> Self {
        Self {
            waiting: Mutex::new(jobs.into()),
            finished: Mutex::default(),
            begun: Instant::now(),
        }
    }

    /// Does the work as [`run`] does, until [`BATCH_TIME`] is over. Returns how
    /// many cheap jobs were done and how long they took.
    pub fn run(&self, cache: &Cache) -> (usize, Duration) {
        let start = Instant::now();
        let mut cheap = 0;
        while cheap == 0 || start.elapsed() < BATCH_TIME {
            let next = lock(&self.waiting).pop_front();
            let Some((job, locator)) = next else { break };
            let outcome = run(&job, locator.as_path(), cache);
            lock(&self.finished).push((job.id, job.asset, outcome));
            if matches!(job.work, Work::Decode(_)) {
                break; // Always alone.
            }
            cheap += 1;
        }
        (cheap, start.elapsed())
    }

    /// The results so far, and whatever has not begun as skipped.
    pub fn collect(&self) -> Vec<Finished> {
        let skipped = |(job, _): (Job, Locator)| (job.id, job.asset, Outcome::Skipped);
        let waiting = std::mem::take(&mut *lock(&self.waiting));
        let mut finished = std::mem::take(&mut *lock(&self.finished));
        finished.extend(waiting.into_iter().map(skipped));
        finished
    }

    pub fn is_late(&self) -> bool {
        self.begun.elapsed() >= BATCH_PATIENCE
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
            let fingerprint = pictures::fingerprint(path)?;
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
    let fingerprint = pictures::fingerprint(path)?;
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
    pictures::probe(path, OVERVIEW_SIDE, &job.cancelled).map(Outcome::Probed)
}

/// Decodes the file, at no less than what makes a complete overview entry.
fn decode(job: &Job, path: &Path, side: u32, cache: &Cache) -> Result<Outcome<Image>, MediaError> {
    let before = Before::now(path, job.source.map(|source| source.fingerprint));
    let decoded_side = side.max(OVERVIEW_SIDE);
    let pixels = pictures::decode(path, decoded_side, &job.cancelled)?;
    let fingerprint = pixels.fingerprint;
    let mut picture = Picture {
        width: pixels.width,
        height: pixels.height,
        bgra: pixels.bgra,
    };
    if let Some(source) = job.source.filter(|s| s.fingerprint == fingerprint) {
        if decoded_side <= LARGEST_SIDE {
            cache.store(path, &source, decoded_side, &picture, before);
        } else if !cache.has_overview(path, fingerprint, before) {
            let overview = picture.reduced(OVERVIEW_SIDE);
            cache.store(path, &source, OVERVIEW_SIDE, &overview, before);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, sync::atomic::AtomicBool, thread};
    use visual_manager_core::{
        identity::{Catalog, Observation, Reconciled},
        previews::{Demand, Previews},
    };

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Shows one file at this size in a new session with this cache. Returns the
    /// work that took and the preview.
    fn show(path: &Path, cache: &Cache, pixels: f64) -> (Vec<Work>, Image) {
        let locator = Locator::new(path.into());
        let observed = Catalog::default().observe(Observation {
            locator: locator.clone(),
            file_key: None,
            revision: None,
        });
        let Reconciled::New { id: asset, .. } = observed else {
            panic!("{observed:?}");
        };
        let mut previews = Previews::new(LIMITS);
        previews.want([Demand {
            asset,
            pixels,
            distance: 0.0,
            selected: false,
            visible: true,
        }]);
        let mut work = Vec::new();
        while let Some(job) = previews.dispatch() {
            work.push(job.work);
            let batch = Batch::new(vec![(job, locator.clone())]);
            batch.run(cache);
            for (id, _, outcome) in batch.collect() {
                previews.complete(id, outcome);
            }
        }
        assert!(previews.is_settled());
        (work, previews.paint(asset, pixels).expect("shown").clone())
    }

    fn bytes(image: &Image) -> &[u8] {
        image.as_bytes(0).unwrap()
    }

    fn written(cache: &Cache, count: u64) {
        let start = Instant::now();
        while cache.stats().written < count {
            assert!(start.elapsed() < Duration::from_secs(10), "never stored");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_size_of_the_cache_can_be_set() {
        let bytes =
            |mib| resized(CACHE_LIMITS, mib).map(|limits| (limits.bytes, limits.large_bytes));
        assert_eq!(bytes(Some("64")), Some((64 * MIB, 32 * MIB)));
        assert_eq!(bytes(Some("0")), None);
        for unusable in [None, Some(""), Some("-1"), Some("much")] {
            assert_eq!(bytes(unusable), Some((1024 * MIB, 512 * MIB)));
        }
        assert!(platform::available_bytes(&std::env::temp_dir().join("no/such/folder")).is_some());
    }

    #[test]
    fn a_restart_reads_previews_from_disk_until_the_file_or_the_entries_change() {
        let name = format!("vm-loader-{}", std::process::id());
        let directory = Directory(std::env::temp_dir().join(name));
        fs::create_dir(&directory.0).unwrap();
        let path = directory.0.join("a.png");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/fixtures");
        fs::copy(fixture.join("mock-image.png"), &path).unwrap();
        let folder = directory.0.join("previews");
        let session = || Cache::open(folder.clone(), REPRESENTATION, CACHE_LIMITS);

        // What was copied a moment ago could still change without a trace.
        let cache = session();
        show(&path, &cache, 100.0);
        drop(cache);
        thread::sleep(Duration::from_millis(3_200));
        assert!(!folder.exists());

        let cache = session();
        let (work, first) = show(&path, &cache, 500.0);
        assert_eq!(work, [Work::Probe, Work::Decode(512)]);
        let decoded = pictures::decode(&path, 512, &AtomicBool::new(false)).unwrap();
        assert_eq!(bytes(&first), decoded.bgra);
        written(&cache, 2);

        let cache = session();
        let (work, again) = show(&path, &cache, 500.0);
        assert_eq!(work, [Work::Probe, Work::Load(512)]);
        assert_eq!(bytes(&again), bytes(&first));
        for pixels in [8.0, 14.0, 30.0, 60.0, 100.0] {
            let (work, small) = show(&path, &cache, pixels);
            assert_eq!(work, [Work::Probe], "at {pixels}");
            let side = small.size(0).width.max(small.size(0).height).0;
            assert!((pixels..pixels * 2.5).contains(&side.into()), "{side}");
        }
        assert_eq!(cache.stats().written, 0);

        // Damaged entries cost a decode and are replaced.
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap().path();
            let mut bytes = fs::read(&entry).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 1;
            fs::write(entry, bytes).unwrap();
        }
        let (work, repaired) = show(&path, &cache, 500.0);
        assert_eq!(work, [Work::Probe, Work::Decode(512)]);
        assert_eq!(bytes(&repaired), bytes(&first));
        written(&cache, 2);
        assert_eq!(show(&path, &cache, 500.0).0, [Work::Probe, Work::Load(512)]);

        // Another picture under the same name.
        let mut other = fs::read(&path).unwrap();
        other.extend([0; 16]);
        fs::write(&path, other).unwrap();
        let (work, _) = show(&path, &cache, 500.0);
        assert_eq!(work, [Work::Probe, Work::Decode(512)]);

        // The folder disappears.
        fs::remove_dir_all(&folder).unwrap();
        let (work, _) = show(&path, &cache, 30.0);
        assert_eq!(work, [Work::Probe, Work::Decode(32)]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_video_shows_a_frame_and_one_without_pictures_says_so() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("video/tests/fixtures");
        let cache = Cache::disabled();
        let (work, frame) = show(&fixtures.join("h264.mp4"), &cache, 100.0);
        assert_eq!(work, [Work::Probe, Work::Decode(128)]);
        assert!(bytes(&frame).chunks(4).any(|pixel| pixel[..3] != [0; 3]));

        let sound = fixtures.join("sound-only.mp4");
        assert!(pictures::supported(&sound));
        let probed = pictures::probe(&sound, 1, &AtomicBool::new(false));
        assert_eq!(probed, Err(MediaError::Unsupported));
    }

    #[test]
    fn a_batch_gives_back_what_is_ready_and_what_has_not_begun() {
        let name = format!("vm-loader-batch-{}", std::process::id());
        let directory = Directory(std::env::temp_dir().join(name));
        fs::create_dir(&directory.0).unwrap();
        let mut catalog = Catalog::default();
        let mut files = Vec::new();
        for name in ["a.png", "b.png", "c.png", "d.png"] {
            let path = directory.0.join(name);
            fs::write(&path, "").unwrap();
            let locator = Locator::new(path);
            let seen = Observation {
                locator: locator.clone(),
                file_key: None,
                revision: None,
            };
            let Reconciled::New { id, .. } = catalog.observe(seen) else {
                panic!("a new file")
            };
            files.push((id, locator));
        }
        let mut previews = Previews::<Image>::new(LIMITS);
        previews.pace(100, Duration::from_micros(1));
        previews.pace(100, Duration::from_micros(1));
        previews.want(files.iter().enumerate().map(|(index, file)| Demand {
            asset: file.0,
            pixels: 100.0,
            distance: index as f64,
            selected: false,
            visible: true,
        }));
        let jobs = previews.dispatch_batch().into_iter();
        let jobs: Vec<_> = jobs.zip(files.iter().map(|file| file.1.clone())).collect();
        assert_eq!(jobs.len(), 4);
        let batch = Batch::new(jobs);
        // Stopped after two of them.
        let first = lock(&batch.waiting).split_off(2);
        let rest = std::mem::replace(&mut *lock(&batch.waiting), first);
        assert_eq!(batch.run(&Cache::disabled()).0, 2);
        *lock(&batch.waiting) = rest;
        let outcomes: Vec<_> = batch.collect().into_iter().map(|done| done.2).collect();
        assert!(matches!(
            outcomes[..],
            [
                Outcome::Failed(_),
                Outcome::Failed(_),
                Outcome::Skipped,
                Outcome::Skipped
            ]
        ));
        assert!(batch.collect().is_empty(), "nothing is reported twice");
    }
}
