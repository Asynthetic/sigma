//! Measures saving and opening workspaces of 1,000, 10,000 and 100,000 objects.
//!
//! `cargo run --release --example documents [folder]` writes to the folder, or to
//! a temporary one, and removes what it wrote. Run it once per size with
//! `VISUAL_MANAGER_OBJECTS` to get the peak memory of that size alone.
//!
//! Only `snapshot` and `show` happen on the main thread of the app.

use std::{
    hint::black_box,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use visual_manager_core::{
    canvas::Canvas,
    discovery::{Batch, Discovery, Limits, Progress, ScanEnd},
    geometry::{Point, Size},
    identity::{Locator, Observation, Revision},
    store::{self, Replace},
    workspace::Workspace,
};

const ROUNDS: usize = 15;

fn main() {
    let folder = std::env::args_os().nth(1).map(PathBuf::from);
    let folder = folder.unwrap_or_else(std::env::temp_dir);
    let file = folder.join(format!("vm-documents-{}.vmanager", std::process::id()));
    let sizes = std::env::var("VISUAL_MANAGER_OBJECTS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(vec![1_000, 10_000, 100_000], |size| vec![size]);
    println!(
        "objects,mib,snapshot_ms,serialize_ms,save_ms,save_max_ms,read_ms,parse_ms,restore_ms,\
         show_ms,peak_mib"
    );
    for size in sizes {
        measure(size, &file);
        let _ = std::fs::remove_file(&file);
    }
}

fn measure(objects: usize, file: &Path) {
    let (workspace, canvas) = arranged(objects);
    let view = canvas.looks_at();
    let mut times: [Vec<Duration>; 8] = Default::default();
    let (mut bytes, mut peak) = (0, String::new());
    for round in 0..ROUNDS {
        let mut start = Instant::now();
        let mut lap = |times: &mut Vec<Duration>| {
            times.push(start.elapsed());
            start = Instant::now();
        };
        let [snapshot, serialize, save, read, parse, restore, show, _] = &mut times;
        let document = workspace.snapshot(view);
        lap(snapshot);
        let mut sink = std::io::sink();
        document
            .write(Path::new("/media"), &mut sink)
            .expect("valid");
        lap(serialize);
        let replace = match round {
            0 => Replace::Nothing,
            _ => Replace::Any,
        };
        bytes = store::save(&document, file, replace).expect("saved").bytes;
        lap(save);
        let contents = store::read(file).expect("read");
        lap(read);
        let opened = store::open(&contents).expect("opened");
        lap(parse);
        let mut next = workspace.successor();
        next.restore(opened);
        lap(restore);
        // What the main thread does: swap the workspace and set the view.
        let mut canvas = Canvas::default();
        canvas.look_at(view.0, view.1);
        let shown = std::mem::take(&mut next);
        lap(show);
        // Later rounds would add what the allocator keeps of earlier ones.
        if round == 0 {
            peak = peak_mib();
        }
        assert_eq!(black_box(&shown).scene().objects().len(), objects);
        assert_eq!(shown.snapshot(view), document, "nothing is lost");
    }
    let slowest = times[2].iter().max().copied().unwrap_or_default();
    let [snapshot, serialize, save, read, parse, restore, show, _] = times.map(median);
    println!(
        "{objects},{:.2},{snapshot:.2},{serialize:.2},{save:.2},{:.2},{read:.2},{parse:.2},\
         {restore:.2},{show:.3},{peak}",
        bytes as f64 / (1 << 20) as f64,
        slowest.as_secs_f64() * 1e3,
    );
}

/// A folder in which the user has moved every tenth object to the front.
fn arranged(objects: usize) -> (Workspace, Canvas) {
    let mut discovery = Discovery::default();
    let limits = Limits {
        max_entries: 1,
        max_depth: 1,
    };
    let generation = discovery
        .start("/var/empty".into(), limits)
        .expect("a reader");
    let observation = |index: usize| {
        let path = format!("/media/Shoot {:03}/DSC{index:06}.ARW", index / 500);
        Observation {
            locator: Locator::new(path.into()),
            file_key: None,
            revision: Some(Revision {
                file: Some(12_000_000 + index as u64),
                size: 50_000_000 + index as u64,
                modified_ns: 1_760_000_000_123_456_789 + index as i64,
            }),
        }
    };
    let mut workspace = Workspace::default();
    workspace.begin(generation, "/media".into());
    let applied = workspace.apply(Batch {
        generation,
        observations: (0..objects).map(observation).collect(),
        findings: Vec::new(),
        volumes: Vec::new(),
        progress: Progress::default(),
        flushed_at: Instant::now(),
        end: Some(ScanEnd::Exhausted),
    });
    let mut canvas = Canvas::default();
    canvas.set_viewport(Size {
        width: 1200.0,
        height: 734.0,
    });
    for asset in applied.expect("current").added {
        workspace.learn_size(&mut canvas, asset, 7008, 4672);
    }
    let tenth = workspace.scene().objects().iter().step_by(10);
    canvas.select(tenth.map(|object| object.id).collect());
    let ids = canvas.selection().clone();
    let scene = workspace.scene_mut();
    for &id in ids.ids() {
        let bounds = scene.get(id).expect("selected").bounds;
        let by = Point {
            x: 0.1,
            y: -1.0 / 3.0,
        };
        scene.set_bounds(id, bounds.translated(by));
    }
    scene.raise(&ids);
    (workspace, canvas)
}

fn median(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    let middle = samples.get(samples.len() / 2).copied();
    middle.unwrap_or_default().as_secs_f64() * 1e3
}

/// The most memory that this process has used so far. The present and the opened
/// workspace are both part of it.
#[cfg(target_os = "linux")]
fn peak_mib() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = status.lines().find_map(|line| {
        let value = line.strip_prefix("VmHWM:")?.trim();
        value.split(' ').next()?.parse::<u64>().ok()
    });
    peak.map_or("?".into(), |kib| (kib >> 10).to_string())
}

/// The most memory that this process has used so far.
#[cfg(not(target_os = "linux"))]
fn peak_mib() -> String {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("/usr/bin/footprint")
        .args(["-f", "bytes", &pid])
        .output();
    let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    let peak = text.unwrap_or_default().lines().find_map(|line| {
        let value = line.trim().strip_prefix("phys_footprint_peak: ")?;
        value.split(' ').next()?.parse::<u64>().ok()
    });
    peak.map_or("?".into(), |bytes| (bytes >> 20).to_string())
}
