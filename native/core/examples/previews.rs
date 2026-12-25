//! Main-thread cost of scheduling previews, without any decoding.
//!
//! Run in release mode. Prints CSV, one line per operation and number of images
//! on screen. `load` is everything from the first demand until all are held,
//! divided by the number of jobs.

use std::{hint::black_box, time::Instant};

use visual_manager_core::{
    identity::{AssetId, Catalog, Fingerprint, Locator, Observation, Reconciled},
    previews::{Demand, Limits, Outcome, Previews, Source, TIERS, Work},
};

const SAMPLES: usize = 101;
const LIMITS: Limits = Limits {
    held_bytes: 256 << 20,
    working_bytes: 256 << 20,
    jobs: 6,
    threads: 12,
    upload_bytes: u64::MAX,
    parked_bytes: 48 << 20,
    patience: std::time::Duration::MAX,
};

fn main() {
    println!("operation,images,p50_us,p95_us,p99_us,max_us");
    for count in [100, 1_000, 12_000] {
        let assets = assets(count);
        let mut previews = Previews::new(LIMITS);
        let demands = |pixels: f64| {
            assets
                .iter()
                .enumerate()
                .map(move |(index, &asset)| Demand {
                    asset,
                    pixels,
                    distance: (index * 7919 % count) as f64,
                    selected: false,
                    visible: true,
                })
        };

        let mut times = Vec::new();
        for _ in 0..SAMPLES {
            let start = Instant::now();
            previews.want(demands(60.));
            times.push(start.elapsed().as_nanos());
        }
        report("frame, nothing loaded", count, &mut times);

        let start = Instant::now();
        let mut jobs = 0;
        while let Some(job) = previews.dispatch() {
            jobs += 1;
            let outcome = match job.work {
                Work::Probe => Outcome::Probed(source()),
                Work::Load(side) | Work::Decode(side) => Outcome::Decoded {
                    fingerprint: source().fingerprint,
                    bytes: u64::from(side).pow(2) * 8 / 3,
                    preview: (),
                },
            };
            previews.complete(job.id, outcome);
        }
        let mut each = vec![start.elapsed().as_nanos() / jobs];
        report("load, per job", count, &mut each);
        assert_eq!(previews.stats().held, count);

        for _ in 0..SAMPLES {
            let start = Instant::now();
            previews.want(demands(60.));
            assert!(previews.dispatch().is_none());
            times.push(start.elapsed().as_nanos());
        }
        report("frame, all loaded", count, &mut times);
        for _ in 0..SAMPLES {
            let start = Instant::now();
            for &asset in &assets {
                black_box(previews.paint(asset, 60.));
            }
            times.push(start.elapsed().as_nanos());
        }
        report("choosing what to paint", count, &mut times);
    }

    // A long look around a large folder: all were on screen, 30 still are.
    let assets = assets(100_000);
    let mut previews = Previews::<()>::new(LIMITS);
    let demand = |&asset| Demand {
        asset,
        pixels: 300.,
        distance: 0.,
        selected: false,
        visible: true,
    };
    previews.want(assets.iter().map(demand));
    let mut times = Vec::new();
    for _ in 0..SAMPLES {
        let start = Instant::now();
        previews.want(assets[..30].iter().map(demand));
        times.push(start.elapsed().as_nanos());
    }
    report("frame, 30 of those seen", assets.len(), &mut times);
}

fn report(operation: &str, count: usize, times: &mut Vec<u128>) {
    times.sort_unstable();
    let at = |percent: usize| {
        let index = (times.len() * percent).div_ceil(100).max(1) - 1;
        times[index] as f64 / 1e3
    };
    let (p50, p95, p99, max) = (at(50), at(95), at(99), at(100));
    println!("{operation},{count},{p50:.1},{p95:.1},{p99:.1},{max:.1}");
    times.clear();
}

fn assets(count: usize) -> Vec<AssetId> {
    let mut catalog = Catalog::default();
    let mut add = |index| {
        let locator = Locator::new(format!("/{index}").into());
        let observation = Observation {
            locator,
            file_key: None,
            revision: None,
        };
        match catalog.observe(observation) {
            Reconciled::New { id, .. } => id,
            _ => unreachable!("every path is different"),
        }
    };
    (0..count).map(&mut add).collect()
}

fn source() -> Source {
    Source {
        width: 6000,
        height: 4000,
        fingerprint: Fingerprint {
            volume: 0,
            file: 0,
            size: 0,
            modified_ns: 0,
            changed_ns: 0,
        },
        decode_mib: [8; TIERS.len()],
    }
}
