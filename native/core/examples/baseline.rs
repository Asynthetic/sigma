//! Linear visibility, the reference any spatial index must match and beat.

use std::{hint::black_box, time::Instant};

use visual_manager_core::spatial::{Point, Rect, Scene};

const SAMPLES: usize = 101;

fn measure(mut workload: impl FnMut(usize)) -> [u128; 3] {
    for index in 0..5 {
        workload(index);
    }
    let mut nanos = [0; SAMPLES];
    for (index, sample) in nanos.iter_mut().enumerate() {
        let start = Instant::now();
        workload(index);
        *sample = start.elapsed().as_nanos();
    }
    nanos.sort_unstable();
    [50, 95, 99].map(|percent| nanos[(SAMPLES * percent).div_ceil(100) - 1])
}

fn rectangle(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        origin: Point { x, y },
        width,
        height,
    }
}

fn main() {
    println!("workload,count,p50_ns,p95_ns,p99_ns");
    for count in [1_000, 10_000, 100_000] {
        let mut scene = Scene::default();
        for index in 0..count {
            scene.insert(
                rectangle(
                    (index % 100) as f32 * 32.,
                    (index / 100) as f32 * 32.,
                    24.,
                    24.,
                ),
                (),
            );
        }
        let [p50, p95, p99] = measure(|index| {
            let viewport = rectangle(index as f32 * 8., index as f32, 640., 400.);
            black_box(black_box(&scene).visible(black_box(viewport)).count());
        });
        println!("linear_visibility,{count},{p50},{p95},{p99}");
    }
}
