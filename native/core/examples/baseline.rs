//! Costs of the per-frame and per-event queries, and of a grid index as the
//! candidate that would replace the linear scan.
//!
//! Run in release mode. Prints CSV, one line per workload, operation and size.

use std::{collections::HashMap, hint::black_box, time::Instant};

use visual_manager_core::{
    canvas::{Canvas, Press},
    density::Plan,
    geometry::{Camera, Point, Rect, Size},
    layout,
    scene::{Scene, Selection},
};

const SAMPLES: usize = 101;
const VIEWPORT: Size = Size {
    width: 1680.,
    height: 945.,
};
/// What the native view draws at most.
const BUDGET: usize = 12_000;

struct Random(u64);

impl Random {
    fn next(&mut self, limit: f64) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 40) as f64 / f64::from(1 << 24) * limit
    }
}

fn scene(workload: &str, count: usize) -> Scene<()> {
    let mut random = Random(count as u64);
    let mut scene = Scene::default();
    let span = (count as f64).sqrt() * 180.;
    for index in 0..count {
        let slot = layout::slot(index);
        let bounds = match workload {
            "layout" => slot,
            "mixed_aspect" => slot.fit_aspect(0.3 + random.next(3.)),
            // Fifty places, each with a fiftieth of the objects.
            "clustered" => {
                let center = layout::slot(index % 50 * 48).origin;
                let spread = 600.;
                let (x, y) = (random.next(spread), random.next(spread));
                Rect::new(center.x + x, center.y + y, 160., 100.)
            }
            // Everything on top of everything else within one screen.
            "overlapping" => Rect::new(random.next(1500.), random.next(800.), 160., 100.),
            "large_and_small" => {
                let side = if index % 100 == 0 { 4_000. } else { 40. };
                Rect::new(random.next(span), random.next(span), side, side)
            }
            _ => unreachable!(),
        };
        scene.insert(bounds, ());
    }
    scene
}

/// A uniform grid from cell to the objects that touch it.
struct Grid(HashMap<(i32, i32), Vec<u32>>);

impl Grid {
    const CELL: f64 = 512.;

    fn new(scene: &Scene<()>) -> Self {
        let mut cells: HashMap<_, Vec<u32>> = HashMap::new();
        for (index, object) in scene.objects().iter().enumerate() {
            for cell in Self::cells(object.bounds) {
                cells.entry(cell).or_default().push(index as u32);
            }
        }
        Self(cells)
    }

    fn cells(rect: Rect) -> impl Iterator<Item = (i32, i32)> {
        let cell = |position: f64| (position / Self::CELL).floor() as i32;
        let rows = cell(rect.origin.y)..=cell(rect.bottom());
        rows.flat_map(move |y| (cell(rect.origin.x)..=cell(rect.right())).map(move |x| (x, y)))
    }

    /// The same objects in the same order as [`Scene::visible`].
    fn visible(&self, scene: &Scene<()>, area: Rect) -> Vec<u32> {
        let mut found: Vec<_> = Self::cells(area)
            .filter_map(|cell| self.0.get(&cell))
            .flatten()
            .copied()
            .filter(|&index| scene.objects()[index as usize].bounds.intersects(area))
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }
}

fn measure(workload: &str, operation: &str, count: usize, mut run: impl FnMut(usize)) {
    for index in 0..5 {
        run(index);
    }
    let mut micros: Vec<_> = (0..SAMPLES)
        .map(|index| {
            let start = Instant::now();
            run(index);
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    micros.sort_unstable_by(f64::total_cmp);
    let at = |percent: usize| micros[(SAMPLES * percent).div_ceil(100) - 1];
    println!(
        "{workload},{operation},{count},{:.1},{:.1},{:.1},{:.1}",
        at(50),
        at(95),
        at(99),
        at(100)
    );
}

fn main() {
    println!("workload,operation,objects,p50_us,p95_us,p99_us,max_us");
    for workload in [
        "layout",
        "mixed_aspect",
        "clustered",
        "overlapping",
        "large_and_small",
    ] {
        for count in [100, 1_000, 10_000, 100_000] {
            run(workload, count);
        }
    }
}

fn run(workload: &str, count: usize) {
    let mut scene = scene(workload, count);
    let detail = |index: usize| {
        let mut camera = Camera::default();
        camera.pan(Point {
            x: index as f64 * -8.,
            y: index as f64 * -3.,
        });
        camera
    };
    let mut overview = Camera::default();
    overview.fit(scene.extent().expect("objects"), VIEWPORT, 32., 1.);
    let none = Selection::default();

    let grid = Grid::new(&scene);
    for camera in [detail(0), detail(50), overview] {
        let area = camera.visible_world(VIEWPORT);
        let ids: Vec<_> = scene.visible(area).map(|object| object.id).collect();
        let found = grid.visible(&scene, area).into_iter();
        assert!(
            found
                .map(|index| scene.objects()[index as usize].id)
                .eq(ids)
        );
    }

    measure(workload, "visible_linear", count, |index| {
        let area = detail(index).visible_world(VIEWPORT);
        black_box(black_box(&scene).visible(area).count());
    });
    measure(workload, "visible_grid", count, |index| {
        let area = detail(index).visible_world(VIEWPORT);
        black_box(grid.visible(black_box(&scene), area).len());
    });
    if count == 100_000 {
        measure(workload, "build_grid", count, |_| {
            black_box(Grid::new(black_box(&scene)));
        });
    }
    measure(workload, "plan_detail", count, |index| {
        black_box(Plan::new(&scene, &detail(index), VIEWPORT, &none, BUDGET));
    });
    measure(workload, "plan_overview", count, |_| {
        black_box(Plan::new(&scene, &overview, VIEWPORT, &none, BUDGET));
    });
    measure(workload, "hit_test_miss", count, |index| {
        let point = Point {
            x: -1e6,
            y: index as f64,
        };
        black_box(black_box(&scene).hit_test(point));
    });

    let mut canvas = Canvas::default();
    canvas.set_viewport(VIEWPORT);
    canvas.fit_all(&mut scene);
    canvas.press(&scene, Point { x: 1., y: 1. }, Press::default());
    measure(workload, "rectangle_select", count, |index| {
        let to = Point {
            x: 1_600. - index as f64,
            y: 900.,
        };
        canvas.drag(&mut scene, to);
    });
    canvas.select_all(&scene);
    // Press the last object, which is on top, at its center.
    let bounds = canvas.camera().project(scene.objects()[count - 1].bounds);
    let center = Point {
        x: bounds.origin.x + bounds.width / 2.,
        y: bounds.origin.y + bounds.height / 2.,
    };
    canvas.press(&scene, center, Press::default());
    measure(workload, "move_all", count, |index| {
        let to = Point {
            x: center.x + 10. + index as f64,
            y: center.y,
        };
        canvas.drag(&mut scene, to);
    });
    assert_eq!(canvas.selection().ids().len(), count);
    canvas.cancel(&mut scene);
}
