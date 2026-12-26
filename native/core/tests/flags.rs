//! Flags of assets, and showing only what is flagged.

use std::{path::PathBuf, time::Instant};

use visual_manager_core::{
    canvas::{Canvas, Side},
    discovery::{Batch, Discovery, Limits, Progress, ScanEnd},
    document::{self, Document},
    geometry::{Point, Size},
    identity::{Locator, Observation},
    scene::{ObjectId, Selection},
    workspace::{Filter, Workspace},
};

const FOLDER: &str = "/photos";

/// A workspace with this many files that exist only in name.
fn workspace(files: usize) -> (Workspace, Canvas) {
    let mut discovery = Discovery::default();
    let limits = Limits {
        max_entries: 1,
        max_depth: 1,
    };
    let generation = discovery.start("/var/empty".into(), limits).unwrap();
    let mut workspace = Workspace::default();
    workspace.begin(generation, FOLDER.into());
    let observation = |index| Observation {
        locator: Locator::new(PathBuf::from(format!("{FOLDER}/{index:06}.jpg"))),
        file_key: None,
        revision: None,
    };
    let applied = workspace.apply(Batch {
        generation,
        observations: (0..files).map(observation).collect(),
        findings: Vec::new(),
        volumes: Vec::new(),
        progress: Progress::default(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::Exhausted),
    });
    assert_eq!(applied.unwrap().added.len(), files);
    let mut canvas = Canvas::default();
    canvas.set_viewport(Size {
        width: 1200.,
        height: 800.,
    });
    canvas.reset();
    (workspace, canvas)
}

fn ids(workspace: &Workspace) -> Vec<ObjectId> {
    let objects = workspace.scene().objects().iter();
    objects.map(|object| object.id).collect()
}

fn select(canvas: &mut Canvas, ids: &[ObjectId]) {
    canvas.select(ids.iter().copied().collect());
}

fn flagged(workspace: &Workspace) -> Vec<usize> {
    let objects = workspace.scene().objects().iter().enumerate();
    objects
        .filter(|(_, object)| workspace.is_flagged(object.payload.asset))
        .map(|(index, _)| index)
        .collect()
}

fn shown(workspace: &Workspace) -> Vec<ObjectId> {
    workspace.scene().shown().map(|object| object.id).collect()
}

fn text(document: &Document) -> String {
    let mut bytes = Vec::new();
    document.write("/documents".as_ref(), &mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

fn reopened(workspace: &Workspace, canvas: &Canvas) -> Workspace {
    let text = text(&workspace.snapshot(canvas.looks_at()));
    let mut again = Workspace::default();
    again.restore(document::parse(text.as_bytes()).unwrap().resolve(None));
    again
}

#[test]
fn a_mixed_selection_is_flagged_first_and_each_action_is_one_step() {
    let (mut workspace, mut canvas) = workspace(5);
    let ids = ids(&workspace);
    let saved = workspace.state();

    select(&mut canvas, &ids[1..2]);
    assert!(workspace.toggle_flag(&mut canvas));
    select(&mut canvas, &ids[..3]);
    assert!(workspace.toggle_flag(&mut canvas));
    assert_eq!(flagged(&workspace), [0, 1, 2]);
    assert_eq!(workspace.flagged(), 3);
    assert!(workspace.toggle_flag(&mut canvas));
    assert!(flagged(&workspace).is_empty());

    assert!(workspace.undo(&mut canvas));
    assert_eq!(flagged(&workspace), [0, 1, 2]);
    // The one that was flagged before stays flagged.
    assert!(workspace.undo(&mut canvas));
    assert_eq!(flagged(&workspace), [1]);
    assert_ne!(workspace.state(), saved);
    assert!(workspace.undo(&mut canvas));
    assert_eq!(workspace.state(), saved, "nothing is left to save");
    assert_eq!(workspace.flagged(), 0);
    for _ in 0..3 {
        assert!(workspace.redo(&mut canvas));
    }
    assert!(flagged(&workspace).is_empty());
}

#[test]
fn flagging_what_is_flagged_is_no_edit() {
    let (mut workspace, mut canvas) = workspace(2);
    assert!(!workspace.toggle_flag(&mut canvas), "nothing is selected");
    canvas.select_all(workspace.scene());
    assert!(!workspace.flag(&mut canvas, false));
    assert!(!workspace.can_undo());
    assert!(workspace.flag(&mut canvas, true));
    let state = workspace.state();
    assert!(!workspace.flag(&mut canvas, true));
    assert_eq!(workspace.state(), state);
}

#[test]
fn all_objects_of_an_asset_share_its_flag() {
    let (mut workspace, mut canvas) = workspace(3);
    let first = ids(&workspace)[0];
    select(&mut canvas, &[first]);
    workspace.duplicate(&mut canvas);
    let copy = canvas.selection().ids()[0];
    // Both are selected, and still one asset changes.
    select(&mut canvas, &[first, copy]);
    workspace.toggle_flag(&mut canvas);
    assert_eq!((flagged(&workspace), workspace.flagged()), (vec![0, 3], 1));
    select(&mut canvas, &[copy]);
    workspace.toggle_flag(&mut canvas);
    assert_eq!((flagged(&workspace), workspace.flagged()), (vec![], 0));
    // A removed object leaves the flag with its asset.
    workspace.toggle_flag(&mut canvas);
    select(&mut canvas, &[first, copy]);
    workspace.remove(&mut canvas);
    assert_eq!((flagged(&workspace), workspace.flagged()), (vec![], 1));
    let again = reopened(&workspace, &canvas);
    assert_eq!(again.flagged(), 1);
}

#[test]
fn flags_survive_saving_and_a_document_without_them_stays_as_it_was() {
    let (mut workspace, mut canvas) = workspace(4);
    let ids = ids(&workspace);
    assert!(!text(&workspace.snapshot(canvas.looks_at())).contains("flagged"));
    select(&mut canvas, &[ids[1], ids[3]]);
    workspace.toggle_flag(&mut canvas);
    let again = reopened(&workspace, &canvas);
    assert_eq!(flagged(&again), [1, 3]);
    assert_eq!(again.filter(), Filter::All, "the filter is not saved");
    assert_eq!(
        text(&again.snapshot(canvas.looks_at())),
        text(&workspace.snapshot(canvas.looks_at()))
    );
}

#[test]
fn a_flag_follows_its_file_to_another_place() {
    let (mut workspace, mut canvas) = workspace(2);
    select(&mut canvas, &ids(&workspace)[..1]);
    workspace.toggle_flag(&mut canvas);
    let asset = workspace.scene().objects()[0].payload.asset;
    let found = Observation {
        locator: Locator::new("/elsewhere/moved.jpg".into()),
        file_key: None,
        revision: None,
    };
    workspace.relink(asset, found).unwrap();
    assert!(workspace.is_flagged(asset));
    assert_eq!(flagged(&reopened(&workspace, &canvas)), [0]);
}

#[test]
fn two_records_of_one_file_keep_the_flag_of_either() {
    let (mut workspace, mut canvas) = workspace(2);
    select(&mut canvas, &ids(&workspace)[1..]);
    workspace.toggle_flag(&mut canvas);
    let text = text(&workspace.snapshot(canvas.looks_at())).replace("000001.jpg", "000000.jpg");
    let document = document::parse(text.as_bytes()).unwrap().resolve(None);
    assert_eq!(document.assets.len(), 1);
    assert!(document.assets[0].flagged);
}

#[test]
fn a_filter_hides_without_moving_anything() {
    let (mut workspace, mut canvas) = workspace(200);
    let all = ids(&workspace);
    select(&mut canvas, &all[5..8]);
    workspace.toggle_flag(&mut canvas);
    let before = text(&workspace.snapshot(canvas.looks_at()));
    let (state, view) = (workspace.state(), canvas.looks_at());

    select(&mut canvas, &all[4..7]);
    workspace.show(&mut canvas, Filter::Flagged);
    assert_eq!(canvas.looks_at(), view, "a flagged one is already in view");
    assert_eq!(shown(&workspace), all[5..8]);
    assert_eq!(canvas.selection().ids(), &all[5..7]);
    assert_eq!(text(&workspace.snapshot(view)), before);

    // Neither pointing, selecting everything nor walking finds a hidden one.
    let scene = workspace.scene();
    assert_eq!(scene.hit_test(scene.objects()[4].bounds.middle()), None);
    let sixth = scene.objects()[5].bounds.middle();
    assert_eq!(scene.hit_test(sixth), Some(all[5]));
    canvas.select_all(scene);
    assert_eq!(canvas.selection().ids(), &all[5..8]);
    select(&mut canvas, &all[5..6]);
    canvas.step(workspace.scene_mut(), Side::Left);
    assert_eq!(canvas.selection().ids(), &all[5..6]);
    canvas.step(workspace.scene_mut(), Side::Right);
    assert_eq!(canvas.selection().ids(), &all[6..7]);

    canvas.fit_all(workspace.scene_mut());
    workspace.show(&mut canvas, Filter::All);
    let (center, zoom) = canvas.looks_at();
    assert!((center.x - view.0.x).abs() < 1e-6 && (center.y - view.0.y).abs() < 1e-6);
    assert_eq!(zoom, view.1);
    assert_eq!(shown(&workspace), all);
    assert_eq!(workspace.state(), state, "looking is no edit");
}

#[test]
fn a_filter_goes_to_what_it_leaves_when_nothing_of_it_is_in_view() {
    let (mut workspace, mut canvas) = workspace(5_000);
    let all = ids(&workspace);
    select(&mut canvas, &all[4_990..]);
    workspace.toggle_flag(&mut canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    let area = canvas.camera().visible_world(canvas.viewport());
    assert_eq!(workspace.scene().visible(area).count(), 10);
}

#[test]
fn an_empty_filter_shows_nothing_and_can_be_left() {
    let (mut workspace, mut canvas) = workspace(10);
    canvas.select_all(workspace.scene());
    let view = canvas.looks_at();
    workspace.show(&mut canvas, Filter::Flagged);
    assert!(shown(&workspace).is_empty() && canvas.selection().ids().is_empty());
    canvas.fit_all(workspace.scene_mut());
    canvas.step(workspace.scene_mut(), Side::Down);
    assert_eq!(canvas.looks_at(), view);
    workspace.show(&mut canvas, Filter::All);
    assert_eq!(shown(&workspace).len(), 10);
}

#[test]
fn unflagging_while_filtered_goes_on_with_the_nearest_one() {
    let (mut workspace, mut canvas) = workspace(48);
    let all = ids(&workspace);
    select(&mut canvas, &[all[0], all[1], all[7]]);
    workspace.toggle_flag(&mut canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    select(&mut canvas, &all[..1]);
    workspace.toggle_flag(&mut canvas);
    assert_eq!(shown(&workspace), [all[1], all[7]]);
    assert_eq!(canvas.selection().ids(), &all[1..2]);
    workspace.undo(&mut canvas);
    assert_eq!(shown(&workspace), [all[0], all[1], all[7]]);
    canvas.select_all(workspace.scene());
    workspace.toggle_flag(&mut canvas);
    assert!(shown(&workspace).is_empty() && canvas.selection().ids().is_empty());
}

#[test]
fn removing_and_copying_while_filtered_keep_hidden_ones_hidden() {
    let (mut workspace, mut canvas) = workspace(6);
    let all = ids(&workspace);
    select(&mut canvas, &all[2..4]);
    workspace.toggle_flag(&mut canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    select(&mut canvas, &all[2..3]);
    workspace.duplicate(&mut canvas);
    let copy = canvas.selection().ids()[0];
    assert_eq!(shown(&workspace), [all[2], all[3], copy]);
    workspace.remove(&mut canvas);
    workspace.undo(&mut canvas);
    assert_eq!(shown(&workspace), [all[2], all[3], copy]);
    // One that was hidden when it was taken out appears when everything does.
    workspace.show(&mut canvas, Filter::All);
    select(&mut canvas, &all[..1]);
    workspace.remove(&mut canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    workspace.undo(&mut canvas);
    assert_eq!(shown(&workspace), [all[2], all[3], copy]);
    workspace.show(&mut canvas, Filter::All);
    assert_eq!(shown(&workspace).len(), 7);
}

/// Hidden objects come back to their places, so nothing may be put there.
#[test]
fn files_that_arrive_while_filtered_cover_no_hidden_object() {
    let (mut workspace, mut canvas) = workspace(50);
    workspace.show(&mut canvas, Filter::Flagged);
    let generation = Discovery::default()
        .start(
            "/var/empty".into(),
            Limits {
                max_entries: 1,
                max_depth: 1,
            },
        )
        .unwrap();
    workspace.resume(generation);
    // As after a move of a hidden object to the next free place.
    let next = visual_manager_core::layout::slot(50);
    let first = ids(&workspace)[0];
    workspace.scene_mut().set_bounds(first, next);
    workspace.apply(Batch {
        generation,
        observations: vec![Observation {
            locator: Locator::new("/photos/new.jpg".into()),
            file_key: None,
            revision: None,
        }],
        findings: Vec::new(),
        volumes: Vec::new(),
        progress: Progress::default(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::Exhausted),
    });
    let scene = workspace.scene();
    let new = scene.objects().last().unwrap();
    assert!(!new.bounds.intersects(next));
    assert!(!scene.is_shown(new.id), "it is not flagged");
}

#[test]
fn undoing_the_flag_of_a_hidden_selection_never_selects_it() {
    let (mut workspace, mut canvas) = workspace(3);
    let all = ids(&workspace);
    select(&mut canvas, &all);
    workspace.toggle_flag(&mut canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    canvas.select_all(workspace.scene());
    workspace.undo(&mut canvas);
    assert_eq!(*canvas.selection(), Selection::default());
    let middle = Point { x: 80., y: 80. };
    assert_eq!(workspace.scene().hit_test(middle), None);
}
