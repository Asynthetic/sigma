//! Defects that an independent review of the workspaces found. Each test failed
//! before its fix.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use visual_manager_core::{
    canvas::{Canvas, Press},
    discovery::{Batch, Discovery, Limits, Poll, Progress, ScanEnd},
    document::{self, Document},
    geometry::{Point, Size},
    identity::Locator,
    legacy,
    recovery::Recovery,
    store::{self, Replace},
    survey::{self, Finding},
    workspace::{Ingestion, Presence, Workspace},
};

const LIMITS: Limits = Limits {
    max_entries: 10_000,
    max_depth: 8,
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-review-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn finish(discovery: &mut Discovery, workspace: &mut Workspace) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(workspace.ingestion(), Ingestion::Running(_)) {
        assert!(Instant::now() < deadline, "stalled");
        match discovery.poll() {
            Poll::Batch(batch) => {
                workspace.apply(batch).unwrap();
            }
            _ => thread::sleep(Duration::from_millis(1)),
        }
    }
}
fn open_folder(path: &Path) -> Workspace {
    let (mut d, mut w) = (Discovery::default(), Workspace::default());
    let generation = d.start(path.into(), LIMITS).unwrap();
    w.begin(generation, path.into());
    finish(&mut d, &mut w);
    w
}
fn survey(w: &mut Workspace) {
    let mut d = Discovery::default();
    let root = w.root().filter(|r| r.scan).map(|r| r.path.clone());
    let generation = d
        .survey(root, LIMITS, w.known(), w.volumes().to_vec())
        .unwrap();
    w.resume(generation);
    finish(&mut d, w);
}
fn canvas() -> Canvas {
    let mut c = Canvas::default();
    c.set_viewport(Size {
        width: 1200.,
        height: 800.,
    });
    c
}
fn save(w: &Workspace, path: &Path) -> Result<store::Saved, store::SaveError> {
    store::save(&w.snapshot(canvas().looks_at()), path, Replace::Any)
}
fn load(path: &Path) -> Workspace {
    let document = store::open(&store::read(path).unwrap()).unwrap();
    let mut w = Workspace::default();
    w.restore(document);
    w
}
fn paths(w: &Workspace) -> Vec<PathBuf> {
    w.scene()
        .paint_order()
        .map(|o| w.locator(o.id).unwrap().as_path().into())
        .collect()
}

#[test]
fn a_workspace_with_a_relative_folder_can_be_opened_again() {
    let folder = Folder::new();
    // What `visual-manager-native photos` leads to: Root { path: "photos" }.
    let mut d = Discovery::default();
    let mut w = Workspace::default();
    let generation = d.start("tests".into(), LIMITS).unwrap();
    w.begin(generation, "tests".into());
    finish(&mut d, &mut w);
    assert!(!w.catalog().is_empty());
    let file = folder.0.join("a.vmanager");
    if save(&w, &file).is_err() {
        return;
    } // Refusing would be fine.
    let read = store::open(&store::read(&file).unwrap());
    assert!(
        read.is_ok(),
        "saved, but cannot be opened: {}",
        read.unwrap_err()
    );
}

/// The user locates a missing file while "Look for Files Again" is still
/// reading, and the file has come back at its old place meanwhile.
fn relinked_during_survey() -> (Folder, Workspace, Discovery) {
    let folder = Folder::new();
    let old = folder.file("media/a.txt", "a");
    folder.file("media/b.txt", "b");
    let copy = folder.file("copy/a.txt", "a");
    let mut w = open_folder(&folder.0.join("media"));
    fs::remove_file(&old).unwrap();
    survey(&mut w);
    let id = w.absent()[0].id;
    fs::write(&old, "a").unwrap(); // Its disk is connected again.
    let mut d = Discovery::default();
    let root = w.root().map(|r| r.path.clone());
    let generation = d.survey(root, LIMITS, w.known(), Vec::new()).unwrap();
    w.resume(generation);
    assert!(
        matches!(w.presence(id), Some(Presence::Absent(_))),
        "can be located"
    );
    w.relink(id, survey::look(&copy).unwrap()).unwrap();
    (folder, w, d)
}

#[test]
fn relinking_during_a_survey_keeps_one_record_per_asset() {
    let (_folder, mut w, mut d) = relinked_during_survey();
    finish(&mut d, &mut w);
    let assets = w.catalog().len();
    assert_eq!(w.known().len(), assets, "assets without a record");
}

#[test]
fn relinking_during_a_survey_does_not_crash_the_next_one() {
    let (folder, mut w, mut d) = relinked_during_survey();
    folder.file("media/new.txt", "new");
    finish(&mut d, &mut w);
    survey(&mut w); // ⌘R again
    w.snapshot(canvas().looks_at());
}

#[test]
fn a_name_that_only_changed_its_case_is_the_same_file() {
    let folder = Folder::new();
    let old = folder.file("media/IMG_1.JPG", "a");
    let mut w = open_folder(&folder.0.join("media"));
    fs::rename(&old, folder.0.join("media/img_1.jpg")).unwrap();
    survey(&mut w);
    assert_eq!(paths(&w).len(), 1, "{:?}", paths(&w));
}

/// Other systems take the two forms for two names.
#[cfg(target_os = "macos")]
#[test]
fn a_name_in_another_normal_form_is_the_same_file() {
    let folder = Folder::new();
    let media = folder.0.join("media");
    folder.file("media/caf\u{e9}.jpg", "a");
    let w = open_folder(&media);
    let file = folder.0.join("a.vmanager");
    save(&w, &file).unwrap();
    // Copied back from a backup that decomposes names.
    fs::remove_file(media.join("caf\u{e9}.jpg")).unwrap();
    fs::write(media.join("cafe\u{301}.jpg"), "a").unwrap();
    let mut w = load(&file);
    survey(&mut w);
    assert_eq!(paths(&w).len(), 1, "{:?}", paths(&w));
}

#[test]
fn moving_only_the_document_does_not_swap_in_other_files() {
    let folder = Folder::new();
    folder.file("a/media/IMG_0001.jpg", "the original photo");
    folder.file(
        "b/media/IMG_0001.jpg",
        "something else entirely, of another size",
    );
    let w = open_folder(&folder.0.join("a/media"));
    let before = folder.0.join("a/w.vmanager");
    save(&w, &before).unwrap();
    let after = folder.0.join("b/w.vmanager");
    fs::rename(&before, &after).unwrap();
    let w = load(&after);
    assert_eq!(paths(&w), [folder.0.join("a/media/IMG_0001.jpg")]);
}

#[test]
fn equal_states_mean_equal_contents_when_a_size_arrives_after_a_resize() {
    let folder = Folder::new();
    folder.file("a.jpg", "a");
    let mut w = open_folder(&folder.0);
    let mut c = canvas();
    let id = w.scene().objects()[0].id;
    let asset = w.scene().objects()[0].payload.asset;
    c.select([id].into_iter().collect());
    let corner = c.camera().to_screen(Point { x: 160., y: 160. });
    c.press(w.scene(), corner, Press::default());
    c.drag(
        w.scene_mut(),
        Point {
            x: corner.x + 160.,
            y: corner.y + 160.,
        },
    );
    c.release(w.scene());
    for edit in c.take_edits() {
        w.commit(edit);
    }
    w.learn_size(&mut c, asset, 2000, 1000); // The preview arrives.
    let (saved, bounds) = (w.state(), w.scene().get(id).unwrap().bounds);
    assert_eq!((bounds.width, bounds.height), (320., 320.));
    assert!(w.undo(&mut c));
    assert!(w.redo(&mut c));
    assert_eq!(w.state(), saved, "counts as saved");
    assert_eq!(
        w.scene().get(id).unwrap().bounds,
        bounds,
        "but looks different"
    );
}

#[test]
fn an_imported_canvas_can_be_opened_after_saving_whatever_is_nested_in_it() {
    let folder = Folder::new();
    // Depth accepted by the reader: 128 in total.
    for depth in 1..125 {
        let nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let text = format!(
            r#"{{"items":[{{"id":"a","type":"image","filePath":"a.jpg","x":0,"y":0,"width":1,"height":1,"note":{nested}}}]}}"#
        );
        let Ok(import) = legacy::import(text.as_bytes(), &folder.0) else {
            continue;
        };
        let file = folder.0.join("a.vmanager");
        store::save(&import.document, &file, Replace::Any).unwrap();
        let read = store::open(&store::read(&file).unwrap());
        assert!(read.is_ok(), "depth {depth}: {}", read.unwrap_err());
    }
}

#[test]
fn an_imported_canvas_can_be_saved_if_it_was_accepted() {
    let folder = Folder::new();
    let text = r#"{"items":[{"id":"a","type":"image","filePath":"a.jpg","x":1e13,"y":0,"width":1,"height":1}]}"#;
    let Ok(import) = legacy::import(text.as_bytes(), &folder.0) else {
        return;
    };
    store::save(&import.document, &folder.0.join("a.vmanager"), Replace::Any).unwrap();
}

#[test]
fn a_linked_picture_of_the_old_app_is_not_missing() {
    let folder = Folder::new();
    let real = folder.file("real/a.jpg", "a");
    std::os::unix::fs::symlink(&real, folder.0.join("a.jpg")).unwrap();
    let text = r#"{"items":[{"id":"a","type":"image","filePath":"a.jpg","x":0,"y":0,"width":1,"height":1}]}"#;
    let import = legacy::import(text.as_bytes(), &folder.0).unwrap();
    let mut w = Workspace::default();
    w.restore(import.document);
    survey(&mut w);
    let id = w.known()[0].id;
    assert_eq!(w.presence(id), Some(Presence::Found));
}

#[test]
fn accepted_counters_still_allow_a_save_after_one_more_file() {
    for (key, slot) in [(1_u64 << 53, 0_usize), (10, 1 << 36), (1 << 52, 1 << 35)] {
        let folder = Folder::new();
        folder.file("media/a.txt", "a");
        let text = format!(
            r#"{{"format":"visual-manager-workspace","version":1,"id":"{:032x}","paths":"unix","next_key":{key},"next_slot":{slot},"root":{{"path":{:?},"scan":true}},"assets":[],"objects":[]}}"#,
            1,
            folder.0.join("media")
        );
        let mut w = Workspace::default();
        let Ok(document) = document::parse(text.as_bytes()) else {
            continue;
        };
        w.restore(document.resolve(None));
        survey(&mut w);
        let result = save(&w, &folder.0.join("a.vmanager"));
        assert!(
            result.is_ok(),
            "key {key} slot {slot}: {}",
            result.unwrap_err()
        );
    }
}

#[test]
fn empty_leftovers_do_not_block_saving_for_good() {
    let folder = Folder::new();
    let file = folder.0.join("a.vmanager");
    store::save(&Document::new(), &file, Replace::Any).unwrap();
    // The names that a save uses, found by watching the folder.
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    file.file_name().hash(&mut hasher);
    let name = hasher.finish();
    for index in 0..8 {
        // Crash or power failure between creating the file and its first bytes.
        let path = folder.0.join(format!(".vmanager-{name:016x}-{index}.tmp"));
        let left = fs::File::create(path).unwrap();
        left.set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
            .unwrap();
    }
    let result = store::save(&Document::new(), &file, Replace::Any);
    assert!(result.is_ok(), "{}", result.unwrap_err());
}

#[test]
fn instances_that_start_together_do_not_take_each_other_for_ended() {
    let mut failed = 0;
    let mut stolen = 0;
    for _ in 0..100 {
        let folder = Folder::new();
        let path = folder.0.join("Recovery");
        fs::create_dir(&path).unwrap();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                thread::spawn(move || Recovery::open(path))
            })
            .collect();
        let mut sessions = Vec::new();
        for thread in threads {
            match thread.join().unwrap() {
                Ok(recovery) => sessions.push(recovery),
                Err(_) => failed += 1,
            }
        }
        for session in &mut sessions {
            session.write(Document::new(), None).unwrap();
        }
        // All of them are alive, so a newcomer must find nothing.
        let found = Recovery::open(path).unwrap().abandoned();
        stolen += usize::from(!found.is_empty());
    }
    assert_eq!(
        (failed, stolen),
        (0, 0),
        "(could not start, live copies offered)"
    );
}

#[test]
fn a_late_finding_for_a_relocated_asset_changes_nothing_else() {
    // The same as above without a filesystem race, for the exact state.
    let folder = Folder::new();
    let path = folder.file("m/a.txt", "a");
    let mut w = open_folder(&folder.0.join("m"));
    let id = w.known()[0].id;
    let mut d = Discovery::default();
    let generation = d.start(folder.0.join("m"), LIMITS).unwrap();
    d.stop();
    w.resume(generation);
    let there = folder.file("n/a.txt", "a");
    w.relink(id, survey::look(&there).unwrap()).unwrap();
    w.apply(Batch {
        generation,
        observations: Vec::new(),
        progress: Progress::default(),
        findings: vec![Finding::Present(id, survey::look(&path).unwrap())],
        volumes: Vec::new(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::Exhausted),
    });
    assert_eq!(w.catalog().len(), 1);
    assert_eq!(w.catalog().get(id).unwrap().locator, Locator::new(there));
}

/// `src/utils/media.tsx`: the whole picture is `width + left + right` by
/// `height + top + bottom`; `width` and `height` are the visible part.
#[test]
fn a_cropped_item_shown_whole_keeps_its_proportions() {
    let text = r#"{"items":[{"id":"a","type":"image","filePath":"a.jpg","x":0,"y":0,
        "width":400,"height":100,"sourceWidth":4000,"sourceHeight":3000,
        "crop":{"top":100,"right":0,"bottom":100,"left":0}}]}"#;
    let import = legacy::import(text.as_bytes(), Path::new("/p")).unwrap();
    let object = import.document.objects[0];
    let (width, height) = import.document.assets[0].pixels.unwrap();
    assert!(object.settled, "never adjusted later");
    assert_eq!(
        object.bounds.width / object.bounds.height,
        f64::from(width) / f64::from(height)
    );
}
