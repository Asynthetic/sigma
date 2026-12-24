//! Discovery qualification. `native/scripts/measure-discovery.sh` runs it all.
//!
//! ```text
//! discovery create <new-directory> <flat|tree> <entries>
//! discovery warm <directory>     101 traversals, 101 cancellations, paced runs
//! discovery once <directory>     one traversal, for cold-cache samples
//! discovery hold <directory>     one paced ingestion, for peak memory
//! ```

use std::{
    fs,
    hint::black_box,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use visual_manager_core::{
    discovery::{Batch, Discovery, Limits, Poll, QUEUE_BATCHES, ScanEnd},
    spatial::{Point, Rect},
    workspace::Workspace,
};

const LIMITS: Limits = Limits {
    max_entries: 1_000_000,
    max_depth: 16,
};
const WARM_UPS: usize = 3;
const SAMPLES: usize = 101;
const PACED_RUNS: usize = 5;
/// The interval the GPUI view uses.
const TICK: Duration = Duration::from_millis(16);

/// `flat` is one directory of empty files. `tree` spends one entry in every
/// hundred on a directory, each holding up to 99 files and ten children.
fn create(root: &Path, shape: &str, entries: usize) -> std::io::Result<()> {
    fs::create_dir(root)?;
    let mut directories = vec![root.to_path_buf()];
    for index in 0..entries {
        if shape == "tree" && index % 100 == 0 {
            let parent = &directories[directories.len().saturating_sub(1) / 10];
            let directory = parent.join(format!("dir-{index:06}"));
            fs::create_dir(&directory)?;
            directories.push(directory);
        } else {
            let directory = directories.last().expect("the root");
            fs::File::create(directory.join(format!("entry-{index:06}")))?;
        }
    }
    Ok(())
}

fn next(discovery: &mut Discovery) -> Batch {
    loop {
        match discovery.poll() {
            Poll::Batch(batch) => return batch,
            Poll::Pending => thread::yield_now(),
            Poll::Idle => panic!("no active traversal"),
        }
    }
}

struct Traversal {
    first: Duration,
    total: Duration,
    deliveries: Vec<Duration>,
    entries: usize,
}

fn traverse(discovery: &mut Discovery, root: &Path) -> Traversal {
    let mut deliveries = Vec::new();
    let mut first = None;
    let start = Instant::now();
    discovery.start(root.into(), LIMITS).expect("reader thread");
    loop {
        let batch = next(discovery);
        first.get_or_insert(start.elapsed());
        deliveries.push(batch.flushed_at.elapsed());
        let entries = batch.progress.entries;
        if let Some(end) = black_box(batch).end {
            assert_eq!(end, ScanEnd::Exhausted);
            return Traversal {
                first: first.expect("set above"),
                total: start.elapsed(),
                deliveries,
                entries,
            };
        }
    }
}

struct Paced {
    total: Duration,
    ticks: Vec<Duration>,
    queries: Vec<Duration>,
    deliveries: Vec<Duration>,
    workspace: Workspace,
}

/// Consumes like the GPUI view: one queue at most per tick, followed by the
/// visibility query a frame needs. Element building and drawing are excluded.
fn ingest_paced(discovery: &mut Discovery, root: &Path) -> Paced {
    let mut workspace = Workspace::default();
    let (mut ticks, mut queries, mut deliveries) = (Vec::new(), Vec::new(), Vec::new());
    let start = Instant::now();
    workspace.begin(discovery.start(root.into(), LIMITS).expect("reader thread"));
    let mut running = true;
    while running {
        thread::sleep(TICK);
        let tick = Instant::now();
        for _ in 0..QUEUE_BATCHES {
            let Poll::Batch(batch) = discovery.poll() else {
                break;
            };
            deliveries.push(batch.flushed_at.elapsed());
            running = batch.end.is_none();
            black_box(workspace.apply(batch));
        }
        let viewport = Rect {
            origin: Point {
                x: 0.,
                y: ticks.len() as f32 * 8.,
            },
            width: 940.,
            height: 584.,
        };
        let query = Instant::now();
        black_box(workspace.scene().visible(black_box(viewport)).count());
        queries.push(query.elapsed());
        ticks.push(tick.elapsed());
    }
    Paced {
        total: start.elapsed(),
        ticks,
        queries,
        deliveries,
        workspace,
    }
}

/// Prints percentiles only where the sample count can resolve them.
fn report(metric: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let micros = |time: Duration| time.as_secs_f64() * 1e6;
    let at = |percent: usize, needed: usize| {
        if samples.len() < needed {
            return "-".to_string();
        }
        let index = (samples.len() * percent).div_ceil(100) - 1;
        format!("{:.1}", micros(samples[index]))
    };
    println!(
        "{metric},{},{},{},{},{:.1}",
        samples.len(),
        at(50, 1),
        at(95, 20),
        at(99, 100),
        micros(*samples.last().expect("samples")),
    );
}

fn warm(root: &Path) {
    let mut discovery = Discovery::default();
    for _ in 0..WARM_UPS {
        traverse(&mut discovery, root);
    }
    let runs: Vec<_> = (0..SAMPLES)
        .map(|_| traverse(&mut discovery, root))
        .collect();
    println!("entries={}", runs[0].entries);
    println!("metric,samples,p50_us,p95_us,p99_us,max_us");
    report("first_batch", runs.iter().map(|run| run.first).collect());
    report("traversal", runs.iter().map(|run| run.total).collect());
    report(
        "delivery_eager",
        runs.into_iter().flat_map(|run| run.deliveries).collect(),
    );

    // Stop mid-traversal: how long the caller is held, and the reader works on.
    let (mut held, mut released) = (Vec::new(), Vec::new());
    for _ in 0..SAMPLES {
        discovery.start(root.into(), LIMITS).expect("reader thread");
        next(&mut discovery);
        let start = Instant::now();
        discovery.stop();
        held.push(start.elapsed());
        while discovery.busy_readers() > 0 {
            thread::yield_now();
        }
        released.push(start.elapsed());
    }
    report("cancel_caller", held);
    report("cancel_reader", released);

    let paced: Vec<_> = (0..PACED_RUNS)
        .map(|_| ingest_paced(&mut discovery, root))
        .collect();
    report("paced_total", paced.iter().map(|run| run.total).collect());
    let pool = |samples: fn(&Paced) -> &Vec<Duration>| {
        paced
            .iter()
            .flat_map(|run| samples(run).iter().copied())
            .collect()
    };
    report("paced_delivery", pool(|run| &run.deliveries));
    report("paced_tick_work", pool(|run| &run.ticks));
    report("paced_query", pool(|run| &run.queries));
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["create", root, shape @ ("flat" | "tree"), entries] => {
            create(
                &PathBuf::from(root),
                shape,
                entries.parse().expect("a count"),
            )
            .expect("create the fixture");
        }
        ["warm", root] => warm(Path::new(root)),
        ["once", root] => {
            let run = traverse(&mut Discovery::default(), Path::new(root));
            println!(
                "{:.1},{:.1}",
                run.first.as_secs_f64() * 1e6,
                run.total.as_secs_f64() * 1e6
            );
        }
        ["hold", root] => {
            let run = ingest_paced(&mut Discovery::default(), Path::new(root));
            println!("assets={}", run.workspace.catalog().len());
        }
        _ => {
            eprintln!("Usage: discovery <create|warm|once|hold> <directory> [flat|tree] [entries]");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
