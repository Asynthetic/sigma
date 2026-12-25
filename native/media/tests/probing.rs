//! Memory of probes that have to read whole files. This is the only test in its
//! process, because it measures the footprint of the process.
#![cfg(target_os = "macos")]

#[path = "support/mod.rs"]
#[allow(dead_code)]
mod support;

use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use support::{Directory, footprint};
use visual_manager_media::{Format, MediaError, Probe, probe};

const MIB: u64 = 1 << 20;

/// An uncompressed TIFF of black pixels with its directory at the end. The
/// pixels are a hole, so the file takes no space on disk.
fn tiff(directory: &Directory, name: &str, mebibytes: u32) -> PathBuf {
    let (width, height) = (1024_u32, mebibytes * 1024 / 3);
    let pixels = width * height * 3;
    let at = 8 + pixels;
    let mut end = 10_u16.to_le_bytes().to_vec();
    let mut entry = |tag: u16, kind: u16, count: u32, value: u32| {
        end.extend(tag.to_le_bytes());
        end.extend(kind.to_le_bytes());
        end.extend(count.to_le_bytes());
        end.extend(value.to_le_bytes());
    };
    entry(256, 4, 1, width);
    entry(257, 4, 1, height);
    entry(258, 3, 3, at + 2 + 10 * 12 + 4);
    entry(259, 3, 1, 1); // Uncompressed.
    entry(262, 3, 1, 2); // RGB.
    entry(273, 4, 1, 8);
    entry(277, 3, 1, 3);
    entry(278, 4, 1, height);
    entry(279, 4, 1, pixels);
    entry(284, 3, 1, 1);
    end.extend([0; 4]);
    end.extend([8, 0, 8, 0, 8, 0]);

    let path = directory.path(name);
    let file = File::create(&path).unwrap();
    file.write_all_at(b"II*\0", 0).unwrap();
    file.write_all_at(&at.to_le_bytes(), 4).unwrap();
    file.write_all_at(&end, at.into()).unwrap();
    path
}

/// Probes every file at the same time and returns by how much the footprint
/// exceeded `before`. Memory that was freed can still count, so every call needs
/// the footprint from before the first one.
fn growth(before: u64, paths: &[PathBuf]) -> u64 {
    let start = Barrier::new(paths.len());
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut highest = before;
            while !done.load(Ordering::Relaxed) {
                highest = highest.max(footprint().0);
                thread::sleep(Duration::from_micros(200));
            }
            highest
        });
        let probes: Vec<_> = paths
            .iter()
            .map(|path| {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    assert_eq!(read(path).unwrap().format, Format::Tiff);
                })
            })
            .collect();
        for probe in probes {
            probe.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        sampler.join().unwrap() - before
    })
}

fn read(path: &Path) -> Result<Probe, MediaError> {
    probe(path, &AtomicBool::new(false))
}

#[test]
fn probes_that_read_whole_files_share_one_allowance() {
    let directory = Directory::new();
    let files = |count: usize, mebibytes| -> Vec<_> {
        (0..count)
            .map(|index| tiff(&directory, &format!("{mebibytes}-{index}.tif"), mebibytes))
            .collect()
    };

    // Twelve threads are the most that the app uses. Small files do not wait for
    // each other.
    let before = footprint().0;
    let small = growth(before, &files(12, 3));
    assert!(small < 12 * 4 * MIB, "{small}");
    let one = growth(before, &files(1, 96));
    assert!(
        one > 90 * MIB,
        "the fixture must need the whole file: {one}"
    );
    let twelve = growth(before, &files(12, 96));
    assert!(twelve < one + 24 * MIB, "{twelve} against {one}");
    let mixed = growth(before, &[files(6, 96), files(6, 3)].concat());
    assert!(mixed < one + 48 * MIB, "{mixed} against {one}");
    println!("twelve small {small}, one {one}, twelve {twelve}, mixed {mixed}");

    // One that waits for its turn can be cancelled. The turn is taken by
    // probing large files over and over.
    let large = files(2, 192);
    let (done, cancelled) = (AtomicBool::new(false), AtomicBool::new(false));
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    read(&large[0]).unwrap();
                }
            });
        }
        let waiting = scope.spawn(|| {
            loop {
                if let Err(error) = probe(&large[1], &cancelled) {
                    return (error, Instant::now());
                }
            }
        });
        thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        let (error, returned) = waiting.join().unwrap();
        done.store(true, Ordering::Relaxed);
        assert_eq!(error, MediaError::Cancelled);
        let took = returned.saturating_duration_since(start);
        assert!(took < Duration::from_secs(1), "{took:?}");
    });
}
