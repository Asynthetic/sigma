//! Where a workspace looks for its media after it, the media or a disk has moved.
//! Cameras reuse names, and some write files of one size only.

use std::{
    fs::{self, File},
    os::unix::fs::DirEntryExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};

use visual_manager_core::{
    discovery::{Discovery, Limits, Poll},
    document::{Asset, Document, Key, Root},
    identity::Locator,
    store::{self, Replace},
    survey,
    workspace::{Ingestion, Workspace},
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-relocation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const COUNT: u64 = 40;

/// Files named as by a camera. `size` and `hour` tell apart what is in them and
/// when it was taken.
fn photos(folder: &Path, size: impl Fn(u64) -> u64, hour: u64) {
    fs::create_dir_all(folder).unwrap();
    for index in 0..COUNT {
        // Emptying a file first would give it another number on exFAT.
        let mut options = File::options();
        options.write(true).create(true).truncate(false);
        let path = folder.join(format!("DSCF{index:04}.RAF"));
        let file = options.open(path).unwrap();
        file.set_len(size(index)).unwrap();
        let taken = Duration::from_secs(1_600_000_000 + hour * 3600 + index);
        file.set_modified(SystemTime::UNIX_EPOCH + taken).unwrap();
    }
}

/// A workspace of everything in `media`, saved at `path`.
fn workspace(path: &Path, media: &Path) {
    let mut document = Document::new();
    document.root = Some(Root {
        path: media.into(),
        scan: true,
    });
    let mut files: Vec<_> = fs::read_dir(media)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        // As discovery does. They all have one size and look like proof.
        .filter(|path| {
            !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("._")
        })
        .collect();
    files.sort();
    for (index, file) in files.into_iter().enumerate() {
        document.assets.push(Asset {
            key: Key(index as u64 + 1),
            revision: survey::look(&file).unwrap().revision,
            locator: Locator::new(file),
            pixels: None,
            flagged: false,
        });
    }
    document.next_key = document.assets.len() as u64 + 1;
    store::save(&document, path, Replace::Nothing).unwrap();
}

fn root(path: &Path) -> PathBuf {
    let document = store::open(&store::read(path).unwrap()).unwrap();
    document.root.unwrap().path
}

fn varied(index: u64) -> u64 {
    8_000_000 + index * 7919
}

fn uniform(_: u64) -> u64 {
    50_000_000
}

/// The workspace moves from `project` to `desk`, which has a folder of the same
/// name. Returns where it finds its media, relative to all of that.
fn moved(prepare: impl Fn(&Folder)) -> String {
    let folder = Folder::new();
    photos(&folder.at("project/DCIM"), varied, 0);
    prepare(&folder);
    let saved = folder.at("project/a.vmanager");
    if !saved.exists() {
        workspace(&saved, &folder.at("project/DCIM"));
    }
    fs::create_dir_all(folder.at("desk")).unwrap();
    fs::rename(saved, folder.at("desk/a.vmanager")).unwrap();
    let root = root(&folder.at("desk/a.vmanager"));
    root.strip_prefix(&folder.0).unwrap().display().to_string()
}

fn save(folder: &Folder) {
    workspace(&folder.at("project/a.vmanager"), &folder.at("project/DCIM"));
}

#[test]
fn other_photos_with_the_same_names_are_not_taken_for_the_missing_ones() {
    let found = moved(|folder| {
        save(folder);
        // The disk with the media is not connected.
        fs::remove_dir_all(folder.at("project/DCIM")).unwrap();
        photos(&folder.at("desk/DCIM"), |index| varied(index) + 1, 5);
    });
    assert_eq!(found, "project/DCIM");
}

#[test]
fn photos_of_one_size_need_another_reason_to_be_the_same() {
    let uncompressed = |hour, connected: bool| {
        moved(|folder| {
            photos(&folder.at("project/DCIM"), uniform, 0);
            save(folder);
            photos(&folder.at("desk/DCIM"), uniform, hour);
            if !connected {
                fs::remove_dir_all(folder.at("project/DCIM")).unwrap();
            }
        })
    };
    assert_eq!(uncompressed(5, false), "project/DCIM", "taken later");
    assert_eq!(uncompressed(5, true), "project/DCIM", "both are there");
    assert_eq!(uncompressed(0, false), "desk/DCIM", "moved with its times");
}

#[test]
fn a_few_that_fit_by_chance_do_not_decide_for_the_rest() {
    let found = moved(|folder| {
        save(folder);
        fs::remove_dir_all(folder.at("project/DCIM")).unwrap();
        let mostly_other = |index| varied(index) + u64::from(index % 4 != 0);
        photos(&folder.at("desk/DCIM"), mostly_other, 5);
    });
    assert_eq!(found, "project/DCIM");
}

#[test]
fn copies_are_recognized_with_and_without_their_times() {
    for hour in [0, 5] {
        let found = moved(|folder| {
            save(folder);
            fs::remove_dir_all(folder.at("project/DCIM")).unwrap();
            photos(&folder.at("desk/DCIM"), varied, hour);
        });
        assert_eq!(found, "desk/DCIM", "{hour}");
    }
}

#[test]
fn the_very_files_win_over_ones_that_only_have_their_size() {
    let both = |hour| {
        moved(|folder| {
            save(folder);
            photos(&folder.at("desk/DCIM"), varied, hour);
        })
    };
    assert_eq!(both(5), "project/DCIM");
    // An exact copy beside the workspace belongs to it.
    assert_eq!(both(0), "desk/DCIM");
}

/// Opens a workspace and looks for its files.
fn exchanged(path: &Path) -> usize {
    let document = store::open(&store::read(path).unwrap()).unwrap();
    let folder = document.root.clone().unwrap().path;
    let mut workspace = Workspace::default();
    workspace.restore(document);
    let mut discovery = Discovery::default();
    let limits = Limits {
        max_entries: 1000,
        max_depth: 8,
    };
    let known = workspace.known();
    let volumes = workspace.volumes().to_vec();
    let generation = discovery
        .survey(Some(folder), limits, known, volumes)
        .expect("a reader");
    workspace.resume(generation);
    while !matches!(workspace.ingestion(), Ingestion::Ended(..)) {
        match discovery.poll() {
            Poll::Batch(batch) => drop(workspace.apply(batch)),
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    workspace.exchanged()
}

#[test]
fn another_disk_in_the_same_place_does_not_go_unnoticed() {
    let folder = Folder::new();
    let (media, path) = (folder.at("disk/DCIM"), folder.at("a.vmanager"));
    photos(&media, varied, 0);
    workspace(&path, &media);
    assert_eq!(exchanged(&path), 0);

    // One that was edited in place, and one that only got another time.
    let file = File::options()
        .append(true)
        .open(media.join("DSCF0003.RAF"));
    file.unwrap().set_len(5).unwrap();
    let file = File::options()
        .append(true)
        .open(media.join("DSCF0004.RAF"));
    file.unwrap().set_modified(SystemTime::now()).unwrap();
    assert_eq!(exchanged(&path), 0);

    fs::rename(folder.at("disk"), folder.at("unplugged")).unwrap();
    photos(&media, |index| varied(index) + 1, 5);
    assert_eq!(exchanged(&path), COUNT as usize);
}

#[test]
fn another_disk_that_numbers_its_files_alike_does_not_go_unnoticed() {
    let folder = Folder::new();
    let (media, path) = (folder.at("disk/DCIM"), folder.at("a.vmanager"));
    photos(&media, varied, 0);
    workspace(&path, &media);
    // Writing into the same files keeps their numbers. Cards that were filled in
    // the same order have the same numbers too.
    let numbers = || -> Vec<_> {
        let mut entries: Vec<_> = fs::read_dir(&media).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.path());
        entries.iter().map(|entry| entry.ino()).collect()
    };
    let before = numbers();
    photos(&media, |index| varied(index) + 1, 5);
    assert_eq!(numbers(), before);
    assert_eq!(exchanged(&path), COUNT as usize);
}
