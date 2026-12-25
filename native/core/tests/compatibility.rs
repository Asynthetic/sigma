//! What a later version adds to a workspace has to survive this one.

use std::path::Path;

use serde_json::{Value, json};
use visual_manager_core::{canvas::Canvas, document, workspace::Workspace};

fn written(document: &document::Document) -> Value {
    let mut bytes = Vec::new();
    document.write(Path::new("/p"), &mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn unknown_fields_survive_everywhere_even_when_the_view_changes() {
    let future = json!({"nested": [1, null, {"deep": "ü"}], "exact": 0.1});
    let saved = json!({
        "format": document::FORMAT, "version": 1, "paths": "unix",
        "id": "0123456789abcdef0123456789abcdef", "next_key": 9, "next_slot": 1,
        "view": {"x": 1.5, "y": 2.5, "zoom": 0.5, "future": future},
        "root": {"path": "/p/m", "relative": "m", "scan": false, "future": future},
        "volumes": [],
        "assets": [{"id": 1, "path": "a.jpg", "future": future}],
        "objects": [{"id": 2, "asset": 1, "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0,
                     "settled": true, "future": future}],
        "links": [{"id": 3, "kind": "k", "future": future,
                   "members": [{"asset": 1, "role": "r", "future": future}]}],
        "future": future,
    });
    let read = document::parse(saved.to_string().as_bytes())
        .unwrap()
        .resolve(None);
    assert_eq!(written(&read), saved);

    // The app takes the document apart, and the user looks elsewhere.
    let mut workspace = Workspace::default();
    workspace.restore(read);
    let mut canvas = Canvas::default();
    canvas.reset();
    let again = written(&workspace.snapshot(canvas.looks_at()));
    for part in ["view", "root"] {
        assert_eq!(again[part]["future"], future, "{part}");
    }
}
