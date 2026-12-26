//! What an independent reviewer found in documents and the history, and what has to
//! stay that way.

use serde_json::{Value, json};
use visual_manager_core::{
    canvas::{Canvas, Corner, Press},
    document,
    geometry::{Point, Rect, Size, Turn},
    scene::ObjectId,
    workspace::{Filter, Sheet, Workspace},
};

fn open(assets: Value, objects: Value) -> (Workspace, Canvas) {
    let text = json!({
        "format": document::FORMAT, "version": 1, "paths": "unix",
        "id": "0123456789abcdef0123456789abcdef", "next_key": 100, "next_slot": 0,
        "root": {"path": "/p", "scan": false}, "volumes": [],
        "assets": assets, "objects": objects, "links": [],
    });
    let mut workspace = Workspace::default();
    let stored = document::parse(text.to_string().as_bytes()).unwrap();
    workspace.restore(stored.resolve(None));
    let mut canvas = Canvas::default();
    canvas.set_viewport(Size {
        width: 1200.,
        height: 800.,
    });
    canvas.reset();
    (workspace, canvas)
}

fn saved(workspace: &Workspace, canvas: &Canvas) -> Value {
    let mut bytes = Vec::new();
    let document = workspace.snapshot(workspace.looks_at(canvas));
    document.write("/d".as_ref(), &mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn first(workspace: &Workspace) -> ObjectId {
    workspace.scene().objects()[0].id
}

fn bounds(workspace: &Workspace, id: ObjectId) -> Rect {
    workspace.scene().get(id).unwrap().bounds
}

fn drag(workspace: &mut Workspace, canvas: &mut Canvas, from: Point, by: f64) {
    canvas.press(workspace.scene(), from, Press::default());
    let to = Point {
        x: from.x + by,
        y: from.y + by,
    };
    canvas.drag(workspace.scene_mut(), to);
    canvas.release(workspace.scene());
    for edit in canvas.take_edits() {
        workspace.commit(edit);
    }
}

/// Moves and removes an object, has its picture read again, and undoes both.
fn removed_and_back(workspace: &mut Workspace, canvas: &mut Canvas, id: ObjectId, reads: usize) {
    let (state, before) = (workspace.state(), bounds(workspace, id));
    let asset = workspace.scene().get(id).unwrap().payload.asset;
    let middle = canvas.camera().to_screen(before.middle());
    drag(workspace, canvas, middle, 50.);
    canvas.select([id].into_iter().collect());
    workspace.remove(canvas);
    for _ in 0..reads {
        workspace.learn_size(canvas, asset, 200, 100);
    }
    workspace.undo(canvas);
    workspace.undo(canvas);
    assert_eq!(workspace.state(), state);
    assert_eq!(bounds(workspace, id), before);
}

#[test]
fn undo_brings_back_the_size_that_a_removed_object_had() {
    let object = |id, x| json!({"id": id, "asset": 1, "x": x, "y": 0, "width": 100, "height": 100, "settled": true});
    let (mut workspace, mut canvas) = open(
        json!([{"id": 1, "path": "a.jpg", "pixels": [200, 100]}]),
        json!([object(2, 0), object(3, 500)]),
    );
    let id = first(&workspace);
    removed_and_back(&mut workspace, &mut canvas, id, 1);
}

#[test]
fn undo_brings_back_a_size_that_was_chosen_before_that_of_the_file_was_known() {
    let object = |id, x| json!({"id": id, "asset": 1, "x": x, "y": 0, "width": 160, "height": 160, "settled": false});
    let (mut workspace, mut canvas) = open(
        json!([{"id": 1, "path": "a.jpg"}]),
        json!([object(2, 0), object(3, 500)]),
    );
    let id = first(&workspace);
    canvas.select([id].into_iter().collect());
    let handle = Corner::BottomRight.of(canvas.frame(workspace.scene()).unwrap().0);
    drag(&mut workspace, &mut canvas, handle, 100.);
    removed_and_back(&mut workspace, &mut canvas, id, 2);
}

#[test]
fn an_edit_at_the_edge_of_the_world_never_prevents_saving() {
    for x in [-1e12, 1e12] {
        let (mut workspace, mut canvas) = open(
            json!([{"id": 1, "path": "a.jpg"}]),
            json!([{"id": 2, "asset": 1, "x": x, "y": 0, "width": 10, "height": 1000, "settled": true}]),
        );
        canvas.select_all(workspace.scene());
        workspace.turn(&mut canvas, Turn::Right);
        saved(&workspace, &canvas);
        workspace.duplicate(&mut canvas);
        saved(&workspace, &canvas);
    }
}

#[test]
fn what_a_later_version_noted_survives_copies_and_files_that_turn_out_to_be_one() {
    let (mut workspace, mut canvas) = open(
        json!([
            {"id": 1, "path": "a.jpg", "stars": 1},
            {"id": 4, "path": "/p/a.jpg", "flagged": true, "rating": 5, "stars": 2},
        ]),
        json!([{"id": 2, "asset": 4, "x": 0, "y": 0, "width": 10, "height": 10, "settled": true, "crop": [1]}]),
    );
    canvas.select_all(workspace.scene());
    assert!(workspace.duplicate(&mut canvas) && workspace.lay_out(&mut canvas, Sheet::Copy));
    let saved = saved(&workspace, &canvas);
    let assets = saved["assets"].as_array().unwrap();
    assert_eq!(assets.len(), 1);
    assert_eq!(
        (&assets[0]["rating"], &assets[0]["flagged"]),
        (&json!(5), &json!(true))
    );
    assert_eq!(assets[0]["stars"], 1, "the record that stays is right");
    let objects = saved["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 3);
    assert!(objects.iter().all(|object| object["crop"] == json!([1])));
}

#[test]
fn a_document_keeps_the_view_of_everything_and_not_that_of_the_filter() {
    let object = |id, asset, x| json!({"id": id, "asset": asset, "x": x, "y": 0, "width": 100, "height": 100, "settled": true});
    let (mut workspace, mut canvas) = open(
        json!([{"id": 1, "path": "a.jpg"}, {"id": 3, "path": "b.jpg", "flagged": true}]),
        json!([object(2, 1, 0), object(4, 3, 90000)]),
    );
    let before = saved(&workspace, &canvas);
    workspace.show(&mut canvas, Filter::Flagged);
    assert_eq!(saved(&workspace, &canvas), before);
    workspace.show(&mut canvas, Filter::All);
    assert_eq!(saved(&workspace, &canvas), before);
}
