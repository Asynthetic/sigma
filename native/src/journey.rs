//! One pass through everything that a photographer does with the app, on real
//! folders. It is not part of the usual run:
//!
//! ```sh
//! VISUAL_MANAGER_JOURNEY=/photos:/videos cargo +1.100.1 test --release --locked \
//!     --features workloads journey -- --ignored --nocapture
//! ```
//!
//! The first folder needs photos and the second one videos. They are only read, and
//! that is checked. The workspace goes to a temporary folder, and nothing goes to
//! the preview cache. It prints totals and no names. Input comes through the window
//! as key presses, but nothing is drawn on a screen.

use std::{
    collections::HashMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use gpui::{Entity, TestAppContext, VisualTestContext};
use visual_manager_core::{
    geometry::Rect,
    scene::ObjectId,
    workspace::{Filter, Ingestion},
};

use crate::{
    browse::footprint,
    desktop::key_bindings,
    pictures,
    view::{
        WorkspaceView,
        tests::{Fixture, open_view},
    },
};

type View = Entity<WorkspaceView>;

/// Everything about the files that a careless write would change.
fn state_of(folder: &Path) -> HashMap<PathBuf, (u64, i64, i64, i64, i64)> {
    let mut all = HashMap::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let about = entry.metadata().unwrap();
            if about.is_dir() {
                folders.push(entry.path());
            }
            let modified = (about.mtime(), about.mtime_nsec());
            let changed = (about.ctime(), about.ctime_nsec());
            let state = (about.len(), modified.0, modified.1, changed.0, changed.1);
            all.insert(entry.path(), state);
        }
    }
    all
}

/// Lets decoders work in real time until something is true.
fn until(view: &View, cx: &mut VisualTestContext, reached: impl Fn(&WorkspaceView) -> bool) {
    let start = Instant::now();
    while !view.read_with(cx, |view, _| reached(view)) {
        assert!(start.elapsed().as_secs() < 30, "waited too long");
        thread::sleep(Duration::from_millis(2));
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

fn is_ready(view: &WorkspaceView) -> bool {
    !matches!(view.workspace.ingestion(), Ingestion::Running(_)) && view.previews.is_settled()
}

fn opened(path: &Path, cx: &mut TestAppContext) -> (View, &'static mut VisualTestContext) {
    let (view, cx) = open_view(Some(path.to_owned()), cx);
    // The window outlives this call, as it does in the app.
    let cx: &'static mut VisualTestContext = Box::leak(Box::new(cx.clone()));
    cx.update(|window, _| window.activate_window());
    until(&view, cx, is_ready);
    (view, cx)
}

/// Objects of the wanted kind, without those that have a reason not to show.
fn objects(view: &View, cx: &mut VisualTestContext, videos: bool) -> Vec<ObjectId> {
    view.read_with(cx, |view, _| {
        let is_wanted = |&id: &ObjectId| {
            let path = view.locator(id).unwrap().as_path();
            pictures::supported(path)
                && pictures::is_video(path) == videos
                && view.remark(id).is_none()
        };
        let all = view.workspace.scene().objects().iter().map(|o| o.id);
        all.filter(is_wanted).collect()
    })
}

fn select(view: &View, cx: &mut VisualTestContext, ids: &[ObjectId]) {
    view.update(cx, |view, cx| {
        view.canvas.select(ids.iter().copied().collect());
        cx.notify();
    });
    cx.run_until_parked();
}

/// What a document has to keep of each object, by its file.
fn arrangement(view: &View, cx: &mut VisualTestContext) -> Vec<(PathBuf, Rect, u16, bool)> {
    view.read_with(cx, |view, _| {
        let kept = view.workspace.scene().paint_order().map(|object| {
            let path = view.locator(object.id).unwrap().as_path().to_owned();
            let flagged = view.workspace.is_flagged(object.payload.asset);
            let turn = object.payload.turn.degrees() as u16;
            (path, object.bounds, turn, flagged)
        });
        kept.collect()
    })
}

#[gpui::test]
#[ignore = "needs folders with real media, see above"]
fn journey(cx: &mut TestAppContext) {
    let folders = std::env::var("VISUAL_MANAGER_JOURNEY").expect("two folders");
    let (photos, videos) = folders.split_once(':').expect("photos:videos");
    let folders = [Path::new(photos), Path::new(videos)];
    let before = folders.map(state_of);
    let elsewhere = Fixture::new(0);
    let file = elsewhere.0.join("journey.vmanager");
    cx.update(|cx| cx.bind_keys(key_bindings()));

    // Open a library and look at all of it.
    let start = Instant::now();
    let (view, cx1) = opened(folders[0], cx);
    cx1.simulate_keystrokes("secondary-1");
    until(&view, cx1, is_ready);
    let all = objects(&view, cx1, false);
    let first = start.elapsed();
    println!(
        "overview: {} photos in {first:.1?}, {} MiB",
        all.len(),
        footprint()
    );
    assert!(all.len() >= 4, "too few photos");

    // Look at some, and read what there is to know about them.
    cx1.simulate_keystrokes("i");
    let (mut told, mut embedded) = (0, 0);
    let step = all.len().div_ceil(24);
    for &id in all.iter().step_by(step) {
        select(&view, cx1, &[id]);
        cx1.simulate_keystrokes("secondary-2");
        until(&view, cx1, |view| {
            is_ready(view) && view.inspected_text().contains("Kind=")
        });
        let text = view.read_with(cx1, |view, _| view.inspected_text());
        told += usize::from(text.contains("Camera=") && !text.contains("Camera=?"));
        embedded += usize::from(text.contains("Shown at most="));
    }
    cx1.simulate_keystrokes("i");
    let looked = all.iter().step_by(step).count();
    println!("inspected: {looked}, {told} with a camera, {embedded} embedded previews");

    // Flag every third, and see only those.
    let flagged: Vec<_> = all.iter().copied().step_by(3).collect();
    select(&view, cx1, &flagged);
    cx1.simulate_keystrokes("f shift-f");
    let count = view.read_with(cx1, |view, _| {
        assert_eq!(view.workspace.filter(), Filter::Flagged);
        view.workspace.flagged()
    });
    assert_eq!(count, flagged.len());

    // Put them on a contact sheet, and turn two.
    cx1.simulate_keystrokes("secondary-a secondary-l");
    select(&view, cx1, &flagged[..2]);
    cx1.simulate_keystrokes("r");
    until(&view, cx1, is_ready);

    // Compare some, and take a flag away meanwhile.
    let some = &flagged[..flagged.len().min(5)];
    select(&view, cx1, some);
    let placed = arrangement(&view, cx1);
    cx1.simulate_keystrokes("c secondary-0");
    until(&view, cx1, is_ready);
    for _ in 0..some.len() {
        cx1.simulate_keystrokes("right");
        until(&view, cx1, is_ready);
    }
    println!("compared: {}, {} MiB", some.len(), footprint());
    cx1.simulate_keystrokes("f secondary-z c");
    assert_eq!(arrangement(&view, cx1), placed);
    cx1.simulate_keystrokes("shift-f");

    // Save, and open it in another window.
    let saved = arrangement(&view, cx1);
    cx1.simulate_keystrokes("secondary-s");
    let to = file.clone();
    cx1.simulate_new_path_selection(|_| Some(to));
    until(&view, cx1, |view| !view.is_edited());
    let look = view.read_with(cx1, |view, _| view.canvas.looks_at());
    cx1.update(|window, _| window.remove_window());
    drop(view);
    let (view, cx2) = opened(&file, cx);
    assert!(arrangement(&view, cx2) == saved, "it came back differently");
    assert_eq!(view.read_with(cx2, |view, _| view.canvas.looks_at()), look);
    println!("reopened: {} objects, all as saved", saved.len());

    // Play every video for a moment.
    view.update(cx2, |view, cx| view.open(folders[1].to_owned(), cx));
    until(&view, cx2, is_ready);
    let clips = objects(&view, cx2, true);
    let (mut played, mut refused) = (0, 0);
    for &id in clips.iter().take(20) {
        select(&view, cx2, &[id]);
        cx2.simulate_keystrokes("secondary-2");
        until(&view, cx2, is_ready);
        cx2.simulate_keystrokes("k");
        until(&view, cx2, |view| {
            view.playback.shows(id) || view.playback.trouble().is_some()
        });
        if view.read_with(cx2, |view, _| view.playback.trouble().is_some()) {
            refused += 1;
            continue;
        }
        let settled = |view: &WorkspaceView| {
            view.playback
                .player()
                .is_none_or(|player| !player.is_waiting())
        };
        for key in ["l", "k", "j", "r", "shift-r", "k"] {
            cx2.simulate_keystrokes(key);
            until(&view, cx2, settled);
        }
        view.read_with(cx2, |view, _| assert_eq!(view.playback.trouble(), None));
        played += 1;
    }
    println!(
        "videos: {played} played, {refused} refused, {} MiB",
        footprint()
    );
    assert!(played > 0);

    // Back to the photos, where nothing plays.
    view.update(cx2, |view, cx| view.open(folders[0].to_owned(), cx));
    until(&view, cx2, is_ready);
    until(&view, cx2, |view| view.playback.players() == (0, 0));
    println!("back: {} MiB", footprint());
    assert!(folders.map(state_of) == before, "a source file has changed");
}
