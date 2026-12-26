//! Navigation, selection and direct manipulation, independent of any UI toolkit.
//!
//! A pointer gesture is one [`Gesture`] value from press to release:
//!
//! ```text
//!            press                    moved 3 px
//!   Idle ───────────▶ Pressed ─────────────────────▶ Moving | Selecting | Resizing
//!    ▲ │ pan button      │ release (a click)                 │
//!    │ └──────────▶ Panning ──────┐                          │
//!    └────────────────────────────┴── release or cancel ─────┘
//! ```
//!
//! Gestures are anchored in world coordinates, so scrolling, zooming or resizing
//! the window in the middle of one keeps the grabbed point under the pointer.
//!
//! What ends a gesture decides what happens to it. [`Canvas::release`] keeps what
//! is on screen; the view also calls it when the button turns out to be up
//! already or the window loses focus. [`Canvas::cancel`] restores the objects
//! and selection from before the press.

use crate::{
    geometry::{Camera, Point, Rect, Size},
    scene::{ObjectId, Scene, Selection},
};

/// Screen distance a pressed pointer may wander and still count as a click.
const DRAG_THRESHOLD: f64 = 3.0;
/// Screen distance from a frame corner within which a press resizes.
const CORNER_REACH: f64 = 8.0;
/// A smaller selection frame has no corners to grab, so that it can be moved.
const MIN_RESIZABLE: f64 = 24.0;
/// World limits for the longest side of an object that is being resized.
const OBJECT_SIDES: (f64, f64) = (4.0, 65_536.0);
const FIT_MARGIN: f64 = 32.0;
/// Fitting never magnifies beyond the size at which objects are laid out.
const FIT_MAX_ZOOM: f64 = 1.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Press {
    /// Add to or remove from the selection instead of replacing it.
    pub extend: bool,
    /// Pan no matter what is under the pointer.
    pub pan: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub fn of(self, rect: Rect) -> Point {
        let (right, bottom) = match self {
            Self::TopLeft => (false, false),
            Self::TopRight => (true, false),
            Self::BottomLeft => (false, true),
            Self::BottomRight => (true, true),
        };
        Point {
            x: if right { rect.right() } else { rect.origin.x },
            y: if bottom { rect.bottom() } else { rect.origin.y },
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::TopLeft => Self::BottomRight,
            Self::TopRight => Self::BottomLeft,
            Self::BottomLeft => Self::TopRight,
            Self::BottomRight => Self::TopLeft,
        }
    }
}

/// What the pointer is over or doing, for choosing a cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Background,
    Object,
    Corner(Corner),
    Panning,
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Background,
    Object(ObjectId),
    Corner(Corner, Rect),
}

#[derive(Debug, Default)]
enum Gesture {
    #[default]
    Idle,
    /// `held` is a point in the world that stays under the pointer.
    Panning { held: Point },
    Pressed {
        at: Point,
        from: Point,
        target: Target,
        extend: bool,
        before: Selection,
    },
    /// `kept` is the selection that the rectangle adds to and removes from.
    Selecting {
        from: Point,
        kept: Selection,
        before: Selection,
    },
    Moving {
        from: Point,
        originals: Vec<(ObjectId, Rect)>,
        raised: Vec<ObjectId>,
        before: Selection,
    },
    Resizing {
        from: Point,
        corner: Corner,
        frame: Rect,
        originals: Vec<(ObjectId, Rect)>,
    },
}

/// Where to look for the next object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

/// What a finished gesture changed, for undoing it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    /// Bounds before and after, in order of ID.
    pub bounds: Vec<(ObjectId, Rect, Rect)>,
    /// [`Scene::raised`] before and after, if the paint order changed.
    pub raised: Option<(Vec<ObjectId>, Vec<ObjectId>)>,
    /// The user chose the sizes and not only the positions.
    pub resized: bool,
}

/// The camera, the selection and the gesture in progress. Methods that can edit
/// or inspect objects take the [`Scene`] they belong to.
#[derive(Debug, Default)]
pub struct Canvas {
    camera: Camera,
    viewport: Size,
    selection: Selection,
    gesture: Gesture,
    pointer: Point,
    /// Finished gestures that [`Canvas::take_edits`] has not reported yet.
    edits: Vec<Edit>,
    /// The center and zoom to show as soon as the size of the canvas is known.
    pending: Option<(Point, f64)>,
}

impl Canvas {
    /// Starts over with an empty selection for a scene that was replaced.
    pub fn reset(&mut self) {
        *self = Self {
            camera: Camera::default(),
            viewport: self.viewport,
            pointer: self.pointer,
            ..Self::default()
        };
        self.camera.pan(Point {
            x: FIT_MARGIN,
            y: FIT_MARGIN,
        });
    }

    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    pub fn viewport(&self) -> Size {
        self.viewport
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.gesture, Gesture::Idle)
    }

    /// The top-left corner of the contents stays where it is.
    pub fn set_viewport(&mut self, viewport: Size) {
        self.viewport = viewport;
        if viewport.width > 0.0
            && viewport.height > 0.0
            && let Some((center, zoom)) = self.pending.take()
        {
            self.look_at(center, zoom);
        }
    }

    /// The world position in the middle of the canvas. With the zoom, it
    /// describes the view for a window of any size.
    pub fn looks_at(&self) -> (Point, f64) {
        let current = (self.camera.to_world(self.center()), self.camera.zoom());
        self.pending.unwrap_or(current)
    }

    /// Shows a world position in the middle, whatever the size of the canvas.
    pub fn look_at(&mut self, center: Point, zoom: f64) {
        if self.viewport.width <= 0.0 || self.viewport.height <= 0.0 {
            self.pending = Some((center, zoom));
            return;
        }
        self.camera.set_zoom_at(Point::default(), zoom);
        self.camera.hold(center, self.center());
    }

    /// Shows a world position in the top left corner, whatever size the canvas
    /// gets.
    pub fn look_from(&mut self, corner: Point, zoom: f64) {
        self.pending = None;
        self.camera.set_zoom_at(Point::default(), zoom);
        self.camera.hold(corner, Point::default());
    }

    /// Takes what finished gestures have changed since the last call.
    pub fn take_edits(&mut self) -> Vec<Edit> {
        std::mem::take(&mut self.edits)
    }

    /// Forgets selected objects that no longer exist or are hidden.
    pub fn prune<T>(&mut self, scene: &Scene<T>) {
        let ids = self.selection.ids().iter().copied();
        self.selection = ids.filter(|&id| scene.is_shown(id)).collect();
    }

    pub fn select(&mut self, selection: Selection) {
        self.selection = selection;
    }

    pub fn press<T>(&mut self, scene: &Scene<T>, at: Point, press: Press) {
        if !at.is_finite() {
            return;
        }
        // A press during a gesture means its release was never delivered.
        self.release(scene);
        self.pointer = at;
        let from = self.camera.to_world(at);
        if press.pan {
            self.gesture = Gesture::Panning { held: from };
            return;
        }
        let before = self.selection.clone();
        let target = self.target(scene, at);
        match target {
            Target::Object(id) if !press.extend && !self.selection.contains(id) => {
                self.selection = Selection::from_iter([id]);
            }
            Target::Background if !press.extend => self.selection = Selection::default(),
            _ => {}
        }
        self.gesture = Gesture::Pressed {
            at,
            from,
            target,
            extend: press.extend,
            before,
        };
    }

    /// Continues the gesture, if any, with the pointer at a new position.
    pub fn drag<T>(&mut self, scene: &mut Scene<T>, to: Point) {
        if !to.is_finite() {
            return;
        }
        self.pointer = to;
        if let Gesture::Pressed { at, .. } = self.gesture {
            if (to.x - at.x).hypot(to.y - at.y) < DRAG_THRESHOLD {
                return;
            }
            self.begin_drag(scene);
        }
        self.follow(scene);
    }

    /// Ends the gesture and keeps its result.
    pub fn release<T>(&mut self, scene: &Scene<T>) {
        let (originals, before, resized) = match std::mem::take(&mut self.gesture) {
            Gesture::Pressed {
                target: Target::Object(id),
                extend,
                ..
            } => {
                // It was a click, which can narrow a selection that a drag would
                // move.
                if extend {
                    self.selection.toggle(id);
                } else {
                    self.selection = Selection::from_iter([id]);
                }
                return;
            }
            Gesture::Moving {
                originals, raised, ..
            } => (originals, Some(raised), false),
            Gesture::Resizing { originals, .. } => (originals, None, true),
            Gesture::Idle
            | Gesture::Panning { .. }
            | Gesture::Pressed { .. }
            | Gesture::Selecting { .. } => return,
        };
        let changed = originals.into_iter().filter_map(|(id, original)| {
            let bounds = scene.get(id)?.bounds;
            (bounds != original).then_some((id, original, bounds))
        });
        let edit = Edit {
            bounds: changed.collect(),
            raised: before
                .filter(|before| before != scene.raised())
                .map(|before| (before, scene.raised().to_vec())),
            resized,
        };
        if !edit.bounds.is_empty() || edit.raised.is_some() {
            self.edits.push(edit);
        }
    }

    /// Undoes the gesture in progress. Without one, clears the selection.
    /// Panning only ends, since there is no edit to undo.
    pub fn cancel<T>(&mut self, scene: &mut Scene<T>) {
        match std::mem::take(&mut self.gesture) {
            Gesture::Idle => self.selection = Selection::default(),
            Gesture::Panning { .. } => {}
            Gesture::Pressed { before, .. } | Gesture::Selecting { before, .. } => {
                self.selection = before;
            }
            Gesture::Moving {
                originals,
                raised,
                before,
                ..
            } => {
                self.selection = before;
                restore(scene, &originals);
                scene.set_raised(raised);
            }
            Gesture::Resizing { originals, .. } => restore(scene, &originals),
        }
    }

    pub fn pan<T>(&mut self, scene: &mut Scene<T>, delta: Point) {
        self.camera.pan(delta);
        if let Gesture::Panning { held } = &mut self.gesture {
            *held = self.camera.to_world(self.pointer);
        }
        self.follow(scene);
    }

    pub fn zoom_at<T>(&mut self, scene: &mut Scene<T>, anchor: Point, factor: f64) {
        self.camera.zoom_at(anchor, factor);
        self.follow(scene);
    }

    /// Multiplies the zoom about the center of the canvas.
    pub fn zoom_by<T>(&mut self, scene: &mut Scene<T>, factor: f64) {
        self.zoom_at(scene, self.center(), factor);
    }

    /// Returns to 100% about the center of the canvas.
    pub fn reset_zoom<T>(&mut self, scene: &mut Scene<T>) {
        self.camera.set_zoom_at(self.center(), 1.0);
        self.follow(scene);
    }

    pub fn fit_all<T>(&mut self, scene: &mut Scene<T>) {
        self.fit(scene.extent());
        self.follow(scene);
    }

    pub fn fit_selection<T>(&mut self, scene: &mut Scene<T>) {
        self.fit(self.selected_bounds(scene));
        self.follow(scene);
    }

    /// Ends the gesture in progress and selects everything.
    pub fn select_all<T>(&mut self, scene: &Scene<T>) {
        self.release(scene);
        self.selection = scene.shown().map(|object| object.id).collect();
    }

    /// Selects the object whose middle is nearest to a point, and shows it.
    pub fn select_nearest<T>(&mut self, scene: &mut Scene<T>, to: Point) {
        let distance = |bounds: Rect| {
            let middle = bounds.middle();
            (middle.x - to.x).hypot(middle.y - to.y)
        };
        let distances = scene.shown().map(|o| (distance(o.bounds), o.id));
        if let Some((_, id)) = distances.min_by(|a, b| a.0.total_cmp(&b.0)) {
            self.selection = [id].into_iter().collect();
            self.show_selection(scene);
        }
    }

    /// Selects the nearest object on one side of the selection and shows it.
    /// Without a selection, starts in the middle of the screen.
    pub fn step<T>(&mut self, scene: &mut Scene<T>, side: Side) {
        let selected = self.selected_bounds(scene).map(Rect::middle);
        let from = selected.unwrap_or_else(|| self.camera.to_world(self.center()));
        // Distance along the direction, and across it with twice the weight.
        // Whatever is more to another side does not count.
        let cost = |bounds: Rect| {
            let to = bounds.middle();
            let (x, y) = (to.x - from.x, to.y - from.y);
            let (along, across) = match side {
                Side::Left => (-x, y),
                Side::Right => (x, y),
                Side::Up => (-y, x),
                Side::Down => (y, x),
            };
            match selected {
                Some(_) => {
                    (along > 0.0 && across.abs() <= along).then(|| along + 2.0 * across.abs())
                }
                None => Some(x.hypot(y)),
            }
        };
        let others = scene.shown();
        let others = others.filter(|object| !self.selection.contains(object.id));
        let costs = others.filter_map(|object| Some((cost(object.bounds)?, object.id)));
        if let Some((_, id)) = costs.min_by(|a, b| a.0.total_cmp(&b.0)) {
            self.selection = [id].into_iter().collect();
            self.show_selection(scene);
        }
    }

    /// Moves the camera no more than necessary to show the whole selection. If
    /// it is too large or too small to look at, zooms to it.
    pub fn show_selection<T>(&mut self, scene: &mut Scene<T>) {
        /// Smaller objects say nothing.
        const SMALLEST: f64 = 48.0;
        let Some((frame, _)) = self.frame(scene) else {
            return;
        };
        let room = Size {
            width: self.viewport.width - 2.0 * FIT_MARGIN,
            height: self.viewport.height - 2.0 * FIT_MARGIN,
        };
        if frame.width.max(frame.height) < SMALLEST
            || frame.width > room.width
            || frame.height > room.height
        {
            return self.fit_selection(scene);
        }
        let shift = |start: f64, length: f64, room: f64| {
            (FIT_MARGIN - start).max(0.0) + (FIT_MARGIN + room - start - length).min(0.0)
        };
        let delta = Point {
            x: shift(frame.origin.x, frame.width, room.width),
            y: shift(frame.origin.y, frame.height, room.height),
        };
        self.pan(scene, delta);
    }

    /// Fits an object to the proportions of its media once they are known. The
    /// object keeps its center and stays within its bounds, so nothing around it
    /// moves. This also holds in the middle of a gesture that includes it.
    pub fn resolve_aspect<T>(&mut self, scene: &mut Scene<T>, id: ObjectId, aspect: f64) {
        if let Gesture::Moving { originals, .. } | Gesture::Resizing { originals, .. } =
            &mut self.gesture
            && let Ok(index) = originals.binary_search_by_key(&id, |(id, _)| *id)
        {
            originals[index].1 = originals[index].1.fit_aspect(aspect);
            // The corner opposite the pointer is that of what is being resized.
            if let Gesture::Resizing {
                frame, originals, ..
            } = &mut self.gesture
                && let Some(fitted) = originals.iter().map(|(_, rect)| *rect).reduce(Rect::union)
            {
                *frame = fitted;
            }
            self.follow(scene);
        } else if let Some(object) = scene.get(id) {
            scene.set_bounds(id, object.bounds.fit_aspect(aspect));
        }
    }

    /// The selection rectangle being drawn, in screen coordinates.
    pub fn selection_rectangle(&self) -> Option<Rect> {
        match self.gesture {
            Gesture::Selecting { from, .. } => {
                Some(Rect::between(self.camera.to_screen(from), self.pointer))
            }
            _ => None,
        }
    }

    /// The outline around the selection in screen coordinates, and whether its
    /// corners can be dragged.
    pub fn frame<T>(&self, scene: &Scene<T>) -> Option<(Rect, bool)> {
        let frame = self.camera.project(self.selected_bounds(scene)?);
        Some((frame, frame.width.min(frame.height) >= MIN_RESIZABLE))
    }

    pub fn hint<T>(&self, scene: &Scene<T>, at: Point) -> Hint {
        match &self.gesture {
            Gesture::Panning { .. } => Hint::Panning,
            Gesture::Resizing { corner, .. } => Hint::Corner(*corner),
            Gesture::Moving { .. } => Hint::Object,
            Gesture::Selecting { .. } => Hint::Background,
            Gesture::Idle | Gesture::Pressed { .. } => match self.target(scene, at) {
                Target::Background => Hint::Background,
                Target::Object(_) => Hint::Object,
                Target::Corner(corner, _) => Hint::Corner(corner),
            },
        }
    }

    fn center(&self) -> Point {
        Point {
            x: self.viewport.width / 2.0,
            y: self.viewport.height / 2.0,
        }
    }

    fn selected_bounds<T>(&self, scene: &Scene<T>) -> Option<Rect> {
        scene.bounds_of(self.selection.ids().iter().copied())
    }

    fn fit(&mut self, bounds: Option<Rect>) {
        if let Some(bounds) = bounds {
            self.camera
                .fit(bounds, self.viewport, FIT_MARGIN, FIT_MAX_ZOOM);
        }
    }

    fn target<T>(&self, scene: &Scene<T>, at: Point) -> Target {
        let hit = scene.hit_test(self.camera.to_world(at));
        if let Some(world) = self.selected_bounds(scene) {
            let screen = self.camera.project(world);
            let near = |corner: &Corner| {
                let point = corner.of(screen);
                (point.x - at.x).abs() <= CORNER_REACH && (point.y - at.y).abs() <= CORNER_REACH
            };
            // A corner reaches outside the frame, but not over a neighbor.
            let neighbor =
                hit.is_some_and(|id| !screen.contains(at) && !self.selection.contains(id));
            if screen.width.min(screen.height) >= MIN_RESIZABLE
                && !neighbor
                && let Some(corner) = Corner::ALL.into_iter().find(near)
            {
                return Target::Corner(corner, world);
            }
        }
        hit.map_or(Target::Background, Target::Object)
    }

    /// Turns a press into the drag that its target calls for.
    fn begin_drag<T>(&mut self, scene: &mut Scene<T>) {
        let Gesture::Pressed {
            from,
            target,
            extend,
            before,
            ..
        } = std::mem::take(&mut self.gesture)
        else {
            return;
        };
        if let Target::Object(id) = target
            && !self.selection.contains(id)
        {
            self.selection.toggle(id);
        }
        let originals = |scene: &Scene<T>| {
            let selected = self.selection.ids().iter();
            selected
                .filter_map(|&id| Some((id, scene.get(id)?.bounds)))
                .collect()
        };
        self.gesture = match target {
            Target::Background => Gesture::Selecting {
                from,
                kept: if extend {
                    before.clone()
                } else {
                    Selection::default()
                },
                before,
            },
            Target::Object(_) => {
                let raised = scene.raised().to_vec();
                scene.raise(&self.selection);
                Gesture::Moving {
                    from,
                    originals: originals(scene),
                    raised,
                    before,
                }
            }
            Target::Corner(corner, frame) => Gesture::Resizing {
                from,
                corner,
                frame,
                originals: originals(scene),
            },
        };
    }

    /// Applies the gesture for the current pointer and camera. Results always
    /// derive from the originals, so nothing accumulates between events.
    fn follow<T>(&mut self, scene: &mut Scene<T>) {
        let pointer = self.camera.to_world(self.pointer);
        match &self.gesture {
            Gesture::Idle | Gesture::Pressed { .. } => {}
            Gesture::Panning { held } => self.camera.hold(*held, self.pointer),
            Gesture::Selecting { from, kept, .. } => {
                // A straight line still selects what it crosses.
                let mut area = Rect::between(*from, pointer);
                let hairline = 0.01 / self.camera.zoom();
                area.width = area.width.max(hairline);
                area.height = area.height.max(hairline);
                let touched = scene.visible(area).map(|object| object.id).collect();
                self.selection = kept.symmetric_difference(&touched);
            }
            Gesture::Moving {
                from, originals, ..
            } => {
                let delta = Point {
                    x: pointer.x - from.x,
                    y: pointer.y - from.y,
                };
                for &(id, original) in originals {
                    scene.set_bounds(id, original.translated(delta));
                }
            }
            Gesture::Resizing {
                from,
                corner,
                frame,
                originals,
            } => {
                let anchor = corner.opposite().of(*frame);
                let factor = resize_factor(*from, pointer, anchor, corner.of(*frame), originals);
                for &(id, original) in originals {
                    scene.set_bounds(id, original.scaled_about(anchor, factor));
                }
            }
        }
    }
}

fn restore<T>(scene: &mut Scene<T>, originals: &[(ObjectId, Rect)]) {
    for &(id, original) in originals {
        scene.set_bounds(id, original);
    }
}

/// How much to scale a frame so that its corner follows the pointer along the
/// diagonal. Proportions are always kept: every object shows media.
fn resize_factor(
    from: Point,
    to: Point,
    anchor: Point,
    corner: Point,
    originals: &[(ObjectId, Rect)],
) -> f64 {
    let diagonal = (corner.x - anchor.x, corner.y - anchor.y);
    let along = (to.x - from.x) * diagonal.0 + (to.y - from.y) * diagonal.1;
    let factor = 1.0 + along / (diagonal.0 * diagonal.0 + diagonal.1 * diagonal.1);
    let sides = originals
        .iter()
        .map(|(_, rect)| rect.width.max(rect.height));
    let (smallest, largest) = sides.fold((f64::INFINITY, 0.0_f64), |(low, high), side| {
        (low.min(side), high.max(side))
    });
    // Never force a change on objects that are already beyond a limit.
    let lowest = (OBJECT_SIDES.0 / smallest).min(1.0);
    let highest = (OBJECT_SIDES.1 / largest).max(1.0);
    if factor.is_finite() {
        factor.clamp(lowest, highest)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADD: Press = Press {
        extend: true,
        pan: false,
    };
    const PAN: Press = Press {
        extend: false,
        pan: true,
    };
    const ONLY: Press = Press {
        extend: false,
        pan: false,
    };

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    /// Three 100 x 50 objects in a row, 20 apart, shown at 100%.
    fn row() -> (Canvas, Scene<()>, [ObjectId; 3]) {
        let mut scene = Scene::default();
        let ids = [0., 120., 240.].map(|x| scene.insert(Rect::new(x, 0., 100., 50.), ()));
        let mut canvas = Canvas::default();
        canvas.set_viewport(Size {
            width: 800.,
            height: 600.,
        });
        (canvas, scene, ids)
    }

    fn click(canvas: &mut Canvas, scene: &Scene<()>, point: Point, press: Press) {
        canvas.press(scene, point, press);
        canvas.release(scene);
    }

    fn drag(canvas: &mut Canvas, scene: &mut Scene<()>, from: Point, to: Point, press: Press) {
        canvas.press(scene, from, press);
        canvas.drag(scene, at((from.x + to.x) / 2., (from.y + to.y) / 2.));
        canvas.drag(scene, to);
    }

    fn bounds(scene: &Scene<()>) -> Vec<Rect> {
        scene.objects().iter().map(|object| object.bounds).collect()
    }

    #[test]
    fn clicks_select_one_object_and_shift_adds_or_removes() {
        let (mut canvas, scene, [a, b, c]) = row();
        click(&mut canvas, &scene, at(10., 10.), ONLY);
        assert_eq!(canvas.selection().ids(), [a]);
        click(&mut canvas, &scene, at(250., 10.), ADD);
        click(&mut canvas, &scene, at(130., 10.), ADD);
        assert_eq!(canvas.selection().ids(), [a, b, c]);
        click(&mut canvas, &scene, at(130., 10.), ADD);
        assert_eq!(canvas.selection().ids(), [a, c]);
        // Shift on the background keeps the selection; a plain click clears it.
        click(&mut canvas, &scene, at(500., 500.), ADD);
        assert_eq!(canvas.selection().ids(), [a, c]);
        click(&mut canvas, &scene, at(50., 25.), ONLY);
        assert_eq!(canvas.selection().ids(), [a]);
        click(&mut canvas, &scene, at(500., 500.), ONLY);
        assert!(canvas.selection().ids().is_empty());
    }

    #[test]
    fn pointer_jitter_below_the_threshold_is_still_a_click() {
        let (mut canvas, mut scene, [a, ..]) = row();
        let before = bounds(&scene);
        canvas.press(&scene, at(10., 10.), ONLY);
        canvas.drag(&mut scene, at(12., 11.));
        canvas.release(&scene);
        assert_eq!(bounds(&scene), before);
        assert_eq!(canvas.selection().ids(), [a]);
    }

    #[test]
    fn dragging_moves_the_whole_selection_and_keeps_the_grabbed_point() {
        let (mut canvas, mut scene, [a, b, _]) = row();
        canvas.zoom_at(&mut scene, at(0., 0.), 2.0);
        click(&mut canvas, &scene, at(20., 20.), ONLY);
        click(&mut canvas, &scene, at(260., 20.), ADD);
        drag(&mut canvas, &mut scene, at(260., 20.), at(300., 80.), ONLY);
        assert_eq!(scene.get(a).unwrap().bounds.origin, at(20., 30.));
        assert_eq!(scene.get(b).unwrap().bounds.origin, at(140., 30.));

        // Scrolling and zooming while dragging keep it under the pointer.
        canvas.pan(&mut scene, at(-50., 10.));
        canvas.zoom_at(&mut scene, at(300., 80.), 0.5);
        canvas.release(&scene);
        let grabbed = canvas
            .camera()
            .to_screen(scene.get(b).unwrap().bounds.origin);
        assert_eq!(grabbed, at(300. - 10., 80. - 10.));
        assert_eq!(canvas.selection().ids(), [a, b]);
    }

    #[test]
    fn dragging_an_unselected_object_selects_it_and_shift_joins_the_selection() {
        let (mut canvas, mut scene, [a, b, c]) = row();
        click(&mut canvas, &scene, at(10., 10.), ONLY);
        drag(&mut canvas, &mut scene, at(130., 10.), at(130., 100.), ADD);
        canvas.release(&scene);
        assert_eq!(canvas.selection().ids(), [a, b]);
        assert_eq!(scene.get(a).unwrap().bounds.origin, at(0., 90.));
        drag(&mut canvas, &mut scene, at(250., 10.), at(250., 20.), ONLY);
        canvas.release(&scene);
        assert_eq!(canvas.selection().ids(), [c]);
    }

    #[test]
    fn a_rectangle_selects_what_it_touches_and_shift_toggles_it() {
        let (mut canvas, mut scene, [a, b, c]) = row();
        drag(&mut canvas, &mut scene, at(90., 80.), at(130., 40.), ONLY);
        assert_eq!(canvas.selection().ids(), [a, b]);
        assert_eq!(
            canvas.selection_rectangle(),
            Some(Rect::new(90., 40., 40., 40.))
        );
        canvas.drag(&mut scene, at(95., 60.));
        assert!(canvas.selection().ids().is_empty(), "shrinking deselects");
        canvas.drag(&mut scene, at(130., 40.));
        canvas.release(&scene);
        assert_eq!(canvas.selection_rectangle(), None);

        drag(&mut canvas, &mut scene, at(130., 80.), at(300., 40.), ADD);
        assert_eq!(canvas.selection().ids(), [a, c]);
        canvas.cancel(&mut scene);
        assert_eq!(canvas.selection().ids(), [a, b]);
    }

    #[test]
    fn resizing_a_corner_scales_the_selection_about_the_opposite_one() {
        let (mut canvas, mut scene, [a, b, _]) = row();
        click(&mut canvas, &scene, at(10., 10.), ONLY);
        click(&mut canvas, &scene, at(130., 10.), ADD);
        let (frame, resizable) = canvas.frame(&scene).unwrap();
        assert_eq!((frame, resizable), (Rect::new(0., 0., 220., 50.), true));
        assert_eq!(
            canvas.hint(&scene, at(221., 51.)),
            Hint::Corner(Corner::BottomRight)
        );
        drag(&mut canvas, &mut scene, at(222., 52.), at(442., 102.), ONLY);
        assert_eq!(scene.get(a).unwrap().bounds, Rect::new(0., 0., 200., 100.));
        assert_eq!(
            scene.get(b).unwrap().bounds,
            Rect::new(240., 0., 200., 100.)
        );

        // It cannot be turned inside out, and cancelling restores everything.
        canvas.drag(&mut scene, at(-900., -900.));
        let smallest = scene.get(a).unwrap().bounds;
        assert_eq!((smallest.width, smallest.height), (4., 2.));
        canvas.cancel(&mut scene);
        assert_eq!(scene.get(b).unwrap().bounds, Rect::new(120., 0., 100., 50.));
        assert_eq!(canvas.selection().ids(), [a, b]);
    }

    #[test]
    fn cancelling_a_move_restores_objects_and_selection_then_clears() {
        let (mut canvas, mut scene, [a, ..]) = row();
        let before = bounds(&scene);
        click(&mut canvas, &scene, at(10., 10.), ONLY);
        drag(
            &mut canvas,
            &mut scene,
            at(250., 10.),
            at(603.7, 91.3),
            ONLY,
        );
        assert_ne!(bounds(&scene), before);
        canvas.cancel(&mut scene);
        assert_eq!(bounds(&scene), before);
        assert_eq!(canvas.selection().ids(), [a]);
        // The button is still down, but the gesture is over.
        canvas.drag(&mut scene, at(300., 300.));
        canvas.release(&scene);
        assert_eq!(bounds(&scene), before);
        canvas.cancel(&mut scene);
        assert!(canvas.selection().ids().is_empty());
    }

    #[test]
    fn a_missing_release_keeps_the_result_and_starts_the_next_gesture() {
        let (mut canvas, mut scene, [a, b, _]) = row();
        drag(&mut canvas, &mut scene, at(10., 10.), at(10., 110.), ONLY);
        canvas.press(&scene, at(130., 10.), ONLY);
        canvas.release(&scene);
        assert_eq!(scene.get(a).unwrap().bounds.origin, at(0., 100.));
        assert_eq!(canvas.selection().ids(), [b]);
    }

    #[test]
    fn panning_ignores_objects_and_keeps_its_grip_while_zooming() {
        let (mut canvas, mut scene, _) = row();
        let before = bounds(&scene);
        let world = canvas.camera().to_world(at(10., 10.));
        drag(&mut canvas, &mut scene, at(10., 10.), at(70., 40.), PAN);
        assert_eq!(canvas.camera().to_screen(world), at(70., 40.));
        canvas.zoom_at(&mut scene, at(400., 300.), 2.0);
        canvas.drag(&mut scene, at(71., 41.));
        assert_eq!(canvas.camera().to_screen(world), at(71., 41.));
        assert_eq!(bounds(&scene), before);
        assert!(canvas.selection().ids().is_empty());
        assert_eq!(canvas.hint(&scene, at(0., 0.)), Hint::Panning);
    }

    #[test]
    fn learning_the_proportions_mid_gesture_leaves_no_jump_behind() {
        let (mut canvas, mut scene, [a, b, _]) = row();
        canvas.resolve_aspect(&mut scene, b, 1.0);
        assert_eq!(
            scene.get(b).unwrap().bounds,
            Rect::new(120., -25., 100., 100.)
        );

        drag(&mut canvas, &mut scene, at(10., 10.), at(20., 40.), ONLY);
        canvas.resolve_aspect(&mut scene, a, 1.0);
        assert_eq!(scene.get(a).unwrap().bounds, Rect::new(10., 5., 100., 100.));
        canvas.cancel(&mut scene);
        assert_eq!(
            scene.get(a).unwrap().bounds,
            Rect::new(0., -25., 100., 100.)
        );
    }

    #[test]
    fn learning_the_proportions_while_resizing_keeps_the_opposite_corner() {
        let mut scene = Scene::default();
        let id = scene.insert(Rect::new(0., 0., 160., 160.), ());
        let mut canvas = Canvas::default();
        canvas.set_viewport(Size {
            width: 800.,
            height: 600.,
        });
        click(&mut canvas, &scene, at(80., 80.), ONLY);
        canvas.press(&scene, at(160., 160.), ONLY);
        canvas.drag(&mut scene, at(170., 170.));
        canvas.resolve_aspect(&mut scene, id, 2.0);
        for to in [180., 320., 200.] {
            canvas.drag(&mut scene, at(to, to));
            let bounds = scene.get(id).unwrap().bounds;
            assert!((bounds.origin.x - 0.).abs() < 1e-9, "{bounds:?}");
            assert!((bounds.origin.y - 40.).abs() < 1e-9, "{bounds:?}");
        }
        canvas.cancel(&mut scene);
        let fitted = Rect::new(0., 40., 160., 80.);
        assert_eq!(scene.get(id).unwrap().bounds, fitted);
    }

    #[test]
    fn fitting_shows_everything_or_only_the_selection() {
        let (mut canvas, mut scene, [_, b, _]) = row();
        scene.set_bounds(b, Rect::new(5_000., 9_000., 2_000., 1_000.));
        canvas.fit_all(&mut scene);
        let area = canvas.camera().visible_world(canvas.viewport());
        assert_eq!(scene.visible(area).count(), 3);
        let everything = *canvas.camera();
        canvas.fit_selection(&mut scene);
        assert_eq!(*canvas.camera(), everything, "nothing is selected");
        canvas.select_all(&scene);
        canvas.selection = Selection::from_iter([b]);
        canvas.fit_selection(&mut scene);
        let area = canvas.camera().visible_world(canvas.viewport());
        assert_eq!(scene.visible(area).count(), 1);
        canvas.reset_zoom(&mut scene);
        assert_eq!(canvas.camera().zoom(), 1.0);
    }

    #[test]
    fn a_straight_line_selects_what_it_crosses() {
        let (mut canvas, mut scene, [_, b, _]) = row();
        let middle = scene.get(b).unwrap().bounds;
        let y = middle.origin.y + middle.height / 2.0;
        let from = at(middle.origin.x - 5.0, y);
        canvas.press(&scene, from, Press::default());
        canvas.drag(&mut scene, at(middle.origin.x + 5.0, y));
        assert_eq!(canvas.selection().ids(), [b]);
    }

    #[test]
    fn a_press_near_a_corner_takes_the_neighbor_under_it() {
        let (mut canvas, mut scene, [a, b, _]) = row();
        let first = scene.get(a).unwrap().bounds;
        scene.set_bounds(b, first.translated(at(first.width + 2.0, 0.0)));
        canvas.selection = Selection::from_iter([a]);
        let near = at(first.right() + 4.0, first.origin.y + 2.0);
        assert!(matches!(canvas.target(&scene, near), Target::Object(id) if id == b));
        let gap = at(first.right() + 1.0, first.origin.y + 2.0);
        assert!(matches!(canvas.target(&scene, gap), Target::Corner(..)));
    }

    /// Any sequence of input leaves finite geometry, a sorted selection of live
    /// objects and unchanged proportions. Cancelling restores bounds, paint
    /// order and selection.
    #[test]
    fn random_input_never_breaks_the_canvas() {
        for seed in 0..200_u64 {
            let mut state = seed;
            let mut random = |limit: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 33) % limit
            };
            let (mut canvas, mut scene, _) = row();
            let state_of = |canvas: &Canvas, scene: &Scene<_>| {
                (
                    bounds(scene),
                    scene.raised().to_vec(),
                    canvas.selection().clone(),
                )
            };
            let mut settled = state_of(&canvas, &scene);
            for _ in 0..400 {
                let point = at(random(900) as f64 - 50., random(700) as f64 - 50.);
                match random(14) {
                    0..3 => {
                        canvas.release(&scene);
                        settled = state_of(&canvas, &scene);
                        canvas.press(
                            &scene,
                            point,
                            Press {
                                extend: random(2) == 0,
                                pan: random(5) == 0,
                            },
                        );
                    }
                    3..8 => canvas.drag(&mut scene, point),
                    8 => {
                        canvas.release(&scene);
                        settled = state_of(&canvas, &scene);
                    }
                    9 => {
                        let panning = matches!(canvas.gesture, Gesture::Panning { .. });
                        if canvas.is_idle() || panning {
                            settled.2 = Selection::default();
                        }
                        canvas.cancel(&mut scene);
                        if !panning {
                            assert_eq!(state_of(&canvas, &scene), settled);
                        }
                        settled = state_of(&canvas, &scene);
                    }
                    10 => canvas.zoom_at(
                        &mut scene,
                        point,
                        [0.01, 0.8, 1.25, 90.][random(4) as usize],
                    ),
                    11 => canvas.pan(&mut scene, point),
                    12 => canvas.fit_all(&mut scene),
                    _ => canvas.drag(&mut scene, at(f64::NAN, f64::INFINITY)),
                }
                assert!(canvas.selection().ids().is_sorted());
                for object in scene.objects() {
                    assert!(object.bounds.is_valid());
                    let aspect = object.bounds.width / object.bounds.height;
                    assert!((aspect - 2.0).abs() < 1e-6, "{aspect}");
                }
            }
        }
    }

    #[test]
    fn arrow_keys_walk_over_a_grid_and_keep_the_selection_in_sight() {
        let mut scene = Scene::default();
        for index in 0..400 {
            let (x, y) = (f64::from(index % 20) * 200., f64::from(index / 20) * 200.);
            scene.insert(Rect::new(x, y, 160., 160.), ());
        }
        let ids: Vec<_> = scene.objects().iter().map(|object| object.id).collect();
        let mut canvas = Canvas::default();
        canvas.set_viewport(Size {
            width: 800.,
            height: 600.,
        });
        let index = |canvas: &Canvas| {
            let &[id] = canvas.selection().ids() else {
                panic!("one object");
            };
            ids.binary_search(&id).unwrap()
        };
        canvas.step(&mut scene, Side::Down);
        assert_eq!(index(&canvas), 22, "the one in the middle of the screen");
        for (side, expected) in [
            (Side::Right, 23),
            (Side::Down, 43),
            (Side::Left, 42),
            (Side::Up, 22),
        ] {
            canvas.step(&mut scene, side);
            assert_eq!(index(&canvas), expected);
        }
        for _ in 0..30 {
            canvas.step(&mut scene, Side::Right);
            let (frame, _) = canvas.frame(&scene).unwrap();
            assert!(frame.origin.x >= 0. && frame.right() <= 800.);
        }
        assert_eq!(index(&canvas), 39, "stops at the edge");
        assert_eq!(canvas.camera().zoom(), 1.0);
        assert!(canvas.take_edits().is_empty());
    }
}
