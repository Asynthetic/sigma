//! Bounded, incremental and read-only directory discovery.
//!
//! [`Discovery`] runs one traversal at a time for its owner and delivers
//! [`Batch`]es through a bounded queue. Starting again, stopping or dropping it
//! cancels the traversal in progress. No call waits for the filesystem.
//!
//! Cancellation is cooperative. A traversal checks it between directory entries
//! and while the queue is full, so a system call that is already blocked, for
//! instance on an unreachable network volume, has to return first. Such a call
//! occupies one of [`MAX_READERS`] threads and never the caller.

use std::{
    collections::VecDeque,
    fs, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use crate::identity::{FileKey, Locator, Observation};

/// Most observations in one batch.
pub const BATCH_SIZE: usize = 256;
/// Batches that may wait for the consumer before the traversal pauses.
pub const QUEUE_BATCHES: usize = 4;
/// Threads that may be occupied at once, including ones stuck in a system call.
pub const MAX_READERS: usize = 2;
/// A partial batch is delivered at the first entry after this long.
const FLUSH_AFTER: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Directory entries to read, whatever their kind. This also bounds the
    /// directories waiting to be visited.
    pub max_entries: usize,
    /// Directory levels to read below the root. Zero reads only the root.
    pub max_depth: usize,
}

/// Orders traversals started by one [`Discovery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Generation(u64);

/// Running totals for one traversal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub entries: usize,
    pub files: usize,
    pub directories: usize,
    pub skipped_links: usize,
    /// Directories left unread because of [`Limits::max_depth`].
    pub depth_limited: usize,
    /// Entries or directories that could not be read. Traversal continues.
    pub errors: usize,
    pub first_error: Option<(Locator, io::ErrorKind)>,
}

impl Progress {
    fn record_error(&mut self, path: &Path, error: &io::Error) {
        self.errors += 1;
        self.first_error
            .get_or_insert_with(|| (Locator::new(path.into()), error.kind()));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanEnd {
    /// Everything within the depth limit was visited. Check
    /// [`Progress::errors`] and [`Progress::depth_limited`] for gaps.
    Exhausted,
    EntryLimit,
    RootUnavailable(String),
    /// The reader stopped without reporting an outcome.
    Interrupted,
}

#[derive(Debug)]
pub struct Batch {
    pub generation: Generation,
    /// Sorted by locator within the batch. Order across batches follows the
    /// breadth-first traversal and the filesystem's own enumeration order.
    pub observations: Vec<Observation>,
    pub progress: Progress,
    /// When the reader handed the batch over, before any wait for queue space.
    pub flushed_at: Instant,
    /// Present on the last batch only.
    pub end: Option<ScanEnd>,
}

#[derive(Debug)]
pub enum Poll {
    Batch(Batch),
    /// A traversal is running or waiting for a reader.
    Pending,
    /// No traversal is active. The last one, if any, delivered its end.
    Idle,
}

struct Request {
    generation: Generation,
    root: PathBuf,
    limits: Limits,
    cancelled: Arc<AtomicBool>,
    batches: SyncSender<Batch>,
}

impl Request {
    fn run(self) {
        traverse(
            self.generation,
            &self.root,
            self.limits,
            || self.cancelled.load(Ordering::Relaxed),
            // Fails once the owner has dropped its receiver.
            |batch| self.batches.send(batch).is_ok(),
        );
    }
}

struct Active {
    generation: Generation,
    cancelled: Arc<AtomicBool>,
    batches: Receiver<Batch>,
}

impl Drop for Active {
    fn drop(&mut self) {
        // Dropping the receiver afterwards wakes a reader blocked on a full queue.
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Slot {
    /// Latest request without a reader. A newer one replaces it.
    waiting: Option<Request>,
    idle: usize,
    readers: usize,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    changed: Condvar,
}

/// Owns at most one active traversal and a fixed number of reader threads.
///
/// The queue belongs to the active traversal, so batches from a replaced one
/// cannot be received. Batches also carry a [`Generation`] for consumers that
/// hold on to them.
pub struct Discovery {
    shared: Arc<Shared>,
    run: fn(Request),
    last: Generation,
    active: Option<Active>,
}

impl Default for Discovery {
    fn default() -> Self {
        Self::with_runner(Request::run)
    }
}

impl Discovery {
    fn with_runner(run: fn(Request)) -> Self {
        Self {
            shared: Arc::default(),
            run,
            last: Generation(0),
            active: None,
        }
    }

    /// Cancels the active traversal and starts another. When every reader is
    /// occupied, the request waits and [`Discovery::poll`] reports `Pending`.
    /// Fails only if the system cannot create a first reader thread.
    pub fn start(&mut self, root: PathBuf, limits: Limits) -> io::Result<Generation> {
        self.stop();
        self.last.0 += 1;
        let generation = self.last;
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, batches) = sync_channel(QUEUE_BATCHES);

        let mut slot = self.shared.slot.lock().unwrap();
        if slot.idle == 0 && slot.readers < MAX_READERS {
            let shared = self.shared.clone();
            let run = self.run;
            let reader = thread::Builder::new()
                .name("vm-discovery".into())
                .spawn(move || read_requests(&shared, run));
            match reader {
                Ok(_) => slot.readers += 1,
                Err(error) if slot.readers == 0 => return Err(error),
                Err(_) => {} // An existing reader will take the request.
            }
        }
        slot.waiting = Some(Request {
            generation,
            root,
            limits,
            cancelled: cancelled.clone(),
            batches: sender,
        });
        drop(slot);
        self.shared.changed.notify_one();
        self.active = Some(Active {
            generation,
            cancelled,
            batches,
        });
        Ok(generation)
    }

    /// Cancels the active traversal and discards its undelivered batches.
    pub fn stop(&mut self) {
        self.active = None;
        self.shared.slot.lock().unwrap().waiting = None;
    }

    /// Reader threads working on a traversal, including cancelled ones that have
    /// not returned yet.
    pub fn busy_readers(&self) -> usize {
        let slot = self.shared.slot.lock().unwrap();
        slot.readers - slot.idle
    }

    /// Takes the next batch without blocking.
    pub fn poll(&mut self) -> Poll {
        let Some(active) = &self.active else {
            return Poll::Idle;
        };
        let batch = match active.batches.try_recv() {
            Ok(batch) => batch,
            Err(TryRecvError::Empty) => return Poll::Pending,
            Err(TryRecvError::Disconnected) => Batch {
                generation: active.generation,
                observations: Vec::new(),
                progress: Progress::default(),
                flushed_at: Instant::now(),
                end: Some(ScanEnd::Interrupted),
            },
        };
        if batch.end.is_some() {
            self.active = None;
        }
        Poll::Batch(batch)
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        // Readers are not joined: one may be stuck in a system call.
        self.stop();
        self.shared.slot.lock().unwrap().closed = true;
        self.shared.changed.notify_all();
    }
}

fn read_requests(shared: &Shared, run: fn(Request)) {
    let mut slot = shared.slot.lock().unwrap();
    while !slot.closed {
        if let Some(request) = slot.waiting.take() {
            drop(slot);
            // A panic must not end the thread, which would use up its place in
            // the pool. Unwinding drops the request, so its owner sees
            // `Interrupted`. Nothing else is shared with the traversal.
            let _ = catch_unwind(AssertUnwindSafe(|| run(request)));
            slot = shared.slot.lock().unwrap();
        } else {
            slot.idle += 1;
            slot = shared.changed.wait(slot).unwrap();
            slot.idle -= 1;
        }
    }
}

/// Collects observations and hands them over by count or age.
struct Batcher<E> {
    generation: Generation,
    observations: Vec<Observation>,
    since: Instant,
    emit: E,
}

impl<E: FnMut(Batch) -> bool> Batcher<E> {
    fn is_due(&self) -> bool {
        self.observations.len() >= BATCH_SIZE || self.since.elapsed() >= FLUSH_AFTER
    }

    /// Returns false when the consumer is gone.
    fn flush(&mut self, progress: &Progress, end: Option<ScanEnd>) -> bool {
        let mut observations = std::mem::take(&mut self.observations);
        observations.sort_unstable_by(|a, b| a.locator.cmp(&b.locator));
        let delivered = (self.emit)(Batch {
            generation: self.generation,
            observations,
            progress: progress.clone(),
            flushed_at: Instant::now(),
            end,
        });
        self.since = Instant::now();
        delivered
    }
}

/// Visits directories breadth first, holding one open at a time. Symlinks are
/// counted and never followed, so links cannot create cycles.
fn traverse(
    generation: Generation,
    root: &Path,
    limits: Limits,
    is_cancelled: impl Fn() -> bool,
    emit: impl FnMut(Batch) -> bool,
) {
    let mut batcher = Batcher {
        generation,
        observations: Vec::new(),
        since: Instant::now(),
        emit,
    };
    let mut progress = Progress::default();
    let mut waiting = VecDeque::from([(root.to_path_buf(), 0)]);

    while let Some((directory, depth)) = waiting.pop_front() {
        if is_cancelled() {
            return;
        }
        let entries = match open_directory(&directory) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                batcher.flush(&progress, Some(ScanEnd::RootUnavailable(error.to_string())));
                return;
            }
            Err(error) => {
                progress.record_error(&directory, &error);
                continue;
            }
        };
        progress.directories += 1;

        for entry in entries {
            if is_cancelled() {
                return;
            }
            // Reaching the limit needs an entry beyond it, so a directory of
            // exactly `max_entries` is exhausted.
            if progress.entries == limits.max_entries {
                batcher.flush(&progress, Some(ScanEnd::EntryLimit));
                return;
            }
            progress.entries += 1;
            match entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) {
                Ok((entry, kind)) if kind.is_file() => {
                    progress.files += 1;
                    batcher.observations.push(Observation {
                        locator: Locator::new(entry.path()),
                        file_key: file_key(&entry),
                    });
                }
                Ok((_, kind)) if kind.is_symlink() => progress.skipped_links += 1,
                Ok((_, kind)) if kind.is_dir() && depth == limits.max_depth => {
                    progress.depth_limited += 1;
                }
                Ok((entry, kind)) if kind.is_dir() => {
                    waiting.push_back((entry.path(), depth + 1));
                }
                Ok(_) => {} // Sockets, pipes and devices are not assets.
                Err(error) => progress.record_error(&directory, &error),
            }
            if batcher.is_due() && !batcher.flush(&progress, None) {
                return;
            }
        }
    }
    batcher.flush(&progress, Some(ScanEnd::Exhausted));
}

/// Opens a directory unless its final component is a symlink. The check and the
/// open are separate calls, so a concurrent swap can still redirect this read.
fn open_directory(path: &Path) -> io::Result<fs::ReadDir> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "this is a symbolic link, open the folder it points to",
        ));
    }
    if !kind.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "this is not a folder",
        ));
    }
    fs::read_dir(path)
}

/// Missing metadata leaves the observation usable without a key.
#[cfg(unix)]
fn file_key(entry: &fs::DirEntry) -> Option<FileKey> {
    use std::os::unix::fs::MetadataExt;
    entry.metadata().ok().map(|metadata| FileKey {
        volume: metadata.dev(),
        file: metadata.ino(),
    })
}

#[cfg(not(unix))]
fn file_key(_: &fs::DirEntry) -> Option<FileKey> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const LIMITS: Limits = Limits {
        max_entries: 10,
        max_depth: 0,
    };

    fn wait_until(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "condition not reached");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits for the next batch and returns the end it carries.
    fn outcome(discovery: &mut Discovery) -> Option<ScanEnd> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match discovery.poll() {
                Poll::Batch(batch) => return batch.end,
                Poll::Idle => panic!("no outcome"),
                Poll::Pending => {
                    assert!(Instant::now() < deadline, "discovery stalled");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    #[test]
    fn readers_stuck_in_a_system_call_stay_bounded_and_the_latest_request_wins() {
        static STUCK: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicBool = AtomicBool::new(false);
        // Ignores cancellation until released, like a blocked system call.
        fn stall(request: Request) {
            if request.root == Path::new("stuck") {
                STUCK.fetch_add(1, Ordering::SeqCst);
                wait_until(|| RELEASED.load(Ordering::SeqCst));
            }
            request.run();
        }

        let mut discovery = Discovery::with_runner(stall);
        for readers in 1..=MAX_READERS {
            discovery.start("stuck".into(), LIMITS).unwrap();
            wait_until(|| STUCK.load(Ordering::SeqCst) == readers);
        }
        let mut latest = Generation(0);
        for _ in 0..50 {
            latest = discovery.start("missing".into(), LIMITS).unwrap();
        }
        assert_eq!(discovery.shared.slot.lock().unwrap().readers, MAX_READERS);
        assert!(matches!(discovery.poll(), Poll::Pending));

        RELEASED.store(true, Ordering::SeqCst);
        wait_until(|| discovery.shared.slot.lock().unwrap().waiting.is_none());
        loop {
            match discovery.poll() {
                Poll::Pending => thread::sleep(Duration::from_millis(1)),
                Poll::Batch(batch) => {
                    assert_eq!(batch.generation, latest);
                    assert!(matches!(batch.end, Some(ScanEnd::RootUnavailable(_))));
                    break;
                }
                Poll::Idle => panic!("the latest request was lost"),
            }
        }
    }

    #[test]
    fn a_full_queue_pauses_the_traversal_until_the_consumer_reads() {
        static SENT: AtomicUsize = AtomicUsize::new(0);
        // One batch per entry, counted once the queue has accepted it.
        fn send_each(request: Request) {
            for _ in 0..QUEUE_BATCHES * 3 {
                let sent = traverse_one(&request);
                if !sent {
                    return;
                }
                SENT.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn traverse_one(request: &Request) -> bool {
            let mut delivered = false;
            traverse(
                request.generation,
                &request.root,
                request.limits,
                || false,
                |mut batch| {
                    batch.end = None;
                    delivered = request.batches.send(batch).is_ok();
                    delivered
                },
            );
            delivered
        }

        let mut discovery = Discovery::with_runner(send_each);
        discovery.start("missing".into(), LIMITS).unwrap();
        wait_until(|| SENT.load(Ordering::SeqCst) == QUEUE_BATCHES);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(SENT.load(Ordering::SeqCst), QUEUE_BATCHES);

        assert!(matches!(discovery.poll(), Poll::Batch(_)));
        wait_until(|| SENT.load(Ordering::SeqCst) == QUEUE_BATCHES + 1);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(SENT.load(Ordering::SeqCst), QUEUE_BATCHES + 1);
    }

    #[test]
    fn readers_exit_after_their_owner_is_dropped() {
        let mut discovery = Discovery::default();
        discovery.start("missing".into(), LIMITS).unwrap();
        let shared = Arc::downgrade(&discovery.shared);
        drop(discovery);
        wait_until(|| shared.strong_count() == 0);
    }

    #[test]
    fn a_stopped_reader_becomes_available_again() {
        let mut discovery = Discovery::default();
        discovery.start("missing".into(), LIMITS).unwrap();
        discovery.stop();
        wait_until(|| discovery.busy_readers() == 0);
        discovery.start("missing".into(), LIMITS).unwrap();
        assert_eq!(discovery.shared.slot.lock().unwrap().readers, 1);
    }

    #[test]
    fn a_reader_that_vanishes_is_reported_as_interrupted() {
        let mut discovery = Discovery::with_runner(drop);
        discovery.start("any".into(), LIMITS).unwrap();
        assert_eq!(outcome(&mut discovery), Some(ScanEnd::Interrupted));
        assert!(matches!(discovery.poll(), Poll::Idle));
    }

    #[test]
    fn panicking_traversals_are_interrupted_and_do_not_use_up_the_readers() {
        fn fail(request: Request) {
            assert!(request.root != Path::new("panic"), "expected by this test");
            request.run();
        }
        let mut discovery = Discovery::with_runner(fail);
        for _ in 0..=MAX_READERS {
            discovery.start("panic".into(), LIMITS).unwrap();
            assert_eq!(outcome(&mut discovery), Some(ScanEnd::Interrupted));
        }
        discovery.start("missing".into(), LIMITS).unwrap();
        assert!(matches!(
            outcome(&mut discovery),
            Some(ScanEnd::RootUnavailable(_))
        ));
        wait_until(|| discovery.busy_readers() == 0);
    }

    #[test]
    fn traversal_checks_cancellation_before_every_entry() {
        let checks = std::cell::Cell::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for allowed in 0..4 {
            checks.set(0);
            traverse(
                Generation(1),
                root,
                LIMITS,
                || checks.replace(checks.get() + 1) == allowed,
                |_| panic!("a cancelled traversal delivers nothing"),
            );
            assert_eq!(checks.get(), allowed + 1);
        }
    }
}
