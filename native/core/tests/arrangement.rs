//! Turning objects, and laying them out as a contact sheet.

use std::{path::PathBuf, time::Instant};

use visual_manager_core::{
    canvas::{Canvas, Corner, Press},
    discovery::{Batch, Discovery, Limits, Progress, ScanEnd},
    document::{self, Document},
    geometry::{Point, Rect, Size, Turn},
    identity::{Locator, Observation},
    layout,
    scene::ObjectId,
    workspace::{Filter, Sheet, Workspace},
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
    workspace.apply(Batch {
        generation,
        observations: (0..files).map(observation).collect(),
        findings: Vec::new(),
        volumes: Vec::new(),
        progress: Progress::default(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::Exhausted),
    });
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

fn bounds(workspace: &Workspace, id: ObjectId) -> Rect {
    workspace.scene().get(id).unwrap().bounds
}

fn turn(workspace: &Workspace, id: ObjectId) -> Turn {
    workspace.scene().get(id).unwrap().payload.turn
}

fn learn(workspace: &mut Workspace, canvas: &mut Canvas, id: ObjectId, size: (u32, u32)) {
    let asset = workspace.scene().get(id).unwrap().payload.asset;
    workspace.learn_size(canvas, asset, size.0, size.1);
}

/// Every object with its place, from back to front.
fn arrangement(workspace: &Workspace) -> Vec<(ObjectId, Rect, Turn)> {
    let objects = workspace.scene().paint_order();
    objects.map(|o| (o.id, o.bounds, o.payload.turn)).collect()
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

fn drag(workspace: &mut Workspace, canvas: &mut Canvas, from: Point, by: (f64, f64)) {
    canvas.press(workspace.scene(), from, Press::default());
    let to = Point {
        x: from.x + by.0,
        y: from.y + by.1,
    };
    canvas.drag(workspace.scene_mut(), to);
    canvas.release(workspace.scene());
    for edit in canvas.take_edits() {
        workspace.commit(edit);
    }
}

fn near(a: Rect, b: Rect) -> bool {
    let (a, b) = (
        [a.origin.x, a.origin.y, a.width, a.height],
        [b.origin.x, b.origin.y, b.width, b.height],
    );
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6)
}

fn aspect(rect: Rect) -> f64 {
    rect.width / rect.height
}

#[test]
fn each_selected_object_turns_about_its_own_middle_in_one_step() {
    let (mut workspace, mut canvas) = workspace(4);
    let ids = ids(&workspace);
    for (&id, size) in ids
        .iter()
        .zip([(300, 200), (200, 300), (400, 400), (900, 100)])
    {
        learn(&mut workspace, &mut canvas, id, size);
    }
    let before = arrangement(&workspace);
    assert!(
        !workspace.turn(&mut canvas, Turn::Right),
        "nothing selected"
    );
    select(&mut canvas, &ids[..3]);
    assert!(workspace.turn(&mut canvas, Turn::Right));
    for &(id, rect, _) in &before[..3] {
        let after = bounds(&workspace, id);
        assert_eq!(after.middle(), rect.middle());
        assert_eq!((after.width, after.height), (rect.height, rect.width));
        assert_eq!(turn(&workspace, id), Turn::Right);
    }
    assert_eq!(bounds(&workspace, ids[3]), before[3].1);
    let after = arrangement(&workspace);
    assert!(workspace.undo(&mut canvas));
    assert_eq!(arrangement(&workspace), before);
    assert!(!workspace.can_undo());
    assert!(workspace.redo(&mut canvas));
    assert_eq!(arrangement(&workspace), after);

    // A mixed selection turns by the same amount and goes back together.
    canvas.select_all(workspace.scene());
    workspace.turn(&mut canvas, Turn::Left);
    assert_eq!(turn(&workspace, ids[0]), Turn::None);
    assert_eq!(turn(&workspace, ids[3]), Turn::Left);
    assert!(workspace.turn_back(&mut canvas));
    assert_eq!(arrangement(&workspace), before);
    assert!(!workspace.turn_back(&mut canvas), "nothing is turned");
}

#[test]
fn a_turned_object_is_found_selected_and_resized_where_it_is_seen() {
    let (mut workspace, mut canvas) = workspace(1);
    let id = ids(&workspace)[0];
    learn(&mut workspace, &mut canvas, id, (400, 100));
    select(&mut canvas, &[id]);
    for step in [Turn::Right, Turn::Right, Turn::Right] {
        workspace.turn(&mut canvas, step);
        let rect = bounds(&workspace, id);
        let middle = rect.middle();
        let hit = |x, y| workspace.scene().hit_test(Point { x, y });
        assert_eq!(hit(middle.x, rect.origin.y + 1.0), Some(id));
        assert_eq!(hit(rect.origin.x + 1.0, middle.y), Some(id));
        assert_eq!(hit(rect.origin.x - 1.0, middle.y), None);
        assert_eq!(hit(middle.x, rect.origin.y - 1.0), None);
        let frame = canvas.frame(workspace.scene()).unwrap().0;
        assert!(near(frame, canvas.camera().project(rect)));
    }
    // It stands on its side now. Its corner keeps the proportions.
    let rect = bounds(&workspace, id);
    assert!((aspect(rect) - 0.25).abs() < 1e-9);
    canvas.fit_selection(workspace.scene_mut());
    let frame = canvas.frame(workspace.scene()).unwrap().0;
    let corner = Corner::BottomRight.of(frame);
    drag(&mut workspace, &mut canvas, corner, (30., 120.));
    let resized = bounds(&workspace, id);
    assert!(resized.height > rect.height * 1.5);
    assert!((aspect(resized) - 0.25).abs() < 1e-9);
    assert!(workspace.turn_back(&mut canvas));
    assert!((aspect(bounds(&workspace, id)) - 4.0).abs() < 1e-9);
}

#[test]
fn turns_belong_to_objects_and_survive_reopening() {
    let (mut workspace, mut canvas) = workspace(3);
    let first = ids(&workspace)[0];
    learn(&mut workspace, &mut canvas, first, (300, 200));
    let upright = text(&workspace.snapshot(canvas.looks_at()));
    assert!(!upright.contains("rotation"), "{upright}");
    select(&mut canvas, &[first]);
    workspace.duplicate(&mut canvas);
    workspace.turn(&mut canvas, Turn::Left);
    workspace.duplicate(&mut canvas);
    let copies = ids(&workspace);
    let turns = [0, 3, 4].map(|index: usize| turn(&workspace, copies[index]));
    assert_eq!(turns, [Turn::None, Turn::Left, Turn::Left]);

    let saved = text(&workspace.snapshot(canvas.looks_at()));
    assert_eq!(saved.matches("\"rotation\":270").count(), 2, "{saved}");
    assert!(saved.contains("\"version\":1"));
    let again = reopened(&workspace, &canvas);
    let places = |w: &Workspace| -> Vec<_> {
        let all = arrangement(w).into_iter();
        all.map(|(_, rect, turn)| (rect, turn)).collect()
    };
    assert_eq!(places(&again), places(&workspace));

    for unknown in ["45", "360"] {
        let odd = saved.replace("\"rotation\":270", &format!("\"rotation\":{unknown}"));
        let error = document::parse(odd.as_bytes()).unwrap_err().to_string();
        assert!(error.contains("right angle"), "{error}");
    }
}

/// Sizes arrive while the user is already at work, in any order.
#[test]
fn proportions_that_arrive_late_fit_every_turn_in_the_history() {
    const SIZES: [(u32, u32); 5] = [(300, 200), (100, 400), (500, 500), (160, 90), (90, 160)];
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for round in 0..300 {
        let (mut workspace, mut canvas) = workspace(SIZES.len());
        let files = ids(&workspace);
        let mut unknown: Vec<usize> = (0..SIZES.len()).collect();
        for _ in 0..random(30) {
            let all = ids(&workspace);
            let some: Vec<_> = all.iter().copied().filter(|_| random(2) == 0).collect();
            select(&mut canvas, &some);
            match random(9) {
                0 | 1 => _ = workspace.turn(&mut canvas, Turn::ALL[1 + random(3)]),
                2 => _ = workspace.turn_back(&mut canvas),
                3 => _ = workspace.duplicate(&mut canvas),
                4 => _ = workspace.lay_out(&mut canvas, [Sheet::Move, Sheet::Copy][random(2)]),
                5 if all.len() > SIZES.len() => _ = workspace.remove(&mut canvas),
                6 => _ = workspace.undo(&mut canvas),
                7 => _ = workspace.redo(&mut canvas),
                _ if !unknown.is_empty() => {
                    let index = unknown.swap_remove(random(unknown.len()));
                    // Its object may be gone at the moment, but not its asset.
                    if workspace.scene().get(files[index]).is_some() {
                        learn(&mut workspace, &mut canvas, files[index], SIZES[index]);
                    } else {
                        unknown.push(index);
                    }
                }
                _ => {}
            }
        }
        while workspace.undo(&mut canvas) {}
        for index in unknown {
            learn(&mut workspace, &mut canvas, files[index], SIZES[index]);
        }
        let check = |workspace: &Workspace| {
            for object in workspace.scene().objects() {
                let pixels = workspace.pixels(object.payload.asset).unwrap();
                let (width, height) = object.payload.turn.sides(pixels);
                let expected = f64::from(width) / f64::from(height);
                let shown = aspect(object.bounds);
                assert!(
                    (shown / expected - 1.0).abs() < 1e-9,
                    "round {round}: {shown} instead of {expected}"
                );
            }
        };
        check(&workspace);
        while workspace.redo(&mut canvas) {
            check(&workspace);
        }
        while workspace.undo(&mut canvas) {
            check(&workspace);
        }
    }
}

#[test]
fn a_size_that_the_user_chose_stays_through_turns() {
    let (mut workspace, mut canvas) = workspace(1);
    let id = ids(&workspace)[0];
    select(&mut canvas, &[id]);
    workspace.turn(&mut canvas, Turn::Right);
    let frame = canvas.frame(workspace.scene()).unwrap().0;
    let corner = Corner::BottomRight.of(frame);
    drag(&mut workspace, &mut canvas, corner, (40., 40.));
    let chosen = bounds(&workspace, id);
    workspace.turn(&mut canvas, Turn::Right);
    learn(&mut workspace, &mut canvas, id, (300, 100));
    assert_eq!(bounds(&workspace, id), chosen, "it was a square");
    workspace.undo(&mut canvas);
    assert_eq!(bounds(&workspace, id), chosen);
    // Before the user chose, it follows the media, which was turned.
    workspace.undo(&mut canvas);
    assert!((aspect(bounds(&workspace, id)) - 1.0 / 3.0).abs() < 1e-9);
    workspace.undo(&mut canvas);
    assert!((aspect(bounds(&workspace, id)) - 3.0).abs() < 1e-9);
}

fn assert_apart(workspace: &Workspace) {
    let all = arrangement(workspace);
    for (index, a) in all.iter().enumerate() {
        for b in &all[index + 1..] {
            assert!(!a.1.intersects(b.1), "{a:?} covers {b:?}");
        }
    }
}

#[test]
fn a_contact_sheet_moves_the_selection_beside_everything_else() {
    let (mut workspace, mut canvas) = workspace(60);
    let all = ids(&workspace);
    for (index, &id) in all.iter().enumerate() {
        let size = [(300, 200), (200, 300), (100, 900)][index % 3];
        learn(&mut workspace, &mut canvas, id, size);
    }
    // Picked in the wrong order, some of them turned, large or flagged.
    let picks = [all[40], all[3], all[21], all[9], all[33]];
    select(&mut canvas, &[all[21]]);
    workspace.turn(&mut canvas, Turn::Right);
    select(&mut canvas, &picks);
    workspace.flag(&mut canvas, true);
    let before = arrangement(&workspace);
    let aspects = picks.map(|id| aspect(bounds(&workspace, id)));

    assert!(workspace.lay_out(&mut canvas, Sheet::Move));
    assert_apart(&workspace);
    let after = arrangement(&workspace);
    for (old, new) in before.iter().zip(&after) {
        assert_eq!((old.0, old.2), (new.0, new.2), "order and turns");
        assert_eq!(old.1 == new.1, !picks.contains(&old.0));
    }
    for (id, aspect_before) in picks.into_iter().zip(aspects) {
        let rect = bounds(&workspace, id);
        assert!((aspect(rect) / aspect_before - 1.0).abs() < 1e-9);
        assert!((rect.width.max(rect.height) - layout::SLOT).abs() < 1e-9);
        assert!(workspace.is_flagged(workspace.scene().get(id).unwrap().payload.asset));
    }
    // In the order of the names, whatever the order of picking.
    let row = [3, 9, 21].map(|index: usize| bounds(&workspace, all[index]).middle());
    assert!(row[0].x < row[1].x && row[1].x < row[2].x);
    assert!((row[0].y - row[2].y).abs() < 1e-9);
    // It is on screen and still selected.
    assert_eq!(canvas.selection().ids().len(), picks.len());
    let frame = canvas.frame(workspace.scene()).unwrap().0;
    assert!(frame.origin.x >= 0. && frame.origin.y >= 0.);
    assert!(frame.right() <= 1200. && frame.bottom() <= 800.);

    // Laying it out again changes nothing, so there is nothing more to undo.
    let state = workspace.state();
    assert!(!workspace.lay_out(&mut canvas, Sheet::Move));
    assert_eq!(workspace.state(), state);
    assert!(workspace.undo(&mut canvas));
    assert_eq!(arrangement(&workspace), before);
    assert!(workspace.redo(&mut canvas));
    assert_eq!(arrangement(&workspace), after);
    let places = |w: &Workspace| arrangement(w).into_iter().map(|o| o.1).collect::<Vec<_>>();
    assert_eq!(places(&reopened(&workspace, &canvas)), places(&workspace));
}

#[test]
fn a_contact_sheet_can_be_made_of_further_objects() {
    let (mut workspace, mut canvas) = workspace(10);
    let all = ids(&workspace);
    select(&mut canvas, &[all[2]]);
    workspace.turn(&mut canvas, Turn::Half);
    select(&mut canvas, &all[2..5]);
    workspace.flag(&mut canvas, true);
    let before = arrangement(&workspace);
    assert!(workspace.lay_out(&mut canvas, Sheet::Copy));
    assert_apart(&workspace);
    let after = arrangement(&workspace);
    assert_eq!(after[..10], before);
    assert_eq!(after.len(), 13);
    assert_eq!(workspace.catalog().len(), 10);
    assert_eq!(workspace.flagged(), 3);
    let copies: Vec<_> = after[10..].iter().map(|object| object.0).collect();
    assert_eq!(canvas.selection().ids(), copies);
    let asset = |id| workspace.scene().get(id).unwrap().payload;
    assert_eq!(asset(copies[0]).asset, asset(all[2]).asset);
    assert_eq!(asset(copies[0]).turn, Turn::Half);
    assert_ne!(asset(copies[0]).key, asset(all[2]).key);
    // Copies that are still squares take on their proportions as well.
    learn(&mut workspace, &mut canvas, all[2], (300, 100));
    assert!((aspect(bounds(&workspace, copies[0])) - 3.0).abs() < 1e-9);
    workspace.undo(&mut canvas);
    assert_eq!(ids(&workspace), all);
}

#[test]
fn a_contact_sheet_covers_nothing_that_the_filter_hides() {
    let (mut workspace, mut canvas) = workspace(100);
    let all = ids(&workspace);
    let picks: Vec<_> = all.iter().copied().step_by(9).collect();
    select(&mut canvas, &picks);
    workspace.flag(&mut canvas, true);
    workspace.show(&mut canvas, Filter::Flagged);
    for sheet in [Sheet::Move, Sheet::Copy, Sheet::Move] {
        canvas.select_all(workspace.scene());
        workspace.lay_out(&mut canvas, sheet);
        assert_apart(&workspace);
    }
    assert_eq!(canvas.selection().ids().len(), 2 * picks.len());
}

#[test]
fn a_sheet_of_everything_stays_where_it_is_and_one_at_the_edge_of_the_world_is_refused() {
    let (mut workspace, mut canvas) = workspace(60);
    canvas.select_all(workspace.scene());
    let corner = workspace.scene().extent().unwrap().origin;
    assert!(workspace.lay_out(&mut canvas, Sheet::Move));
    assert_eq!(workspace.scene().extent().unwrap().origin, corner);
    assert_apart(&workspace);

    let far = document::MAX_LENGTH - 10.0;
    for (index, id) in ids(&workspace).into_iter().enumerate() {
        let side = if index % 2 == 0 { -far } else { far };
        let rect = Rect::new(side - 1.0, side - 1.0, 2., 2.);
        workspace.scene_mut().set_bounds(id, rect);
    }
    canvas.select_all(workspace.scene());
    assert!(!workspace.lay_out(&mut canvas, Sheet::Copy));
}

#[test]
fn nothing_is_turned_to_where_it_could_not_be_saved() {
    let (mut workspace, mut canvas) = workspace(2);
    let all = ids(&workspace);
    let edge = Rect::new(document::MAX_LENGTH, 0., 400., 100.);
    workspace.scene_mut().set_bounds(all[0], edge);
    canvas.select_all(workspace.scene());
    assert!(workspace.turn(&mut canvas, Turn::Right));
    assert_eq!(
        (turn(&workspace, all[0]), bounds(&workspace, all[0])),
        (Turn::None, edge)
    );
    assert_eq!(turn(&workspace, all[1]), Turn::Right);
    text(&workspace.snapshot(canvas.looks_at()));
}

#[test]
#[ignore = "a measurement, for a release build"]
fn what_arranging_many_objects_costs() {
    for count in [1_000, 10_000, 100_000] {
        let (mut workspace, mut canvas) = workspace(count);
        canvas.select_all(workspace.scene());
        let mut time = |what: &str, run: &mut dyn FnMut(&mut Workspace, &mut Canvas)| {
            let mut times: Vec<_> = (0..9)
                .map(|_| {
                    let start = Instant::now();
                    run(&mut workspace, &mut canvas);
                    start.elapsed()
                })
                .collect();
            times.sort_unstable();
            println!("{count:>6} {what}: {:?}", times[4]);
        };
        time("turn", &mut |w, c| assert!(w.turn(c, Turn::Right)));
        time("undo and redo a turn", &mut |w, c| {
            assert!(w.undo(c) && w.redo(c));
        });
        time("lay out and undo", &mut |w, c| {
            assert!(w.lay_out(c, Sheet::Copy) && w.undo(c));
            c.select_all(w.scene());
        });
    }
}
