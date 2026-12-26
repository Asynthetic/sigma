//! Decides which previews to load, at which resolution, and which to keep.
//!
//! Each frame states its [`Demand`]. Everything else follows from the latest
//! one, including which jobs come next, so a request that no longer matters
//! disappears by itself. The caller runs each [`Job`] on another thread and reports its
//! [`Outcome`]. Nothing here blocks, reads files or knows what a preview is.
//!
//! Five identities stay apart:
//!
//! - [`Subject`]: what is shown, on any number of objects. Either an asset, or an
//!   asset [`Shown`] in one of the ways that it can be turned.
//! - [`Fingerprint`]: the revision of its file that something was read from.
//! - [`JobId`]: one attempt to read it.
//! - Subject, fingerprint and tier: one preview held in memory.
//! - Whatever the UI toolkit names the texture it uploads for that preview.
//!
//! Three separate limits bound memory: previews held, estimated working memory
//! of running decoders, and bytes handed to the GPU in one frame.

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    hash::Hash,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    cache::{LARGEST_SIDE, OVERVIEW_SIDE},
    geometry::Turn,
    identity::{AssetId, Fingerprint},
};

/// Longest side in pixels of a preview at each tier. Doubling keeps the decoded
/// size within twice the size on screen. The first ones are for overviews of
/// thousands of images. Images above the last tier are shown magnified when
/// zoomed in further.
pub const TIERS: [u32; 9] = [16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
const TOP: usize = TIERS.len() - 1;

/// One dispatch in this many takes whatever has waited longest instead of what
/// is most important, so that nothing on screen waits forever.
const FAIR_SHARE: u64 = 8;
/// How many of the next jobs are ranked at a time. Ranking looks at everything
/// that is wanted, which would be too slow for every single job.
const SHORTLIST: usize = 64;
/// What an upload costs beyond its pixels, as if it had this many more bytes.
/// Without it, thousands of tiny images would all go to the GPU in one frame.
const UPLOAD_OVERHEAD: u64 = 16 << 10;
/// The most files that one thread probes or loads in a row. Their results reach
/// the main thread together. While it draws every frame it may look at results
/// only once per frame, and one per thread would then take seconds for thousands
/// of files.
const BATCH: usize = 32;
/// How long a batch should take. It ends early if its jobs turn out to be slower.
pub const BATCH_TIME: Duration = Duration::from_millis(4);
/// Estimated memory of the files in a batch, unless it is a single one. Larger
/// previews take longer to read, so there is less to gain from sharing.
const BATCH_BYTES: u64 = 8 << 20;
/// Attempts at a file that is unavailable or keeps changing.
const ATTEMPTS: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Pixels of previews in memory.
    pub held_bytes: u64,
    /// Estimated working memory of running decoders. A job that needs more than
    /// this on its own runs alone.
    pub working_bytes: u64,
    /// How long a job may run before others stop waiting for a large one that
    /// needs its memory. It may be stuck on a volume that does not answer.
    pub patience: Duration,
    /// Threads that run jobs whose results are wanted.
    pub jobs: usize,
    /// Threads in total, including those with only cancelled jobs that have not
    /// returned. A read from an unreachable volume can hold one for minutes.
    pub threads: usize,
    /// Pixels handed to the GPU in one frame. A larger preview goes alone.
    pub upload_bytes: u64,
    /// Previews that the UI toolkit keeps on the GPU after they leave the screen.
    pub parked_bytes: u64,
}

/// What a preview is of.
pub trait Subject: Copy + Debug + Eq + Hash + Ord {
    /// Whether making the preview takes another copy of its pixels.
    fn is_copied(self) -> bool;
}

impl Subject for AssetId {
    fn is_copied(self) -> bool {
        false
    }
}

/// An asset the way that some of its objects show it. Each way has previews of its
/// own, because the canvas cannot turn what it paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Shown {
    pub asset: AssetId,
    pub turn: Turn,
}

impl Shown {
    /// The other ways to show the same asset.
    pub fn others(self) -> impl Iterator<Item = Self> {
        let turns = Turn::ALL.into_iter().filter(move |&turn| turn != self.turn);
        turns.map(move |turn| Self { turn, ..self })
    }
}

impl Subject for Shown {
    fn is_copied(self) -> bool {
        self.turn != Turn::None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Demand<K = AssetId> {
    pub asset: K,
    /// Longest side on screen in physical pixels.
    pub pixels: f64,
    /// Screen distance from where the user is looking.
    pub distance: f64,
    pub selected: bool,
    /// False for something that is only likely to come into view.
    pub visible: bool,
}

/// What a probe learned about a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub width: u32,
    pub height: u32,
    pub fingerprint: Fingerprint,
    /// Estimated MiB of working memory to decode at each tier, rounded up.
    pub decode_mib: [u16; TIERS.len()],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Cannot be read at the moment.
    Unavailable,
    /// Changed during every attempt to read it.
    Changing,
    Unsupported,
    Corrupt,
    TooLarge,
    /// The decoder panicked.
    Crashed,
}

#[derive(Debug)]
pub enum Outcome<T> {
    Probed(Source),
    /// A probe that found what an earlier session stored about this revision of
    /// the file, with the stored preview that suits [`Job::side`] best. `side` is
    /// the tier of that preview.
    Found {
        source: Source,
        side: u32,
        bytes: u64,
        preview: T,
    },
    /// A probe found the revision named by [`Job::source`].
    Unchanged,
    /// Nothing usable was stored, so the file itself has to be decoded.
    Missing,
    Decoded {
        fingerprint: Fingerprint,
        bytes: u64,
        preview: T,
    },
    Failed(Failure),
    Cancelled,
    /// Not begun, because others of its batch took long.
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Probe,
    /// Read a stored preview of this tier. Cheap compared to decoding.
    Load(u32),
    /// Decode with the longest side at most this many pixels.
    Decode(u32),
}

#[derive(Clone, Debug)]
pub struct Job<K = AssetId> {
    pub id: JobId,
    pub asset: K,
    pub work: Work,
    /// Longest side of the tier that is wanted.
    pub side: u32,
    /// What is known about the file so far.
    pub source: Option<Source>,
    /// Set when the result is no longer wanted.
    pub cancelled: Arc<AtomicBool>,
}

/// Totals since the start, of jobs when they return, and the state at this moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub probes: u64,
    /// Probes answered by what was stored on disk.
    pub found: u64,
    /// Attempts to read a stored preview, and those that had to decode instead.
    pub loads: u64,
    pub missing: u64,
    pub decodes: u64,
    pub cancelled: u64,
    /// Results discarded because the file or the folder had changed.
    pub stale: u64,
    pub failed: u64,
    pub evicted: u64,
    /// Demands of visible assets that found the wanted tier in memory, and all.
    pub hits: u64,
    pub lookups: u64,
    /// Demands for an asset that another object had already asked for.
    pub shared: u64,
    pub held: usize,
    pub held_bytes: u64,
    /// The most that was ever held.
    pub peak_bytes: u64,
    pub working_bytes: u64,
    pub running: usize,
    /// Cancelled jobs that have not returned.
    pub abandoned: usize,
    /// Assets on screen that still need work, including what is running.
    pub waiting: usize,
}

struct Held<T> {
    tier: usize,
    fingerprint: Fingerprint,
    bytes: u64,
    preview: T,
    /// The last frame that showed it.
    painted: u64,
    /// Whether the GPU is expected to have it.
    uploaded: bool,
}

/// Demand for one asset, merged from all of its objects.
#[derive(Clone, Copy, Default)]
struct Want {
    frame: u64,
    /// Number of the dispatch that came first after the asset was wanted.
    since: u64,
    pixels: f64,
    distance: f64,
    selected: bool,
    visible: bool,
    /// The tier to hold, unless the budget has no room for it.
    tier: Option<usize>,
}

struct Entry<T> {
    source: Option<Source>,
    /// Files are checked again when this falls behind the current check.
    checked: u64,
    failure: Option<Failure>,
    attempts: u8,
    job: Option<JobId>,
    want: Want,
    /// One bit for each tier that is probably on disk for this revision.
    stored: u16,
    held: Vec<Held<T>>,
}

impl<T> Entry<T> {
    fn new() -> Self {
        Self {
            source: None,
            checked: 0,
            failure: None,
            attempts: 0,
            job: None,
            want: Want::default(),
            stored: 0,
            held: Vec::new(),
        }
    }

    /// The highest tier that differs from the one below it.
    fn top(&self) -> usize {
        let side = self.source.map_or(u32::MAX, |s| s.width.max(s.height));
        tier_for(side.into())
    }

    /// Bytes of a preview, or the most it can take when the size is unknown.
    fn bytes(&self, tier: usize) -> u64 {
        let side = u64::from(TIERS[tier]);
        let Some(source) = &self.source else {
            return side * side * 4;
        };
        let (width, height) = (u64::from(source.width), u64::from(source.height));
        let longest = width.max(height).max(1);
        let scaled = |length: u64| match side < longest {
            true => (length * side).div_ceil(longest).max(1),
            false => length,
        };
        scaled(width) * scaled(height) * 4
    }

    fn current(&self, held: &Held<T>) -> bool {
        self.source
            .is_none_or(|source| source.fingerprint == held.fingerprint)
    }

    fn has(&self, tier: usize) -> bool {
        let same = |held: &Held<T>| held.tier == tier && self.current(held);
        self.held.iter().any(same)
    }

    /// The work this asset needs next.
    fn next(&self, check: u64) -> Option<Work> {
        let tier = self.want.tier?;
        if self.job.is_some() {
            return None;
        }
        if self.checked < check || (self.source.is_none() && self.failure.is_none()) {
            return Some(Work::Probe);
        }
        if self.failure.is_some() || self.has(tier) {
            return None;
        }
        Some(match self.stored & bit(tier) {
            0 => Work::Decode(TIERS[tier]),
            _ => Work::Load(TIERS[tier]),
        })
    }

    fn working_bytes(&self, work: Work) -> u64 {
        match (work, &self.source) {
            (Work::Decode(side), Some(source)) => {
                u64::from(source.decode_mib[tier_for(side.into())]) << 20
            }
            // The entry as it is on disk, and its pixels.
            (Work::Load(side), _) => 2 * self.bytes(tier_for(side.into())),
            _ => 0,
        }
    }

    /// Whether nothing is held that comes close to what a tier would show.
    fn is_blank(&self, side: u32) -> bool {
        let best = self.held.last().map_or(0, |held| TIERS[held.tier]);
        best * 4 <= side
    }

    /// Lower runs first: what the user selected, then anything without a usable
    /// preview, then sharper previews, then files to check, then guesses. What is
    /// on disk goes before what has to be decoded.
    fn rank(&self, work: Work) -> Rank {
        let selected = self.want.selected;
        let class = match work {
            _ if !self.want.visible => 7,
            Work::Probe if self.source.is_none() => 0,
            Work::Probe => 6,
            Work::Load(side) | Work::Decode(side) => {
                let decode = u8::from(matches!(work, Work::Decode(_)));
                match (self.is_blank(side), selected) {
                    (true, true) => 0,
                    (true, false) => 1 + decode,
                    (false, true) => 3,
                    (false, false) => 4 + decode,
                }
            }
        };
        (class, self.attempts, self.want.distance)
    }
}

/// Class, failed attempts and distance.
type Rank = (u8, u8, f64);

fn compare(a: Rank, b: Rank) -> std::cmp::Ordering {
    let order = (a.0, a.1).cmp(&(b.0, b.1));
    order.then(a.2.total_cmp(&b.2))
}

/// The bit of [`Entry::stored`] for a tier.
fn bit(tier: usize) -> u16 {
    1 << tier
}

/// Bits of all tiers up to this side.
fn bits_to(side: u32) -> u16 {
    bit(tier_for(side.into()) + 1) - 1
}

/// The smallest tier with at least this many pixels.
fn tier_for(pixels: f64) -> usize {
    let enough = |&side: &u32| f64::from(side) >= pixels;
    TIERS.iter().position(enough).unwrap_or(TOP)
}

struct Running<K> {
    asset: K,
    /// The first job of those that share a thread.
    batch: JobId,
    work: Work,
    working_bytes: u64,
    /// Value of [`Previews::check`] when it began to read.
    check: u64,
    started: Instant,
    cancelled: Arc<AtomicBool>,
    abandoned: bool,
}

pub struct Previews<T, K: Subject = AssetId> {
    limits: Limits,
    entries: HashMap<K, Entry<T>>,
    /// Assets wanted by the current frame.
    wanted: Vec<K>,
    /// The most important assets that need work, best last. Assets that were left
    /// out are found when it runs empty.
    shortlist: Vec<K>,
    /// Those that have waited longest, longest last.
    overdue: Vec<K>,
    /// Something on screen that comes next, as soon as there is enough memory.
    blocked: Option<K>,
    running: HashMap<JobId, Running<K>>,
    frame: u64,
    dispatches: u64,
    /// Incremented to have every file checked again before it is trusted.
    check: u64,
    /// Highest tier that lets everything on screen fit into memory.
    cap: usize,
    /// How many cheap jobs share a thread at the moment.
    batch: usize,
    uploaded_bytes: u64,
    postponed: bool,
    stats: Stats,
}

impl<T, K: Subject> Previews<T, K> {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            entries: HashMap::new(),
            wanted: Vec::new(),
            shortlist: Vec::new(),
            overdue: Vec::new(),
            blocked: None,
            running: HashMap::new(),
            frame: 0,
            dispatches: 0,
            check: 0,
            cap: TOP,
            batch: 1,
            uploaded_bytes: 0,
            postponed: false,
            stats: Stats::default(),
        }
    }

    /// Forgets every asset and releases its previews. Running jobs are cancelled
    /// and their results will be discarded.
    pub fn clear(&mut self) {
        for job in self.running.values_mut() {
            abandon(job, &mut self.stats);
        }
        self.entries.clear();
        self.wanted.clear();
        self.shortlist.clear();
        self.overdue.clear();
        self.blocked = None;
        self.cap = TOP;
        self.batch = 1;
        self.postponed = false;
        (self.stats.held, self.stats.held_bytes) = (0, 0);
    }

    /// Has every wanted file checked for changes, including those that failed.
    /// Previews stay visible until something newer replaces them.
    pub fn recheck(&mut self) {
        self.check += 1;
    }

    /// Whether a subject has a preview and what it was made from.
    pub fn knows(&self, asset: K) -> bool {
        let entry = self.entries.get(&asset);
        entry.is_some_and(|entry| entry.source.is_some() && !entry.held.is_empty())
    }

    /// Has a subject probed again unless what is known about it is of this revision,
    /// which another subject with the same file turned out to have.
    pub fn outdate(&mut self, asset: K, fingerprint: Fingerprint) {
        if let Some(entry) = self.entries.get_mut(&asset)
            && entry.source.is_some_and(|s| s.fingerprint != fingerprint)
        {
            (entry.source, entry.failure) = (None, None);
        }
    }

    /// Lets a subject that has neither a preview nor a failure begin with everything
    /// that is known about `other`, which has the same file. `make` turns the largest
    /// preview of at most `bytes` into one for the new subject, to show until its own
    /// is there.
    pub fn adopt(&mut self, new: K, other: K, bytes: u64, make: impl FnOnce(&T) -> T) -> u64 {
        // One that failed must not forget that, or it would be read again forever.
        if self.knows(new) || self.failure(new).is_some() {
            return 0;
        }
        let Some(from) = self.entries.get(&other).filter(|e| e.source.is_some()) else {
            return 0;
        };
        let (source, checked, failure, stored) =
            (from.source, from.checked, from.failure, from.stored);
        let small = |held: &&Held<T>| held.bytes <= bytes && from.current(held);
        let held = from.held.iter().rev().find(small);
        let made = held.map(|h| (h.tier, h.fingerprint, h.bytes, make(&h.preview)));
        let entry = self.entries.entry(new).or_insert_with(Entry::new);
        if entry.source.is_none() {
            entry.source = source;
            entry.checked = checked;
            entry.failure = failure;
            entry.stored = stored;
        } else if entry.source.map(|s| s.fingerprint) != source.map(|s| s.fingerprint) {
            return 0;
        }
        made.map_or(0, |(tier, fingerprint, bytes, preview)| {
            self.hold(new, tier, fingerprint, bytes, preview);
            bytes
        })
    }

    /// The preview that a job would load or decode, if it is in memory for another
    /// subject with the same file.
    pub fn held(&self, other: K, job: &Job<K>) -> Option<&T> {
        let (Work::Load(side) | Work::Decode(side)) = job.work else {
            return None;
        };
        let (tier, fingerprint) = (tier_for(side.into()), job.source?.fingerprint);
        let held = self.entries.get(&other)?.held.iter();
        let mut same = held.filter(|held| held.tier == tier && held.fingerprint == fingerprint);
        same.next().map(|held| &held.preview)
    }

    /// Starts a frame, replacing the demand of the previous one.
    pub fn want(&mut self, demands: impl IntoIterator<Item = Demand<K>>) {
        self.park();
        self.frame += 1;
        self.uploaded_bytes = 0;
        self.postponed = false;
        self.wanted.clear();
        for demand in demands {
            let entry = self.entries.entry(demand.asset).or_insert_with(|| {
                let mut entry = Entry::new();
                entry.checked = self.check;
                entry
            });
            let want = &mut entry.want;
            if want.frame == self.frame {
                self.stats.shared += 1;
                want.pixels = want.pixels.max(demand.pixels);
                want.distance = want.distance.min(demand.distance);
                want.selected |= demand.selected;
                want.visible |= demand.visible;
                continue;
            }
            *want = Want {
                frame: self.frame,
                since: match want.frame + 1 == self.frame {
                    true => want.since,
                    false => self.dispatches,
                },
                pixels: demand.pixels,
                distance: demand.distance,
                selected: demand.selected,
                visible: demand.visible,
                tier: None,
            };
            self.wanted.push(demand.asset);
        }
        self.choose_tiers();
        self.abandon_obsolete();
        self.shortlist.clear();
        self.overdue.clear();
        let entries = &self.entries;
        self.blocked = self.blocked.filter(|asset| {
            let want = &entries[asset].want;
            want.frame == self.frame && want.visible
        });
    }

    /// Ranks everything that needs work and keeps the first few.
    fn shortlist(&mut self) {
        let (entries, check) = (&self.entries, self.check);
        let mut candidates: Vec<_> = self
            .wanted
            .iter()
            .filter_map(|&asset| {
                let entry = &entries[&asset];
                let rank = entry.rank(entry.next(check)?);
                Some((rank, (!entry.want.visible, entry.want.since), asset))
            })
            .collect();
        let by_rank = |a: &(Rank, _, _), b: &(Rank, _, _)| compare(a.0, b.0);
        let longest = SHORTLIST / FAIR_SHARE as usize;
        if candidates.len() > longest {
            candidates.select_nth_unstable_by_key(longest, |candidate| candidate.1);
        }
        let mut overdue = candidates[..longest.min(candidates.len())].to_vec();
        overdue.sort_unstable_by_key(|candidate| std::cmp::Reverse(candidate.1));
        self.overdue = overdue.into_iter().map(|(.., asset)| asset).collect();
        if candidates.len() > SHORTLIST {
            candidates.select_nth_unstable_by(SHORTLIST, by_rank);
            candidates.truncate(SHORTLIST);
        }
        candidates.sort_unstable_by(|a, b| by_rank(b, a));
        self.shortlist = candidates.into_iter().map(|(.., asset)| asset).collect();
    }

    /// Takes the next asset to work on, with what it needs.
    fn take(&mut self) -> Option<(K, Work)> {
        if let Some(asset) = self.blocked.take()
            && let Some(work) = self.entries[&asset].next(self.check)
        {
            return Some((asset, work));
        }
        let overdue = (self.dispatches + 1).is_multiple_of(FAIR_SHARE);
        for refilled in [false, true] {
            if refilled {
                self.shortlist();
            }
            loop {
                let next = match overdue {
                    true => self.overdue.pop().or_else(|| self.shortlist.pop()),
                    false => self.shortlist.pop(),
                };
                let Some(asset) = next else { break };
                // It may have been in the other list as well.
                if let Some(work) = self.entries[&asset].next(self.check) {
                    return Some((asset, work));
                }
            }
        }
        None
    }

    /// Takes the most important asset that fits beside the running jobs.
    fn take_fitting(&mut self) -> Option<(K, Work)> {
        self.shortlist();
        let next = |asset| Some((asset, self.entries[&asset].next(self.check)?));
        let mut candidates = self.shortlist.iter().rev().copied().filter_map(next);
        // Marked as busy once it runs, so it need not leave the list.
        candidates.find(|&(asset, work)| self.fits(asset, work))
    }

    /// Estimated memory that a job takes while it runs.
    fn needed_bytes(&self, asset: K, work: Work) -> u64 {
        let entry = &self.entries[&asset];
        let copy = match work {
            Work::Load(side) | Work::Decode(side) if asset.is_copied() => {
                // What it is made from can be as large as an overview entry.
                entry.bytes(tier_for(side.max(OVERVIEW_SIDE).into()))
            }
            _ => 0,
        };
        entry.working_bytes(work) + copy
    }

    fn fits(&self, asset: K, work: Work) -> bool {
        let busy = self.working_bytes();
        busy == 0 || busy + self.needed_bytes(asset, work) <= self.limits.working_bytes
    }

    /// Whether something waits for memory. If so, call [`Self::dispatch`] again
    /// after [`Limits::patience`], even if no job has returned by then.
    pub fn is_blocked(&self) -> bool {
        self.blocked.is_some()
    }

    /// Lists an asset whose next work depends on a job that has just finished.
    fn relist(&mut self, asset: K) {
        let entry = &self.entries[&asset];
        let Some(work) = entry
            .next(self.check)
            .filter(|_| entry.want.frame == self.frame)
        else {
            return;
        };
        let rank = entry.rank(work);
        let index = self.shortlist.partition_point(|other| {
            let other = &self.entries[other];
            let other = other.next(self.check).map(|work| other.rank(work));
            other.is_some_and(|other| compare(other, rank).is_gt())
        });
        // Behind the whole list there may be others that were left out.
        if index > 0 {
            self.shortlist.insert(index, asset);
        }
    }

    /// Picks what each wanted asset should hold, so that all of it fits.
    fn choose_tiers(&mut self) {
        let mut totals = [0; TIERS.len()];
        for asset in &self.wanted {
            let entry = &self.entries[asset];
            if entry.want.visible {
                let tier = tier_for(entry.want.pixels).min(entry.top());
                let full = entry.bytes(tier);
                for (cap, total) in totals.iter_mut().enumerate() {
                    *total += match cap < tier {
                        true => entry.bytes(cap),
                        false => full,
                    };
                }
            }
        }
        let budget = self.limits.held_bytes;
        // Raising the cap needs some room to spare. Otherwise a small movement
        // back and forth could load and drop the same previews repeatedly.
        let spare = budget / 4 * 3;
        while self.cap > 0 && totals[self.cap] > budget {
            self.cap -= 1;
        }
        while self.cap < TOP && totals[self.cap + 1] <= spare {
            self.cap += 1;
        }

        let everything = totals[self.cap] <= budget;
        if !everything {
            // Even the smallest previews do not fit. The most important ones win.
            let entries = &self.entries;
            self.wanted.sort_by(|a, b| {
                let key = |asset| {
                    let want = &entries[asset].want;
                    (!want.visible, !want.selected, want.distance)
                };
                key(a).partial_cmp(&key(b)).expect("distances are numbers")
            });
        }
        let mut used = if everything { totals[self.cap] } else { 0 };
        for asset in &self.wanted {
            let entry = self.entries.get_mut(asset).expect("wanted");
            let tier = tier_for(entry.want.pixels).min(entry.top()).min(self.cap);
            let bytes = entry.bytes(tier);
            let fits = match entry.want.visible {
                true if everything => true,
                true => used + bytes <= budget,
                false => used + bytes <= spare,
            };
            if fits {
                entry.want.tier = Some(tier);
                if !(everything && entry.want.visible) {
                    used += bytes;
                }
            }
            if entry.want.visible {
                self.stats.lookups += 1;
                self.stats.hits += u64::from(fits && entry.has(tier));
            }
        }
    }

    fn abandon_obsolete(&mut self) {
        for job in self.running.values_mut().filter(|job| !job.abandoned) {
            let Some(entry) = self.entries.get_mut(&job.asset) else {
                continue;
            };
            let useful = entry.want.frame == self.frame
                && match (job.work, entry.want.tier) {
                    (_, None) => false,
                    (Work::Probe, _) => true,
                    // Any preview is better than none.
                    (Work::Load(side) | Work::Decode(side), Some(tier)) => {
                        side == TIERS[tier] || entry.held.is_empty()
                    }
                };
            if !useful {
                entry.job = None;
                abandon(job, &mut self.stats);
            }
        }
    }

    /// The next jobs, for one thread to run in this order: one that decodes, or
    /// several cheap ones. None if the limits do not allow any.
    pub fn dispatch_batch(&mut self) -> Vec<Job<K>> {
        let mut jobs = Vec::from_iter(self.dispatch());
        let Some(first) = jobs.first() else {
            return jobs;
        };
        let batch = first.id;
        let is_cheap = |work| !matches!(work, Work::Decode(_));
        if is_cheap(first.work) {
            let mut bytes = self.running[&batch].working_bytes;
            while jobs.len() < self.batch
                && self.blocked.is_none()
                && let Some((asset, work)) = self.take()
            {
                bytes += self.needed_bytes(asset, work);
                if !is_cheap(work) || bytes > BATCH_BYTES || !self.fits(asset, work) {
                    self.shortlist.push(asset);
                    break;
                }
                jobs.push(self.start(asset, work, Some(batch)));
            }
        }
        jobs
    }

    /// Learns from a batch of cheap jobs how many of them the next ones should
    /// have. On a slow volume each gets a thread of its own.
    pub fn pace(&mut self, jobs: usize, time: Duration) {
        let fitting = BATCH_TIME.as_secs_f64() / time.as_secs_f64().max(1e-9) * jobs as f64;
        self.batch = (fitting as usize).clamp(1, (self.batch * 2).min(BATCH));
    }

    /// Threads in use, and those of them with a job that is not cancelled.
    fn threads(&self) -> (usize, usize) {
        let count = |abandoned: bool| {
            let jobs = self.running.values();
            let jobs = jobs.filter(|job| abandoned || !job.abandoned);
            jobs.map(|job| job.batch).collect::<HashSet<_>>().len()
        };
        (count(true), count(false))
    }

    /// The next job to run now, if the limits allow one.
    pub fn dispatch(&mut self) -> Option<Job<K>> {
        let (threads, active) = self.threads();
        if active >= self.limits.jobs || threads >= self.limits.threads {
            return None;
        }
        let (mut asset, mut work) = self.take()?;
        if !self.fits(asset, work) {
            // Wait rather than let smaller jobs pass, or it might never run.
            match self.entries[&asset].want.visible {
                true => self.blocked = Some(asset),
                false => self.shortlist.push(asset),
            }
            let patience = self.limits.patience;
            let mut running = self.running.values();
            if running.all(|job| job.started.elapsed() < patience) {
                return None;
            }
            (asset, work) = self.take_fitting()?;
        }
        Some(self.start(asset, work, None))
    }

    fn start(&mut self, asset: K, work: Work, batch: Option<JobId>) -> Job<K> {
        let entry = &self.entries[&asset];
        let working_bytes = self.needed_bytes(asset, work);
        let source = entry.source;
        let side = entry.want.tier.map_or(0, |tier| TIERS[tier]);

        self.dispatches += 1;
        let id = JobId(self.dispatches);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.entries.get_mut(&asset).expect("wanted").job = Some(id);
        self.running.insert(
            id,
            Running {
                asset,
                batch: batch.unwrap_or(id),
                work,
                working_bytes,
                check: self.check,
                started: Instant::now(),
                cancelled: cancelled.clone(),
                abandoned: false,
            },
        );
        Job {
            id,
            asset,
            work,
            side,
            source,
            cancelled,
        }
    }

    /// Takes the result of a job. Returns whether something wanted changed.
    pub fn complete(&mut self, id: JobId, outcome: Outcome<T>) -> bool {
        let Some(job) = self.running.remove(&id) else {
            return false;
        };
        if !matches!(outcome, Outcome::Skipped) {
            match job.work {
                Work::Probe => self.stats.probes += 1,
                Work::Load(_) => self.stats.loads += 1,
                Work::Decode(_) => self.stats.decodes += 1,
            }
        }
        let has_result = !matches!(outcome, Outcome::Cancelled | Outcome::Skipped);
        let Some(entry) = self.entries.get_mut(&job.asset) else {
            self.stats.stale += u64::from(has_result);
            return false;
        };
        if job.abandoned {
            // It may have read the file before a job that has already returned.
            // Only a preview that is certainly current is worth keeping.
            let current = match (&outcome, &entry.source) {
                (Outcome::Decoded { fingerprint, .. }, Some(source)) => {
                    source.fingerprint == *fingerprint
                }
                _ => false,
            };
            if !current {
                self.stats.stale += u64::from(has_result);
                return false;
            }
        } else {
            entry.job = None;
        }
        match outcome {
            Outcome::Cancelled => return false,
            Outcome::Skipped => {
                self.relist(job.asset);
                return false;
            }
            Outcome::Missing => {
                if let Work::Load(side) = job.work {
                    entry.stored &= match side <= OVERVIEW_SIDE {
                        true => !bits_to(OVERVIEW_SIDE),
                        false => !bit(tier_for(side.into())),
                    };
                }
                self.stats.missing += 1;
                self.relist(job.asset);
                return false;
            }
            Outcome::Probed(_) | Outcome::Found { .. } | Outcome::Unchanged => {
                let (source, preview) = match outcome {
                    Outcome::Probed(source) => (Some(source), None),
                    Outcome::Found {
                        source,
                        side,
                        bytes,
                        preview,
                    } => (Some(source), Some((side, bytes, preview))),
                    _ => (entry.source, None),
                };
                let Some(source) = source else {
                    return false;
                };
                if entry.checked < job.check {
                    // Attempts otherwise include those to decode, which would
                    // never end if each successful probe reset them.
                    entry.attempts = 0;
                }
                entry.checked = job.check;
                entry.failure = None;
                let known = entry.source.replace(source);
                if known.is_none_or(|known| known.fingerprint != source.fingerprint) {
                    entry.stored = 0;
                }
                if let Some((side, bytes, preview)) = preview {
                    // Larger ones may be stored as well.
                    entry.stored = bits_to(LARGEST_SIDE);
                    let tier = tier_for(side.into()).min(entry.top());
                    if !entry.has(tier) {
                        self.hold(job.asset, tier, source.fingerprint, bytes, preview);
                    }
                    self.stats.found += 1;
                } else if known == Some(source) {
                    // The last check of the screen makes room for reading ahead.
                    let visible = entry.want.visible;
                    return visible && self.is_settled();
                }
            }
            Outcome::Decoded {
                fingerprint,
                bytes,
                preview,
            } => {
                let (Work::Load(side) | Work::Decode(side)) = job.work else {
                    return false;
                };
                entry.attempts = 0;
                if entry.source.is_some_and(|s| s.fingerprint != fingerprint) {
                    // The file changed since it was probed, and so may its size.
                    entry.source = None;
                }
                let tier = tier_for(side.into());
                if matches!(job.work, Work::Decode(_)) {
                    // The overview is made from any preview.
                    entry.stored |= bits_to(OVERVIEW_SIDE);
                    if side <= LARGEST_SIDE {
                        entry.stored |= bit(tier);
                    }
                }
                self.hold(job.asset, tier, fingerprint, bytes, preview);
            }
            Outcome::Failed(failure) => {
                entry.attempts += 1;
                let temporary = matches!(failure, Failure::Unavailable | Failure::Changing);
                if temporary && entry.attempts < ATTEMPTS {
                    entry.source = None;
                    self.relist(job.asset);
                    return false;
                }
                entry.checked = job.check;
                entry.failure = Some(failure);
                entry.attempts = 0;
                self.stats.failed += 1;
                if !temporary {
                    // What is held shows a file that no longer exists.
                    if job.work == Work::Probe {
                        entry.source = None;
                    }
                    let source = entry.source;
                    let (held, stats) = (&mut entry.held, &mut self.stats);
                    held.retain(|held| {
                        let keep = source.is_some_and(|s| s.fingerprint == held.fingerprint);
                        if !keep {
                            stats.held -= 1;
                            stats.held_bytes -= held.bytes;
                        }
                        keep
                    });
                }
            }
        }
        self.relist(job.asset);
        self.entries[&job.asset].want.frame == self.frame
    }

    /// Keeps a preview, in place of any of the same tier or another revision.
    fn hold(&mut self, asset: K, tier: usize, fingerprint: Fingerprint, bytes: u64, new: T) {
        let held = &mut self.entries.get_mut(&asset).expect("known").held;
        let stats = &mut self.stats;
        held.retain(|held| {
            let keep = held.fingerprint == fingerprint && held.tier != tier;
            if !keep {
                stats.held -= 1;
                stats.held_bytes -= held.bytes;
            }
            keep
        });
        held.push(Held {
            tier,
            fingerprint,
            bytes,
            preview: new,
            painted: self.frame,
            uploaded: false,
        });
        held.sort_unstable_by_key(|held| held.tier);
        stats.held += 1;
        stats.held_bytes += bytes;
        self.evict();
    }

    /// Releases previews until the budget holds, least useful first.
    fn evict(&mut self) {
        let budget = self.limits.held_bytes;
        if self.stats.held_bytes > budget {
            let mut candidates = Vec::with_capacity(self.stats.held);
            for (&asset, entry) in &self.entries {
                let wanted = entry.want.tier.filter(|_| entry.want.frame == self.frame);
                for held in &entry.held {
                    let importance = match wanted {
                        None => 0,
                        Some(tier) if tier == held.tier => 3,
                        // Shown only until the wanted tier arrives.
                        Some(tier) if !entry.has(tier) && entry.held.len() == 1 => 2,
                        Some(_) => 1,
                    };
                    candidates.push((importance, held.painted, asset, held.tier));
                }
            }
            candidates.sort_unstable();
            for (importance, _, asset, tier) in candidates {
                // Some room to spare avoids doing this for every preview.
                let enough = if importance <= 1 {
                    budget / 8 * 7
                } else {
                    budget
                };
                if self.stats.held_bytes <= enough {
                    break;
                }
                let held = &mut self.entries.get_mut(&asset).expect("listed").held;
                let index = held.iter().position(|held| held.tier == tier);
                self.stats.held_bytes -= held.remove(index.expect("listed")).bytes;
                self.stats.held -= 1;
                self.stats.evicted += 1;
            }
        }
        self.stats.peak_bytes = self.stats.peak_bytes.max(self.stats.held_bytes);
    }

    /// Marks previews that the UI toolkit is likely to have removed from the GPU
    /// after they left the screen, so that showing them counts as an upload.
    fn park(&mut self) {
        let frame = self.frame;
        let mut parked: Vec<_> = self
            .entries
            .values_mut()
            .flat_map(|entry| &mut entry.held)
            .filter(|held| held.uploaded && held.painted < frame)
            .collect();
        if parked.iter().map(|held| held.bytes).sum::<u64>() <= self.limits.parked_bytes {
            return;
        }
        parked.sort_unstable_by_key(|held| std::cmp::Reverse(held.painted));
        let mut bytes = 0;
        for held in parked {
            bytes += held.bytes;
            held.uploaded = bytes <= self.limits.parked_bytes;
        }
    }

    /// The best preview to paint in this frame for an asset shown at this size:
    /// the smallest that is large enough, or else the largest. Falls back to one
    /// that the GPU already has once the frame has uploaded its share.
    pub fn paint(&mut self, asset: K, pixels: f64) -> Option<&T> {
        let entry = self.entries.get_mut(&asset)?;
        let ideal = entry
            .held
            .iter()
            .position(|held| f64::from(TIERS[held.tier]) >= pixels)
            .unwrap_or(entry.held.len().checked_sub(1)?);
        let held = &entry.held[ideal];
        let cost = |held: &Held<T>| held.bytes + UPLOAD_OVERHEAD;
        let room = self.uploaded_bytes == 0
            || self.uploaded_bytes + cost(held) <= self.limits.upload_bytes;
        let index = if held.uploaded || room {
            ideal
        } else {
            self.postponed = true;
            let ready = |&index: &usize| entry.held[index].uploaded;
            // Nearest in resolution, preferring sharper.
            let sharper = (ideal + 1..entry.held.len()).find(ready);
            sharper.or_else(|| (0..ideal).rev().find(ready))?
        };
        let held = &mut entry.held[index];
        if !held.uploaded {
            held.uploaded = true;
            self.uploaded_bytes += cost(held);
        }
        held.painted = self.frame;
        Some(&held.preview)
    }

    /// Whether the frame left an upload for the next one.
    pub fn postponed(&self) -> bool {
        self.postponed
    }

    pub fn source(&self, asset: K) -> Option<&Source> {
        self.entries.get(&asset)?.source.as_ref()
    }

    /// Why an asset has no preview, or no newer one.
    pub fn failure(&self, asset: K) -> Option<Failure> {
        self.entries.get(&asset)?.failure
    }

    /// Longest sides of the previews held for an asset and of the one wanted.
    pub fn tiers(&self, asset: K) -> (Vec<u32>, Option<u32>) {
        self.entries
            .get(&asset)
            .map_or_else(Default::default, |entry| {
                let held = entry.held.iter().map(|held| TIERS[held.tier]).collect();
                (held, entry.want.tier.map(|tier| TIERS[tier]))
            })
    }

    /// What the latest frame showed: each asset with the longest sides of its
    /// best preview and of the one it wants.
    pub fn on_screen(&self) -> impl Iterator<Item = (K, Option<u32>, Option<u32>)> {
        let shown = self
            .wanted
            .iter()
            .map(|asset| (asset, &self.entries[asset]));
        shown
            .filter(|(_, entry)| entry.want.visible)
            .map(|(&asset, entry)| {
                let best = entry.held.last().map(|held| TIERS[held.tier]);
                (asset, best, entry.want.tier.map(|tier| TIERS[tier]))
            })
    }

    /// Whether everything on screen is loaded or has failed.
    pub fn is_settled(&self) -> bool {
        self.wanted.iter().all(|asset| !self.is_waiting(asset))
    }

    fn is_waiting(&self, asset: &K) -> bool {
        let entry = &self.entries[asset];
        entry.want.visible && (entry.job.is_some() || entry.next(self.check).is_some())
    }

    fn working_bytes(&self) -> u64 {
        self.running.values().map(|job| job.working_bytes).sum()
    }

    pub fn stats(&self) -> Stats {
        Stats {
            working_bytes: self.working_bytes(),
            running: self.running.len(),
            abandoned: self.running.values().filter(|job| job.abandoned).count(),
            waiting: self.wanted.iter().filter(|a| self.is_waiting(a)).count(),
            ..self.stats
        }
    }
}

impl<T, K: Subject> Drop for Previews<T, K> {
    fn drop(&mut self) {
        self.clear();
    }
}

fn abandon<K>(job: &mut Running<K>, stats: &mut Stats) {
    if !std::mem::replace(&mut job.abandoned, true) {
        job.cancelled.store(true, Ordering::Relaxed);
        stats.cancelled += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{Catalog, Locator, Observation, Reconciled};

    const MIB: u64 = 1 << 20;
    const LIMITS: Limits = Limits {
        held_bytes: 16 * MIB,
        working_bytes: 64 * MIB,
        jobs: 2,
        threads: 4,
        upload_bytes: MIB,
        parked_bytes: 4 * MIB,
        patience: Duration::from_secs(600),
    };

    /// A preview that remembers which revision and size it was decoded from.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Image {
        revision: u64,
        side: u32,
    }

    fn assets(count: usize) -> Vec<AssetId> {
        let mut catalog = Catalog::default();
        let mut add = |index| {
            let locator = Locator::new(format!("/{index}").into());
            match catalog.observe(Observation {
                locator,
                file_key: None,
                revision: None,
            }) {
                Reconciled::New { id, .. } => id,
                other => panic!("{other:?}"),
            }
        };
        (0..count).map(&mut add).collect()
    }

    fn fingerprint(revision: u64) -> Fingerprint {
        Fingerprint {
            volume: 1,
            file: 1,
            size: 1,
            modified_ns: revision.into(),
            changed_ns: 0,
        }
    }

    fn source(revision: u64) -> Source {
        Source {
            width: 3000,
            height: 2000,
            fingerprint: fingerprint(revision),
            decode_mib: [1, 1, 1, 1, 1, 2, 8, 32, 96],
        }
    }

    fn visible(asset: AssetId, pixels: f64) -> Demand {
        Demand {
            asset,
            pixels,
            distance: 0.0,
            selected: false,
            visible: true,
        }
    }

    /// What reading revision `revision` of the file reports.
    fn read(job: &Job, revision: u64) -> Outcome<Image> {
        match job.work {
            Work::Probe => Outcome::Probed(source(revision)),
            Work::Load(side) | Work::Decode(side) => Outcome::Decoded {
                fingerprint: fingerprint(revision),
                bytes: u64::from(side) * u64::from(side) * 2 / 3 * 4,
                preview: Image { revision, side },
            },
        }
    }

    /// Runs jobs one after another until there are none and returns their work.
    fn settle(previews: &mut Previews<Image>, revision: u64) -> Vec<(AssetId, Work)> {
        let mut done = Vec::new();
        while let Some(job) = previews.dispatch() {
            done.push((job.asset, job.work));
            let outcome = read(&job, revision);
            previews.complete(job.id, outcome);
            assert!(done.len() < 10_000, "never settles");
        }
        done
    }

    #[test]
    fn a_visible_asset_is_probed_then_decoded_at_the_size_it_is_shown() {
        let ids = assets(2);
        let mut previews = Previews::new(LIMITS);
        // Two objects show the first asset, and the larger one decides.
        let demands = [visible(ids[0], 100.0), visible(ids[0], 300.0)];
        previews.want(demands);
        assert!(!previews.is_settled());
        let work = settle(&mut previews, 1);
        assert_eq!(work, [(ids[0], Work::Probe), (ids[0], Work::Decode(512))]);
        previews.want(demands);
        assert!(previews.is_settled());
        let image = Image {
            revision: 1,
            side: 512,
        };
        assert_eq!(previews.paint(ids[0], 300.0), Some(&image));
        assert_eq!(previews.paint(ids[1], 300.0), None);
        let stats = previews.stats();
        assert_eq!((stats.probes, stats.decodes, stats.shared), (1, 1, 2));
        assert_eq!((stats.hits, stats.lookups), (1, 2));
    }

    #[test]
    fn zooming_keeps_the_previous_preview_until_the_sharper_one_arrives() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(id, 100.0)]);
        settle(&mut previews, 1);
        previews.want([visible(id, 700.0)]);
        assert_eq!(previews.paint(id, 700.0).unwrap().side, 128);
        let job = previews.dispatch().unwrap();
        assert_eq!(job.work, Work::Decode(1024));
        assert_eq!(previews.paint(id, 700.0).unwrap().side, 128);
        previews.complete(job.id, read(&job, 1));
        previews.want([visible(id, 700.0)]);
        assert_eq!(previews.paint(id, 700.0).unwrap().side, 1024);
        // Crossing back and forth costs nothing while both are in memory.
        for pixels in [120.0, 700.0, 120.0] {
            previews.want([visible(id, pixels)]);
            assert!(previews.dispatch().is_none());
        }
        assert_eq!(previews.paint(id, 120.0).unwrap().side, 128);
        // No tier exceeds the source: 3000 pixels need the last one at most.
        previews.want([visible(id, 90_000.0)]);
        assert_eq!(previews.tiers(id).1, Some(2048), "limited by the budget");
    }

    #[test]
    fn work_is_ordered_by_what_the_user_is_looking_at() {
        let ids = assets(5);
        let mut previews = Previews::new(LIMITS);
        let near = |asset, distance| Demand {
            distance,
            ..visible(asset, 100.0)
        };
        // The last asset has a small preview already.
        previews.want([visible(ids[4], 60.0)]);
        settle(&mut previews, 1);
        previews.want([
            Demand {
                visible: false,
                ..near(ids[0], 0.0)
            },
            near(ids[1], 9.0),
            near(ids[2], 1.0),
            Demand {
                selected: true,
                ..near(ids[3], 50.0)
            },
            near(ids[4], 0.0),
        ]);
        previews.dispatches = 0; // Keeps the fair share out of the way.
        let mut order = settle(&mut previews, 1);
        order.retain(|(_, work)| *work != Work::Probe);
        let order: Vec<_> = order.into_iter().map(|(asset, _)| asset).collect();
        let expected = [ids[3], ids[2], ids[1], ids[4], ids[0]];
        assert_eq!(order, expected);
    }

    #[test]
    fn nothing_on_screen_waits_forever_behind_more_important_work() {
        let ids = assets(200);
        let mut previews = Previews::new(LIMITS);
        let distant = Demand {
            distance: 1e9,
            ..visible(ids[0], 100.0)
        };
        // Every frame brings a new, nearer asset into view.
        for (frame, &id) in ids[1..].iter().enumerate() {
            previews.want([distant, visible(id, 100.0), visible(ids[frame], 100.0)]);
            let job = previews.dispatch().unwrap();
            previews.complete(job.id, read(&job, 1));
        }
        assert!(previews.paint(ids[0], 100.0).is_some());
    }

    #[test]
    fn leaving_the_screen_cancels_and_frees_the_slot() {
        let ids = assets(3);
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(ids[0], 100.0), visible(ids[1], 100.0)]);
        let (a, b) = (previews.dispatch().unwrap(), previews.dispatch().unwrap());
        assert!(previews.dispatch().is_none(), "two at a time");
        previews.want([visible(ids[2], 100.0)]);
        assert!(a.cancelled.load(Ordering::Relaxed) && b.cancelled.load(Ordering::Relaxed));
        // The cancelled ones may be stuck, so they do not hold the slots.
        let c = previews.dispatch().unwrap();
        assert_eq!(c.asset, ids[2]);
        assert_eq!(previews.stats().abandoned, 2);
        assert!(!previews.complete(a.id, Outcome::Cancelled));
        previews.complete(b.id, read(&b, 1));
        assert_eq!(previews.stats().abandoned, 0);
        assert!(previews.source(ids[1]).is_none(), "an obsolete probe");

        // Threads have their own limit, however many jobs were cancelled.
        let ids = assets(20);
        for &id in &ids {
            previews.want([visible(id, 100.0)]);
            let _ = previews.dispatch();
            assert!(previews.stats().running <= LIMITS.threads);
        }
    }

    #[test]
    fn results_for_a_closed_folder_are_discarded() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(id, 100.0)]);
        settle(&mut previews, 1);
        previews.want([visible(id, 500.0)]);
        let job = previews.dispatch().unwrap();
        previews.clear();
        assert!(job.cancelled.load(Ordering::Relaxed));
        assert!(!previews.complete(job.id, read(&job, 1)));
        assert!(!previews.complete(job.id, read(&job, 1)), "reported twice");
        let stats = previews.stats();
        assert_eq!((stats.held, stats.held_bytes, stats.running), (0, 0, 0));
        assert_eq!(stats.stale, 1);
        assert!(previews.paint(id, 100.0).is_none());
    }

    #[test]
    fn a_changed_file_is_shown_until_its_new_revision_is_ready() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        let demand = [visible(id, 100.0)];
        previews.want(demand);
        settle(&mut previews, 1);

        // Found by checking again.
        previews.recheck();
        previews.want(demand);
        let probe = previews.dispatch().unwrap();
        assert_eq!(probe.work, Work::Probe);
        previews.complete(probe.id, read(&probe, 2));
        previews.want(demand);
        assert_eq!(previews.paint(id, 100.0).unwrap().revision, 1);
        assert_eq!(settle(&mut previews, 2), [(id, Work::Decode(128))]);
        assert_eq!(previews.paint(id, 100.0).unwrap().revision, 2);
        assert_eq!(previews.stats().held, 1);

        // Found while decoding another size, which must not mix revisions.
        previews.want([visible(id, 500.0)]);
        assert_eq!(
            settle(&mut previews, 3),
            [(id, Work::Decode(512)), (id, Work::Probe)]
        );
        assert_eq!(previews.tiers(id).0, [512]);

        // An unchanged file is not decoded again.
        previews.recheck();
        previews.want([visible(id, 500.0)]);
        assert_eq!(settle(&mut previews, 3), [(id, Work::Probe)]);
    }

    #[test]
    fn a_cancelled_result_cannot_bring_back_an_older_revision() {
        let ids = assets(2);
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(ids[0], 100.0)]);
        settle(&mut previews, 1);
        previews.want([visible(ids[0], 500.0)]);
        let old = previews.dispatch().unwrap();
        previews.want([visible(ids[1], 100.0)]);
        previews.recheck();
        previews.want([visible(ids[0], 500.0)]);
        settle(&mut previews, 2);
        previews.complete(old.id, read(&old, 1));
        assert_eq!(previews.paint(ids[0], 500.0).unwrap().revision, 2);
        assert_eq!(previews.stats().stale, 1);
    }

    #[test]
    fn a_turned_asset_begins_with_what_is_known_and_has_previews_of_its_own() {
        let [asset] = assets(1)[..] else { panic!() };
        let [upright, turned] = [Turn::None, Turn::Right].map(|turn| Shown { asset, turn });
        assert_eq!(upright.others().count(), 3);
        let demand = |asset, pixels| Demand {
            asset,
            pixels,
            distance: 0.0,
            selected: false,
            visible: true,
        };
        let mut previews = Previews::<Image, Shown>::new(LIMITS);
        let run = |previews: &mut Previews<Image, Shown>| {
            let mut done = Vec::new();
            while let Some(job) = previews.dispatch() {
                let outcome = match job.work {
                    Work::Probe => Outcome::Probed(source(1)),
                    Work::Load(side) | Work::Decode(side) => Outcome::Decoded {
                        fingerprint: fingerprint(1),
                        bytes: u64::from(side) * 100,
                        preview: Image { revision: 1, side },
                    },
                };
                done.push((job.clone(), previews.stats().working_bytes));
                previews.complete(job.id, outcome);
            }
            done
        };
        previews.want([demand(upright, 100.0)]);
        run(&mut previews);
        previews.want([demand(upright, 500.0)]);
        let first = run(&mut previews);
        assert_eq!(first.len(), 1);

        // Only the small one may be turned at once.
        assert_eq!(
            previews.adopt(turned, upright, 128 * 100, |image| *image),
            12_800
        );
        assert_eq!(
            previews.adopt(turned, upright, 128 * 100, |image| *image),
            0
        );
        assert_eq!(previews.stats().held_bytes, (128 + 512 + 128) * 100);
        previews.want([demand(turned, 500.0)]);
        assert_eq!(previews.paint(turned, 500.0).unwrap().side, 128);
        // No probe, and the large one is there to be turned.
        let work = run(&mut previews);
        assert_eq!(work.len(), 1);
        let (job, working) = &work[0];
        assert_eq!(job.work, Work::Load(512), "it was decoded before");
        assert_eq!(previews.held(upright, job).unwrap().side, 512);
        let alone = previews.needed_bytes(upright, job.work);
        assert!(*working > alone, "the copy counts as well");
        assert_eq!(previews.paint(turned, 500.0).unwrap().side, 512);
        // Nothing is known about it, so there is nothing to begin with.
        let [_, other] = assets(2)[..] else { panic!() };
        let [new, unknown] = [Turn::Half, Turn::None].map(|turn| Shown { asset: other, turn });
        assert_eq!(previews.adopt(new, unknown, u64::MAX, |image| *image), 0);
        assert!(!previews.knows(new));
    }

    #[test]
    fn failures_are_reported_and_retried_only_with_reason() {
        let id = assets(1)[0];
        let mut previews = Previews::<Image>::new(LIMITS);
        let attempts = |failure, previews: &mut Previews<Image>| {
            let mut attempts = 0;
            previews.want([visible(id, 100.0)]);
            while let Some(job) = previews.dispatch() {
                previews.complete(job.id, Outcome::Failed(failure));
                attempts += 1;
            }
            assert_eq!(previews.failure(id), Some(failure));
            assert!(previews.is_settled());
            attempts
        };
        assert_eq!(attempts(Failure::Corrupt, &mut previews), 1);
        assert_eq!(attempts(Failure::Corrupt, &mut previews), 0);
        previews.recheck();
        assert_eq!(attempts(Failure::Unavailable, &mut previews), 3);
        previews.recheck();
        previews.want([visible(id, 100.0)]);
        settle(&mut previews, 1);
        assert_eq!(previews.failure(id), None);
        assert!(previews.paint(id, 100.0).is_some());

        // A file that became unreadable keeps its last preview. One that became
        // corrupt does not, because it no longer shows what the file contains.
        previews.recheck();
        attempts(Failure::Unavailable, &mut previews);
        assert!(previews.paint(id, 100.0).is_some());
        previews.recheck();
        previews.want([visible(id, 100.0)]);
        let probe = previews.dispatch().unwrap();
        previews.complete(probe.id, read(&probe, 2));
        let decode = previews.dispatch().unwrap();
        previews.complete(decode.id, Outcome::Failed(Failure::Corrupt));
        assert!(previews.paint(id, 100.0).is_none());
        assert_eq!(previews.stats().held_bytes, 0);
    }

    fn found(revision: u64, side: u32) -> Outcome<Image> {
        Outcome::Found {
            source: source(revision),
            side,
            bytes: 1_000,
            preview: Image { revision, side },
        }
    }

    #[test]
    fn a_known_file_is_shown_from_disk_and_decoded_only_when_that_fails() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(id, 500.0)]);
        let probe = previews.dispatch().unwrap();
        assert_eq!(
            (probe.work, probe.side, probe.source),
            (Work::Probe, 512, None)
        );
        assert!(previews.complete(probe.id, found(1, 128)));
        assert_eq!(previews.source(id), Some(&source(1)));
        assert_eq!(previews.paint(id, 500.0).unwrap().side, 128, "at once");

        let load = previews.dispatch().unwrap();
        assert_eq!(load.work, Work::Load(512));
        assert!(!previews.complete(load.id, Outcome::Missing));
        let decode = previews.dispatch().unwrap();
        assert_eq!(decode.work, Work::Decode(512));
        previews.complete(decode.id, read(&decode, 1));
        assert!(previews.is_settled());

        // What has been decoded is on disk, up to the largest size stored.
        previews.want([visible(id, 60.0)]);
        assert_eq!(settle(&mut previews, 1), [(id, Work::Load(64))]);
        previews.want([visible(id, 1000.0)]);
        assert_eq!(settle(&mut previews, 1), [(id, Work::Decode(1024))]);
        let stats = previews.stats();
        assert_eq!((stats.found, stats.loads, stats.missing), (1, 2, 1));

        // The overview is stored as a whole, so it is also missing as a whole.
        previews.want([visible(id, 30.0)]);
        let load = previews.dispatch().unwrap();
        previews.complete(load.id, Outcome::Missing);
        previews.want([visible(id, 10.0)]);
        assert_eq!(settle(&mut previews, 1), [(id, Work::Decode(16))]);
    }

    #[test]
    fn a_new_revision_is_not_expected_on_disk() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        let demand = [visible(id, 60.0)];
        previews.want(demand);
        let probe = previews.dispatch().unwrap();
        previews.complete(probe.id, found(1, 64));
        assert!(previews.is_settled());

        previews.recheck();
        previews.want(demand);
        let probe = previews.dispatch().unwrap();
        assert_eq!(probe.source, Some(source(1)));
        previews.complete(probe.id, Outcome::Unchanged);
        assert!(previews.is_settled() && previews.dispatch().is_none());

        previews.recheck();
        previews.want(demand);
        let probe = previews.dispatch().unwrap();
        previews.complete(probe.id, read(&probe, 2));
        assert_eq!(settle(&mut previews, 2), [(id, Work::Decode(64))]);
        assert_eq!(previews.paint(id, 60.0).unwrap().revision, 2);
    }

    #[test]
    fn what_is_on_disk_goes_first_but_never_before_the_selection() {
        let ids = assets(5);
        let mut previews = Previews::new(LIMITS);
        let small: Vec<_> = ids.iter().map(|&id| visible(id, 100.0)).collect();
        previews.want(small);
        while let Some(job) = previews.dispatch() {
            // The first two are not on disk.
            let known = !ids[..2].contains(&job.asset);
            let outcome = match (job.work, known) {
                (Work::Probe, true) => found(1, 128),
                _ => read(&job, 1),
            };
            previews.complete(job.id, outcome);
        }
        for &id in &ids[..2] {
            previews.entries.get_mut(&id).unwrap().stored = 0;
        }
        let at = |index: usize, pixels, selected| Demand {
            distance: index as f64,
            selected,
            ..visible(ids[index], pixels)
        };
        previews.want([
            at(0, 200.0, false),
            at(1, 200.0, true),
            at(2, 200.0, false),
            // So blurred that it counts as not shown at all.
            at(3, 900.0, false),
            at(4, 200.0, false),
        ]);
        previews.dispatches = 0; // Keeps the fair share out of the way.
        let order = settle(&mut previews, 1);
        let expected = [
            (ids[3], Work::Decode(1024)),
            (ids[1], Work::Decode(256)),
            (ids[2], Work::Load(256)),
            (ids[4], Work::Load(256)),
            (ids[0], Work::Decode(256)),
        ];
        assert_eq!(order, expected);
    }

    #[test]
    fn cheap_jobs_share_threads_and_decoders_do_not() {
        let ids = assets(200);
        let mut previews = Previews::new(LIMITS);
        let demands: Vec<_> = ids.iter().map(|&id| visible(id, 10.0)).collect();
        previews.want(demands.clone());
        previews.batch = BATCH;
        let (a, b) = (previews.dispatch_batch(), previews.dispatch_batch());
        assert_eq!((a.len(), b.len()), (BATCH, BATCH));
        assert!(previews.dispatch_batch().is_empty(), "two threads");
        // A thread that was busy too long returns the rest, which run later.
        for (index, job) in a.iter().enumerate() {
            let outcome = match index {
                0..4 => read(job, 1),
                _ => Outcome::Skipped,
            };
            previews.complete(job.id, outcome);
        }
        assert_eq!(previews.stats().probes, 4);
        for job in &b {
            previews.complete(job.id, read(job, 1));
        }
        while previews.stats().probes < 200 {
            let batch = previews.dispatch_batch();
            let decodes = batch.iter().any(|job| matches!(job.work, Work::Decode(_)));
            assert!(!decodes || batch.len() == 1);
            for job in batch {
                previews.complete(job.id, read(&job, 1));
            }
        }
        let decode = previews.dispatch_batch();
        assert_eq!((decode.len(), decode[0].work), (1, Work::Decode(16)));

        // A few large previews fill a batch: 512 x 342 pixels, counted twice.
        let mut previews = Previews::new(LIMITS);
        previews.batch = BATCH;
        previews.want(ids.iter().map(|&id| visible(id, 10.0)));
        while previews.stats().found < 200 {
            for job in previews.dispatch_batch() {
                previews.complete(job.id, found(1, 16));
            }
        }
        previews.want(ids[..12].iter().map(|&id| visible(id, 500.0)));
        let load = previews.dispatch_batch();
        assert_eq!((load.len(), load[0].work), (5, Work::Load(512)));

        // Cancelled threads count as such only when all their jobs are.
        let mut previews = Previews::<Image>::new(LIMITS);
        previews.batch = BATCH;
        previews.want(demands.clone());
        let a = previews.dispatch_batch();
        let first = demands.iter().find(|demand| demand.asset == a[0].asset);
        previews.want([*first.unwrap()]);
        assert_eq!(previews.threads(), (1, 1));
        previews.want([]);
        assert_eq!(previews.threads(), (1, 0));
        assert!(a.iter().all(|job| job.cancelled.load(Ordering::Relaxed)));
    }

    #[test]
    fn an_overview_of_thousands_needs_only_the_smallest_previews() {
        let ids = assets(5_500);
        let limits = Limits {
            held_bytes: 256 * MIB,
            ..LIMITS
        };
        let mut previews = Previews::new(limits);
        let demands: Vec<_> = ids.iter().map(|&id| visible(id, 14.0)).collect();
        previews.want(demands.clone());
        let mut jobs = 0;
        loop {
            let batch = previews.dispatch_batch();
            if batch.is_empty() {
                break;
            }
            for job in batch {
                assert_eq!((job.work, job.side), (Work::Probe, 16));
                previews.complete(job.id, found(1, job.side));
                jobs += 1;
            }
        }
        previews.want(demands);
        assert_eq!(jobs, 5_500);
        assert!(previews.is_settled());
        assert_eq!(previews.stats().held_bytes, 5_500_000);
    }

    #[test]
    fn many_large_previews_share_the_budget_at_a_lower_resolution() {
        let ids = assets(40);
        let mut previews = Previews::new(LIMITS);
        // At 1024 pixels these would need 107 MiB.
        let demands: Vec<_> = ids.iter().map(|&id| visible(id, 1000.0)).collect();
        previews.want(demands.clone());
        settle(&mut previews, 1);
        previews.want(demands.clone());
        settle(&mut previews, 1);
        previews.want(demands);
        assert!(previews.is_settled());
        for &id in &ids {
            let (held, wanted) = previews.tiers(id);
            assert_eq!((held.last(), wanted), (Some(&256), Some(256)));
        }
        assert!(previews.stats().peak_bytes <= LIMITS.held_bytes);
        // With fewer on screen the rest of the budget goes to them.
        previews.want([visible(ids[0], 1000.0)]);
        settle(&mut previews, 1);
        previews.want([visible(ids[0], 1000.0)]);
        assert_eq!(previews.tiers(ids[0]).1, Some(1024));
    }

    #[test]
    fn a_large_decode_waits_for_room_and_is_not_overtaken() {
        let ids = assets(3);
        let limits = Limits {
            held_bytes: 1 << 30,
            jobs: 3,
            ..LIMITS
        };
        let mut previews = Previews::new(limits);
        let demands = [
            Demand {
                distance: 1.0,
                ..visible(ids[0], 2000.0)
            },
            Demand {
                distance: 2.0,
                ..visible(ids[1], 4000.0)
            },
            Demand {
                distance: 3.0,
                ..visible(ids[2], 100.0)
            },
        ];
        previews.want(demands);
        for _ in &ids {
            let job = previews.dispatch().unwrap();
            previews.complete(job.id, read(&job, 1));
        }
        let first = previews.dispatch().unwrap();
        assert_eq!(first.work, Work::Decode(2048));
        assert!(previews.dispatch().is_none(), "96 MiB do not fit now");
        previews.complete(first.id, read(&first, 1));
        let second = previews.dispatch().unwrap();
        assert_eq!(second.work, Work::Decode(4096), "runs alone");
        assert!(previews.dispatch().is_none());
        previews.complete(second.id, read(&second, 1));
        assert_eq!(previews.dispatch().unwrap().asset, ids[2]);
    }

    #[test]
    fn a_large_decode_keeps_its_turn_while_new_images_come_into_view() {
        let ids = assets(400);
        let limits = Limits {
            jobs: 6,
            threads: 12,
            ..LIMITS
        };
        // The last one needs more memory than there is, so it runs alone.
        let huge = |asset| Source {
            decode_mib: [if asset == ids[399] { 96 } else { 1 }; TIERS.len()],
            ..source(1)
        };
        let mut previews = Previews::<Image>::new(limits);
        previews.want(ids.iter().map(|&id| visible(id, 100.0)));
        while previews.stats().probes < 400 {
            let job = previews.dispatch().unwrap();
            let outcome = match job.work {
                Work::Probe => Outcome::Probed(huge(job.asset)),
                _ => Outcome::Cancelled,
            };
            previews.complete(job.id, outcome);
        }
        let mut running = Vec::new();
        for frame in 0..90 {
            // Four images leave and four others arrive with every frame.
            let shown = &ids[frame * 4..frame * 4 + 20];
            let last = Demand {
                distance: 1.0,
                ..visible(ids[399], 100.0)
            };
            previews.want(shown.iter().map(|&id| visible(id, 100.0)).chain([last]));
            // The app looks for more work whenever a job returns.
            for _ in 0..3 {
                while let Some(job) = previews.dispatch() {
                    if job.asset == ids[399] {
                        assert!(frame < 40, "overtaken for {frame} frames");
                        return;
                    }
                    running.push(job);
                }
                let job = running.remove(0);
                previews.complete(job.id, read(&job, 1));
            }
        }
        panic!("never ran");
    }

    #[test]
    fn a_job_that_hangs_does_not_stop_smaller_ones() {
        let ids = assets(3);
        let limits = Limits {
            held_bytes: 1 << 30,
            jobs: 3,
            patience: Duration::ZERO,
            ..LIMITS
        };
        let mut previews = Previews::new(limits);
        let demands = [(0, 2000.0), (1, 4000.0), (2, 100.0)].map(|(index, pixels)| Demand {
            distance: index as f64,
            ..visible(ids[index], pixels)
        });
        previews.want(demands);
        for _ in &ids {
            let job = previews.dispatch().unwrap();
            previews.complete(job.id, read(&job, 1));
        }
        let hung = previews.dispatch().unwrap();
        assert_eq!(hung.asset, ids[0]);
        let small = previews.dispatch().unwrap();
        assert_eq!(small.asset, ids[2], "fits beside it");
        previews.complete(small.id, read(&small, 1));
        assert!(previews.dispatch().is_none());
        assert!(previews.is_blocked());
        // The large one comes next once there is room.
        previews.want(demands);
        previews.complete(hung.id, read(&hung, 1));
        assert_eq!(previews.dispatch().unwrap().asset, ids[1]);
        assert!(!previews.is_blocked());
    }

    #[test]
    fn a_file_that_can_be_probed_but_not_decoded_is_given_up() {
        for failure in [Failure::Changing, Failure::Unavailable] {
            let id = assets(1)[0];
            let mut previews = Previews::<Image>::new(LIMITS);
            for round in 1..3 {
                previews.want([visible(id, 100.0)]);
                while let Some(job) = previews.dispatch() {
                    let outcome = match job.work {
                        Work::Probe => read(&job, 1),
                        _ => Outcome::Failed(failure),
                    };
                    previews.complete(job.id, outcome);
                    assert!(previews.stats().decodes <= 3 * round, "retried forever");
                }
                assert_eq!(previews.failure(id), Some(failure));
                assert_eq!(previews.stats().decodes, 3 * round);
                assert!(previews.is_settled());
                previews.recheck();
            }
        }
    }

    #[test]
    fn a_file_replaced_by_something_unreadable_loses_its_preview() {
        let id = assets(1)[0];
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(id, 100.0)]);
        settle(&mut previews, 1);
        previews.recheck();
        previews.want([visible(id, 100.0)]);
        let probe = previews.dispatch().unwrap();
        assert_eq!(probe.work, Work::Probe);
        previews.complete(probe.id, Outcome::Failed(Failure::Unsupported));
        assert_eq!(previews.paint(id, 100.0), None);
        assert_eq!(previews.stats().held_bytes, 0);
    }

    #[test]
    fn a_recheck_also_covers_jobs_that_are_already_running() {
        let id = assets(1)[0];
        // A half-written file fails, but is complete when the user returns.
        let mut previews = Previews::new(LIMITS);
        previews.want([visible(id, 100.0)]);
        let probe = previews.dispatch().unwrap();
        previews.complete(probe.id, read(&probe, 1));
        let decode = previews.dispatch().unwrap();
        previews.recheck();
        previews.complete(decode.id, Outcome::Failed(Failure::Corrupt));
        settle(&mut previews, 2);
        assert_eq!(previews.failure(id), None);
        assert_eq!(previews.paint(id, 100.0).unwrap().revision, 2);

        // A check that began before the latest change does not count for it.
        previews.recheck();
        previews.want([visible(id, 100.0)]);
        let probe = previews.dispatch().unwrap();
        previews.recheck();
        previews.complete(probe.id, read(&probe, 2));
        settle(&mut previews, 3);
        assert_eq!(previews.paint(id, 100.0).unwrap().revision, 3);
    }

    #[test]
    fn uploads_are_spread_over_frames_without_hiding_what_is_ready() {
        let ids = assets(8);
        let mut previews = Previews::new(LIMITS);
        let small: Vec<_> = ids.iter().map(|&id| visible(id, 100.0)).collect();
        let large: Vec<_> = ids.iter().map(|&id| visible(id, 500.0)).collect();
        previews.want(small.clone());
        settle(&mut previews, 1);
        previews.want(small);
        for &id in &ids {
            assert_eq!(previews.paint(id, 100.0).unwrap().side, 128);
        }
        assert!(!previews.postponed());
        previews.want(large.clone());
        settle(&mut previews, 1);
        // One MiB per frame holds one preview of 683 KiB.
        for frame in 1..=8 {
            previews.want(large.clone());
            let sides = ids
                .iter()
                .map(|&id| previews.paint(id, 500.0).unwrap().side);
            let sharp = sides.filter(|&side| side == 512).count();
            assert_eq!(sharp, frame);
            assert_eq!(previews.postponed(), frame < 8);
        }
        // Off screen, the GPU keeps 4 MiB. The rest counts as an upload again.
        previews.want([]);
        previews.want(large);
        let sharp = |&&id: &&AssetId| {
            let image = previews.paint(id, 500.0);
            image.is_some_and(|image| image.side == 512)
        };
        assert_eq!(ids.iter().filter(sharp).count(), 7);
        assert!(previews.postponed());
    }

    #[test]
    fn thousands_of_tiny_previews_are_not_uploaded_in_one_frame() {
        let ids = assets(200);
        let mut previews = Previews::new(LIMITS);
        let demands: Vec<_> = ids.iter().map(|&id| visible(id, 10.0)).collect();
        previews.want(demands.clone());
        settle(&mut previews, 1);
        for frame in 1..=4 {
            previews.want(demands.clone());
            let shown = |&&id: &&AssetId| previews.paint(id, 10.0).is_some();
            let shown = ids.iter().filter(shown).count();
            // One MiB at 16 KiB and some pixels each.
            assert_eq!(shown, (frame * 61).min(200));
            assert_eq!(previews.postponed(), frame < 4);
        }
    }

    /// Any sequence of demand, results, failures, file changes and folder changes
    /// respects every limit, and once input stops everything visible settles on
    /// the newest revision.
    #[test]
    fn random_use_respects_every_limit_and_settles() {
        for seed in 0..150_u64 {
            let mut state = seed;
            let mut random = |limit: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 33) % limit
            };
            let ids = assets(60);
            let mut revisions = vec![1; ids.len()];
            let index = |id| ids.iter().position(|&other| other == id).unwrap();
            let limits = Limits {
                jobs: 3,
                threads: 5,
                held_bytes: 6 * MIB,
                patience: Duration::from_secs(seed % 2 * 600),
                ..LIMITS
            };
            let mut previews = Previews::new(limits);
            let mut running: Vec<(Job, u64)> = Vec::new();
            let mut demands = Vec::new();
            for _ in 0..600 {
                match random(10) {
                    0..3 => {
                        let first = random(60) as usize;
                        let last = (first + random(30) as usize).min(60);
                        let pixels = (20 << random(8)) as f64;
                        demands = ids[first..last]
                            .iter()
                            .map(|&asset| Demand {
                                asset,
                                pixels,
                                distance: random(1000) as f64,
                                selected: random(5) == 0,
                                visible: random(4) != 0,
                            })
                            .collect();
                        previews.want(demands.iter().copied());
                    }
                    3..6 => {
                        for job in previews.dispatch_batch() {
                            let revision = revisions[index(job.asset)];
                            running.push((job, revision));
                        }
                    }
                    6..9 if !running.is_empty() => {
                        let (job, revision) =
                            running.swap_remove(random(running.len() as u64) as usize);
                        let outcome = match random(12) {
                            0 => Outcome::Failed(Failure::Unavailable),
                            1 => Outcome::Failed(Failure::Changing),
                            2 => Outcome::Skipped,
                            3..6 if matches!(job.work, Work::Load(_)) => Outcome::Missing,
                            3..8 if job.work == Work::Probe => match job.source {
                                Some(known) if known == source(revision) => Outcome::Unchanged,
                                _ => found(revision, job.side.min(OVERVIEW_SIDE)),
                            },
                            _ if job.cancelled.load(Ordering::Relaxed) && random(2) == 0 => {
                                Outcome::Cancelled
                            }
                            _ => read(&job, revision),
                        };
                        previews.complete(job.id, outcome);
                    }
                    9 => match random(20) {
                        0 => {
                            previews.clear();
                            demands.clear();
                        }
                        1..4 => {
                            revisions[random(60) as usize] += 1;
                            previews.recheck();
                        }
                        _ => {
                            for demand in &demands {
                                previews.paint(demand.asset, demand.pixels);
                            }
                        }
                    },
                    _ => {}
                }
                let stats = previews.stats();
                assert!(stats.held_bytes <= limits.held_bytes);
                let (threads, active) = previews.threads();
                assert!(threads <= limits.threads && active <= limits.jobs);
                assert_eq!(stats.running, running.len());
                let alone = stats.running == 1 || stats.working_bytes <= limits.working_bytes;
                assert!(alone || stats.working_bytes <= 96 * MIB, "{stats:?}");
                let held = previews.entries.values().flat_map(|entry| &entry.held);
                assert_eq!(held.map(|held| held.bytes).sum::<u64>(), stats.held_bytes);
            }

            previews.recheck();
            for (job, revision) in running.drain(..) {
                previews.complete(job.id, read(&job, revision));
            }
            // Probing reveals sizes, which can leave room for more.
            for _ in 0..4 {
                previews.want(demands.iter().copied());
                while let Some(job) = previews.dispatch() {
                    let revision = revisions[index(job.asset)];
                    previews.complete(job.id, read(&job, revision));
                }
            }
            previews.want(demands.iter().copied());
            assert!(previews.is_settled());
            for demand in demands.iter().filter(|demand| demand.visible) {
                previews.uploaded_bytes = 0;
                let image = previews
                    .paint(demand.asset, demand.pixels)
                    .expect("settled");
                assert_eq!(image.revision, revisions[index(demand.asset)]);
            }
        }
    }

    /// Milliseconds until each of `count` files on screen is found in the cache,
    /// nearest first, if looking at one takes `latency(index)` milliseconds.
    /// Follows what the app does with batches: one ends after [`BATCH_TIME`], and
    /// after 100 ms it gives back what it has not begun.
    fn shown_after(count: usize, latency: impl Fn(usize) -> f64) -> Vec<f64> {
        const PATIENCE: f64 = 100.0;
        let ids = assets(count);
        let index = |asset| ids.iter().position(|&id| id == asset).unwrap();
        let mut previews = Previews::<Image>::new(Limits {
            held_bytes: 256 * MIB,
            jobs: 6,
            threads: 12,
            ..LIMITS
        });
        previews.want(ids.iter().map(|&id| Demand {
            distance: index(id) as f64,
            ..visible(id, 100.0)
        }));
        let (mut now, mut shown) = (0.0, vec![f64::MAX; count]);
        // When the app hears of these results, and what the batch says of its pace.
        type Results = Vec<(Job, bool)>;
        let mut events: Vec<(f64, Results, (usize, f64))> = Vec::new();
        loop {
            loop {
                let batch = previews.dispatch_batch();
                if batch.is_empty() {
                    break;
                }
                let (mut elapsed, mut in_time, mut late) = (0.0, Vec::new(), Vec::new());
                let (shared, mut begun) = (batch.len() > 1, 0);
                for job in batch {
                    let begins = elapsed < BATCH_TIME.as_secs_f64() * 1e3;
                    if begins {
                        elapsed += latency(index(job.asset));
                        begun += 1;
                    }
                    match shared && begins && elapsed > PATIENCE {
                        true => late.push((job, true)),
                        false => in_time.push((job, begins)),
                    }
                }
                let at = |time| now + time;
                if !late.is_empty() {
                    events.push((at(elapsed), late, (1, elapsed)));
                    elapsed = PATIENCE;
                    begun = 1;
                }
                events.push((at(elapsed), in_time, (begun, elapsed)));
            }
            events.sort_by(|a, b| b.0.total_cmp(&a.0));
            let Some((at, results, (jobs, time))) = events.pop() else {
                return shown;
            };
            now = at;
            previews.pace(jobs, Duration::from_secs_f64(time / 1e3));
            for (job, done) in results {
                let outcome = match done {
                    true => found(1, 128),
                    false => Outcome::Skipped,
                };
                if done {
                    shown[index(job.asset)] = now;
                }
                previews.complete(job.id, outcome);
            }
        }
    }

    #[test]
    fn slow_files_are_read_in_parallel_and_the_nearest_first() {
        let last = |shown: &[f64]| shown.iter().copied().fold(0.0, f64::max);
        // Six at a time, in as many rounds as that takes.
        assert!(last(&shown_after(20, |_| 50.0)) <= 200.0);
        assert!(last(&shown_after(1_000, |_| 50.0)[..32]) <= 300.0);
        // Quick ones share threads, once that is known.
        assert!(last(&shown_after(1_000, |_| 0.1)) < 25.0);
    }

    #[test]
    fn a_file_that_hangs_holds_back_no_other_for_long() {
        for hung in [2, 50, 150] {
            let shown = shown_after(200, |index| if index == hung { 60_000.0 } else { 0.1 });
            let late = |&index: &usize| shown[index] > 250.0;
            assert_eq!((0..200).filter(late).collect::<Vec<_>>(), [hung]);
        }
    }
}
