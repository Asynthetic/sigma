//! Previews on disk, so that a known folder does not have to be decoded again.
//!
//! Losing any of it, at any moment, only costs time. An entry counts only if its
//! checksum holds and it names the very path, file revision and representation
//! that were asked for. Everything else is a miss: damage, an older format,
//! someone else's file, a folder that cannot be read.
//!
//! There are two kinds of files, both in one folder:
//!
//! - An *overview* entry has the size of the image and its previews of up to
//!   [`OVERVIEW_SIDE`] pixels. One read is enough to show a file.
//! - A *large* entry has one preview of up to [`LARGEST_SIDE`] pixels.
//!
//! A new revision of a file replaces the entries of the previous one. Entries
//! are written by one thread to a temporary name and then renamed, so readers
//! in this or another process see all of an entry or nothing.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    geometry::Turn,
    identity::Fingerprint,
    previews::{Source, TIERS},
};

/// Longest side of the largest preview in an overview entry. Decoding a photo at
/// this size takes as long as at the smallest one.
pub const OVERVIEW_SIDE: u32 = 128;
/// Longest side of the largest preview that is stored at all.
pub const LARGEST_SIDE: u32 = 512;

/// Changes with the layout of an entry.
const FORMAT: u32 = 2;
const MAGIC: [u8; 8] = *b"VMPREV\r\n";
/// Files with longer paths are not stored.
const MAX_PATH: usize = 4096;
/// Everything in an entry except its path and pixels fits into this.
const MAX_HEADER: usize = 512;
const MAX_ENTRY: usize = (LARGEST_SIDE * LARGEST_SIDE * 4) as usize + MAX_PATH + MAX_HEADER;
/// What a file occupies is a multiple of this on common filesystems.
const BLOCK: u64 = 4096;

const ENTRY: &str = ".preview";
const PARTIAL: &str = ".partial";
/// A temporary file of this age was left behind by a process that ended.
const ABANDONED: Duration = Duration::from_secs(60 * 60);
/// The time of last use is written at most this often.
const USED_AGAIN: Duration = Duration::from_secs(60 * 60);
/// After a failure, such as a full disk, nothing is written for this long.
const PAUSE: Duration = Duration::from_secs(60);
/// Some volumes record times in steps of two seconds.
const TIMESTAMP_STEP: Duration = Duration::from_secs(3);
/// What is read at the start and at the end of a file, see [`sample`].
const SAMPLE: u64 = 64 << 10;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Size of all entries. Passed by what every process writes between two
    /// looks at the folder, at most a sixteenth of this each.
    pub bytes: u64,
    /// The part that large entries may take, so that looking at some files
    /// closely does not cost the overview of many.
    pub large_bytes: u64,
    /// Pixels waiting to be written. Whatever does not fit is not stored.
    pub queued_bytes: u64,
    /// Free space that others need more. With less, nothing is written, and entries
    /// make room once a minute until there is enough again or none are left.
    pub reserved_bytes: u64,
    /// Free space on the disk of a folder, if the system says.
    pub available: fn(&Path) -> Option<u64>,
}

/// What a cache takes on the disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub entries: usize,
    pub bytes: u64,
}

/// Tight rows, top first, of 8-bit blue, green, red and straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Picture {
    /// Copies pixels like those of a picture, turned.
    pub fn turned(width: u32, height: u32, bgra: &[u8], turn: Turn) -> Self {
        /// Side of the squares that are copied at a time. Following whole columns
        /// would miss the processor's cache with every pixel.
        const BLOCK: usize = 32;
        let (across, down) = (width as usize, height as usize);
        let (width, height) = turn.sides((width, height));
        let from = bgra.as_chunks::<4>().0;
        assert_eq!(from.len(), across * down);
        let mut bgra = match turn {
            Turn::None => bgra.to_vec(),
            Turn::Half => from.iter().rev().copied().flatten().collect(),
            Turn::Right | Turn::Left => vec![0; bgra.len()],
        };
        if turn.is_sideways() {
            let to = bgra.as_chunks_mut::<4>().0;
            for top in (0..down).step_by(BLOCK) {
                for left in (0..across).step_by(BLOCK) {
                    for y in top..(top + BLOCK).min(down) {
                        let end = (left + BLOCK).min(across);
                        for (x, pixel) in (left..).zip(&from[y * across + left..y * across + end]) {
                            let place = match turn {
                                Turn::Right => x * down + (down - 1 - y),
                                _ => (across - 1 - x) * down + y,
                            };
                            to[place] = *pixel;
                        }
                    }
                }
            }
        }
        Self {
            width,
            height,
            bgra,
        }
    }

    /// A copy with the longest side at most `side`, each pixel the average of
    /// those it replaces. Transparent ones do not count for the color.
    pub fn reduced(&self, side: u32) -> Self {
        let longest = self.width.max(self.height);
        if longest <= side {
            return self.clone();
        }
        let scaled = |length: u32| {
            let (length, longest) = (u64::from(length) * u64::from(side), u64::from(longest));
            ((length + longest / 2) / longest).max(1) as usize
        };
        let (from_width, from_height) = (self.width as usize, self.height as usize);
        let (width, height) = (scaled(self.width), scaled(self.height));
        let mut bgra = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let rows = y * from_height / height..(y + 1) * from_height / height;
            for x in 0..width {
                let columns = x * from_width / width..(x + 1) * from_width / width;
                let (mut color, mut alpha) = ([0_u64; 3], 0_u64);
                for row in rows.clone() {
                    let row = row * from_width;
                    let pixels = &self.bgra[(row + columns.start) * 4..(row + columns.end) * 4];
                    for pixel in pixels.as_chunks::<4>().0 {
                        let weight = u64::from(pixel[3]);
                        alpha += weight;
                        for (sum, &value) in color.iter_mut().zip(pixel) {
                            *sum += u64::from(value) * weight;
                        }
                    }
                }
                let count = (rows.len() * columns.len()) as u64;
                let average = |sum| ((sum + alpha / 2) / alpha.max(1)) as u8;
                bgra.extend(color.map(average));
                bgra.push(((alpha + count / 2) / count) as u8);
            }
        }
        Self {
            width: width as u32,
            height: height as u32,
            bgra,
        }
    }
}

/// Totals since the cache was opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub hits: u64,
    pub misses: u64,
    pub written: u64,
    pub written_bytes: u64,
    /// Not stored because too much was waiting, or writing had failed.
    pub dropped: u64,
    pub evicted: u64,
}

/// What was known before a file was read, for [`Cache::store`].
#[derive(Clone, Copy, Debug)]
pub struct Before {
    at: SystemTime,
    content: Option<u64>,
}

impl Before {
    /// `fingerprint` is the one that the file is expected to have.
    pub fn now(path: &Path, fingerprint: Option<Fingerprint>) -> Self {
        Self {
            at: SystemTime::now(),
            content: fingerprint.and_then(|fingerprint| sample(path, &fingerprint)),
        }
    }
}

/// Tells contents apart where time stamps cannot. FAT and exFAT have no time of
/// the last change that programs cannot set, and macOS reports the modification
/// time instead. So the start and the end of the file are compared as well, which
/// is where cameras and editors store the rotation. Elsewhere this is zero, or
/// costs a short read of files that were never touched. None if it cannot be read.
fn sample(path: &Path, fingerprint: &Fingerprint) -> Option<u64> {
    // The volumes in question count in steps of at least 10 ms.
    let is_coarse = fingerprint.modified_ns % 10_000_000 == 0;
    if fingerprint.changed_ns != fingerprint.modified_ns || !is_coarse {
        return Some(0);
    }
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    (&mut file).take(SAMPLE).read_to_end(&mut bytes).ok()?;
    if fingerprint.size > SAMPLE {
        let start = fingerprint.size.saturating_sub(SAMPLE).max(SAMPLE);
        file.seek(SeekFrom::Start(start)).ok()?;
        file.take(SAMPLE).read_to_end(&mut bytes).ok()?;
    }
    Some(checksum(3, &bytes))
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    written: AtomicU64,
    written_bytes: AtomicU64,
    dropped: AtomicU64,
    evicted: AtomicU64,
    /// Pixels that wait to be written.
    queued: AtomicU64,
}

enum Message {
    Store(Box<Path>, Source, u64, u32, Picture),
    Clear(Sender<io::Result<Usage>>),
    #[cfg(test)]
    Flush(Sender<()>),
}

/// Reads block and may happen on any thread. Writes are only queued.
pub struct Cache {
    store: Option<(Store, Sender<Message>)>,
    limits: Limits,
    counters: Arc<Counters>,
}

impl Cache {
    /// Uses `folder`, which is created with the first entry. `representation`
    /// stands for everything that decides the pixels made from a file: decoder,
    /// color conversion and orientation. Entries of another one are misses.
    pub fn open(folder: PathBuf, representation: u32, limits: Limits) -> Self {
        let counters = Arc::<Counters>::default();
        let store = Store {
            folder,
            representation,
        };
        let (sender, messages) = channel();
        let writer = Writer {
            store: store.clone(),
            limits,
            counters: counters.clone(),
            bytes: None,
            unseen: 0,
            paused: None,
        };
        // It ends with the sender, after what is still queued. A process that
        // exits earlier leaves at most one partial file.
        let thread = thread::Builder::new().name("preview cache".into());
        let running = thread.spawn(move || writer.run(messages)).is_ok();
        Self {
            store: running.then_some((store, sender)),
            limits,
            counters,
        }
    }

    /// Never has or stores anything.
    pub fn disabled() -> Self {
        Self {
            store: None,
            limits: Limits {
                bytes: 0,
                large_bytes: 0,
                queued_bytes: 0,
                reserved_bytes: 0,
                available: |_| None,
            },
            counters: Arc::default(),
        }
    }

    /// What an earlier look at this revision of a file found out, with its
    /// smallest preview of at least `side` pixels, or else the largest.
    pub fn overview(
        &self,
        path: &Path,
        fingerprint: Fingerprint,
        side: u32,
    ) -> Option<(Source, Picture)> {
        self.look_up(path, fingerprint, OVERVIEW_SIDE, side)
    }

    /// The preview of this revision of a file for a tier.
    pub fn picture(&self, path: &Path, fingerprint: Fingerprint, side: u32) -> Option<Picture> {
        let found = self.look_up(path, fingerprint, side.max(OVERVIEW_SIDE), side);
        found.map(|(_, picture)| picture)
    }

    /// Whether there is an overview entry for this revision of a file.
    pub fn has_overview(&self, path: &Path, fingerprint: Fingerprint, before: Before) -> bool {
        let store = self.store.as_ref().map(|(store, _)| store);
        store.zip(before.content).is_some_and(|(store, content)| {
            let found = store.read(path, fingerprint, content, OVERVIEW_SIDE, 0);
            found.is_some()
        })
    }

    fn look_up(
        &self,
        path: &Path,
        fingerprint: Fingerprint,
        entry: u32,
        side: u32,
    ) -> Option<(Source, Picture)> {
        let (store, _) = self.store.as_ref()?;
        // Reading the entry first would not help: it is named by path alone.
        let found = sample(path, &fingerprint)
            .and_then(|content| store.read(path, fingerprint, content, entry, side));
        match found {
            Some(_) => self.counters.hits.fetch_add(1, Relaxed),
            None => self.counters.misses.fetch_add(1, Relaxed),
        };
        found
    }

    /// Queues a preview made for the tier `side`, which must be from
    /// [`OVERVIEW_SIDE`] to [`LARGEST_SIDE`]. Smaller ones are made from it.
    ///
    /// `before` was made before the file was opened. A file that had only just
    /// changed is not stored: it could change again without a new time stamp,
    /// and the entry would then be wrong for good.
    pub fn store(
        &self,
        path: &Path,
        source: &Source,
        side: u32,
        picture: &Picture,
        before: Before,
    ) {
        debug_assert!((OVERVIEW_SIDE..=LARGEST_SIDE).contains(&side));
        let (Some((_, sender)), Some(content)) = (&self.store, before.content) else {
            return;
        };
        let bytes = picture.bgra.len() as u64;
        let queued = &self.counters.queued;
        let room = |queued| Some(queued + bytes).filter(|&sum| sum <= self.limits.queued_bytes);
        if !is_settled(&source.fingerprint, before.at)
            || path.as_os_str().len() > MAX_PATH
            || picture.width.max(picture.height) > side
        {
            return;
        }
        if queued.try_update(Relaxed, Relaxed, room).is_err() {
            self.counters.dropped.fetch_add(1, Relaxed);
            return;
        }
        if sender
            .send(Message::Store(
                path.into(),
                *source,
                content,
                side,
                picture.clone(),
            ))
            .is_err()
        {
            queued.fetch_sub(bytes, Relaxed);
        }
    }

    pub fn stats(&self) -> Stats {
        let counters = &self.counters;
        Stats {
            hits: counters.hits.load(Relaxed),
            misses: counters.misses.load(Relaxed),
            written: counters.written.load(Relaxed),
            written_bytes: counters.written_bytes.load(Relaxed),
            dropped: counters.dropped.load(Relaxed),
            evicted: counters.evicted.load(Relaxed),
        }
    }

    /// Looks at the folder, so never call it on the main thread. Includes what other
    /// processes have stored.
    pub fn usage(&self) -> io::Result<Usage> {
        let Some((store, _)) = &self.store else {
            return Ok(Usage::default());
        };
        let mut usage = Usage::default();
        for file in store.files()? {
            usage.entries += 1;
            usage.bytes += file.bytes;
        }
        Ok(usage)
    }

    /// Removes all entries, also those of other processes and what is still queued,
    /// and says what that was. Blocks. Files with other names stay. Whatever is
    /// decoded afterwards is stored again.
    pub fn clear(&self) -> io::Result<Usage> {
        let Some((_, sender)) = &self.store else {
            return Err(io::Error::other("it is turned off"));
        };
        let (done, wait) = channel();
        let stopped = || io::Error::other("the cache has stopped");
        sender.send(Message::Clear(done)).map_err(|_| stopped())?;
        wait.recv().map_err(|_| stopped())?
    }

    /// Waits until everything queued so far is stored.
    #[cfg(test)]
    fn flush(&self) {
        let (done, wait) = channel();
        if let Some((_, sender)) = &self.store {
            sender.send(Message::Flush(done)).unwrap();
            wait.recv().unwrap();
        }
    }
}

/// Where previews are kept for this user, if the environment says.
pub fn default_folder() -> Option<PathBuf> {
    const APP: &str = "com.asynthetic.visual-manager.native";
    let absolute = |name: &str| {
        let path = PathBuf::from(std::env::var_os(name)?);
        path.is_absolute().then_some(path)
    };
    let caches = match cfg!(target_os = "macos") {
        true => absolute("HOME")?.join("Library/Caches"),
        false => absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?,
    };
    Some(caches.join(APP).join("previews"))
}

/// Whether a later change is certain to give the file a new time stamp.
fn is_settled(fingerprint: &Fingerprint, began: SystemTime) -> bool {
    let nanoseconds = |time: SystemTime| {
        let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        since.as_nanos() as i128
    };
    let (now, old) = (nanoseconds(began), nanoseconds(began - TIMESTAMP_STEP));
    // Anyone can set the modification time, so one in the future proves nothing.
    fingerprint.changed_ns < old && !(old..=now).contains(&fingerprint.modified_ns)
}

/// The folder and what counts as current in it.
#[derive(Clone)]
struct Store {
    folder: PathBuf,
    representation: u32,
}

impl Store {
    /// `entry` is the longest side that the entry was made for.
    fn path(&self, path: &Path, entry: u32) -> PathBuf {
        let bytes = path.as_os_str().as_encoded_bytes();
        let (a, b) = (checksum(1, bytes), checksum(2, bytes));
        self.folder.join(format!("{a:016x}{b:016x}-{entry}{ENTRY}"))
    }

    fn read(
        &self,
        path: &Path,
        fingerprint: Fingerprint,
        content: u64,
        entry: u32,
        side: u32,
    ) -> Option<(Source, Picture)> {
        let name = self.path(path, entry);
        // Opening a pipe would block, and a link leads out of the folder.
        let metadata = fs::symlink_metadata(&name).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_ENTRY as u64 {
            return None;
        }
        let file = File::open(name).ok()?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
        let limit = MAX_ENTRY as u64 + 1;
        (&file).take(limit).read_to_end(&mut bytes).ok()?;
        let representation = (self.representation, content);
        let found = decode(&bytes, representation, path, fingerprint, side)?;
        let used = last_used(&metadata);
        if used.elapsed().is_ok_and(|age| age > USED_AGAIN) {
            // Only decides what is evicted first.
            let _ = file.set_modified(SystemTime::now());
        }
        Some(found)
    }

    /// Whether the folder is one of our own rather than a link to another.
    fn is_usable(&self) -> bool {
        fs::symlink_metadata(&self.folder).is_ok_and(|metadata| metadata.is_dir())
    }

    fn create(&self) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.folder)?;
        match self.is_usable() {
            true => Ok(()),
            false => Err(io::ErrorKind::NotADirectory.into()),
        }
    }

    /// The files in the folder that belong to the cache. None if there is no folder.
    fn files(&self) -> io::Result<Vec<Stored>> {
        let entries = match fs::symlink_metadata(&self.folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
            // A link leads to a folder of someone else.
            Ok(metadata) if !metadata.is_dir() => return Err(io::ErrorKind::NotADirectory.into()),
            Ok(_) => fs::read_dir(&self.folder)?,
        };
        let mut files = Vec::new();
        for file in entries {
            let file = file?;
            let Some(kind) = Kind::of(&file.file_name()) else {
                continue;
            };
            // Does not follow links. Another process may have removed it.
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            if metadata.is_file() {
                files.push(Stored {
                    used: last_used(&metadata),
                    bytes: occupied(metadata.len()),
                    kind,
                    name: file.file_name(),
                });
            }
        }
        Ok(files)
    }

    /// Makes an entry visible under its name at once and completely. An error
    /// concerns the folder. False if only this name cannot be used.
    fn publish(&self, name: &Path, bytes: &[u8]) -> io::Result<bool> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let partial = self.folder.join(format!(
            "{}-{}-{}{PARTIAL}",
            std::process::id(),
            since.unwrap_or_default().as_nanos(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&partial)?;
        // Not flushed to the disk. If the machine stops, the checksum tells.
        let written = file.write_all(bytes);
        drop(file);
        let published = written.is_ok() && fs::rename(&partial, name).is_ok();
        if !published {
            let _ = fs::remove_file(&partial);
        }
        written.map(|()| published)
    }
}

struct Stored {
    used: SystemTime,
    bytes: u64,
    kind: Kind,
    name: OsString,
}

struct Writer {
    store: Store,
    limits: Limits,
    counters: Arc<Counters>,
    /// Size of all entries, once the folder has been looked at.
    bytes: Option<u64>,
    /// What was written since. Another process may have written as much.
    unseen: u64,
    paused: Option<Instant>,
}

impl Writer {
    fn run(mut self, messages: Receiver<Message>) {
        for message in messages {
            match message {
                Message::Store(path, source, content, side, picture) => {
                    let bytes = picture.bgra.len() as u64;
                    if self.paused.is_some_and(|since| since.elapsed() < PAUSE) {
                        self.counters.dropped.fetch_add(1, Relaxed);
                    } else {
                        let stored = self.store(&path, &source, content, side, picture);
                        self.paused = stored.is_err().then(Instant::now);
                    }
                    self.counters.queued.fetch_sub(bytes, Relaxed);
                }
                Message::Clear(done) => drop(done.send(self.clear())),
                #[cfg(test)]
                Message::Flush(done) => drop(done.send(())),
            }
        }
    }

    fn store(
        &mut self,
        path: &Path,
        source: &Source,
        content: u64,
        side: u32,
        picture: Picture,
    ) -> io::Result<()> {
        if self.bytes.is_none() || !self.store.is_usable() {
            self.store.create()?;
            self.clean()?;
        }
        if self
            .free()
            .is_some_and(|free| free < self.limits.reserved_bytes)
        {
            // Some filesystems report the space of removed files much later, so
            // only the pause after an error keeps this from removing all of them.
            self.clean()?;
            return Err(io::ErrorKind::StorageFull.into());
        }
        if side > OVERVIEW_SIDE {
            self.write(path, side, source, content, std::slice::from_ref(&picture))?;
            let fingerprint = source.fingerprint;
            let store = &self.store;
            let known = store.read(path, fingerprint, content, OVERVIEW_SIDE, 0);
            if known.is_some() {
                return Ok(());
            }
        }
        let mut pictures = vec![picture.reduced(OVERVIEW_SIDE)];
        for side in TIERS.into_iter().filter(|&side| side < OVERVIEW_SIDE).rev() {
            let last = pictures.last().expect("not empty");
            if last.width.max(last.height) > side {
                pictures.push(last.reduced(side));
            }
        }
        self.write(path, OVERVIEW_SIDE, source, content, &pictures)
    }

    fn write(
        &mut self,
        path: &Path,
        entry: u32,
        source: &Source,
        content: u64,
        pictures: &[Picture],
    ) -> io::Result<()> {
        let representation = (self.store.representation, content);
        let bytes = encode(representation, path, source, pictures);
        if !self.store.publish(&self.store.path(path, entry), &bytes)? {
            self.counters.dropped.fetch_add(1, Relaxed);
            return Ok(());
        }
        let size = occupied(bytes.len() as u64);
        self.counters.written.fetch_add(1, Relaxed);
        self.counters.written_bytes.fetch_add(size, Relaxed);
        self.unseen += size;
        let bytes = self.bytes.unwrap_or(0) + self.unseen;
        if self.unseen > self.limits.bytes / 16 || bytes > self.limits.bytes {
            self.clean()?;
        }
        Ok(())
    }

    /// Removes what was left behind and, over the limits, what was not used for
    /// longest. Counts what remains. Fails if that is still too much.
    fn clean(&mut self) -> io::Result<()> {
        let (partial, mut entries): (Vec<_>, Vec<_>) =
            (self.store.files()?.into_iter()).partition(|file| file.kind == Kind::Partial);
        for file in partial {
            if file.used.elapsed().is_ok_and(|age| age > ABANDONED) {
                let _ = fs::remove_file(self.store.folder.join(file.name));
            }
        }
        entries.sort_unstable_by_key(|entry| entry.used);
        let sum = |large: bool| {
            let counted = (entries.iter()).filter(|entry| !large || entry.kind == Kind::Large);
            counted.map(|entry| entry.bytes).sum::<u64>()
        };
        let (mut all, mut large) = (sum(false), sum(true));
        // Some room to spare avoids doing this for every entry.
        let enough = |bytes, limit| if bytes > limit { limit / 8 * 7 } else { limit };
        let enough_large = enough(large, self.limits.large_bytes);
        // Nor may they take what is reserved for others.
        let left = |free: u64| {
            all.saturating_add(free)
                .saturating_sub(self.limits.reserved_bytes)
        };
        let limit = self.free().map_or(u64::MAX, left).min(self.limits.bytes);
        let enough_all = enough(all, limit);
        let mut kept = Vec::new();
        for entry in entries {
            if entry.kind == Kind::Large && large > enough_large && self.evict(&entry.name) {
                large -= entry.bytes;
                all -= entry.bytes;
            } else {
                kept.push(entry);
            }
        }
        for entry in kept {
            if all <= enough_all {
                break;
            }
            if self.evict(&entry.name) {
                all -= entry.bytes;
            }
        }
        (self.bytes, self.unseen) = (Some(all), 0);
        match all <= self.limits.bytes {
            true => Ok(()),
            false => Err(io::ErrorKind::StorageFull.into()),
        }
    }

    fn free(&self) -> Option<u64> {
        (self.limits.available)(&self.store.folder)
    }

    fn clear(&mut self) -> io::Result<Usage> {
        let (mut removed, mut failure) = (Usage::default(), None);
        for file in self.store.files()? {
            match fs::remove_file(self.store.folder.join(file.name)) {
                Ok(()) => {
                    removed.entries += 1;
                    removed.bytes += file.bytes;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => failure = Some(error),
            }
        }
        // The next entry looks at the folder again, and may be written at once.
        (self.bytes, self.paused) = (None, None);
        failure.map_or(Ok(removed), Err)
    }

    /// Whether the entry is gone. A single one may be locked by the user.
    fn evict(&self, name: &OsStr) -> bool {
        match fs::remove_file(self.store.folder.join(name)) {
            Ok(()) => {
                self.counters.evicted.fetch_add(1, Relaxed);
                true
            }
            // Another process may have been faster.
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }
}

/// The files that may be removed. Nothing else in the folder is touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Overview,
    Large,
    Partial,
}

impl Kind {
    fn of(name: &OsStr) -> Option<Self> {
        let name = name.to_str()?;
        if let Some(name) = name.strip_suffix(PARTIAL) {
            let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            return (name.split('-').count() == 3 && name.split('-').all(number))
                .then_some(Self::Partial);
        }
        let (hash, side) = name.strip_suffix(ENTRY)?.split_once('-')?;
        let digit = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if hash.len() != 32 || !hash.bytes().all(digit) {
            return None;
        }
        let side = TIERS.into_iter().find(|tier| tier.to_string() == side)?;
        match side {
            OVERVIEW_SIDE => Some(Self::Overview),
            _ => (OVERVIEW_SIDE..=LARGEST_SIDE)
                .contains(&side)
                .then_some(Self::Large),
        }
    }
}

/// A time in the future comes from a clock that was wrong, and says nothing.
fn last_used(metadata: &fs::Metadata) -> SystemTime {
    let soon = SystemTime::now() + Duration::from_secs(60);
    let used = metadata.modified().ok().filter(|&used| used < soon);
    used.unwrap_or(UNIX_EPOCH)
}

fn occupied(bytes: u64) -> u64 {
    bytes.next_multiple_of(BLOCK)
}

/// Whatever has to match for an entry to be used, in the order of its bytes. The
/// volume number is left out, because it changes when a disk is mounted again.
/// The representation comes with what [`sample`] says about the file.
fn identity(
    (representation, content): (u32, u64),
    path: &Path,
    fingerprint: &Fingerprint,
) -> Vec<u8> {
    let path = path.as_os_str().as_encoded_bytes();
    let mut bytes = Vec::with_capacity(MAX_HEADER + path.len());
    bytes.extend(MAGIC);
    bytes.extend(FORMAT.to_le_bytes());
    // The estimates in an entry are made for these.
    bytes.extend(TIERS.iter().flat_map(|side| side.to_le_bytes()));
    bytes.extend(representation.to_le_bytes());
    bytes.extend(content.to_le_bytes());
    bytes.extend(fingerprint.file.to_le_bytes());
    bytes.extend(fingerprint.size.to_le_bytes());
    bytes.extend(fingerprint.modified_ns.to_le_bytes());
    bytes.extend(fingerprint.changed_ns.to_le_bytes());
    bytes.extend((path.len() as u32).to_le_bytes());
    bytes.extend(path);
    bytes
}

/// Identity, source, number of pictures, the size of each and whether it has
/// transparency, their pixels, and a checksum of all that. `pictures` are ordered
/// from large to small.
fn encode(
    representation: (u32, u64),
    path: &Path,
    source: &Source,
    pictures: &[Picture],
) -> Vec<u8> {
    let mut bytes = identity(representation, path, &source.fingerprint);
    bytes.extend(source.width.to_le_bytes());
    bytes.extend(source.height.to_le_bytes());
    bytes.extend(source.decode_mib.iter().flat_map(|mib| mib.to_le_bytes()));
    bytes.push(pictures.len() as u8);
    let opaque = |picture: &Picture| picture.bgra.iter().skip(3).step_by(4).all(|&a| a == 255);
    let opaque: Vec<_> = pictures.iter().map(opaque).collect();
    for (picture, &opaque) in pictures.iter().zip(&opaque) {
        bytes.extend(picture.width.to_le_bytes());
        bytes.extend(picture.height.to_le_bytes());
        bytes.push(u8::from(opaque));
    }
    for (picture, opaque) in pictures.iter().zip(opaque) {
        match opaque {
            true => {
                bytes.reserve(picture.bgra.len() / 4 * 3 + 8);
                for pixel in picture.bgra.as_chunks::<4>().0 {
                    bytes.extend_from_slice(&pixel[..3]);
                }
            }
            false => bytes.extend(&picture.bgra),
        }
    }
    let sum = checksum(0, &bytes);
    bytes.extend(sum.to_le_bytes());
    bytes
}

/// Reads an entry if it is intact and made for this file, with its smallest
/// picture of at least `side` pixels, or else the largest.
fn decode(
    bytes: &[u8],
    representation: (u32, u64),
    path: &Path,
    fingerprint: Fingerprint,
    side: u32,
) -> Option<(Source, Picture)> {
    let (bytes, sum) = bytes.split_last_chunk()?;
    let mut rest = Bytes(bytes.strip_prefix(&*identity(representation, path, &fingerprint))?);
    if checksum(0, bytes) != u64::from_le_bytes(*sum) {
        return None;
    }
    let mut source = Source {
        width: rest.number()?,
        height: rest.number()?,
        fingerprint,
        decode_mib: [0; TIERS.len()],
    };
    if source.width == 0 || source.height == 0 {
        return None;
    }
    for mib in &mut source.decode_mib {
        *mib = u16::from_le_bytes(rest.take()?);
    }
    let [count] = rest.take()?;
    let mut sizes = Vec::with_capacity(count.into());
    for _ in 0..count {
        let (width, height, [opaque]) = (rest.number()?, rest.number()?, rest.take()?);
        if !(1..=LARGEST_SIDE).contains(&width) || !(1..=LARGEST_SIDE).contains(&height) {
            return None;
        }
        sizes.push((width, height, opaque != 0));
    }
    let enough = |&(width, height, _): &(u32, u32, bool)| width.max(height) >= side;
    let chosen = sizes.iter().rposition(enough).unwrap_or(0);
    let mut found = None;
    for (index, (width, height, opaque)) in sizes.into_iter().enumerate() {
        let count = (width * height) as usize;
        let (pixels, after) = rest
            .0
            .split_at_checked(count * if opaque { 3 } else { 4 })?;
        rest = Bytes(after);
        if index == chosen {
            let bgra = match opaque {
                true => {
                    let mut bgra = vec![255; count * 4];
                    let to = bgra.as_chunks_mut::<4>().0.iter_mut();
                    for (to, from) in to.zip(pixels.as_chunks::<3>().0) {
                        to[..3].copy_from_slice(from);
                    }
                    bgra
                }
                false => pixels.to_vec(),
            };
            found = Some(Picture {
                width,
                height,
                bgra,
            });
        }
    }
    found
        .filter(|_| rest.0.is_empty())
        .map(|found| (source, found))
}

struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (first, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*first)
    }

    fn number(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
}

/// Detects damage, and names files, but does not resist anyone who wants two
/// inputs to agree. A path that shares its name with another is told apart by
/// the path inside the entry. Must not change without [`FORMAT`].
fn checksum(seed: u64, bytes: &[u8]) -> u64 {
    const FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |sum: u64, word: u64| {
        let sum = (sum ^ word).wrapping_mul(FACTOR);
        sum ^ sum >> 29
    };
    // Four sums at a time keep the processor busy.
    let mut lanes = [seed, seed + 1, seed + 2, seed + 3].map(|lane| mix(FACTOR, lane));
    let (words, rest) = bytes.as_chunks::<8>();
    let (blocks, words) = words.as_chunks::<4>();
    for block in blocks {
        for (lane, word) in lanes.iter_mut().zip(block) {
            *lane = mix(*lane, u64::from_le_bytes(*word));
        }
    }
    let mut sum = lanes.into_iter().fold(bytes.len() as u64, mix);
    for word in words {
        sum = mix(sum, u64::from_le_bytes(*word));
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    mix(mix(sum, u64::from_le_bytes(last)), seed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        bytes: 64 << 20,
        large_bytes: 32 << 20,
        queued_bytes: 64 << 20,
        reserved_bytes: 0,
        available: |_| None,
    };

    /// A directory removed on drop, with a cache in it.
    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let name = format!(
                "vm-cache-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn folder(&self) -> PathBuf {
            self.0.join("previews")
        }

        fn open(&self) -> Cache {
            Cache::open(self.folder(), 1, LIMITS)
        }

        fn names(&self) -> Vec<String> {
            let files = fs::read_dir(self.folder()).into_iter().flatten().flatten();
            let mut names: Vec<_> = files
                .map(|file| file.file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn bytes(&self) -> u64 {
            let files = fs::read_dir(self.folder()).unwrap().flatten();
            files
                .map(|file| occupied(file.metadata().unwrap().len()))
                .sum()
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fingerprint(file: u64) -> Fingerprint {
        Fingerprint {
            volume: 1,
            file,
            size: 5_000_000,
            modified_ns: 1_700_000_000_123_456_789,
            changed_ns: 1_700_000_001_123_456_789,
        }
    }

    /// For files that do not exist and whose time stamps suffice.
    fn before(at: SystemTime) -> Before {
        let content = Some(0);
        Before { at, content }
    }

    fn source(file: u64) -> Source {
        Source {
            width: 6000,
            height: 4000,
            fingerprint: fingerprint(file),
            decode_mib: [3; TIERS.len()],
        }
    }

    /// Pixels that differ between seeds.
    fn picture(side: u32, seed: u64) -> Picture {
        let (width, height) = (side, side * 2 / 3);
        let mut state = seed;
        let mut next = || {
            state = checksum(state, &seed.to_le_bytes());
            state.to_le_bytes()
        };
        let pixels = (0..width * height).flat_map(|_| {
            let [b, g, r, ..] = next();
            [b, g, r, 255]
        });
        Picture {
            width,
            height,
            bgra: pixels.collect(),
        }
    }

    fn put(cache: &Cache, path: &str, file: u64, side: u32) -> Picture {
        let picture = picture(side, file);
        let (path, now) = (Path::new(path), before(SystemTime::now()));
        cache.store(path, &source(file), side, &picture, now);
        cache.flush();
        picture
    }

    #[test]
    fn one_large_preview_also_provides_the_overview() {
        let directory = Directory::new();
        let cache = directory.open();
        let path = Path::new("/a.jpg");
        assert_eq!(cache.overview(path, fingerprint(1), 64), None);
        assert!(!directory.folder().exists(), "nothing stored yet");
        let large = put(&cache, "/a.jpg", 1, 512);
        assert_eq!(cache.picture(path, fingerprint(1), 512), Some(large));
        assert_eq!(cache.picture(path, fingerprint(1), 256), None);
        for side in [16, 32, 64, 128] {
            let (found, picture) = cache.overview(path, fingerprint(1), side).unwrap();
            assert_eq!(found, source(1));
            assert_eq!(picture.width, side);
            assert_eq!(picture.bgra.len() as u32, side * picture.height * 4);
            assert_eq!(cache.picture(path, fingerprint(1), side), Some(picture));
        }
        // Sharper than anything stored: the best there is.
        let (_, best) = cache.overview(path, fingerprint(1), 1024).unwrap();
        assert_eq!(best.width, 128);
        assert_eq!(directory.names().len(), 2);

        // Available to the next session, but not written again.
        let next = directory.open();
        assert!(next.has_overview(path, fingerprint(1), before(UNIX_EPOCH)));
        put(&next, "/a.jpg", 1, 256);
        assert_eq!(next.stats().written, 1);
        assert_eq!(directory.names().len(), 3);
        assert!(directory.names().iter().all(|name| name.len() < 48));
    }

    #[test]
    fn small_and_transparent_images_keep_their_pixels() {
        let directory = Directory::new();
        let cache = directory.open();
        let small = Picture {
            width: 20,
            height: 3,
            bgra: (0..240).map(|value| value as u8).collect(),
        };
        let (path, now) = (Path::new("/icon.png"), before(SystemTime::now()));
        cache.store(path, &source(1), 128, &small, now);
        cache.flush();
        for side in [32, 64, 128] {
            let found = cache.overview(path, fingerprint(1), side).unwrap().1;
            assert_eq!(found, small, "at {side}");
        }
        let smallest = cache.overview(path, fingerprint(1), 16).unwrap().1;
        assert_eq!((smallest.width, smallest.height), (16, 2));
    }

    #[test]
    fn every_part_of_the_key_matters_except_the_volume() {
        let directory = Directory::new();
        let cache = directory.open();
        put(&cache, "/a/b.jpg", 1, 256);
        let path = Path::new("/a/b.jpg");
        let same = fingerprint(1);
        let hit = |cache: &Cache, path: &Path, fingerprint| {
            let overview = cache.overview(path, fingerprint, 64).is_some();
            assert_eq!(overview, cache.picture(path, fingerprint, 256).is_some());
            overview
        };
        assert!(hit(&cache, path, same));
        assert!(hit(&cache, path, Fingerprint { volume: 9, ..same }));
        for other in [
            Fingerprint { file: 2, ..same },
            Fingerprint { size: 1, ..same },
            Fingerprint {
                modified_ns: same.modified_ns + 1,
                ..same
            },
            Fingerprint {
                changed_ns: same.changed_ns + 1,
                ..same
            },
        ] {
            assert!(!hit(&cache, path, other), "{other:?}");
        }
        for other in ["/a/B.jpg", "/a/b.jpg ", "/a//b.jpg", "b.jpg"] {
            assert!(!hit(&cache, Path::new(other), same), "{other}");
        }
        assert!(cache.picture(path, same, 512).is_none(), "another tier");
        let newer = Cache::open(directory.folder(), 2, LIMITS);
        assert!(!hit(&newer, path, same), "another decoder");
        // It replaces the entries, which the older decoder then misses.
        put(&newer, "/a/b.jpg", 1, 256);
        assert!(hit(&newer, path, same) && !hit(&cache, path, same));
        assert_eq!(directory.names().len(), 2);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn names_that_are_not_text_are_told_apart() {
        use std::os::unix::ffi::OsStrExt;
        let directory = Directory::new();
        let cache = directory.open();
        let names =
            [&b"/\xff.jpg"[..], b"/\xfe.jpg"].map(|name| Path::new(OsStr::from_bytes(name)));
        cache.store(
            names[0],
            &source(1),
            128,
            &picture(128, 1),
            before(SystemTime::now()),
        );
        cache.flush();
        assert!(cache.overview(names[0], fingerprint(1), 64).is_some());
        assert!(cache.overview(names[1], fingerprint(1), 64).is_none());
    }

    #[test]
    fn a_new_revision_replaces_the_previous_one() {
        let directory = Directory::new();
        let cache = directory.open();
        put(&cache, "/a.jpg", 1, 512);
        let names = directory.names();
        let new = put(&cache, "/a.jpg", 2, 512);
        assert_eq!(directory.names(), names);
        let path = Path::new("/a.jpg");
        assert_eq!(cache.picture(path, fingerprint(2), 512), Some(new));
        assert!(cache.overview(path, fingerprint(1), 16).is_none());
        assert!(cache.overview(path, fingerprint(2), 16).is_some());
    }

    #[test]
    fn damage_of_any_kind_is_a_miss_and_repaired_by_the_next_store() {
        let directory = Directory::new();
        let cache = directory.open();
        let tiny = Picture {
            width: 3,
            height: 2,
            bgra: (0..24).collect(),
        };
        let (path, now) = (Path::new("/a.jpg"), before(SystemTime::now()));
        cache.store(path, &source(1), 128, &tiny, now);
        cache.flush();
        let file = directory.folder().join(&directory.names()[0]);
        let intact = fs::read(&file).unwrap();
        let found = || cache.overview(path, fingerprint(1), 64);
        assert!(found().is_some());
        for index in 0..intact.len() {
            for bit in [0, 7] {
                let mut bytes = intact.clone();
                bytes[index] ^= 1 << bit;
                fs::write(&file, bytes).unwrap();
                assert_eq!(found(), None, "bit {bit} of byte {index}");
            }
            fs::write(&file, &intact[..index]).unwrap();
            assert_eq!(found(), None, "cut at {index}");
        }
        let longer = [&intact[..], &[0]].concat();
        let huge = vec![0; MAX_ENTRY + 1];
        for bytes in [longer, huge, vec![0; intact.len()]] {
            fs::write(&file, bytes).unwrap();
            assert_eq!(found(), None);
        }
        cache.store(path, &source(1), 128, &tiny, now);
        cache.flush();
        assert_eq!(found().unwrap().1, tiny);
    }

    /// A checksum that holds does not make sizes plausible.
    #[test]
    fn contradictory_sizes_are_a_miss() {
        let (path, tiny) = (Path::new("/a"), picture(6, 1));
        for (width, height) in [(6, 5), (0, 0), (u32::MAX, u32::MAX), (513, 1), (1, 24)] {
            let wrong = Picture {
                width,
                height,
                ..tiny.clone()
            };
            let bytes = encode((1, 0), path, &source(1), &[wrong]);
            let found = decode(&bytes, (1, 0), path, fingerprint(1), 16);
            assert_eq!(
                found.is_some(),
                (width, height) == (1, 24),
                "{width} x {height}"
            );
        }
        let none = encode((1, 0), path, &source(1), &[]);
        assert!(decode(&none, (1, 0), path, fingerprint(1), 16).is_none());
    }

    #[test]
    fn files_that_have_just_changed_are_not_stored() {
        let directory = Directory::new();
        let cache = directory.open();
        let now = SystemTime::now();
        let at = |seconds: i128| {
            let now = now.duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128;
            now + seconds * 1_000_000_000
        };
        let mut file = 0;
        let mut stored = |modified_ns, changed_ns| {
            file += 1;
            let fingerprint = Fingerprint {
                modified_ns,
                changed_ns,
                ..fingerprint(file)
            };
            let source = Source {
                fingerprint,
                ..source(file)
            };
            let path = Path::new("/a.jpg");
            cache.store(path, &source, 128, &picture(128, 1), before(now));
            cache.flush();
            cache.has_overview(path, fingerprint, before(UNIX_EPOCH))
        };
        assert!(stored(at(-10), at(-10)));
        assert!(!stored(at(-1), at(-1)));
        assert!(!stored(at(-10), at(-1)), "copied or renamed just now");
        assert!(!stored(at(-1), at(-10)));
        assert!(!stored(at(100), at(100)), "a clock that is ahead");
        assert!(stored(at(1_000_000), at(-10)), "set by hand");
    }

    #[test]
    fn the_least_recently_used_entries_go_first_and_large_ones_have_their_own_limit() {
        let directory = Directory::new();
        let limits = Limits {
            bytes: 4 << 20,
            large_bytes: 2 << 20,
            queued_bytes: 64 << 20,
            ..LIMITS
        };
        let cache = Cache::open(directory.folder(), 1, limits);
        let old = SystemTime::now() - Duration::from_secs(90_000);
        let path = |index: u64| PathBuf::from(format!("/{index}.jpg"));
        // Later ones are newer, but all were last used yesterday.
        let add = |index, side| {
            let path = path(index);
            put(&cache, path.to_str().unwrap(), index, side);
            for entry in [128, 512] {
                let name = cache.store.as_ref().unwrap().0.path(&path, entry);
                // The large entry may be gone already.
                if let Ok(file) = File::open(name) {
                    let age = Duration::from_secs(index);
                    file.set_modified(old + age).unwrap();
                }
            }
        };
        for index in 0..40 {
            add(index, 512);
            // Someone keeps looking at the first one.
            assert!(
                cache
                    .overview(Path::new("/0.jpg"), fingerprint(0), 16)
                    .is_some()
            );
            assert!(directory.bytes() <= limits.bytes);
        }
        let large = |index| cache.picture(&path(index), fingerprint(index), 512);
        assert!(large(39).is_some() && large(1).is_none());
        let kept = (0..40).filter(|&index| {
            cache.has_overview(&path(index), fingerprint(index), before(UNIX_EPOCH))
        });
        assert_eq!(kept.count(), 40, "large ones made room");

        // Many small ones push out the oldest.
        for index in 40..200 {
            add(index, 128);
            assert!(
                cache
                    .overview(Path::new("/0.jpg"), fingerprint(0), 16)
                    .is_some()
            );
            assert!(directory.bytes() <= limits.bytes);
        }
        assert!(!cache.has_overview(&path(50), fingerprint(50), before(UNIX_EPOCH)));
        assert!(cache.has_overview(&path(199), fingerprint(199), before(UNIX_EPOCH)));
        assert!(cache.stats().evicted > 100);
    }

    #[test]
    fn clearing_removes_every_entry_and_nothing_else() {
        let directory = Directory::new();
        let cache = directory.open();
        assert_eq!(cache.usage().unwrap(), Usage::default());
        assert_eq!(cache.clear().unwrap(), Usage::default(), "no folder yet");
        for file in 0..5 {
            put(&cache, &format!("/{file}.jpg"), file, 512);
        }
        let other = directory.open();
        put(&other, "/other.jpg", 9, 128);
        // Something of another process that is being written, and other files.
        fs::write(directory.folder().join("1-2-3.partial"), [1; 100]).unwrap();
        let victim = directory.0.join("victim.jpg");
        fs::write(&victim, "a photo").unwrap();
        fs::write(directory.folder().join("notes.txt"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            &victim,
            directory.folder().join(format!("{:032x}-128.preview", 1)),
        )
        .unwrap();
        let usage = cache.usage().unwrap();
        assert_eq!(usage.entries, 12);
        // Waits for what is queued.
        let now = before(SystemTime::now());
        cache.store(Path::new("/q.jpg"), &source(7), 128, &picture(128, 7), now);
        let removed = cache.clear().unwrap();
        assert_eq!(removed.entries, 13);
        assert!(removed.bytes > usage.bytes);
        assert_eq!(cache.usage().unwrap(), Usage::default());
        assert!(directory.names().contains(&"notes.txt".into()));
        assert_eq!(fs::read(&victim).unwrap(), b"a photo");
        assert!(
            cache
                .overview(Path::new("/0.jpg"), fingerprint(0), 16)
                .is_none()
        );
        // And it goes on.
        put(&cache, "/0.jpg", 0, 128);
        assert_eq!(cache.usage().unwrap().entries, 1);
        assert!(Cache::disabled().clear().is_err());
    }

    #[test]
    fn a_disk_that_is_nearly_full_gets_its_space_back() {
        static FREE: AtomicU64 = AtomicU64::new(u64::MAX);
        let limits = Limits {
            reserved_bytes: 10 << 20,
            available: |_| Some(FREE.load(Relaxed)),
            ..LIMITS
        };
        let directory = Directory::new();
        let open = || Cache::open(directory.folder(), 1, limits);
        let cache = open();
        for file in 0..8 {
            put(&cache, &format!("/{file}.jpg"), file, 512);
        }
        let before = cache.usage().unwrap();
        assert_eq!(before.entries, 16);

        // One MiB is missing. The entries make room for it, and nothing is added.
        FREE.store(9 << 20, Relaxed);
        put(&cache, "/8.jpg", 8, 512);
        let after = cache.usage().unwrap();
        assert!(after.bytes <= before.bytes - (1 << 20), "{after:?}");
        assert!(after.entries > 0);
        // Not again for each one, because the space may be reported late.
        put(&cache, "/9.jpg", 9, 512);
        assert_eq!(cache.usage().unwrap(), after);
        assert_eq!(cache.stats().written, 16);

        // Even without entries there would not be enough.
        FREE.store(0, Relaxed);
        put(&open(), "/9.jpg", 9, 512);
        assert_eq!(cache.usage().unwrap().entries, 0);
        FREE.store(11 << 20, Relaxed);
        put(&open(), "/9.jpg", 9, 512);
        assert_eq!(cache.usage().unwrap().entries, 2);
    }

    /// `unshare -rm sh -c 'mount -t tmpfs -o size=4m none /mnt && TMPDIR=/mnt cargo
    /// test --lib full_disk -- --ignored'`
    #[test]
    #[ignore = "needs TMPDIR on a disk of 4 MiB"]
    fn a_full_disk_costs_only_the_entries() {
        let directory = Directory::new();
        let cache = directory.open();
        for file in 0..12 {
            put(&cache, &format!("/{file}.jpg"), file, 512);
        }
        let stats = cache.stats();
        assert!(stats.written > 0 && stats.dropped > 0, "{stats:?}");
        assert!(directory.names().iter().all(|name| name.ends_with(ENTRY)));
        let found = (0..12).filter(|&file| {
            let path = format!("/{file}.jpg");
            let found = cache.picture(Path::new(&path), fingerprint(file), 512);
            found.is_some_and(|found| found == picture(512, file))
        });
        assert!(found.count() >= 2);
    }

    #[test]
    fn a_smaller_limit_applies_to_what_is_already_there() {
        let directory = Directory::new();
        let cache = directory.open();
        for index in 0..60 {
            put(&cache, &format!("/{index}"), index, 128);
        }
        let limits = Limits {
            bytes: 1 << 20,
            ..LIMITS
        };
        assert!(directory.bytes() > limits.bytes);
        put(&Cache::open(directory.folder(), 1, limits), "/new", 99, 128);
        assert!(directory.bytes() <= limits.bytes);
    }

    #[test]
    #[cfg(unix)]
    fn only_its_own_files_are_removed_and_links_are_never_followed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = Directory::new();
        let outside = directory.0.join("precious");
        fs::write(&outside, vec![1; 3 << 20]).unwrap();
        let ancient = |path: &Path| {
            let file = File::open(path).unwrap();
            file.set_modified(UNIX_EPOCH).unwrap();
        };
        ancient(&outside);
        put(&directory.open(), "/a.jpg", 1, 512);
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(directory.folder()), 0o700);
        let folder = directory.folder();
        assert!(
            directory
                .names()
                .iter()
                .all(|name| mode(folder.join(name)) == 0o600)
        );

        let hash = "0123456789abcdef0123456789abcdef";
        let foreign = [
            "notes.txt".into(),
            format!("{hash}-128.preview.bak"),
            format!("{hash}-100.preview"),
            format!("{hash}-1024.preview"),
            format!("{}-128.preview", "ABCDEF01".repeat(4)),
            "download.partial".into(),
            "1-2-x.partial".into(),
        ];
        for name in &foreign {
            fs::write(folder.join(name), vec![0; 1 << 20]).unwrap();
            ancient(&folder.join(name));
        }
        symlink(&outside, folder.join(format!("{hash}-128.preview"))).unwrap();
        symlink(&outside, folder.join("1-2-3.partial")).unwrap();
        fs::create_dir(folder.join(format!("{hash}-512.preview"))).unwrap();
        fs::write(folder.join("4-5-6.partial"), "left behind").unwrap();
        ancient(&folder.join("4-5-6.partial"));
        fs::write(folder.join("7-8-9.partial"), "being written").unwrap();

        // An entry whose name is taken by a link is a miss, and is replaced.
        let victim = "/linked.jpg";
        let cache = Cache::open(
            folder.clone(),
            1,
            Limits {
                bytes: 256 << 10,
                ..LIMITS
            },
        );
        let name = cache.store.as_ref().unwrap().0.path(Path::new(victim), 128);
        symlink(&outside, &name).unwrap();
        assert!(
            cache
                .overview(Path::new(victim), fingerprint(7), 16)
                .is_none()
        );
        put(&cache, victim, 7, 128);
        assert!(
            cache
                .overview(Path::new(victim), fingerprint(7), 16)
                .is_some()
        );
        for index in 10..40 {
            put(&cache, &format!("/{index}"), index, 128);
        }

        assert_eq!(fs::read(&outside).unwrap(), vec![1; 3 << 20]);
        let names = directory.names();
        assert!(foreign.iter().all(|name| names.contains(name)));
        assert!(names.contains(&"1-2-3.partial".into()));
        assert!(!names.contains(&"4-5-6.partial".into()));
        assert!(names.contains(&"7-8-9.partial".into()));
        assert!(names.contains(&format!("{hash}-128.preview")));
        assert!(names.contains(&format!("{hash}-512.preview")));
        let ours = |name: &&String| name.ends_with(ENTRY) && !name.starts_with(hash);
        assert!(names.iter().filter(ours).count() < 12, "{names:?}");
    }

    #[test]
    #[cfg(unix)]
    fn a_folder_that_cannot_be_used_costs_nothing_but_the_entries() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let path = Path::new("/a.jpg");
        // The folder is a link to another one.
        let directory = Directory::new();
        let elsewhere = directory.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, directory.folder()).unwrap();
        let cache = directory.open();
        put(&cache, "/a.jpg", 1, 512);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // After a failure it does not try again for a while.
        put(&cache, "/a.jpg", 1, 512);
        assert_eq!((cache.stats().written, cache.stats().dropped), (0, 1));

        // A file is in its place.
        let directory = Directory::new();
        fs::write(directory.folder(), "mine").unwrap();
        let cache = directory.open();
        put(&cache, "/a.jpg", 1, 128);
        assert!(cache.overview(path, fingerprint(1), 16).is_none());
        assert_eq!(fs::read(directory.folder()).unwrap(), b"mine");

        // It can be read but not written.
        let directory = Directory::new();
        put(&directory.open(), "/a.jpg", 1, 128);
        let allow = |mode| {
            let permissions = fs::Permissions::from_mode(mode);
            fs::set_permissions(directory.folder(), permissions).unwrap();
        };
        allow(0o500);
        let cache = directory.open();
        put(&cache, "/b.jpg", 2, 128);
        let stored = cache.stats().written;
        assert!(cache.overview(path, fingerprint(1), 16).is_some());
        allow(0o000);
        assert!(stored > 0 || cache.overview(path, fingerprint(1), 16).is_none());
        allow(0o700);

        // It disappears while in use, and comes back with the next entry.
        let cache = directory.open();
        put(&cache, "/a.jpg", 1, 128);
        fs::remove_dir_all(directory.folder()).unwrap();
        assert!(cache.overview(path, fingerprint(1), 16).is_none());
        put(&cache, "/a.jpg", 1, 128);
        assert!(cache.overview(path, fingerprint(1), 16).is_some());

        let none = Cache::disabled();
        none.store(
            path,
            &source(1),
            128,
            &picture(128, 1),
            before(SystemTime::now()),
        );
        assert!(none.overview(path, fingerprint(1), 16).is_none());
        assert_eq!(none.stats(), Stats::default());
    }

    #[test]
    fn what_waits_to_be_written_is_bounded() {
        let directory = Directory::new();
        let limits = Limits {
            queued_bytes: 100 << 10,
            ..LIMITS
        };
        let cache = Cache::open(directory.folder(), 1, limits);
        for index in 0..200 {
            let path = PathBuf::from(format!("/{index}"));
            let picture = picture(128, index);
            cache.store(
                &path,
                &source(index),
                128,
                &picture,
                before(SystemTime::now()),
            );
            assert!(cache.counters.queued.load(Relaxed) <= limits.queued_bytes);
        }
        cache.flush();
        let stats = cache.stats();
        assert_eq!(stats.written + stats.dropped, 200);
        assert!(stats.written > 0);
        assert_eq!(cache.counters.queued.load(Relaxed), 0);
        put(&cache, "/too-large", 1, 512);
        assert_eq!(cache.stats().dropped, stats.dropped + 1);
    }

    /// Reads and writes the same few files with changing revisions, and evicts
    /// all the time. Whatever is found must be what was stored.
    fn disturb(folder: &Path, seed: u64) -> u64 {
        let limits = Limits {
            bytes: 600 << 10,
            large_bytes: 300 << 10,
            ..LIMITS
        };
        let cache = Cache::open(folder.into(), 1, limits);
        for step in 0..400 {
            let random = checksum(seed, &u64::to_le_bytes(step));
            let path = PathBuf::from(format!("/{}.jpg", random % 7));
            // The revision determines the pixels.
            let file = (random >> 8) % 3;
            let side = [128, 256][(random >> 16) as usize % 2];
            if random >> 24 & 1 == 0 {
                let picture = picture(side, file);
                cache.store(
                    &path,
                    &source(file),
                    side,
                    &picture,
                    before(SystemTime::now()),
                );
            } else if let Some(found) = cache.picture(&path, fingerprint(file), side) {
                // An overview may have been made from either size.
                let made = [side, 256].map(|side| picture(side, file).reduced(found.width));
                assert!(made.contains(&found));
            }
        }
        cache.flush();
        cache.stats().hits
    }

    #[test]
    fn several_processes_and_threads_share_a_folder() {
        const NAME: &str = "cache::tests::several_processes_and_threads_share_a_folder";
        const FOLDER: &str = "VISUAL_MANAGER_TEST_CACHE";
        if let Some(folder) = std::env::var_os(FOLDER) {
            disturb(Path::new(&folder), u64::from(std::process::id()));
            return;
        }
        let directory = Directory::new();
        let folder = directory.folder();
        let mut processes: Vec<_> = (0..2)
            .map(|_| {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command.args(["--exact", NAME]).env(FOLDER, &folder);
                command.stdout(std::process::Stdio::null()).spawn().unwrap()
            })
            .collect();
        let hits: u64 = thread::scope(|scope| {
            let folder = &folder;
            let threads: Vec<_> = (0..3)
                .map(|seed| scope.spawn(move || disturb(folder, seed)))
                .collect();
            let results = threads.into_iter().map(|thread| thread.join().unwrap());
            results.sum()
        });
        for process in &mut processes {
            assert!(process.wait().unwrap().success());
        }
        assert!(hits > 0);
        assert!(directory.names().iter().all(|name| name.ends_with(ENTRY)));
        // Each may add a sixteenth before it looks at the folder again.
        assert!(directory.bytes() <= (600 << 10) + 5 * ((600 << 10) / 16 + (256 << 10)));
    }

    #[test]
    fn reducing_averages_colors_by_their_opacity() {
        let picture = Picture {
            width: 4,
            height: 2,
            bgra: [
                [0, 0, 0, 255],
                [100, 50, 10, 255],
                [200, 0, 0, 255],
                [9, 9, 9, 0],
                [0, 0, 0, 255],
                [100, 50, 10, 255],
                [200, 0, 0, 255],
                [9, 9, 9, 0],
            ]
            .concat(),
        };
        let half = picture.reduced(2);
        assert_eq!((half.width, half.height), (2, 1));
        assert_eq!(half.bgra, [50, 25, 5, 255, 200, 0, 0, 128]);
        for (turn, corner) in Turn::ALL.into_iter().zip([0, 2, 7, 5]) {
            // The sizes cross the edges of the squares that are copied at once.
            let (width, height) = (70_u32, 41_u32);
            let pixel = |x: u32, y: u32| [x as u8, y as u8, 7, 255];
            let bgra = (0..height).flat_map(|y| (0..width).flat_map(move |x| pixel(x, y)));
            let bgra: Vec<_> = bgra.collect();
            let turned = Picture::turned(width, height, &bgra, turn);
            let first = &turned.bgra[..4];
            let expected = match corner {
                0 => pixel(0, 0),
                2 => pixel(0, height - 1),
                7 => pixel(width - 1, height - 1),
                _ => pixel(width - 1, 0),
            };
            assert_eq!(first, expected, "upper left after {turn:?}");
            assert_eq!((turned.width, turned.height), turn.sides((width, height)));
            let back = turn.until(Turn::None);
            let again = Picture::turned(turned.width, turned.height, &turned.bgra, back);
            assert_eq!(again.bgra, bgra);
        }
        assert_eq!(picture.reduced(4), picture);
        assert_eq!(picture.reduced(1).bgra.len(), 4);
        // The proportions stay, and no side becomes zero.
        let strip = Picture {
            width: 500,
            height: 2,
            bgra: vec![7; 4000],
        };
        let reduced = strip.reduced(16);
        assert_eq!((reduced.width, reduced.height), (16, 1));
        assert!(reduced.bgra.iter().all(|&value| value == 7));
    }

    /// A card from a camera: whoever writes the file can also set every time
    /// stamp it has.
    #[test]
    fn a_file_without_a_time_of_change_is_told_apart_by_its_content() {
        let directory = Directory::new();
        let cache = directory.open();
        let path = directory.0.join("photo.jpg");
        for size in [100_usize, 100_000, 1_000_000] {
            let coarse = 1_700_000_000_020_000_000;
            let fingerprint = Fingerprint {
                size: size as u64,
                modified_ns: coarse,
                changed_ns: coarse,
                ..fingerprint(1)
            };
            let source = Source {
                fingerprint,
                ..source(1)
            };
            let mut content = vec![1; size];
            fs::write(&path, &content).unwrap();
            let known = Before::now(&path, Some(fingerprint));
            cache.store(&path, &source, 128, &picture(128, 1), known);
            cache.flush();
            assert!(cache.overview(&path, fingerprint, 128).is_some());
            for at in [20, size - 20] {
                content[at] = 6;
                fs::write(&path, &content).unwrap();
                assert!(
                    cache.overview(&path, fingerprint, 128).is_none(),
                    "{size} {at}"
                );
                content[at] = 1;
            }
            fs::write(&path, &content).unwrap();
            assert!(cache.overview(&path, fingerprint, 128).is_some());
            fs::remove_file(&path).unwrap();
            assert!(cache.overview(&path, fingerprint, 128).is_none());
        }
        // Elsewhere the file is not read.
        assert_eq!(sample(&path, &fingerprint(1)), Some(0));
    }

    /// The clock was a year ahead in one session, then was corrected.
    #[test]
    fn entries_from_a_wrong_clock_go_first() {
        let directory = Directory::new();
        let limits = Limits {
            bytes: 1 << 20,
            large_bytes: 512 << 10,
            ..LIMITS
        };
        let path = |index| format!("/{index}.jpg");
        let cache = Cache::open(directory.folder(), 1, limits);
        for index in 0..14 {
            put(&cache, &path(index), index, 128);
        }
        cache.flush();
        let ahead = SystemTime::now() + Duration::from_secs(365 * 24 * 3600);
        for file in fs::read_dir(directory.folder()).unwrap().flatten() {
            File::open(file.path())
                .unwrap()
                .set_modified(ahead)
                .unwrap();
        }
        let cache = Cache::open(directory.folder(), 1, limits);
        for index in 100..300 {
            put(&cache, &path(index), index, 128);
        }
        cache.flush();
        let has = |&index: &u64| {
            let path = path(index);
            cache.has_overview(Path::new(&path), fingerprint(index), before(UNIX_EPOCH))
        };
        assert_eq!((0..14).filter(has).count(), 0);
        assert!(has(&299));
    }

    #[test]
    fn an_image_without_pixels_is_a_miss() {
        for (width, height) in [(0, 0), (0, 5), (5, 0)] {
            let (path, fingerprint) = (Path::new("/a"), fingerprint(1));
            let source = Source {
                width,
                height,
                ..source(1)
            };
            let bytes = encode((1, 0), path, &source, &[picture(16, 1)]);
            assert!(decode(&bytes, (1, 0), path, fingerprint, 16).is_none());
        }
    }

    /// A directory has the name of one entry, and another entry is locked.
    #[test]
    fn a_name_that_cannot_be_used_does_not_stop_the_others() {
        let directory = Directory::new();
        let limits = Limits {
            bytes: 1 << 20,
            ..LIMITS
        };
        let cache = Cache::open(directory.folder(), 1, limits);
        let path = |index| format!("/{index}.jpg");
        put(&cache, &path(0), 0, 128);
        cache.flush();
        let name = |index| {
            let path = path(index);
            cache.store.as_ref().unwrap().0.path(Path::new(&path), 128)
        };
        File::open(name(0))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        fs::create_dir(name(1)).unwrap();
        #[cfg(target_os = "macos")]
        let flag = |flag| {
            let mut command = std::process::Command::new("chflags");
            assert!(command.arg(flag).arg(name(0)).status().unwrap().success());
        };
        #[cfg(target_os = "macos")]
        flag("uchg");
        for index in 1..60 {
            put(&cache, &path(index), index, 128);
        }
        cache.flush();
        #[cfg(target_os = "macos")]
        flag("nouchg");
        assert_eq!(cache.stats().dropped, 1);
        assert!(cache.stats().evicted > 0);
    }
}
