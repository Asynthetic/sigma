//! Reads every image below some folders the way the app does, and reports what
//! failed and how long it took. The folders are only read, and no names are
//! printed, so the output of a private collection can be shared.
//!
//! `cargo run --release --example corpus -- THREADS DETAILS FOLDER...`
//!
//! DETAILS is a file for one row per image, including its path, or `-`. Keep it
//! out of the repository.

use std::{
    collections::BTreeMap,
    env, fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

use visual_manager_media::{MediaError, Probe, decode, probe, supported};

/// A tile while browsing, and a large image on screen.
const SIDES: [u32; 2] = [512, 2048];

struct Row {
    path: PathBuf,
    bytes: u64,
    probed: Result<Probe, MediaError>,
    /// Milliseconds for the probe and each of [`SIDES`].
    ms: [f64; 3],
    error: Option<MediaError>,
    /// The preview has other proportions than the probe announced.
    distorted: bool,
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let [threads, details, folders @ ..] = &arguments[..] else {
        eprintln!("usage: corpus THREADS DETAILS FOLDER...");
        return;
    };
    let mut files = Vec::new();
    for folder in folders {
        walk(Path::new(folder), &mut files);
    }
    files.sort();
    let started = Instant::now();
    let (next, rows) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    thread::scope(|scope| {
        for _ in 0..threads.parse().expect("a number of threads") {
            scope.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let row = measure(path);
                    rows.lock().unwrap().push(row);
                }
            });
        }
    });
    let rows = rows.into_inner().unwrap();
    println!(
        "{} images in {:.1} s",
        rows.len(),
        started.elapsed().as_secs_f64()
    );
    report(&rows);
    if details != "-" {
        let mut file = fs::File::create(details).unwrap();
        for row in &rows {
            let (error, ms) = (row.error, row.ms);
            writeln!(
                file,
                "{}\t{}\t{:?}\t{error:?}\t{}\t{:.1}\t{:.1}\t{:.1}",
                row.path.display(),
                row.bytes,
                row.probed.as_ref().map(|p| (p.format, p.width, p.height)),
                row.distorted,
                ms[0],
                ms[1],
                ms[2],
            )
            .unwrap();
        }
    }
}

fn walk(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let (path, kind) = (entry.path(), entry.file_type().unwrap());
        if kind.is_dir() {
            walk(&path, files);
        } else if kind.is_file() && supported(&path) {
            files.push(path);
        }
    }
}

fn measure(path: &Path) -> Row {
    let running = AtomicBool::new(false);
    let mut row = Row {
        path: path.into(),
        bytes: fs::metadata(path).map_or(0, |metadata| metadata.len()),
        probed: Err(MediaError::Cancelled),
        ms: [0.; 3],
        error: None,
        distorted: false,
    };
    let start = Instant::now();
    row.probed = probe(path, &running);
    row.ms[0] = start.elapsed().as_secs_f64() * 1e3;
    let size = match &row.probed {
        Ok(probe) => (f64::from(probe.width), f64::from(probe.height)),
        Err(error) => {
            row.error = Some(*error);
            return row;
        }
    };
    for (index, side) in SIDES.into_iter().enumerate() {
        let start = Instant::now();
        let result = decode(path, side, &running);
        row.ms[index + 1] = start.elapsed().as_secs_f64() * 1e3;
        match result {
            Ok(pixels) => {
                // Each side is rounded to whole pixels.
                let scale = f64::from(pixels.width.max(pixels.height)) / size.0.max(size.1);
                row.distorted |= (size.0 * scale - f64::from(pixels.width)).abs() > 1.
                    || (size.1 * scale - f64::from(pixels.height)).abs() > 1.;
            }
            Err(error) => row.error = Some(error),
        }
    }
    row
}

fn report(rows: &[Row]) {
    let mut groups = BTreeMap::<_, Vec<&Row>>::new();
    for row in rows {
        let extension = row.path.extension().unwrap_or_default().to_string_lossy();
        let format = match &row.probed {
            Ok(probe) => format!("{:?}", probe.format),
            Err(_) => "?".into(),
        };
        let name = format!("{} as {format}", extension.to_lowercase());
        groups.entry(name).or_default().push(row);
    }
    println!(
        "files,images,largest_mp,failed,distorted,probe_p50,probe_p99,\
         512_p50,512_p95,512_max,2048_p50,2048_p95,2048_max"
    );
    for (name, rows) in groups {
        let good: Vec<_> = rows.iter().filter(|row| row.error.is_none()).collect();
        let mut errors = BTreeMap::<_, usize>::new();
        for error in rows.iter().filter_map(|row| row.error) {
            *errors.entry(format!("{error:?}")).or_default() += 1;
        }
        let at = |index: usize, percent: usize| {
            let mut ms: Vec<_> = good.iter().map(|row| row.ms[index]).collect();
            ms.sort_by(f64::total_cmp);
            let at = (ms.len() * percent).div_ceil(100).max(1) - 1;
            ms.get(at).copied().unwrap_or_default()
        };
        let pixels = |probe: &Probe| f64::from(probe.width) * f64::from(probe.height) / 1e6;
        let largest = rows.iter().flat_map(|row| &row.probed).map(pixels);
        println!(
            "{name},{},{:.1},{},{},{:.1},{:.1},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0}",
            rows.len(),
            largest.fold(0., f64::max),
            match errors.is_empty() {
                true => "0".into(),
                false => format!("{errors:?}").replace(',', ";"),
            },
            rows.iter().filter(|row| row.distorted).count(),
            at(0, 50),
            at(0, 99),
            at(1, 50),
            at(1, 95),
            at(1, 100),
            at(2, 50),
            at(2, 95),
            at(2, 100),
        );
    }
}
