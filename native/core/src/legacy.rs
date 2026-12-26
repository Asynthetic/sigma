//! Imports canvases of the Tauri app, whose format is defined by
//! `src/utils/fs.ts`.
//!
//! The original is only read. The result is a new document without a file, so
//! saving it always asks for a name. What has no counterpart here is kept in
//! the field `legacy` of the document or object, and [`Report`] counts it.
//!
//! In the old app a point is on screen at `(item + viewport) * zoom`. Positions
//! are therefore world positions as they are, and the top left corner of the
//! window shows the world position `-viewport`.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    document::{Asset, Document, DocumentError, Extra, Key, Object, Root},
    geometry::{Point, Rect, Turn},
    identity::Locator,
    weigh::{self, Shape},
};

const FIELD: &str = "legacy";
/// The reader accepts 127 levels, and a document adds some of its own.
const MAX_DEPTH: usize = 100;

#[derive(Deserialize)]
struct Canvas {
    items: Vec<Item>,
    viewport: Option<Viewport>,
    /// Settings, and whatever a later version may have added.
    #[serde(flatten)]
    rest: Extra,
}

#[derive(Deserialize)]
struct Viewport {
    x: f64,
    y: f64,
    zoom: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    #[serde(rename = "type")]
    kind: Kind,
    file_path: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    source_width: Option<f64>,
    source_height: Option<f64>,
    #[serde(flatten)]
    rest: Extra,
}

/// What the old app hides on each side, in the unit of the canvas. The size of
/// the item is that of the visible part.
#[derive(Deserialize)]
struct Crop {
    top: f64,
    right: f64,
    bottom: f64,
    left: f64,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Image,
    Video,
}

/// What an import could not translate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub objects: usize,
    /// Objects that are shown without the crop they had.
    pub cropped: usize,
    pub videos: usize,
    /// Settings of the old app that have no effect here.
    pub settings: bool,
}

impl Report {
    /// One sentence for each thing that differs, if any.
    pub fn describe(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let count = |count: usize, one: &str, many: &str| match count {
            1 => format!("1 {one}"),
            _ => format!("{count} {many}"),
        };
        if self.cropped > 0 {
            let items = count(self.cropped, "cropped item is", "cropped items are");
            lines.push(format!("{items} shown whole."));
        }
        if self.videos > 0 {
            let items = count(self.videos, "video does", "videos do");
            lines.push(format!("{items} not play."));
        }
        if self.settings {
            lines.push("Settings of the old app are kept but not used.".into());
        }
        lines
    }
}

#[derive(Debug)]
pub struct Import {
    pub document: Document,
    /// The world position in the top left corner of the window, and the zoom.
    /// The old format does not say how large the window was.
    pub corner: Option<(Point, f64)>,
    pub report: Report,
}

/// Translates a canvas that was read from `folder`. Like the old app, refuses
/// all of it if any item is invalid.
pub fn import(bytes: &[u8], folder: &Path) -> Result<Import, DocumentError> {
    if !weigh::is_bearable(bytes, &Shape::Unknown) {
        return Err(DocumentError::TooLarge);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| DocumentError::NotAWorkspace)?;
    if !value.get("items").is_some_and(Value::is_array) || value.get("format").is_some() {
        return Err(DocumentError::NotAWorkspace);
    }
    let invalid = |reason: String| DocumentError::Invalid(reason);
    if depth(&value) > MAX_DEPTH {
        return Err(invalid("it is nested too deeply".into()));
    }
    let canvas: Canvas =
        serde_json::from_value(value).map_err(|error| invalid(error.to_string()))?;

    let mut report = Report {
        objects: canvas.items.len(),
        settings: canvas.rest.contains_key("settings"),
        ..Report::default()
    };
    let mut document = Document::new();
    document.root = Some(Root {
        path: folder.into(),
        // The old app shows what was dropped on it, not a folder.
        scan: false,
    });
    let mut known = HashMap::new();
    let mut key = || {
        document.next_key += 1;
        Key(document.next_key - 1)
    };
    for (index, item) in canvas.items.into_iter().enumerate() {
        let mut bounds = Rect::new(item.x, item.y, item.width, item.height);
        if !bounds.is_valid() || item.id.is_empty() || item.file_path.is_empty() {
            return Err(invalid(format!("item {} is not valid", index + 1)));
        }
        // The visible part stays where it is, and the rest appears around it.
        let crop = item.rest.get("crop").filter(|crop| !crop.is_null());
        if let Some(Ok(crop)) = crop.map(Crop::deserialize) {
            let whole = Rect::new(
                bounds.origin.x - crop.left,
                bounds.origin.y - crop.top,
                bounds.width + crop.left + crop.right,
                bounds.height + crop.top + crop.bottom,
            );
            if whole.is_valid() {
                bounds = whole;
            }
        }
        report.cropped += usize::from(crop.is_some());
        let path = resolve(folder, &item.file_path);
        let locator = Locator::new(behind_link(&path).unwrap_or(path));
        let asset = *known.entry(locator.clone()).or_insert_with(|| {
            let side = |side: Option<f64>| side.filter(|side| *side >= 1.0 && *side < 1e6);
            let asset = key();
            document.assets.push(Asset {
                key: asset,
                locator,
                revision: None,
                pixels: side(item.source_width)
                    .zip(side(item.source_height))
                    .map(|(width, height)| (width as u32, height as u32)),
                flagged: false,
            });
            asset
        });
        let object = key();
        document.objects.push(Object {
            key: object,
            asset,
            bounds,
            settled: true,
            turn: Turn::None,
        });

        let mut rest = item.rest;
        report.videos += usize::from(item.kind == Kind::Video);
        // Paths into the cache of the old app and to the page that showed it.
        for name in [
            "url",
            "thumbnailPath",
            "imagePreview256Path",
            "imagePreview1024Path",
        ] {
            rest.remove(name);
        }
        rest.insert("id".into(), item.id.into());
        if item.kind == Kind::Video {
            rest.insert("type".into(), "video".into());
        }
        let extra = Map::from_iter([(FIELD.into(), rest.into())]);
        document.record_extra.insert(object, extra);
    }
    if !canvas.rest.is_empty() {
        document.extra.insert(FIELD.into(), canvas.rest.into());
    }
    let corner = match canvas.viewport {
        Some(Viewport { x, y, zoom }) => {
            if !(x.is_finite() && y.is_finite() && zoom.is_finite() && zoom > 0.0) {
                return Err(invalid("the viewport is not valid".into()));
            }
            Some((Point { x: -x, y: -y }, zoom))
        }
        None => None,
    };
    // Whatever is accepted here has to survive being saved.
    document.check()?;
    Ok(Import {
        document,
        corner,
        report,
    })
}

fn depth(value: &Value) -> usize {
    let deepest = match value {
        Value::Array(values) => values.iter().map(depth).max(),
        Value::Object(fields) => fields.values().map(depth).max(),
        _ => return 0,
    };
    1 + deepest.unwrap_or(0)
}

/// The file that a link leads to. The old app follows links and this one does
/// not, so it has to know the file itself.
fn behind_link(path: &Path) -> Option<PathBuf> {
    let metadata = path.symlink_metadata().ok()?;
    metadata.is_symlink().then(|| path.canonicalize().ok())?
}

/// Follows the path rules of the old app: relative to the folder of the canvas,
/// with `/` or `\`, and with `..` resolved by name.
fn resolve(folder: &Path, path: &str) -> PathBuf {
    if path.starts_with('/') {
        return path.into();
    }
    let bytes = path.as_bytes();
    if path.starts_with("\\\\") || (bytes.len() > 1 && bytes[1] == b':') {
        // From Windows. It stays unresolved, but recognizable, and can be
        // pointed to the right file.
        return folder.join(path);
    }
    let mut result = folder.to_path_buf();
    for part in Path::new(&path.replace('\\', "/")).components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::Normal(name) => result.push(name),
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        canvas::Canvas,
        document,
        geometry::{Rect, Size},
        workspace::Workspace,
    };
    use serde_json::json;

    fn canvas() -> Value {
        json!({
            "items": [
                {"id": "a", "type": "image", "filePath": "media/a.jpg", "x": 10.5, "y": -20,
                 "width": 300, "height": 200, "sourceWidth": 3000, "sourceHeight": 2000,
                 "fileSize": 5, "imagePreview256Path": "/cache/x.webp"},
                {"id": "b", "type": "video", "filePath": "../clips/b.mp4", "x": 0, "y": 0,
                 "width": 160, "height": 90, "duration": 12.5, "frameRate": 23.976},
                {"id": "c", "type": "image", "filePath": "media\\a.jpg", "x": 5, "y": 5,
                 "width": 30, "height": 20,
                 "crop": {"top": 4, "right": 0, "bottom": 6, "left": 15}},
                {"id": "d", "type": "image", "filePath": "/abs/d.png", "x": 1, "y": 2,
                 "width": 3, "height": 4},
            ],
            "viewport": {"x": 100, "y": -50, "zoom": 0.5},
            "settings": {"screenshotDirectory": "/s", "canvasBackgroundPattern": "dots"},
            "devMode": true,
        })
    }

    fn read(value: &Value) -> Result<Import, DocumentError> {
        import(value.to_string().as_bytes(), Path::new("/home/project"))
    }

    #[test]
    fn a_canvas_looks_the_same_after_the_import() {
        let import = read(&canvas()).unwrap();
        let mut workspace = Workspace::default();
        workspace.restore(import.document.clone());
        let objects: Vec<_> = workspace.scene().paint_order().collect();
        let paths: Vec<_> = objects
            .iter()
            .map(|object| workspace.locator(object.id).unwrap().as_path())
            .collect();
        assert_eq!(
            paths,
            [
                "/home/project/media/a.jpg",
                "/home/clips/b.mp4",
                "/home/project/media/a.jpg",
                "/abs/d.png"
            ]
            .map(Path::new)
        );
        assert_eq!(objects[0].payload.asset, objects[2].payload.asset);
        assert_eq!(objects[0].bounds, Rect::new(10.5, -20., 300., 200.));
        assert_eq!(
            workspace.pixels(objects[0].payload.asset),
            Some((3000, 2000))
        );

        // `(item + viewport) * zoom`, as in the old app.
        let mut canvas = Canvas::default();
        canvas.set_viewport(Size {
            width: 1000.,
            height: 700.,
        });
        let (corner, zoom) = import.corner.unwrap();
        canvas.look_from(corner, zoom);
        let screen = canvas.camera().project(objects[0].bounds);
        assert_eq!(screen, Rect::new(55.25, -35., 150., 100.));
    }

    #[test]
    fn what_has_no_counterpart_is_reported_and_survives_saving() {
        let import = read(&canvas()).unwrap();
        assert_eq!(
            import.report,
            Report {
                objects: 4,
                cropped: 1,
                videos: 1,
                settings: true
            }
        );
        assert_eq!(import.report.describe().len(), 3);
        let mut bytes = Vec::new();
        let folder = Path::new("/home/project");
        import.document.write(folder, &mut bytes).unwrap();
        let saved = document::parse(&bytes).unwrap().resolve(None);
        assert_eq!(saved, import.document);
        let legacy = |index: usize| &saved.record_extra[&saved.objects[index].key][FIELD];
        assert_eq!(legacy(0), &json!({"id": "a", "fileSize": 5}));
        assert_eq!(legacy(1)["frameRate"], 23.976);
        assert_eq!(legacy(2)["crop"]["left"], 15);
        // As in `getCropBoxStyle` of the old app.
        assert_eq!(saved.objects[2].bounds, Rect::new(-10., 1., 45., 30.));
        assert_eq!(saved.extra[FIELD]["devMode"], true);
        assert!(!saved.root.unwrap().scan);
    }

    #[test]
    fn anything_else_is_refused() {
        for text in ["", "[]", "{}", "{\"items\": 3}", "\u{fffd}"] {
            let error = import(text.as_bytes(), Path::new("/")).unwrap_err();
            assert!(matches!(error, DocumentError::NotAWorkspace), "{text}");
        }
        let changes: [&dyn Fn(&mut Value); 6] = [
            &|v| v["items"][1]["width"] = 0.into(),
            &|v| v["items"][1]["x"] = "1".into(),
            &|v| v["items"][1]["type"] = "audio".into(),
            &|v| v["items"][1]["filePath"] = "".into(),
            &|v| v["items"][1]["id"] = "".into(),
            &|v| v["viewport"]["zoom"] = 0.into(),
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut value = canvas();
            change(&mut value);
            let error = read(&value).unwrap_err();
            assert!(matches!(error, DocumentError::Invalid(_)), "{index}");
        }
        assert!(read(&json!({"items": []})).unwrap().corner.is_none());
    }

    #[test]
    fn paths_from_windows_stay_recognizable() {
        let resolve = |path| resolve(Path::new("/p"), path);
        assert_eq!(resolve("C:\\x\\a.jpg"), Path::new("/p/C:\\x\\a.jpg"));
        assert_eq!(resolve("sub\\..\\a.jpg"), Path::new("/p/a.jpg"));
        assert_eq!(resolve("../../../a.jpg"), Path::new("/a.jpg"));
    }
}
