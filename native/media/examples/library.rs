//! Creates a folder of generated images for browsing measurements:
//! `cargo run --release --example library -- <new folder> <count>`.
//!
//! Formats, sizes and proportions repeat every 20 files. On APFS the copies are
//! clones, so 1,000 files take about 100 MB. One file in 50 cannot be shown:
//! truncated, not an image, or empty.

#[cfg(target_os = "macos")]
#[path = "../tests/support/mod.rs"]
#[allow(dead_code)]
mod support;

#[cfg(target_os = "macos")]
fn main() {
    use std::{env, fs, path::PathBuf, thread};
    use support::{Source, encode};

    let arguments: Vec<_> = env::args().skip(1).collect();
    let [folder, count] = &arguments[..] else {
        panic!("Usage: library <new folder> <count>");
    };
    let (folder, count) = (PathBuf::from(folder), count.parse::<usize>().unwrap());
    fs::create_dir(&folder).expect("a folder that does not exist yet");

    const ORIGINALS: usize = 20;
    let make = |index: usize| {
        let (width, height) = [
            (4000, 3000),
            (6000, 4000),
            (3000, 4000),
            (2400, 2400),
            (6000, 1800),
        ][index % 5];
        let (kind, extension) = match index {
            3 | 13 => ("public.png", "png"),
            7 | 17 => ("public.heic", "heic"),
            8 => ("public.tiff", "tif"),
            _ => ("public.jpeg", "jpg"),
        };
        let rgba = photograph(width, height, index as u32);
        let mut source = Source::opaque(width, height, &rgba);
        source.orientation = (index == 5).then_some(6);
        (encode(kind, &source), extension)
    };
    let mut originals = Vec::new();
    for group in (0..ORIGINALS.min(count)).collect::<Vec<_>>().chunks(4) {
        originals.extend(thread::scope(|scope| {
            let threads: Vec<_> = group
                .iter()
                .map(|&index| scope.spawn(move || make(index)))
                .collect();
            let results = threads.into_iter().map(|thread| thread.join().unwrap());
            results.collect::<Vec<_>>()
        }));
    }
    for index in 0..count {
        let (bytes, extension) = &originals[index % ORIGINALS];
        let path = folder.join(format!("image {index:05}.{extension}"));
        match index {
            _ if index % 150 == 49 => fs::write(path, &bytes[..bytes.len() / 2]).unwrap(),
            _ if index % 150 == 99 => fs::write(path, "not an image").unwrap(),
            _ if index % 150 == 149 => fs::write(path, []).unwrap(),
            0..ORIGINALS => fs::write(path, bytes).unwrap(),
            _ => {
                let original = index % ORIGINALS;
                let original = folder.join(format!("image {original:05}.{extension}"));
                fs::copy(original, path).unwrap();
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}

/// Smooth shapes with grain, which compresses about as well as a photograph.
#[cfg(target_os = "macos")]
fn photograph(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_769) | 1;
    let phase = f64::from(seed) * 0.7;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let grain = f64::from(state % 12);
            let (x, y) = (f64::from(x) / 400.0, f64::from(y) / 400.0);
            let wave = |a: f64, b: f64| 122.0 + 110.0 * (a * x + b * y + phase * a).sin();
            let color = [wave(1.0, 0.4), wave(-0.3, 1.1), wave(0.7, -0.6)];
            rgba.extend(color.map(|value| (value + grain) as u8));
            rgba.push(255);
        }
    }
    rgba
}
