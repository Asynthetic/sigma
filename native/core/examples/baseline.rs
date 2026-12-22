use std::{
    fs,
    hint::black_box,
    io,
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use visual_manager_core::{
    discovery::{ScanEnd, scan},
    spatial::{Point, Rect, Scene},
};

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

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn main() -> io::Result<()> {
    println!("workload,count,p50_ns,p95_ns,p99_ns");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("vm-baseline-{}-{nonce}", std::process::id()));
    fs::create_dir(&root)?;
    let fixture = Fixture(root);
    let active = AtomicBool::new(false);
    let mut populated = 0;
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

        for index in populated..count {
            fs::File::create(fixture.0.join(format!("entry-{index:06}")))?;
        }
        populated = count;
        let result = scan(&fixture.0, count + 1, &active)?;
        assert_eq!(result.files.len(), count);
        assert_eq!(result.end, ScanEnd::Exhausted);
        let [p50, p95, p99] = measure(|_| {
            black_box(scan(&fixture.0, count + 1, &active).expect("benchmark scan"));
        });
        println!("directory_discovery,{count},{p50},{p95},{p99}");
    }
    Ok(())
}
