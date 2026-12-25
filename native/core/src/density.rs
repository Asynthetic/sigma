//! Decides how much of each visible object is worth drawing.
//!
//! Drawing cost follows the number of primitives, so what limits a frame is how
//! many objects are on screen, not how many exist. Objects large enough to
//! recognize are drawn one by one. The rest are only marked in a grid of
//! [`CELL`]-sized squares, whose filled areas are drawn as a few rectangles.

use crate::{
    geometry::{Camera, Point, Rect, Size},
    scene::{ObjectId, Scene, Selection},
};

/// Side of a coverage cell in screen coordinates.
pub const CELL: f64 = 4.0;

/// An object to draw individually, with its bounds in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub id: ObjectId,
    pub bounds: Rect,
    pub selected: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Objects that overlap the canvas.
    pub visible: usize,
    /// Those drawn individually, in paint order.
    pub drawn: Vec<Drawn>,
    /// Screen areas covered by the remaining visible objects.
    pub coverage: Vec<Rect>,
    /// The part of `coverage` with at least one selected object.
    pub selected_coverage: Vec<Rect>,
}

impl Plan {
    /// Draws at most `budget` objects individually. The smallest size that is
    /// drawn doubles until the rest fit, which treats similar objects alike. If
    /// objects of [`MAX_DETAIL`] still do not fit, they overlap or fill a very
    /// large canvas, and the topmost ones win.
    pub fn new<T>(
        scene: &Scene<T>,
        camera: &Camera,
        viewport: Size,
        selection: &Selection,
        budget: usize,
    ) -> Self {
        /// Powers of two from 4 to 32 screen pixels.
        const DETAIL: [f64; 4] = [4.0, 8.0, 16.0, 32.0];
        let mut plan = Self::default();
        if viewport.width <= 0.0 || viewport.height <= 0.0 {
            return plan;
        }
        let area = camera.visible_world(viewport);
        let side = |bounds: Rect| bounds.width.max(bounds.height) * camera.zoom();

        let mut large_enough = [0; DETAIL.len()];
        for object in scene.visible(area) {
            plan.visible += 1;
            for (count, detail) in large_enough.iter_mut().zip(DETAIL) {
                *count += usize::from(side(object.bounds) >= detail);
            }
        }
        let level = large_enough.iter().position(|&count| count <= budget);
        let level = level.unwrap_or(DETAIL.len() - 1);
        let detail = DETAIL[level];
        let mut skip = large_enough[level].saturating_sub(budget);

        let drawn = large_enough[level] - skip;
        plan.drawn.reserve(drawn);
        let mut covered = (drawn < plan.visible).then(|| Coverage::new(camera, viewport));
        let mut selected_covered = None;
        let mut is_selected = vec![false; scene.objects().len()];
        for index in selection.ids().iter().filter_map(|&id| scene.index(id)) {
            is_selected[index] = true;
        }
        for object in scene.visible(area) {
            let selected = scene
                .index(object.id)
                .is_some_and(|index| is_selected[index]);
            let bounds = camera.project(object.bounds);
            if side(object.bounds) >= detail {
                if skip == 0 {
                    plan.drawn.push(Drawn {
                        id: object.id,
                        bounds,
                        selected,
                    });
                    continue;
                }
                skip -= 1;
            }
            if let Some(covered) = &mut covered {
                covered.mark(bounds);
            }
            if selected {
                selected_covered
                    .get_or_insert_with(|| Coverage::new(camera, viewport))
                    .mark(bounds);
            }
        }
        plan.coverage = covered.map(Coverage::rectangles).unwrap_or_default();
        plan.selected_coverage = selected_covered
            .map(Coverage::rectangles)
            .unwrap_or_default();
        plan
    }
}

/// Counts how many rectangles touch each cell. Marking costs the same for any
/// size, since only the corners are recorded until the end.
struct Coverage {
    /// Screen position of the first cell. Cells are anchored to the world, so
    /// panning does not change which ones an object touches.
    origin: Point,
    columns: usize,
    rows: usize,
    /// Second differences of the counts, with one extra column and row.
    corners: Vec<i32>,
}

impl Coverage {
    fn new(camera: &Camera, viewport: Size) -> Self {
        let origin = camera.to_screen(Point::default());
        let first = |offset: f64| offset.rem_euclid(CELL) - CELL;
        let origin = Point {
            x: first(origin.x),
            y: first(origin.y),
        };
        let cells = |length: f64, first: f64| ((length - first) / CELL).ceil() as usize;
        let (columns, rows) = (
            cells(viewport.width, origin.x),
            cells(viewport.height, origin.y),
        );
        Self {
            origin,
            columns,
            rows,
            corners: vec![0; (columns + 1) * (rows + 1)],
        }
    }

    fn mark(&mut self, bounds: Rect) {
        // `as` saturates, so positions outside the canvas clamp to its edges.
        let first = |position: f64, origin: f64, count: usize| {
            (((position - origin) / CELL).floor() as usize).min(count)
        };
        let last = |position: f64, origin: f64, count: usize| {
            (((position - origin) / CELL).ceil() as usize).min(count)
        };
        let left = first(bounds.origin.x, self.origin.x, self.columns);
        let top = first(bounds.origin.y, self.origin.y, self.rows);
        let right = last(bounds.right(), self.origin.x, self.columns);
        let bottom = last(bounds.bottom(), self.origin.y, self.rows);
        let stride = self.columns + 1;
        self.corners[top * stride + left] += 1;
        self.corners[top * stride + right] -= 1;
        self.corners[bottom * stride + left] -= 1;
        self.corners[bottom * stride + right] += 1;
    }

    /// The covered cells as rectangles: runs along each row, extended downwards
    /// while the row below has the same run.
    fn rectangles(mut self) -> Vec<Rect> {
        let stride = self.columns + 1;
        let mut finished = Vec::new();
        // Runs that end at the current row, as (left, right, top).
        let mut open: Vec<(usize, usize, usize)> = Vec::new();
        for row in 0..=self.rows {
            let mut runs: Vec<(usize, usize, usize)> = Vec::new();
            let mut across = 0;
            for column in 0..self.columns {
                let index = row * stride + column;
                across += self.corners[index];
                // Reuse the row for the counts themselves, which the next row adds to.
                let above = if row > 0 {
                    self.corners[index - stride]
                } else {
                    0
                };
                self.corners[index] = above + across;
                if row < self.rows && self.corners[index] > 0 {
                    match runs.last_mut() {
                        Some((_, right, _)) if *right == column => *right += 1,
                        _ => runs.push((column, column + 1, row)),
                    }
                }
            }
            let mut previous = open.into_iter().peekable();
            for run in &mut runs {
                while let Some(ended) = previous.next_if(|old| old.0 < run.0) {
                    finished.push(self.rectangle(ended, row));
                }
                if let Some(old) = previous.next_if(|old| (old.0, old.1) == (run.0, run.1)) {
                    run.2 = old.2;
                }
            }
            finished.extend(previous.map(|ended| self.rectangle(ended, row)));
            open = runs;
        }
        finished
    }

    fn rectangle(&self, (left, right, top): (usize, usize, usize), bottom: usize) -> Rect {
        Rect::new(
            self.origin.x + left as f64 * CELL,
            self.origin.y + top as f64 * CELL,
            (right - left) as f64 * CELL,
            (bottom - top) as f64 * CELL,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWPORT: Size = Size {
        width: 400.0,
        height: 300.0,
    };

    fn plan(scene: &Scene<()>, zoom: f64, selection: &Selection, budget: usize) -> Plan {
        let mut camera = Camera::default();
        camera.set_zoom_at(Point::default(), zoom);
        Plan::new(scene, &camera, VIEWPORT, selection, budget)
    }

    fn grid(count: usize, columns: usize, pitch: f64, side: f64) -> Scene<()> {
        let mut scene = Scene::default();
        for index in 0..count {
            let (x, y) = ((index % columns) as f64, (index / columns) as f64);
            scene.insert(Rect::new(x * pitch, y * pitch, side, side), ());
        }
        scene
    }

    fn area(rects: &[Rect]) -> f64 {
        rects.iter().map(|rect| rect.width * rect.height).sum()
    }

    #[test]
    fn large_objects_are_drawn_in_paint_order_with_their_selection() {
        let scene = grid(12, 4, 100., 80.);
        let selection = scene.objects()[2..4].iter().map(|o| o.id).collect();
        let plan = plan(&scene, 1.0, &selection, 100);
        assert_eq!((plan.visible, plan.drawn.len()), (12, 12));
        assert!(plan.drawn.is_sorted_by_key(|drawn| drawn.id));
        let selected: Vec<_> = plan.drawn.iter().map(|drawn| drawn.selected).collect();
        assert_eq!(selected.iter().filter(|&&selected| selected).count(), 2);
        assert!(selected[2] && selected[3]);
        assert!(plan.coverage.is_empty() && plan.selected_coverage.is_empty());
    }

    #[test]
    fn objects_too_small_to_recognize_become_covered_areas() {
        // 100 x 75 objects of 3 px every 4 px touch every cell of the canvas.
        let scene = grid(7_500, 100, 40., 30.);
        let everything = scene.objects().iter().map(|object| object.id).collect();
        let plan = plan(&scene, 0.1, &everything, 1_000);
        assert_eq!((plan.visible, plan.drawn.len()), (7_500, 0));
        assert_eq!(plan.coverage, plan.selected_coverage);
        assert!(plan.coverage.len() < 20, "{}", plan.coverage.len());
        assert!(area(&plan.coverage) >= VIEWPORT.width * VIEWPORT.height);
    }

    #[test]
    fn a_budget_treats_equal_objects_alike_and_otherwise_keeps_the_topmost() {
        // Equal objects of 6 px either all fit the budget or none are drawn.
        let small = grid(500, 25, 80., 60.);
        assert_eq!(
            plan(&small, 0.1, &Selection::default(), 500).drawn.len(),
            500
        );
        assert_eq!(plan(&small, 0.1, &Selection::default(), 499).drawn.len(), 0);

        // Large objects on top of each other cannot all be recognizable.
        let pile = grid(500, 25, 1., 200.);
        let plan = plan(&pile, 1.0, &Selection::default(), 60);
        assert_eq!(plan.drawn.len(), 60);
        assert_eq!(plan.drawn[0].id, pile.objects()[440].id);
        assert!(!plan.coverage.is_empty());
    }

    #[test]
    fn coverage_contains_every_object_without_overlapping_itself() {
        let mut seed = 7_u64;
        let mut random = |limit: f64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 40) as f64 / (1 << 24) as f64 * limit
        };
        for _ in 0..50 {
            let mut scene = Scene::default();
            for _ in 0..40 {
                let rect = Rect::new(random(500.) - 50., random(400.) - 50., random(60.), 3.);
                if rect.is_valid() {
                    scene.insert(rect, ());
                }
            }
            let plan = plan(&scene, 1.0, &Selection::default(), 0);
            let within = |x: f64, y: f64| {
                let cell = Rect::new(x, y, 1., 1.);
                plan.coverage.iter().filter(|r| r.intersects(cell)).count()
            };
            for y in 0..VIEWPORT.height as usize {
                for x in 0..VIEWPORT.width as usize {
                    let (x, y) = (x as f64, y as f64);
                    let count = within(x, y);
                    assert!(count <= 1, "overlap at {x}, {y}");
                    if scene.visible(Rect::new(x, y, 1., 1.)).next().is_some() {
                        assert_eq!(count, 1, "gap at {x}, {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn panning_does_not_change_which_cells_an_object_covers() {
        let mut scene = Scene::default();
        scene.insert(Rect::new(101., 57., 3., 3.), ());
        for step in 0..40 {
            let mut camera = Camera::default();
            camera.pan(Point {
                x: f64::from(step) * 0.7,
                y: f64::from(step) * -0.4,
            });
            let plan = Plan::new(&scene, &camera, VIEWPORT, &Selection::default(), 0);
            let world = Rect {
                origin: camera.to_world(plan.coverage[0].origin),
                ..plan.coverage[0]
            };
            assert!((world.origin.x - 100.).abs() < 1e-9);
            assert_eq!((world.width, world.height), (4., 4.));
        }
    }
}
