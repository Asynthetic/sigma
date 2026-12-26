//! Discovery and workspace behavior against real temporary directories.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use visual_manager_core::{
    discovery::{BATCH_SIZE, Batch, Discovery, Limits, Poll, Progress, QUEUE_BATCHES, ScanEnd},
    identity::Observation,
    layout,
    workspace::{Ingestion, Workspace},
};

const LIMITS: Limits = Limits {
    max_entries: 100_000,
    max_depth: 16,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-ingestion-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, []).unwrap();
        path
    }

    fn files(&self, count: usize) {
        for index in 0..count {
            self.file(format!("{index:05}"));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn next(discovery: &mut Discovery) -> Option<Batch> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match discovery.poll() {
            Poll::Batch(batch) => return Some(batch),
            Poll::Idle => return None,
            Poll::Pending => {
                assert!(Instant::now() < deadline, "discovery stalled");
                thread::sleep(Duration::from_micros(200));
            }
        }
    }
}

fn drain(discovery: &mut Discovery) -> (Vec<Observation>, Progress, ScanEnd) {
    let mut observations = Vec::new();
    while let Some(batch) = next(discovery) {
        observations.extend(batch.observations);
        if let Some(end) = batch.end {
            assert!(matches!(discovery.poll(), Poll::Idle));
            return (observations, batch.progress, end);
        }
    }
    panic!("no final batch");
}

fn scan(root: &Path, limits: Limits) -> (Vec<Observation>, Progress, ScanEnd) {
    let mut discovery = Discovery::default();
    discovery.start(root.into(), limits).unwrap();
    drain(&mut discovery)
}

fn paths(observations: &[Observation]) -> BTreeSet<&Path> {
    observations
        .iter()
        .map(|observation| observation.locator.as_path())
        .collect()
}

#[test]
fn recursion_stops_at_the_depth_limit_and_reports_what_it_left_out() {
    let fixture = Fixture::new();
    let top = fixture.file("top");
    let one = fixture.file("a/one");
    let two = fixture.file("a/b/two");

    let (all, progress, end) = scan(&fixture.0, LIMITS);
    assert_eq!(end, ScanEnd::Exhausted);
    assert_eq!(paths(&all), BTreeSet::from([&*top, &*one, &*two]));
    assert_eq!((progress.directories, progress.depth_limited), (3, 0));

    let limited = |max_depth| {
        let limits = Limits {
            max_depth,
            ..LIMITS
        };
        scan(&fixture.0, limits)
    };
    let (found, progress, _) = limited(1);
    assert_eq!(paths(&found), BTreeSet::from([&*top, &*one]));
    assert_eq!(progress.depth_limited, 1);
    let (found, progress, _) = limited(0);
    assert_eq!(paths(&found), BTreeSet::from([&*top]));
    assert_eq!((progress.directories, progress.depth_limited), (1, 1));
}

#[test]
fn the_entry_limit_spans_directories_and_keeps_partial_results() {
    let fixture = Fixture::new();
    fixture.file("a/1");
    fixture.file("a/2");
    fixture.file("b/3");
    // Two directories plus three files.
    for (max_entries, end) in [
        (4, ScanEnd::EntryLimit),
        (5, ScanEnd::Exhausted),
        (0, ScanEnd::EntryLimit),
    ] {
        let limits = Limits {
            max_entries,
            ..LIMITS
        };
        let (found, progress, actual) = scan(&fixture.0, limits);
        assert_eq!(actual, end);
        assert_eq!(progress.entries, max_entries);
        assert_eq!(found.len(), max_entries.saturating_sub(2));
    }
}

#[test]
fn batches_are_bounded_sorted_and_carry_running_totals() {
    let fixture = Fixture::new();
    fixture.files(BATCH_SIZE * 2 + 10);
    let mut discovery = Discovery::default();
    let generation = discovery.start(fixture.0.clone(), LIMITS).unwrap();
    let (mut total, mut batches) = (0, 0);
    while let Some(batch) = next(&mut discovery) {
        assert_eq!(batch.generation, generation);
        assert!(batch.observations.len() <= BATCH_SIZE);
        assert!(
            batch
                .observations
                .is_sorted_by(|a, b| a.locator < b.locator)
        );
        total += batch.observations.len();
        batches += 1;
        assert_eq!(batch.progress.files, total);
    }
    assert_eq!(total, BATCH_SIZE * 2 + 10);
    assert!(batches >= 3);
}

#[test]
fn a_slow_consumer_still_receives_everything() {
    let fixture = Fixture::new();
    let count = BATCH_SIZE * (QUEUE_BATCHES + 4);
    fixture.files(count);
    let mut discovery = Discovery::default();
    discovery.start(fixture.0.clone(), LIMITS).unwrap();
    thread::sleep(Duration::from_millis(100));
    let (found, _, end) = drain(&mut discovery);
    assert_eq!(end, ScanEnd::Exhausted);
    assert_eq!(paths(&found).len(), count);
}

#[test]
fn replacing_a_traversal_that_is_blocked_on_its_queue_delivers_only_the_new_one() {
    let (old, new) = (Fixture::new(), Fixture::new());
    old.files(BATCH_SIZE * (QUEUE_BATCHES + 2));
    let expected = new.file("only");
    let mut discovery = Discovery::default();
    // More replacements than readers, each leaving a full queue behind.
    for _ in 0..4 {
        discovery.start(old.0.clone(), LIMITS).unwrap();
        thread::sleep(Duration::from_millis(30));
    }
    let generation = discovery.start(new.0.clone(), LIMITS).unwrap();
    let batch = next(&mut discovery).unwrap();
    assert_eq!(batch.generation, generation);
    assert_eq!(paths(&batch.observations), BTreeSet::from([&*expected]));
}

#[test]
fn stopping_and_dropping_return_without_waiting_for_a_blocked_reader() {
    let fixture = Fixture::new();
    fixture.files(BATCH_SIZE * (QUEUE_BATCHES + 2));
    let mut discovery = Discovery::default();
    discovery.start(fixture.0.clone(), LIMITS).unwrap();
    assert!(next(&mut discovery).is_some());
    discovery.stop();
    assert!(matches!(discovery.poll(), Poll::Idle));

    discovery.start(fixture.0.clone(), LIMITS).unwrap();
    thread::sleep(Duration::from_millis(30));
    let start = Instant::now();
    drop(discovery);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn unusable_roots_end_with_a_reason() {
    let fixture = Fixture::new();
    let file = fixture.file("file");
    for root in [
        fixture.0.join("missing"),
        file,
        PathBuf::new(),
        PathBuf::from("nul\0byte"),
        fixture.0.join("x".repeat(5_000)),
    ] {
        let (found, progress, end) = scan(&root, LIMITS);
        assert!(found.is_empty());
        assert_eq!(progress, Progress::default());
        assert!(matches!(end, ScanEnd::RootUnavailable(_)), "{root:?}");
    }
}

#[cfg(unix)]
#[test]
fn symlinks_are_counted_but_never_followed_or_accepted_as_a_root() {
    use std::os::unix::fs::symlink;
    let (fixture, outside) = (Fixture::new(), Fixture::new());
    outside.file("secret");
    let inside = fixture.file("dir/inside");
    symlink(&inside, fixture.0.join("file-link")).unwrap();
    symlink(&fixture.0, fixture.0.join("dir/cycle")).unwrap();
    symlink(&outside.0, fixture.0.join("escape")).unwrap();
    symlink("nowhere", fixture.0.join("broken")).unwrap();

    let (found, progress, end) = scan(&fixture.0, LIMITS);
    assert_eq!(end, ScanEnd::Exhausted);
    assert_eq!(paths(&found), BTreeSet::from([&*inside]));
    assert_eq!((progress.skipped_links, progress.errors), (4, 0));
    let (_, _, end) = scan(&fixture.0.join("escape"), LIMITS);
    assert!(matches!(end, ScanEnd::RootUnavailable(_)));
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_is_reported_and_its_siblings_are_still_found() {
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt};
    let fixture = Fixture::new();
    fixture.file("locked/hidden");
    let open = fixture.file("open/visible");
    let locked = fixture.0.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_anyway = fs::read_dir(&locked).is_ok(); // Running as root.
    let (found, progress, end) = scan(&fixture.0, LIMITS);
    let (_, _, locked_root) = scan(&locked, LIMITS);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    if readable_anyway {
        return;
    }
    assert_eq!(end, ScanEnd::Exhausted);
    assert_eq!(paths(&found), BTreeSet::from([&*open]));
    assert_eq!(progress.errors, 1);
    let (locator, kind) = progress.first_error.unwrap();
    assert_eq!(
        (locator.as_path(), kind),
        (&*locked, ErrorKind::PermissionDenied)
    );
    assert!(matches!(locked_root, ScanEnd::RootUnavailable(_)));
}

#[cfg(unix)]
#[test]
fn a_directory_that_can_be_listed_but_not_searched_yields_files_without_keys() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let file = fixture.file("listed/file");
    let listed = fixture.0.join("listed");
    fs::set_permissions(&listed, fs::Permissions::from_mode(0o400)).unwrap();
    let searchable_anyway = fs::metadata(&file).is_ok(); // Running as root.
    let (found, _, end) = scan(&listed, LIMITS);
    fs::set_permissions(&listed, fs::Permissions::from_mode(0o700)).unwrap();
    if searchable_anyway {
        return;
    }
    assert_eq!(end, ScanEnd::Exhausted);
    assert_eq!(paths(&found), BTreeSet::from([&*file]));
    assert_eq!(found[0].file_key, None);
}

#[cfg(unix)]
#[test]
fn hard_links_and_renames_share_a_file_key() {
    let fixture = Fixture::new();
    let original = fixture.file("original");
    fs::hard_link(&original, fixture.0.join("alias")).unwrap();
    fixture.file("other");
    let (found, ..) = scan(&fixture.0, LIMITS);
    let key = |observations: &[Observation], name: &str| {
        let path = fixture.0.join(name);
        observations
            .iter()
            .find(|observation| observation.locator.as_path() == path)
            .and_then(|observation| observation.file_key)
            .expect("observed with a key")
    };
    assert_eq!(key(&found, "original"), key(&found, "alias"));
    assert_ne!(key(&found, "original"), key(&found, "other"));

    fs::rename(&original, fixture.0.join("renamed")).unwrap();
    let (after, ..) = scan(&fixture.0, LIMITS);
    assert_eq!(key(&after, "renamed"), key(&found, "original"));
}

#[test]
fn names_differing_only_by_case_follow_the_volume() {
    let fixture = Fixture::new();
    fixture.file("Photo.png");
    let insensitive = fixture.0.join("photo.PNG").exists();
    fixture.file("photo.PNG");
    let (found, ..) = scan(&fixture.0, LIMITS);
    assert_eq!(found.len(), if insensitive { 1 } else { 2 });
    assert!(paths(&found).contains(&*fixture.0.join("Photo.png")));
}

/// macOS filesystems reject these names, so only Linux can store one.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_filenames_survive_discovery() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let fixture = Fixture::new();
    let path = fixture.file(OsStr::from_bytes(b"dir-\xfe/file-\xff"));
    let (found, ..) = scan(&fixture.0, LIMITS);
    assert_eq!(paths(&found), BTreeSet::from([&*path]));
}

#[test]
fn discovery_leaves_file_contents_and_modification_times_alone() {
    let fixture = Fixture::new();
    let path = fixture.0.join("file");
    fs::write(&path, b"original").unwrap();
    let state = || {
        let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        (
            fs::read(&path).unwrap(),
            modified(&path),
            modified(&fixture.0),
        )
    };
    let before = state();
    scan(&fixture.0, LIMITS);
    assert_eq!(state(), before);
}

#[test]
fn ingestion_keeps_placed_objects_and_ignores_stale_or_late_batches() {
    let (first, second) = (Fixture::new(), Fixture::new());
    first.files(BATCH_SIZE + 1);
    second.file("current");
    let mut discovery = Discovery::default();
    let mut workspace = Workspace::default();

    let first_generation = discovery.start(first.0.clone(), LIMITS).unwrap();
    workspace.begin(first_generation, first.0.clone());
    let added = workspace
        .apply(next(&mut discovery).unwrap())
        .unwrap()
        .added;
    let id = workspace.objects_of(added[7]).next().unwrap();
    assert_eq!(workspace.scene().get(id).unwrap().bounds, layout::slot(7));
    let moved = layout::slot(BATCH_SIZE * 9);
    workspace.scene_mut().set_bounds(id, moved);
    let held = next(&mut discovery).unwrap();
    let late = Batch {
        generation: held.generation,
        observations: held.observations.clone(),
        progress: held.progress.clone(),
        findings: Vec::new(),
        volumes: Vec::new(),
        flushed_at: Instant::now(),
        end: None,
    };
    let more = workspace.apply(held).unwrap().added;
    assert_eq!(added.len() + more.len(), BATCH_SIZE + 1);
    let object = workspace.scene().get(id).unwrap();
    assert_eq!((object.bounds, object.payload.asset), (moved, added[7]));
    let last = workspace.objects_of(*more.last().unwrap()).next().unwrap();
    assert_eq!(
        workspace.scene().get(last).unwrap().bounds,
        layout::slot(BATCH_SIZE)
    );
    assert!(matches!(
        workspace.ingestion(),
        Ingestion::Ended(_, ScanEnd::Exhausted)
    ));
    assert!(workspace.apply(late).is_none(), "after the end");

    workspace.close();
    assert!(workspace.scene().objects().is_empty());
    assert!(matches!(workspace.ingestion(), Ingestion::None));

    let current = discovery.start(second.0.clone(), LIMITS).unwrap();
    workspace.begin(current, second.0.clone());
    assert!(workspace.scene().get(id).is_none());
    assert!(workspace.catalog().get(added[0]).is_none());
    let stale = Batch {
        generation: first_generation,
        observations: Vec::new(),
        progress: Progress::default(),
        findings: Vec::new(),
        volumes: Vec::new(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::EntryLimit),
    };
    assert!(stale.generation < current);
    assert!(workspace.apply(stale).is_none(), "from an older generation");
    assert!(workspace.scene().objects().is_empty());

    let batch = next(&mut discovery).unwrap();
    let duplicated = Batch {
        generation: batch.generation,
        observations: [batch.observations.clone(), batch.observations.clone()].concat(),
        progress: batch.progress.clone(),
        findings: Vec::new(),
        volumes: Vec::new(),
        flushed_at: Instant::now(),
        end: None,
    };
    assert_eq!(workspace.apply(duplicated).unwrap().added.len(), 1);
    assert_eq!(workspace.apply(batch).unwrap().added.len(), 0);
    assert_eq!(workspace.scene().objects().len(), 1);
}

/// macOS writes these on volumes such as the exFAT of camera cards.
#[test]
fn files_that_macos_makes_for_itself_are_left_out() {
    let fixture = Fixture::new();
    for name in ["IMG_1.JPG", "._IMG_1.JPG", ".DS_Store", "sub/._IMG_2.JPG"] {
        fixture.file(name);
    }
    // Hidden, but someone made them.
    fixture.file(".hidden.jpg");
    fixture.file(".DS_Store.jpg");
    let (found, progress, _) = scan(&fixture.0, LIMITS);
    let names: Vec<_> = paths(&found)
        .into_iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, [".DS_Store.jpg", ".hidden.jpg", "IMG_1.JPG"]);
    assert_eq!((progress.files, progress.errors), (3, 0));
}
