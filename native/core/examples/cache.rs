//! Cost of the preview cache on disk, without any decoding.
//!
//! `cargo run --release --example cache -- <new folder> <files>` stores previews
//! of made-up photos, reads all of them with six threads as a new session would,
//! and removes the folder. The files stay in the system's file cache, so reading
//! them from the disk itself takes longer.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use visual_manager_core::{
    cache::{Before, Cache, LARGEST_SIDE, Limits, OVERVIEW_SIDE, Picture},
    identity::Fingerprint,
    previews::{Source, TIERS},
};

const LIMITS: Limits = Limits {
    bytes: 4 << 30,
    large_bytes: 4 << 30,
    queued_bytes: 16 << 20,
    reserved_bytes: 0,
    available: |_| None,
};

fn main() {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let [folder, count] = &arguments[..] else {
        panic!("Usage: cache <new folder> <files>");
    };
    let (folder, count) = (PathBuf::from(folder), count.parse::<usize>().unwrap());
    fs::create_dir(&folder).expect("a folder that does not exist yet");

    println!("operation,files,ms,mib,us_per_file");
    for side in [OVERVIEW_SIDE, LARGEST_SIDE] {
        let cache = Cache::open(folder.clone(), 1, LIMITS);
        let picture = picture(side);
        let start = Instant::now();
        for index in 0..count {
            loop {
                let (path, dropped) = (path(index), cache.stats().dropped);
                cache.store(
                    &path,
                    &source(index),
                    side,
                    &picture,
                    Before::now(&path, None),
                );
                if cache.stats().dropped == dropped {
                    break;
                }
                // Too much was waiting. The app would go on without storing it.
                thread::sleep(Duration::from_micros(100));
            }
        }
        while cache.stats().written < count as u64 {
            thread::sleep(Duration::from_micros(100));
        }
        let mib = cache.stats().written_bytes >> 20;
        report(&format!("store at {side}"), count, start, mib);
    }
    for (name, side) in [
        ("overview at 16", 16),
        ("overview at 128", OVERVIEW_SIDE),
        ("large at 512", LARGEST_SIDE),
    ] {
        let cache = Cache::open(folder.clone(), 1, LIMITS);
        let (next, start) = (AtomicUsize::new(0), Instant::now());
        thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            break;
                        }
                        let fingerprint = source(index).fingerprint;
                        let found = cache.picture(&path(index), fingerprint, side);
                        assert_eq!(found.expect("stored").width, side);
                    }
                });
            }
        });
        report(name, count, start, 0);
    }
    fs::remove_dir_all(folder).unwrap();
}

fn report(operation: &str, count: usize, start: Instant, mib: u64) {
    let elapsed = start.elapsed().as_secs_f64();
    let each = elapsed * 1e6 / count as f64;
    println!("{operation},{count},{:.0},{mib},{each:.1}", elapsed * 1e3);
}

fn path(index: usize) -> PathBuf {
    Path::new("/photos").join(format!("{index:06}.jpg"))
}

fn source(index: usize) -> Source {
    Source {
        width: 6000,
        height: 4000,
        fingerprint: Fingerprint {
            volume: 0,
            file: index as u64,
            size: 0,
            modified_ns: 0,
            changed_ns: 0,
        },
        decode_mib: [8; TIERS.len()],
    }
}

fn picture(side: u32) -> Picture {
    let (width, height) = (side, side * 2 / 3);
    let pixels = (0..width * height).flat_map(|index| {
        let [a, b, c, _] = index.wrapping_mul(2_654_435_761).to_le_bytes();
        [a, b, c, 255]
    });
    Picture {
        width,
        height,
        bgra: pixels.collect(),
    }
}
