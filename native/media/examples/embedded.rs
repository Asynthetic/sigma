//! Compares embedded thumbnails and RAW previews with the images they stand for,
//! and measures what they cost. The folders are only read, and no names are
//! printed, so the output of a private collection can be shared.
//!
//! `cargo run --release --example embedded -- agreement|warm|cold|memory FOLDER...`
//!
//! `pairs` instead counts the files that belong to one photo.

#[cfg(target_os = "macos")]
#[path = "../tests/support/mod.rs"]
#[allow(dead_code)]
mod support;

#[cfg(target_os = "macos")]
fn main() {
    qualify::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod qualify {
    use std::{
        collections::BTreeMap,
        env,
        ffi::c_void,
        fs::{self, File},
        hint::black_box,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::Instant,
    };

    use objc2::rc::autoreleasepool;
    use objc2_core_foundation::{
        CFBoolean, CFData, CFDictionary, CFNumber, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
    };
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        CGImageByteOrderInfo, kCGColorSpaceSRGB,
    };
    use objc2_image_io::{
        CGImageSource, kCGImageSourceCreateThumbnailFromImageAlways,
        kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCache,
        kCGImageSourceThumbnailMaxPixelSize,
    };
    use visual_manager_media::{Format, Pixels, Probe, decode, evidence, probe, working_bytes};

    use crate::support::footprint;

    const GRID: usize = 16;
    const KINDS: [&str; 6] = ["heic", "arw", "dng", "jpg", "jpeg", "mov"];

    pub fn main() {
        let arguments: Vec<String> = env::args().skip(1).collect();
        let Some((mode, rest)) = arguments.split_first() else {
            eprintln!("usage: embedded agreement|warm|cold|memory FOLDER...");
            return;
        };
        if mode == "peak" {
            let before = footprint().0;
            run(&rest[0], Path::new(&rest[2]), rest[1].parse().unwrap());
            println!("{}", footprint().1.saturating_sub(before));
            return;
        }
        let mut files = BTreeMap::<String, Vec<PathBuf>>::new();
        for folder in rest {
            walk(Path::new(folder), &mut files);
        }
        if mode == "pairs" {
            pairs(&files);
            return;
        }
        files.retain(|kind, _| ["heic", "arw", "dng"].contains(&kind.as_str()));
        for (kind, files) in &files {
            match mode.as_str() {
                "agreement" => agreement(kind, files),
                "warm" => {
                    for threads in [1, 6] {
                        latency(kind, files, threads);
                    }
                }
                "cold" => cold(kind, files),
                "memory" => memory(kind, files),
                _ => panic!("unknown mode"),
            }
        }
    }

    fn walk(folder: &Path, files: &mut BTreeMap<String, Vec<PathBuf>>) {
        let mut entries: Vec<_> = fs::read_dir(folder).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let (path, kind) = (entry.path(), entry.file_type().unwrap());
            let extension = path.extension().unwrap_or_default().to_string_lossy();
            let extension = extension.to_lowercase();
            // Copies on HFS+ and FAT come with a second file of attributes.
            let hidden = entry.file_name().as_bytes().starts_with(b".");
            if kind.is_dir() {
                walk(&path, files);
            } else if !hidden && KINDS.contains(&extension.as_str()) {
                files.entry(extension).or_default().push(path);
            }
        }
    }

    fn open(path: &Path) -> Probe {
        probe(path, &AtomicBool::new(false)).unwrap()
    }

    /// `decode`, or what stands for the image itself: `whole` reads and decodes
    /// all of a HEIC file, as `decode` did before, and `developed` a RAW file.
    fn run(how: &str, path: &Path, side: u32) -> Pixels {
        if how == "decode" {
            return decode(path, side, &AtomicBool::new(false)).unwrap();
        }
        let number = CFNumber::new_i64(side.into());
        let flag = CFBoolean::new;
        autoreleasepool(|_| {
            // SAFETY: the options have the types ImageIO documents, and the
            // bitmap has the size that the context is told.
            unsafe {
                let source = match how {
                    "whole" => {
                        let bytes = CFData::from_bytes(&fs::read(path).unwrap());
                        CGImageSource::with_data(&bytes, None)
                    }
                    "developed" => {
                        CGImageSource::with_url(&CFURL::from_file_path(path).unwrap(), None)
                    }
                    _ => panic!("unknown decoder"),
                }
                .unwrap();
                let options = CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCGImageSourceShouldCache,
                        kCGImageSourceCreateThumbnailFromImageAlways,
                        kCGImageSourceCreateThumbnailWithTransform,
                        kCGImageSourceThumbnailMaxPixelSize,
                    ],
                    &[flag(false), flag(true), flag(true), &number],
                );
                let index = source.primary_image_index();
                let image = source.thumbnail_at_index(index, Some(options.as_opaque()));
                let image = image.unwrap();
                let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
                let mut bgra = vec![0_u8; width * height * 4];
                let context = CGBitmapContextCreate(
                    bgra.as_mut_ptr().cast::<c_void>(),
                    width,
                    height,
                    8,
                    width * 4,
                    CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).as_deref(),
                    CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
                );
                let bounds = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
                CGContext::draw_image(context.as_deref(), bounds, Some(&image));
                Pixels {
                    width: width as u32,
                    height: height as u32,
                    bgra,
                    fingerprint: open(path).fingerprint,
                }
            }
        })
    }

    fn reference(kind: &str) -> &'static str {
        if kind == "heic" { "whole" } else { "developed" }
    }

    /// Average brightness and color of a grid of cells.
    fn grid(pixels: &Pixels) -> [[f64; GRID * GRID]; 3] {
        let (width, height) = (pixels.width as usize, pixels.height as usize);
        let (mut sums, mut counts) = ([[0.; GRID * GRID]; 3], [0.; GRID * GRID]);
        for (index, pixel) in pixels.bgra.as_chunks::<4>().0.iter().enumerate() {
            let cell = index / width * GRID / height * GRID + index % width * GRID / width;
            counts[cell] += 1.;
            for channel in 0..3 {
                sums[channel][cell] += f64::from(pixel[channel]);
            }
        }
        for channel in &mut sums {
            for (sum, count) in channel.iter_mut().zip(counts) {
                *sum /= count;
            }
        }
        sums
    }

    /// Where a cell comes from if the picture is turned by an EXIF orientation.
    fn turned(orientation: usize, x: usize, y: usize) -> usize {
        let last = GRID - 1;
        let (x, y) = match orientation {
            1 => (x, y),
            2 => (last - x, y),
            3 => (last - x, last - y),
            4 => (x, last - y),
            5 => (y, x),
            6 => (y, last - x),
            7 => (last - y, last - x),
            _ => (last - y, x),
        };
        y * GRID + x
    }

    /// How alike two grids are in brightness, whatever its contrast. 1 is the
    /// most.
    fn correlation(a: &[f64], b: &[f64]) -> f64 {
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        let (mean_a, mean_b) = (mean(a), mean(b));
        let (mut both, mut only_a, mut only_b) = (0., 0., 0.);
        for (a, b) in a.iter().zip(b) {
            let (a, b) = (a - mean_a, b - mean_b);
            (both, only_a, only_b) = (both + a * b, only_a + a * a, only_b + b * b);
        }
        both / (only_a * only_b).sqrt().max(1e-9)
    }

    fn agreement(kind: &str, files: &[PathBuf]) {
        let (mut failed, mut shape, mut turned_otherwise) = (0, 0, 0);
        let mut sizes = BTreeMap::<_, usize>::new();
        let (mut alike, mut color) = (Vec::new(), Vec::new());
        for path in files {
            let running = AtomicBool::new(false);
            let probed = match probe(path, &running) {
                Ok(probed) => probed,
                Err(error) => {
                    *sizes.entry(format!("{error:?}")).or_default() += 1;
                    failed += 1;
                    continue;
                }
            };
            let embedded = probed.embedded.map_or(0, |embedded| embedded.side);
            let description = match probed.format {
                Format::Raw => format!("{}x{}", probed.width, probed.height),
                _ => format!("{}x{} with {embedded}", probed.width, probed.height),
            };
            *sizes.entry(description).or_default() += 1;
            let sides: &[u32] = match probed.format {
                Format::Raw => &[64, 512, 4096],
                _ => &[64, 256],
            };
            let image = run(reference(kind), path, 512);
            let expected = grid(&image);
            for side in sides {
                let Ok(pixels) = decode(path, *side, &running) else {
                    failed += 1;
                    continue;
                };
                let (width, height) = (f64::from(image.width), f64::from(image.height));
                let scale = f64::from(pixels.width.max(pixels.height)) / width.max(height);
                let off = (width * scale - f64::from(pixels.width))
                    .abs()
                    .max((height * scale - f64::from(pixels.height)).abs());
                // The largest difference in proportions that was seen is 0.3%.
                shape += usize::from(off > 1. + 0.005 * f64::from(*side).min(1616.));
                let found = grid(&pixels);
                let like = |orientation| {
                    let cells = |at| found[1][turned(orientation, at % GRID, at / GRID)];
                    let cells: Vec<_> = (0..GRID * GRID).map(cells).collect();
                    correlation(&cells, &expected[1])
                };
                let upright = like(1);
                turned_otherwise += usize::from((2..=8).any(|other| like(other) >= upright));
                alike.push(upright);
                let differences = found.as_flattened().iter().zip(expected.as_flattened());
                let sum: f64 = differences.map(|(a, b)| (a - b).abs()).sum();
                color.push(sum / (3 * GRID * GRID) as f64);
            }
        }
        alike.sort_by(f64::total_cmp);
        color.sort_by(f64::total_cmp);
        println!(
            "{kind}: {} files, {failed} failures, sizes {sizes:?}, {} comparisons, \
             {shape} of other proportions, {turned_otherwise} better in another orientation, \
             correlation min {:.3} p5 {:.3} p50 {:.3}, mean difference of 255 p50 {:.1} max {:.1}",
            files.len(),
            alike.len(),
            alike.first().unwrap_or(&0.),
            rank(&alike, 5),
            rank(&alike, 50),
            rank(&color, 50),
            rank(&color, 100),
        );
    }

    /// Compares every file with every other one.
    fn pairs(files: &BTreeMap<String, Vec<PathBuf>>) {
        let read = |path: &PathBuf| evidence(path, &AtomicBool::new(false)).unwrap();
        let files: Vec<_> = files
            .iter()
            .map(|(kind, paths)| (kind, paths, paths.iter().map(read).collect::<Vec<_>>()))
            .collect();
        for (index, (kind, paths, all)) in files.iter().enumerate() {
            println!("{kind}: {} files", all.len());
            for (other, other_paths, others) in &files[index + 1..] {
                let mut counts = BTreeMap::<_, usize>::new();
                let mut named = 0;
                for (path, a) in paths.iter().zip(all) {
                    for (other_path, b) in other_paths.iter().zip(others) {
                        *counts.entry(format!("{:?}", a.pairing(b))).or_default() += 1;
                        named += usize::from(path.file_stem() == other_path.file_stem());
                    }
                }
                println!("{kind} and {other}: {counts:?}, {named} of equal names");
            }
        }
    }

    fn rank(sorted: &[f64], percent: usize) -> f64 {
        let at = (sorted.len() * percent).div_ceil(100).max(1) - 1;
        sorted.get(at).copied().unwrap_or_default()
    }

    fn summary(mut values: Vec<f64>) -> String {
        values.sort_by(f64::total_cmp);
        let [p50, p95, max] = [50, 95, 100].map(|percent| rank(&values, percent));
        format!("p50 {p50:.1} p95 {p95:.1} max {max:.1}")
    }

    /// The decoders and sides to compare for a kind of file.
    fn cases(kind: &str) -> &'static [(&'static str, u32)] {
        match kind {
            "heic" => &[
                ("whole", 64),
                ("decode", 64),
                ("whole", 256),
                ("decode", 256),
                ("whole", 512),
                ("decode", 512),
            ],
            _ => &[
                ("developed", 512),
                ("decode", 64),
                ("decode", 256),
                ("decode", 512),
                ("decode", 2048),
            ],
        }
    }

    fn latency(kind: &str, files: &[PathBuf], threads: usize) {
        let mut probes = Vec::new();
        for path in files {
            black_box(fs::read(path).unwrap());
            let start = Instant::now();
            open(path);
            probes.push(start.elapsed().as_secs_f64() * 1e3);
        }
        println!("{kind}, probe, one at a time, ms: {}", summary(probes));
        for &(how, side) in cases(kind) {
            let (next, samples) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
            thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let start = Instant::now();
                            black_box(run(how, path, side));
                            let ms = start.elapsed().as_secs_f64() * 1e3;
                            samples.lock().unwrap().push(ms);
                        }
                    });
                }
            });
            let samples = samples.into_inner().unwrap();
            println!(
                "{kind}, {how} {side}, {threads} at once, ms, {} samples: {}",
                samples.len(),
                summary(samples)
            );
        }
    }

    /// Reads after the file has left the cache of the system. The disk may still
    /// hold it in its own.
    fn cold(kind: &str, files: &[PathBuf]) {
        for &(how, side) in cases(kind) {
            let (mut ms, mut read, mut remaining) = (Vec::new(), Vec::new(), 0);
            for path in files {
                remaining += evict(path);
                let before = disk_reads();
                let start = Instant::now();
                black_box(run(how, path, side));
                ms.push(start.elapsed().as_secs_f64() * 1e3);
                read.push((disk_reads() - before) as f64 / 1e3);
            }
            println!(
                "{kind}, {how} {side}, evicted ({remaining} pages stayed), {} samples, \
                 ms: {}; KB from disk: {}",
                ms.len(),
                summary(ms),
                summary(read)
            );
        }
    }

    /// Drops the cached pages of a file and returns how many are left.
    fn evict(path: &Path) -> usize {
        let file = File::open(path).unwrap();
        let length = file.metadata().unwrap().len() as usize;
        // SAFETY: a mapping of the whole file that nothing else refers to, and a
        // vector with one byte for each of its pages.
        unsafe {
            let map = libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            );
            assert_ne!(map, libc::MAP_FAILED);
            assert_eq!(libc::msync(map, length, libc::MS_INVALIDATE), 0);
            let mut pages = vec![0_i8; length.div_ceil(libc::sysconf(libc::_SC_PAGESIZE) as usize)];
            assert_eq!(libc::mincore(map, length, pages.as_mut_ptr()), 0);
            libc::munmap(map, length);
            pages.iter().filter(|page| **page & 1 == 1).count()
        }
    }

    fn disk_reads() -> u64 {
        // SAFETY: the structure is plain integers, for which zero is valid, and
        // its version matches the requested flavor.
        unsafe {
            let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
            let status = libc::proc_pid_rusage(
                std::process::id() as i32,
                libc::RUSAGE_INFO_V4,
                (&raw mut usage).cast(),
            );
            assert_eq!(status, 0);
            usage.ri_diskio_bytesread
        }
    }

    /// Peak growth of a fresh process for every file, next to the estimate.
    fn memory(kind: &str, files: &[PathBuf]) {
        for &(how, side) in cases(kind) {
            let (mut peaks, mut ratios) = (Vec::new(), Vec::new());
            // Enough of them, spread over the whole list.
            for path in files.iter().step_by(files.len().div_ceil(40)) {
                let output = Command::new(env::current_exe().unwrap())
                    .args(["peak", how, &side.to_string()])
                    .arg(path)
                    .output()
                    .unwrap();
                assert!(output.status.success());
                let peak: f64 = String::from_utf8(output.stdout)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                peaks.push(peak / 1e6);
                ratios.push(peak * 100. / working_bytes(&open(path), side) as f64);
            }
            // The estimate is for `decode` only.
            let estimate = match how {
                "decode" => format!("; percent of the estimate: {}", summary(ratios)),
                _ => String::new(),
            };
            println!(
                "{kind}, {how} {side}, {} samples, peak MB: {}{estimate}",
                peaks.len(),
                summary(peaks),
            );
        }
    }
}
