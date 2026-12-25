//! Saves and reopens workspaces, with files that change in between.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use visual_manager_core::{
    canvas::{Canvas, Press},
    discovery::{Discovery, Limits, Poll},
    document::{self, Document, DocumentError, Key},
    geometry::{Point, Rect, Size},
    identity::{AssetId, Locator},
    scene::{ObjectId, Selection},
    survey::Absence,
    workspace::{Applied, Ingestion, Presence, Workspace},
};

const LIMITS: Limits = Limits {
    max_entries: 10_000,
    max_depth: 8,
};
const VIEWPORT: Size = Size {
    width: 1200.,
    height: 800.,
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-documents-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        // The temporary folder can be behind a link.
        Self(path.canonicalize().unwrap())
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, name).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// xorshift, so that a failure can be repeated from its seed.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    /// Any finite fraction, not only ones that are short in decimal.
    fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

fn finish(discovery: &mut Discovery, workspace: &mut Workspace) -> Applied {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Applied::default();
    while matches!(workspace.ingestion(), Ingestion::Running(_)) {
        assert!(Instant::now() < deadline, "stalled");
        match discovery.poll() {
            Poll::Batch(batch) => {
                let applied = workspace.apply(batch).unwrap();
                all.added.extend(applied.added);
                all.changed.extend(applied.changed);
            }
            _ => thread::sleep(Duration::from_millis(1)),
        }
    }
    all
}

fn open_folder(path: &Path) -> Workspace {
    let (mut discovery, mut workspace) = (Discovery::default(), Workspace::default());
    let generation = discovery.start(path.into(), LIMITS).unwrap();
    workspace.begin(generation, path.into());
    finish(&mut discovery, &mut workspace);
    workspace
}

fn survey(workspace: &mut Workspace) -> Applied {
    let mut discovery = Discovery::default();
    let root = workspace.root().filter(|root| root.scan);
    let root = root.map(|root| root.path.clone());
    let volumes = workspace.volumes().to_vec();
    let generation = discovery.survey(root, LIMITS, workspace.known(), volumes);
    workspace.resume(generation.unwrap());
    finish(&mut discovery, workspace)
}

fn canvas() -> Canvas {
    let mut canvas = Canvas::default();
    canvas.set_viewport(VIEWPORT);
    canvas
}

fn text(document: &Document, folder: &Path) -> String {
    let mut bytes = Vec::new();
    document.write(folder, &mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

/// Writes a workspace for `folder` and reads it from there.
fn reopen(workspace: &Workspace, canvas: &Canvas, folder: &Path) -> (Workspace, Document) {
    let saved = workspace.snapshot(canvas.looks_at());
    let text = text(&saved, folder);
    let read = document::parse(text.as_bytes()).unwrap().resolve(None);
    assert_eq!(read, saved);
    let mut restored = Workspace::default();
    restored.restore(read);
    (restored, saved)
}

/// What a user sees, with files instead of session IDs, from back to front.
fn seen(workspace: &Workspace) -> Vec<(PathBuf, [u64; 4])> {
    let objects = workspace.scene().paint_order();
    objects
        .map(|object| {
            let Rect {
                origin,
                width,
                height,
            } = object.bounds;
            let path = workspace.locator(object.id).unwrap().as_path();
            // Compared bit by bit.
            let bounds = [origin.x, origin.y, width, height].map(f64::to_bits);
            (path.into(), bounds)
        })
        .collect()
}

fn asset(workspace: &Workspace, path: &Path) -> AssetId {
    workspace.catalog().id(&Locator::new(path.into())).unwrap()
}

fn object(workspace: &Workspace, path: &Path) -> ObjectId {
    let asset = asset(workspace, path);
    workspace.objects_of(asset).next().unwrap()
}

fn select(canvas: &mut Canvas, ids: &[ObjectId]) {
    canvas.select(ids.iter().copied().collect::<Selection>());
}

/// Drags the object from its middle and commits the result.
fn drag(workspace: &mut Workspace, canvas: &mut Canvas, id: ObjectId, by: Point) {
    let bounds = workspace.scene().get(id).unwrap().bounds;
    let from = canvas.camera().to_screen(Point {
        x: bounds.origin.x + bounds.width / 2.,
        y: bounds.origin.y + bounds.height / 2.,
    });
    canvas.press(workspace.scene(), from, Press::default());
    let to = Point {
        x: from.x + by.x,
        y: from.y + by.y,
    };
    canvas.drag(workspace.scene_mut(), to);
    release(workspace, canvas);
}

/// Drags the bottom right corner of the frame around the selection.
fn resize(workspace: &mut Workspace, canvas: &mut Canvas, by: f64) {
    let (frame, resizable) = canvas.frame(workspace.scene()).unwrap();
    assert!(resizable);
    let at = |by| Point {
        x: frame.right() + by,
        y: frame.bottom() + by,
    };
    canvas.press(workspace.scene(), at(0.), Press::default());
    canvas.drag(workspace.scene_mut(), at(by));
    release(workspace, canvas);
}

fn release(workspace: &mut Workspace, canvas: &mut Canvas) {
    canvas.release(workspace.scene());
    for edit in canvas.take_edits() {
        workspace.commit(edit);
    }
}

#[test]
fn random_arrangements_are_restored_bit_by_bit() {
    let folder = Folder::new();
    for index in 0..300 {
        folder.file(&format!("{}/{index}.jpg", index % 7));
    }
    for seed in 1..=20_u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut workspace = open_folder(&folder.0);
        let mut canvas = canvas();
        for _ in 0..60 {
            let objects = workspace.scene().objects();
            let id = objects[random.below(objects.len())].id;
            let payload = workspace.scene().get(id).unwrap().payload;
            match random.below(7) {
                0 | 1 => {
                    let by = Point {
                        x: random.between(-900., 900.),
                        y: random.between(-900., 900.),
                    };
                    drag(&mut workspace, &mut canvas, id, by);
                }
                2 => {
                    let bounds = workspace.scene().get(id).unwrap().bounds;
                    let middle = Point {
                        x: bounds.origin.x + bounds.width / 2.,
                        y: bounds.origin.y + bounds.height / 2.,
                    };
                    canvas.look_at(middle, 1.);
                    select(&mut canvas, &[id]);
                    let by = random.between(-20., 200.);
                    // Very small objects have no corners to drag.
                    if canvas.frame(workspace.scene()).unwrap().1 {
                        resize(&mut workspace, &mut canvas, by);
                    }
                }
                3 => {
                    let side = |random: &mut Random| 1 + random.below(9000) as u32;
                    let (width, height) = (side(&mut random), side(&mut random));
                    workspace.learn_size(&mut canvas, payload.asset, width, height);
                }
                4 => {
                    select(&mut canvas, &[id]);
                    workspace.duplicate(&mut canvas);
                }
                5 => {
                    select(&mut canvas, &[id]);
                    workspace.remove(&mut canvas);
                }
                _ => {
                    workspace.undo(&mut canvas);
                }
            }
            let anchor = Point {
                x: random.between(0., 1200.),
                y: random.between(0., 800.),
            };
            canvas.zoom_at(workspace.scene_mut(), anchor, random.between(0.8, 1.25));
        }
        let (mut restored, saved) = reopen(&workspace, &canvas, &folder.0);
        assert_eq!(seen(&restored), seen(&workspace), "seed {seed}");

        // Looking for the files changes nothing either, and finds nothing new.
        let applied = survey(&mut restored);
        assert_eq!(applied, Applied::default(), "seed {seed}");
        assert_eq!(seen(&restored), seen(&workspace), "seed {seed}");

        // Neither do further generations of the same document.
        let view = saved.view.unwrap();
        let again = restored.snapshot((view.center, view.zoom));
        assert_eq!(again.objects, saved.objects);
        assert_eq!((again.id, again.next_key), (saved.id, saved.next_key));
        assert!(restored.absences().is_empty());
    }
}

#[test]
fn a_view_shows_the_same_place_in_a_window_of_another_size() {
    let mut first = canvas();
    first.pan(
        Workspace::default().scene_mut(),
        Point { x: -731.3, y: 98.6 },
    );
    first.zoom_by(Workspace::default().scene_mut(), 0.37);
    let (center, zoom) = first.looks_at();

    let mut second = Canvas::default();
    second.look_at(center, zoom);
    assert_eq!(
        second.looks_at(),
        (center, zoom),
        "before the window has a size"
    );
    let small = Size {
        width: 640.,
        height: 480.,
    };
    second.set_viewport(small);
    let middle = second.camera().to_screen(center);
    assert!((middle.x - 320.).abs() < 1e-9 && (middle.y - 240.).abs() < 1e-9);
    assert_eq!(second.camera().zoom(), zoom);
}

#[test]
fn files_that_come_go_and_change_do_not_disturb_the_arrangement() {
    let folder = Folder::new();
    for index in 0..100 {
        folder.file(&format!("{index:03}.jpg"));
    }
    let path = |name: &str| folder.0.join(name);
    let mut workspace = open_folder(&folder.0);
    let mut canvas = canvas();
    let moved = object(&workspace, &path("004.jpg"));
    drag(
        &mut workspace,
        &mut canvas,
        moved,
        Point { x: 300., y: 40. },
    );
    let before = seen(&workspace);
    let (mut restored, _) = reopen(&workspace, &canvas, &folder.0);

    // New names sort before, between and after the ones that are known.
    for name in ["000-a.jpg", "050-a.jpg", "zzz.jpg", "deep/er/x.jpg"] {
        folder.file(name);
    }
    fs::remove_file(path("010.jpg")).unwrap();
    fs::rename(path("020.jpg"), path("renamed.png")).unwrap();
    fs::rename(path("030.jpg"), path("deep/030.jpg")).unwrap();
    fs::write(path("040.jpg"), "other contents of another length").unwrap();
    // A safe save: another file takes over the name.
    fs::write(path("temporary"), "050 rewritten").unwrap();
    fs::rename(path("temporary"), path("050.jpg")).unwrap();

    let applied = survey(&mut restored);
    let mut expected = before.clone();
    for (from, to) in [("020.jpg", "renamed.png"), ("030.jpg", "deep/030.jpg")] {
        let entry = expected.iter_mut().find(|(at, _)| *at == path(from));
        entry.unwrap().0 = path(to);
    }
    assert_eq!(seen(&restored)[..100], expected);
    assert_eq!(applied.added.len(), 4);
    let missing = asset(&restored, &path("010.jpg"));
    assert_eq!(
        restored.presence(missing),
        Some(Presence::Absent(Absence::Missing))
    );
    assert_eq!(restored.absences().len(), 1);
    let renamed = asset(&restored, &path("renamed.png"));
    assert!(applied.changed.contains(&renamed));

    // The new ones are placed in a fixed order and overlap nothing.
    let names = |ids: &[AssetId]| -> Vec<_> {
        let name = |&id| restored.catalog().get(id).unwrap().locator.display_name();
        ids.iter().map(|id| name(id).into_owned()).collect()
    };
    assert_eq!(
        names(&applied.added),
        ["000-a.jpg", "050-a.jpg", "x.jpg", "zzz.jpg"]
    );
    let objects = restored.scene().objects();
    for (index, new) in objects.iter().enumerate().skip(100) {
        let others = objects[..index].iter();
        assert!(
            !others
                .into_iter()
                .any(|other| other.bounds.intersects(new.bounds))
        );
    }
}

#[test]
fn a_file_that_could_be_one_of_several_is_not_guessed() {
    let folder = Folder::new();
    let path = |name: &str| folder.0.join(name);
    folder.file("a.jpg");
    folder.file("b.jpg");
    fs::hard_link(path("b.jpg"), path("b-link.jpg")).unwrap();
    let workspace = open_folder(&folder.0);
    let (mut restored, _) = reopen(&workspace, &canvas(), &folder.0);

    // Two new names for one file, then one new name for two old ones.
    fs::hard_link(path("a.jpg"), path("a1.jpg")).unwrap();
    fs::rename(path("a.jpg"), path("a2.jpg")).unwrap();
    fs::remove_file(path("b.jpg")).unwrap();
    fs::rename(path("b-link.jpg"), path("b2.jpg")).unwrap();
    let applied = survey(&mut restored);
    assert_eq!(applied.added.len(), 3);
    assert_eq!(restored.absences(), [(Absence::Missing, 3)].into());
}

#[test]
fn a_disk_that_is_not_connected_does_not_make_its_files_missing() {
    let folder = Folder::new();
    folder.file("a.jpg");
    let workspace = open_folder(&folder.0);
    let (mut restored, mut saved) = reopen(&workspace, &canvas(), &folder.0);
    survey(&mut restored);
    let volumes = restored.volumes().to_vec();
    assert!(!volumes.is_empty() && volumes.iter().all(|mount| folder.0.starts_with(mount)));

    // As if the folder were on a disk of its own that is gone.
    let elsewhere = folder.0.join("disk");
    saved.volumes = vec![elsewhere.clone()];
    saved.assets[0].locator = Locator::new(elsewhere.join("photos/a.jpg"));
    let mut root = saved.root.clone().unwrap();
    root.path = elsewhere.join("photos");
    saved.root = Some(root);
    for folder_remains in [false, true] {
        if folder_remains {
            fs::create_dir(&elsewhere).unwrap();
        }
        let mut offline = Workspace::default();
        offline.restore(saved.clone());
        let before = seen(&offline);
        let applied = survey(&mut offline);
        assert_eq!(applied, Applied::default());
        assert_eq!(offline.absences(), [(Absence::Disconnected, 1)].into());
        assert_eq!(seen(&offline), before);
        // What is known about the disk is kept for the next time.
        let again = offline.snapshot(Canvas::default().looks_at());
        assert!(again.volumes.contains(&elsewhere));
        assert_eq!(again.assets, saved.assets);
    }

    // The place where removable disks usually appear is enough of a hint.
    let name = format!("/Volumes/vm-test-{}/a.jpg", std::process::id());
    saved.volumes = vec!["/".into()];
    saved.assets[0].locator = Locator::new(name.into());
    saved.root = None;
    let mut offline = Workspace::default();
    offline.restore(saved);
    survey(&mut offline);
    assert_eq!(offline.absences(), [(Absence::Disconnected, 1)].into());
}

#[cfg(unix)]
#[test]
fn a_folder_without_permission_is_not_missing() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new();
    folder.file("closed/a.jpg");
    let workspace = open_folder(&folder.0);
    let (mut restored, _) = reopen(&workspace, &canvas(), &folder.0);
    let closed = folder.0.join("closed");
    let allow = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    allow(0);
    if fs::read_dir(&closed).is_ok() {
        allow(0o700);
        return; // Root may read everything.
    }
    survey(&mut restored);
    allow(0o700);
    assert_eq!(restored.absences(), [(Absence::Denied, 1)].into());
}

#[test]
fn a_document_finds_its_files_after_either_of_them_moved() {
    let base = Folder::new();
    base.file("project/media/a.jpg");
    base.file("project/media/sub/b.jpg");
    let project = base.0.join("project");
    let workspace = open_folder(&project.join("media"));
    let saved = text(&workspace.snapshot(canvas().looks_at()), &project);

    let stored = || document::parse(saved.as_bytes()).unwrap();
    assert_eq!(stored().roots(&project), [project.join("media")]);
    let copied = Path::new("/elsewhere/copy");
    assert_eq!(
        stored().roots(copied),
        [copied.join("media"), project.join("media")]
    );
    let paths: Vec<_> = stored()
        .sample(9)
        .map(|(path, _)| path.to_path_buf())
        .collect();
    assert_eq!(paths, [Path::new("a.jpg"), Path::new("sub/b.jpg")]);
    assert_eq!(stored().sample(1).count(), 1);

    let moved = stored().resolve(Some(copied.join("media")));
    let locators: Vec<_> = moved
        .assets
        .iter()
        .map(|asset| asset.locator.as_path())
        .collect();
    assert_eq!(
        locators,
        [copied.join("media/a.jpg"), copied.join("media/sub/b.jpg")]
    );
    // Beside the media, beneath them, and with nothing in common.
    for (folder, relative) in [
        (project.join("media"), Some(".")),
        (project.join("media/sub/x"), Some("../..")),
        ("/".into(), None),
    ] {
        let text = text(&workspace.snapshot(canvas().looks_at()), &folder);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["root"]["relative"].as_str(), relative);
    }
}

#[test]
fn a_size_that_arrives_late_only_shapes_objects_nobody_has_resized() {
    let folder = Folder::new();
    let paths = ["a.jpg", "b.jpg", "c.jpg"].map(|name| folder.file(name));
    let mut workspace = open_folder(&folder.0);
    let mut canvas = canvas();
    let [a, b, c] = [0, 1, 2].map(|index| object(&workspace, &paths[index]));
    let bounds = |workspace: &Workspace, id| workspace.scene().get(id).unwrap().bounds;
    let learn = |workspace: &mut Workspace, canvas: &mut Canvas| {
        for path in &paths {
            let asset = asset(workspace, path);
            workspace.learn_size(canvas, asset, 200, 100);
        }
    };

    select(&mut canvas, &[a]);
    let square = bounds(&workspace, a);
    resize(&mut workspace, &mut canvas, 40.);
    let resized = bounds(&workspace, a);
    assert!(resized.width > square.width);
    let start = bounds(&workspace, b);
    drag(&mut workspace, &mut canvas, b, Point { x: 7., y: 500. });

    // Also when it is reopened before the sizes are known.
    let (mut restored, _) = reopen(&workspace, &canvas, &folder.0);
    let mut other = self::canvas();
    learn(&mut restored, &mut other);
    learn(&mut workspace, &mut canvas);
    assert_eq!(seen(&restored), seen(&workspace));
    assert_eq!(bounds(&workspace, a), resized, "the user chose it");
    assert_eq!(
        bounds(&workspace, b),
        start.translated(Point { x: 7., y: 500. }).fit_aspect(2.)
    );
    let fitted = bounds(&workspace, c);
    assert_eq!(fitted.width, fitted.height * 2.);

    // A file that changed its proportions since does not move anything.
    let asset = asset(&workspace, &paths[2]);
    workspace.learn_size(&mut canvas, asset, 100, 300);
    assert_eq!(bounds(&workspace, c), fitted);
    assert_eq!(workspace.pixels(asset), Some((100, 300)));

    // Undoing the move keeps the proportions. Undoing the resize makes the
    // object one that nobody has resized.
    assert!(workspace.undo(&mut canvas));
    assert_eq!(bounds(&workspace, b), start.fit_aspect(2.));
    assert!(workspace.undo(&mut canvas));
    assert_eq!(bounds(&workspace, a), square.fit_aspect(2.));
    assert!(!workspace.undo(&mut canvas));
}

#[test]
fn undo_and_redo_retrace_every_step_exactly() {
    let folder = Folder::new();
    for index in 0..40 {
        folder.file(&format!("{index}.jpg"));
    }
    for seed in 1..=30_u64 {
        let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut workspace = open_folder(&folder.0);
        let mut canvas = canvas();
        let mut states = vec![(seen(&workspace), workspace.state())];
        while states.len() < 40 {
            let objects = workspace.scene().objects();
            let mut ids: Vec<_> = objects.iter().map(|object| object.id).collect();
            for index in (1..ids.len()).rev() {
                ids.swap(index, random.below(index + 1));
            }
            ids.truncate(1 + random.below(5));
            let first = ids[0];
            select(&mut canvas, &ids);
            match random.below(4) {
                0 | 1 => {
                    // Whatever is on top is dragged, with the rest if selected.
                    let by = Point {
                        x: random.between(-400., 400.),
                        y: random.between(5., 400.),
                    };
                    drag(&mut workspace, &mut canvas, first, by);
                }
                2 => assert!(workspace.duplicate(&mut canvas)),
                _ if objects.len() > 10 => assert!(workspace.remove(&mut canvas)),
                _ => continue,
            }
            states.push((seen(&workspace), workspace.state()));
        }
        for direction in [false, true, false] {
            let mut expected: Vec<_> = states.iter().collect();
            if !direction {
                expected.reverse();
            }
            for state in &expected[1..] {
                let moved = match direction {
                    true => workspace.redo(&mut canvas),
                    false => workspace.undo(&mut canvas),
                };
                assert!(moved);
                assert_eq!(
                    (seen(&workspace), workspace.state()),
                    **state,
                    "seed {seed}"
                );
                let scene = workspace.scene();
                assert!(
                    canvas
                        .selection()
                        .ids()
                        .iter()
                        .all(|&id| scene.get(id).is_some())
                );
            }
        }
        assert!(!workspace.undo(&mut canvas));

        // A new action ends what could be redone.
        workspace.redo(&mut canvas);
        let id = workspace.scene().objects()[0].id;
        drag(&mut workspace, &mut canvas, id, Point { x: 50., y: 50. });
        assert!(!workspace.can_redo());
        assert!(states.iter().all(|(_, state)| *state != workspace.state()));
    }
}

#[test]
fn a_cancelled_drag_or_a_click_leaves_nothing_to_undo() {
    let folder = Folder::new();
    let path = folder.file("a.jpg");
    let mut workspace = open_folder(&folder.0);
    let mut canvas = canvas();
    let id = object(&workspace, &path);
    let state = workspace.state();
    let at = |x, y| Point { x, y };
    canvas.press(workspace.scene(), at(50., 50.), Press::default());
    canvas.drag(workspace.scene_mut(), at(90., 90.));
    canvas.cancel(workspace.scene_mut());
    release(&mut workspace, &mut canvas);
    drag(&mut workspace, &mut canvas, id, at(0., 0.));
    assert!(!workspace.can_undo());
    assert_eq!(workspace.state(), state);
}

#[test]
fn a_permanent_change_is_never_mistaken_for_the_saved_state() {
    let folder = Folder::new();
    let path = folder.file("a.jpg");
    let other = folder.file("b.jpg");
    let mut workspace = open_folder(&folder.0);
    let mut canvas = canvas();
    let id = object(&workspace, &path);
    let saved = workspace.state();
    drag(&mut workspace, &mut canvas, id, Point { x: 90., y: 0. });
    let members = [
        (asset(&workspace, &path), "still"),
        (asset(&workspace, &other), "motion"),
    ];
    let link = workspace.link("live-photo", &members).unwrap();
    assert!(workspace.undo(&mut canvas));
    assert_ne!(workspace.state(), saved);
    let again = workspace.state();
    workspace.redo(&mut canvas);
    workspace.undo(&mut canvas);
    assert_eq!(workspace.state(), again);

    let (restored, _) = reopen(&workspace, &canvas, &folder.0);
    assert_eq!(restored.links(), workspace.links());
    assert_eq!(restored.links()[0].id, link);
}

#[test]
fn removed_files_stay_removed_and_copies_share_their_file() {
    let folder = Folder::new();
    let paths = ["a.jpg", "b.jpg"].map(|name| folder.file(name));
    let mut workspace = open_folder(&folder.0);
    let mut canvas = canvas();
    let (a, b) = (object(&workspace, &paths[0]), object(&workspace, &paths[1]));
    select(&mut canvas, &[a]);
    assert!(workspace.remove(&mut canvas));
    assert!(
        !workspace.remove(&mut canvas),
        "nothing is selected any more"
    );
    select(&mut canvas, &[b]);
    assert!(workspace.duplicate(&mut canvas));

    let (mut restored, saved) = reopen(&workspace, &canvas, &folder.0);
    assert_eq!((saved.assets.len(), saved.objects.len()), (2, 2));
    assert_eq!(survey(&mut restored), Applied::default());
    assert_eq!(seen(&restored), seen(&workspace));
    let shared = asset(&restored, &paths[1]);
    assert_eq!(restored.objects_of(shared).count(), 2);
    let gone = asset(&restored, &paths[0]);
    assert_eq!(restored.objects_of(gone).count(), 0);
    assert_eq!(restored.presence(gone), Some(Presence::Found));
}

#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_text_survive() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let folder = Folder::new();
    for name in [&b"f-\xff.jpg"[..], b"f-\xfe.jpg"] {
        fs::write(folder.0.join(OsStr::from_bytes(name)), "").unwrap();
    }
    let workspace = open_folder(&folder.0);
    let (mut restored, _) = reopen(&workspace, &canvas(), &folder.0);
    assert_eq!(seen(&restored), seen(&workspace));
    assert_eq!(survey(&mut restored), Applied::default());
    assert!(restored.absences().is_empty());
}

/// A small document as JSON, to be changed by the tests below.
fn sample() -> serde_json::Value {
    serde_json::json!({
        "format": "visual-manager-workspace",
        "version": 1,
        "id": "00112233445566778899aabbccddeeff",
        "paths": "unix",
        "next_key": 10,
        "next_slot": 2,
        "view": {"x": 1.5, "y": -2.0, "zoom": 0.5},
        "root": {"path": "/media", "scan": true},
        "volumes": ["/"],
        "assets": [
            {"id": 1, "path": "a.jpg", "size": 3, "modified_ns": 5},
            {"id": 2, "path": "/other/b.mov", "pixels": [4, 3]},
        ],
        "objects": [
            {"id": 3, "asset": 2, "x": 0.1, "y": 0.2, "width": 3.0, "height": 4.0, "settled": true},
            {"id": 4, "asset": 1, "x": 1e3, "y": 0.0, "width": 3.0, "height": 4.0, "settled": false},
        ],
        "links": [{"id": 5, "kind": "x", "members": [{"asset": 1, "role": "y"}]}],
    })
}

#[test]
fn unknown_fields_are_kept() {
    let mut value = sample();
    value["later"] = serde_json::json!({"nested": [1, null]});
    value["assets"][1]["rating"] = 5.into();
    value["objects"][0]["crop"] = serde_json::json!([0.25, 0.5]);
    value["links"][0]["confidence"] = "high".into();
    value["links"][0]["members"][0]["offset"] = 3.into();
    let document = document::parse(value.to_string().as_bytes())
        .unwrap()
        .resolve(None);
    let mut workspace = Workspace::default();
    workspace.restore(document.clone());
    let view = document.view.unwrap();
    let again = workspace.snapshot((view.center, view.zoom));
    assert_eq!(again, document);
    let written: serde_json::Value =
        serde_json::from_str(&text(&again, Path::new("/nowhere"))).unwrap();
    assert_eq!(written, value);
}

#[test]
fn damaged_and_foreign_documents_are_refused_with_a_reason() {
    let refuse = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut value = sample();
        change(&mut value);
        document::parse(value.to_string().as_bytes()).unwrap_err()
    };
    assert!(document::parse(sample().to_string().as_bytes()).is_ok());
    type Damage<'a> = (&'a str, &'a dyn Fn(&mut serde_json::Value));
    let damaged: [Damage; 22] = [
        ("no version", &|v| v["version"] = "1".into()),
        ("version 0", &|v| v["version"] = 0.into()),
        ("short ID", &|v| v["id"] = "12".into()),
        ("signed ID", &|v| {
            v["id"] = "+0112233445566778899aabbccddeeff".into()
        }),
        ("ID used twice", &|v| v["objects"][0]["id"] = 4.into()),
        ("asset and object with one ID", &|v| {
            v["objects"][0]["id"] = 1.into()
        }),
        ("ID above the counter", &|v| v["next_key"] = 5.into()),
        ("negative ID", &|v| v["assets"][0]["id"] = (-1).into()),
        ("counter overflow", &|v| v["next_key"] = u64::MAX.into()),
        ("slot overflow", &|v| v["next_slot"] = u64::MAX.into()),
        ("no width", &|v| v["objects"][0]["width"] = 0.into()),
        ("negative height", &|v| {
            v["objects"][0]["height"] = (-4.0).into()
        }),
        ("too far away", &|v| v["objects"][0]["x"] = 1e300.into()),
        ("null position", &|v| {
            v["objects"][0]["y"] = serde_json::Value::Null
        }),
        ("unknown asset", &|v| v["objects"][0]["asset"] = 9.into()),
        ("unknown member", &|v| {
            v["links"][0]["members"][0]["asset"] = 9.into()
        }),
        ("no pixels", &|v| {
            v["assets"][1]["pixels"] = serde_json::json!([0, 3])
        }),
        ("no zoom", &|v| v["view"]["zoom"] = 0.into()),
        ("relative root", &|v| v["root"]["path"] = "media".into()),
        ("no root", &|v| v["root"] = serde_json::Value::Null),
        ("empty path", &|v| v["assets"][0]["path"] = "".into()),
        ("other system", &|v| v["paths"] = "windows".into()),
    ];
    for (name, change) in damaged {
        let error = refuse(change);
        assert!(
            matches!(error, DocumentError::Invalid(_)),
            "{name}: {error}"
        );
    }
    for path in [
        "a\0b".into(),
        serde_json::json!({"bytes": "6"}),
        serde_json::json!({"bytes": "zz"}),
    ] {
        let error = refuse(&|v| v["assets"][0]["path"] = path.clone());
        assert!(
            matches!(error, DocumentError::Invalid(_)),
            "{path}: {error}"
        );
    }
    assert!(matches!(
        refuse(&|v| v["version"] = 2.into()),
        DocumentError::TooNew(2)
    ));
    assert!(matches!(
        refuse(&|v| v["format"] = "x".into()),
        DocumentError::NotAWorkspace
    ));

    // A later version may look completely different.
    let later = format!(
        r#"{{"format": "{}", "version": 7, "assets": 3}}"#,
        document::FORMAT
    );
    assert!(matches!(
        document::parse(later.as_bytes()),
        Err(DocumentError::TooNew(7))
    ));
    for bytes in [
        &b""[..],
        b"{}",
        b"[]",
        b"null",
        b"\xff\xd8\xff\xe0",
        b"{\"items\": []}",
    ] {
        let error = document::parse(bytes).unwrap_err();
        assert!(
            matches!(error, DocumentError::NotAWorkspace),
            "{bytes:?}: {error}"
        );
    }

    // JSON has no such numbers, but readers differ in what they make of them.
    for number in ["1e999", "NaN", "Infinity", "-1e999"] {
        let text = sample().to_string().replace("1000.0", number);
        assert!(text.contains(number));
        let error = document::parse(text.as_bytes()).unwrap_err();
        assert!(
            matches!(error, DocumentError::Invalid(_)),
            "{number}: {error}"
        );
    }
    let twice = sample()
        .to_string()
        .replacen("\"paths\"", "\"next_slot\":1,\"paths\"", 1);
    assert!(
        document::parse(twice.as_bytes()).is_err(),
        "a field that occurs twice"
    );
}

#[test]
fn no_prefix_or_altered_byte_breaks_the_reader() {
    let text = sample().to_string();
    for end in 0..text.len() {
        assert!(document::parse(&text.as_bytes()[..end]).is_err());
    }
    let mut random = Random(42);
    let mut accepted = 0;
    for _ in 0..20_000 {
        let mut bytes = text.clone().into_bytes();
        for _ in 0..=random.below(3) {
            let at = random.below(bytes.len());
            bytes[at] = b"0123456789-.eE\"{}[],:ntf \xff"[random.below(26)];
        }
        // Whatever is accepted can be restored, saved and read again.
        if let Ok(stored) = document::parse(&bytes) {
            accepted += 1;
            let document = stored.resolve(None);
            let mut workspace = Workspace::default();
            workspace.restore(document.clone());
            let saved = self::text(
                &workspace.snapshot(Canvas::default().looks_at()),
                Path::new("/"),
            );
            let read = document::parse(saved.as_bytes()).unwrap().resolve(None);
            assert_eq!(read.objects, document.objects);
        }
    }
    assert!(accepted > 100, "{accepted}");
}

#[test]
fn two_paths_to_one_file_become_one_asset() {
    let mut value = sample();
    value["assets"][1]["path"] = "/moved/a.jpg".into();
    let stored = document::parse(value.to_string().as_bytes()).unwrap();
    let document = stored.resolve(Some("/moved".into()));
    assert_eq!(document.assets.len(), 1);
    assert!(document.objects.iter().all(|object| object.asset == Key(1)));
    let mut workspace = Workspace::default();
    workspace.restore(document);
    assert_eq!(workspace.scene().objects().len(), 2);
}
