//! Plays the video of one file, without sound.
//!
//! # Who owns what
//!
//! - **Time stamps** come from the container and are never recomputed. Edits of a
//!   QuickTime file are applied once, when a sample is read.
//! - **The clock** belongs to the [`Player`] and with it to the thread that
//!   presents. It is a pair of a media time and the instant at which that was
//!   shown. It starts when the first frame after opening or seeking is shown, so a
//!   slow disk delays the start and drops nothing.
//! - **A generation** is one run from a place in the file. Every seek starts a new
//!   one. The decoding thread reads the number between steps, gives up what it is
//!   doing, and can only queue a frame while the number is still the same.
//! - **The queue** holds at most [`QUEUE`] frames ready to show. The decoding
//!   thread waits when it is full. It also waits when [`SURFACES`] buffers are in
//!   use, so frames that the GPU has not returned count as well.
//! - **Surfaces** go from the decoder's pool to a conversion and return at once.
//!   The converted ones belong to a pool of the player. The queue, the presenter,
//!   GPUI's scenes and Metal hold references, and the last one gives a surface
//!   back. Nothing writes to a surface that somebody still holds.
//! - **Closing** is dropping the player. It never waits. The decoding thread ends
//!   after the call it is in and releases the session and both pools.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use objc2::rc::autoreleasepool;
use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};

use crate::{
    MediaError, Probe,
    convert::{Converter, Pool, Turner},
    decoder::{Decoder, Frame, Layout},
    poster::fit,
    reading,
    source::{Crop, Source, turned},
};

/// Frames decoded ahead: 100 ms at 60 frames per second hides a slow frame.
pub const QUEUE: usize = 6;
/// Converted surfaces in use at once: the queue, the one that is shown, and one
/// for each of the three drawables of GPUI, which may still be read.
pub const SURFACES: usize = QUEUE + 4;
/// Frames held back to sort them by time. Encoders reorder over two or three.
const REORDER: usize = 4;
/// Behind by more than this, the clock is set back instead of dropping frames
/// until the decoder has caught up.
const STALL: Duration = Duration::from_millis(500);
/// Frames that fail in a row before playback ends.
const MAX_FAILURES: u32 = 60;
const CLOSED: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Longest side of a surface in pixels. Never enlarged.
    pub max_pixel: u32,
    pub output: Output,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_pixel: u32::MAX,
            output: Output::Surface,
        }
    }
}

/// The two alternatives exist to be measured against the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// What [`Picture`] describes.
    Surface,
    /// The decoder's surfaces as they are, apart from the range. Colors, size and
    /// rotation are not converted, so most videos look wrong.
    Unconverted,
    /// Tight sRGB pixels for a copy by the CPU, in a BGRA surface.
    Bgra,
}

/// A frame to show: 4:2:0 in two planes of 8 bits in full range, with the BT.601
/// matrix and sRGB curve that GPUI's shader assumes.
#[derive(Clone)]
pub struct Picture {
    pub time: Duration,
    pub generation: u64,
    pub surface: CFRetained<CVPixelBuffer>,
}

// SAFETY: CoreVideo buffers may be retained, released and read on any thread, and
// nobody writes to one after it was queued.
unsafe impl Send for Picture {}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Frames that came out of the decoder, and samples that went in only because
    /// others refer to them.
    pub decoded: u64,
    pub skipped: u64,
    pub shown: u64,
    /// Queued but passed over, because a later one was due as well.
    pub dropped: u64,
    /// Finished after a seek had made them useless.
    pub stale: u64,
    /// Came out later than a frame with a higher time.
    pub unordered: u64,
    pub failed: u64,
    /// Times the clock was set back.
    pub stalls: u64,
    /// Time spent converting on the decoding thread, in total and at most.
    pub converting: Duration,
    pub longest_conversion: Duration,
    /// Time spent waiting for a surface that somebody still holds.
    pub starved: Duration,
    /// Read from a Matroska file. AVFoundation does not tell.
    pub read_bytes: Option<u64>,
    pub hardware: bool,
    /// VideoToolbox hands out the decoder's own surfaces.
    pub shared_pool: bool,
}

#[derive(Default)]
struct State {
    /// The same as in `Shared`, for whoever holds the lock.
    generation: u64,
    target_ns: i64,
    queue: VecDeque<Picture>,
    /// Nothing follows the queue in this generation.
    ended: bool,
    probe: Option<Probe>,
    failure: Option<MediaError>,
    stats: Stats,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    generation: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.generation.load(Ordering::Relaxed) == CLOSED
    }

    /// Whether the decoding thread should give up what it does for `generation`.
    fn outdated(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Relaxed) != generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    Paused(Duration),
    /// Playing, but nothing of this generation was shown yet.
    Waiting(Duration),
    Running {
        from: Duration,
        since: Instant,
    },
}

/// Belongs to the thread that presents. No method waits for a disk or a decoder.
pub struct Player {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    clock: Clock,
    shown: Option<Picture>,
}

impl Player {
    /// Returns at once, paused at the first frame. Errors show up in
    /// [`failure`](Self::failure).
    pub fn open(path: PathBuf, options: Options) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
        });
        let worker = shared.clone();
        let thread = thread::Builder::new()
            .name("video decoder".into())
            .spawn(move || run(&worker, &path, options));
        if let Err(error) = &thread {
            shared.lock().failure = Some(MediaError::Unavailable(error.kind()));
        }
        Self {
            shared,
            thread: thread.ok(),
            clock: Clock::Paused(Duration::ZERO),
            shown: None,
        }
    }

    pub fn play(&mut self, now: Instant) {
        if let Clock::Paused(from) = self.clock {
            self.clock = match self.is_waiting() {
                true => Clock::Waiting(from),
                false => Clock::Running { from, since: now },
            };
        }
    }

    pub fn pause(&mut self, now: Instant) {
        self.clock = Clock::Paused(self.position(now));
    }

    pub fn is_playing(&self) -> bool {
        !matches!(self.clock, Clock::Paused(_))
    }

    /// The time to show, which is that of the target while a seek is running.
    pub fn position(&self, now: Instant) -> Duration {
        match self.clock {
            Clock::Paused(at) | Clock::Waiting(at) => at,
            Clock::Running { from, since } => from + now.saturating_duration_since(since),
        }
    }

    /// Continues at another time, playing or paused as before. The previous frame
    /// stays until the new one is there. Only the last of several seeks matters.
    pub fn seek(&mut self, to: Duration) {
        let mut state = self.shared.lock();
        state.generation += 1;
        state.target_ns = i64::try_from(to.as_nanos()).unwrap_or(i64::MAX);
        state.queue.clear();
        state.ended = false;
        self.shared
            .generation
            .store(state.generation, Ordering::Relaxed);
        drop(state);
        self.shared.wake.notify_one();
        self.clock = match self.is_playing() {
            true => Clock::Waiting(to),
            false => Clock::Paused(to),
        };
    }

    /// Whether the frame that is shown is not from the last seek yet.
    pub fn is_waiting(&self) -> bool {
        let generation = self.shared.lock().generation;
        self.shown
            .as_ref()
            .is_none_or(|shown| shown.generation != generation)
    }

    /// Moves on to the frame that is due at `now` and returns it if it is new.
    pub fn advance(&mut self, now: Instant) -> Option<&Picture> {
        let waiting = self.is_waiting();
        let position = self.position(now);
        let mut state = self.shared.lock();
        let next = if waiting {
            state.queue.pop_front()
        } else if self.is_playing() {
            let mut next = None;
            while state
                .queue
                .front()
                .is_some_and(|picture| picture.time <= position)
            {
                state.stats.dropped += u64::from(next.is_some());
                next = state.queue.pop_front();
            }
            next
        } else {
            None
        }?;
        state.stats.shown += 1;
        if let Clock::Waiting(target) = self.clock {
            self.clock = Clock::Running {
                from: target.max(next.time),
                since: now,
            };
        } else if self.is_playing() && position.saturating_sub(next.time) > STALL {
            state.stats.stalls += 1;
            self.clock = Clock::Running {
                from: next.time,
                since: now,
            };
        }
        drop(state);
        self.shared.wake.notify_one();
        // Replacing the frame releases the one before outside the lock.
        Some(self.shown.insert(next))
    }

    pub fn shown(&self) -> Option<&Picture> {
        self.shown.as_ref()
    }

    /// The last frame was shown.
    pub fn has_ended(&self) -> bool {
        self.is_fully_decoded() && self.queued() == 0
    }

    /// Nothing follows the frames that are queued.
    pub fn is_fully_decoded(&self) -> bool {
        self.shared.lock().ended
    }

    /// Frames ready to show.
    pub fn queued(&self) -> usize {
        self.shared.lock().queue.len()
    }

    pub fn probe(&self) -> Option<Probe> {
        self.shared.lock().probe
    }

    pub fn failure(&self) -> Option<MediaError> {
        self.shared.lock().failure
    }

    pub fn stats(&self) -> Stats {
        self.shared.lock().stats
    }

    /// The same as dropping it, for tests that check when the thread has ended.
    pub fn close(mut self) -> Option<JoinHandle<()>> {
        self.thread.take()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.generation = CLOSED;
        state.queue.clear();
        self.shared.generation.store(CLOSED, Ordering::Relaxed);
        drop(state);
        self.shared.wake.notify_one();
    }
}

fn run(shared: &Shared, path: &std::path::Path, options: Options) {
    // SAFETY: changes only the priority of this thread, to that of work that the
    // user waits for.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
    let result = autoreleasepool(|_| decode(shared, path, options));
    if let Err(error) = result
        && error != MediaError::Cancelled
    {
        let mut state = shared.lock();
        state.failure = Some(error);
        state.ended = true;
    }
}

fn decode(shared: &Shared, path: &std::path::Path, options: Options) -> Result<(), MediaError> {
    let (mut source, probe) = reading(path, &false.into(), |fingerprint| {
        let source = Source::open(path, &|| shared.is_closed())?;
        let probe = source.probe(fingerprint);
        Ok((source, probe))
    })?;
    let layout = match options.output {
        Output::Unconverted => Layout::FullRange,
        Output::Surface | Output::Bgra => Layout::Native,
    };
    let decoder = Decoder::new(&source.format, probe.color.full_range, layout)?;
    let format = match options.output {
        Output::Unconverted => None,
        Output::Surface => Some(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        Output::Bgra => Some(kCVPixelFormatType_32BGRA),
    };
    let finisher = match format {
        None => None,
        Some(format) => Some(Finisher::new(
            &probe,
            source.crop,
            options.max_pixel,
            format,
        )?),
    };
    {
        let mut state = shared.lock();
        state.probe = Some(probe);
        (state.stats.hardware, state.stats.shared_pool) = decoder.evidence();
    }
    let mut run = Run {
        shared,
        source: &mut source,
        decoder,
        finisher,
        interval_ns: (1e9 / probe.frame_rate.unwrap_or(24.0).clamp(1.0, 1000.0)) as i64,
        generation: 0,
        target_ns: 0,
    };
    loop {
        let result = run.generation();
        match result {
            Ok(()) | Err(MediaError::Cancelled) => {}
            Err(error) => return Err(error),
        }
        // Wait for a seek or the end.
        let mut state = shared.lock();
        while state.generation == run.generation {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.generation == CLOSED {
            return Ok(());
        }
        (run.generation, run.target_ns) = (state.generation, state.target_ns);
    }
}

/// The decoding thread at work on one generation after the other.
struct Run<'a> {
    shared: &'a Shared,
    source: &'a mut Source,
    decoder: Decoder,
    finisher: Option<Finisher>,
    interval_ns: i64,
    generation: u64,
    target_ns: i64,
}

impl Run<'_> {
    /// Decodes from the target to the end of the file, or until it is outdated.
    fn generation(&mut self) -> Result<(), MediaError> {
        let shared = self.shared;
        let generation = self.generation;
        let stop = || shared.outdated(generation);
        // Leftovers of the previous generation.
        let _ = self.decoder.wait();
        let stale = self.decoder.take().len() as u64;
        shared.lock().stats.stale += stale;

        self.source.seek(self.target_ns, &stop)?;
        let mut order = Order::default();
        let mut start = None;
        // The last frame before the target, which is shown if the next one is
        // after it.
        let mut before: Option<Frame> = None;
        let (mut latest, mut queued) = (0, false);
        let mut failures = 0;
        loop {
            if stop() {
                return Err(MediaError::Cancelled);
            }
            // AVFoundation autoreleases, and a film is a long time to keep that.
            let sample = autoreleasepool(|_| self.source.next(&stop))?;
            let done = sample.is_none();
            if let Some(sample) = sample {
                let first = *start.get_or_insert(sample.pts_ns);
                if sample.pts_ns < first {
                    // Shown before the keyframe but decoded after it. It may refer
                    // to frames before the keyframe, and nobody asked for it.
                    continue;
                }
                latest = latest.max(sample.pts_ns);
                let skip = sample.pts_ns.saturating_add(2 * self.interval_ns) < self.target_ns;
                match self.decoder.decode(&sample, skip) {
                    Ok(()) => failures = 0,
                    Err(MediaError::Unsupported) => return Err(MediaError::Unsupported),
                    Err(_) => failures += 1,
                }
                let mut state = shared.lock();
                state.stats.skipped += u64::from(skip);
                state.stats.read_bytes = self.source.read_bytes();
                drop(state);
                if first == sample.pts_ns && first >= self.target_ns {
                    // Nothing precedes this one, so it is shown without waiting for
                    // others to compare it with.
                    let _ = self.decoder.wait();
                    order.at_once = true;
                }
            }
            if done && self.decoder.wait().is_err() {
                failures += 1;
            }
            if failures > 0 {
                shared.lock().stats.failed += 1;
                if failures > MAX_FAILURES {
                    return Err(MediaError::Corrupt);
                }
            }
            for frame in self.decoder.take() {
                shared.lock().stats.decoded += 1;
                if !order.push(frame) {
                    shared.lock().stats.unordered += 1;
                }
            }
            while let Some(frame) = order.pop(done) {
                if !self.source.shows(frame.pts_ns) {
                    continue;
                }
                if frame.pts_ns < self.target_ns {
                    before = Some(frame);
                    continue;
                }
                if let Some(before) = before.take()
                    && frame.pts_ns > self.target_ns
                {
                    self.show(before)?;
                }
                self.show(frame)?;
                queued = true;
            }
            if done {
                // A seek beyond the end shows the last frame.
                if let Some(last) = before.take() {
                    self.show(last)?;
                } else if !queued && latest < self.target_ns {
                    self.target_ns = latest;
                    return self.generation();
                }
                let mut state = shared.lock();
                if state.generation == generation {
                    state.ended = true;
                }
                return Ok(());
            }
        }
    }

    /// Prepares a frame and queues it, as soon as there is room.
    fn show(&self, frame: Frame) -> Result<(), MediaError> {
        let shared = self.shared;
        let mut state = shared.lock();
        while state.generation == self.generation && state.queue.len() >= QUEUE {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(state);
        let start = Instant::now();
        let surface = match &self.finisher {
            Some(finisher) => {
                let mut target = finisher.pool.take(SURFACES)?;
                while target.is_none() && !shared.outdated(self.generation) {
                    // Nobody tells when the GPU lets go of a surface.
                    thread::sleep(Duration::from_millis(1));
                    target = finisher.pool.take(SURFACES)?;
                }
                shared.lock().stats.starved += start.elapsed();
                let start = Instant::now();
                match target {
                    Some(target) if !shared.outdated(self.generation) => {
                        finisher.run(&frame.buffer, &target)?;
                        let mut state = shared.lock();
                        let stats = &mut state.stats;
                        stats.converting += start.elapsed();
                        stats.longest_conversion = stats.longest_conversion.max(start.elapsed());
                        Some(target)
                    }
                    _ => None,
                }
            }
            None => Some(frame.buffer),
        };
        let mut state = shared.lock();
        match surface {
            Some(surface) if state.generation == self.generation => {
                state.queue.push_back(Picture {
                    time: Duration::from_nanos(frame.pts_ns.max(0) as u64),
                    generation: self.generation,
                    surface,
                });
                Ok(())
            }
            _ => {
                state.stats.stale += 1;
                Err(MediaError::Cancelled)
            }
        }
    }
}

/// Makes a decoded frame into one that GPUI can draw.
struct Finisher {
    converter: Converter,
    pool: Pool,
    /// The frame lies here before it is turned.
    turn: Option<(Turner, CFRetained<CVPixelBuffer>)>,
}

impl Finisher {
    fn new(
        probe: &Probe,
        crop: Option<Crop>,
        max_pixel: u32,
        format: u32,
    ) -> Result<Self, MediaError> {
        let (width, height) = fit(probe.width, probe.height, max_pixel);
        // Two by two pixels share their color.
        let even = |side: u32| side.next_multiple_of(2);
        let (width, height) = (even(width), even(height));
        let turn = match probe.rotation {
            0 => None,
            rotation => {
                let (width, height) = turned((width, height), rotation);
                let scratch = Pool::new(width, height, format)?.take(1)?;
                let scratch = scratch.ok_or(MediaError::TooLarge)?;
                Some((Turner::new(rotation)?, scratch))
            }
        };
        Ok(Self {
            converter: Converter::new(probe.color, crop)?,
            pool: Pool::new(width, height, format)?,
            turn,
        })
    }

    fn run(&self, frame: &CVPixelBuffer, target: &CVPixelBuffer) -> Result<(), MediaError> {
        match &self.turn {
            None => self.converter.run(frame, target),
            Some((turner, scratch)) => {
                self.converter.run(frame, scratch)?;
                turner.run(scratch, target)
            }
        }
    }
}

/// Sorts frames by time. They leave the decoder in the order of the file, where
/// a frame follows those it refers to.
#[derive(Default)]
struct Order {
    /// The latest first.
    frames: Vec<Frame>,
    last: Option<i64>,
    /// The next frame needs no comparison.
    at_once: bool,
}

impl Order {
    /// Refuses a frame that is earlier than one that has already left.
    fn push(&mut self, frame: Frame) -> bool {
        if self.last.is_some_and(|last| frame.pts_ns <= last) {
            return false;
        }
        let at = self
            .frames
            .partition_point(|other| other.pts_ns > frame.pts_ns);
        self.frames.insert(at, frame);
        true
    }

    /// The earliest frame, once enough others are there. `all` says that no more
    /// will come.
    fn pop(&mut self, all: bool) -> Option<Frame> {
        if self.frames.len() <= REORDER && !all && !self.at_once {
            return None;
        }
        let frame = self.frames.pop()?;
        self.at_once = false;
        self.last = Some(frame.pts_ns);
        Some(frame)
    }
}
