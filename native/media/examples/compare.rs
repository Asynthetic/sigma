//! Compares this decoder with a full decode and downscale by the `image` crate,
//! as the app did before VM-03, on generated photographic fixtures.
//!
//! Run with `cargo run --release --example compare`. It prints CSV and takes
//! about a minute. Files are read from a warm page cache. Peak footprint is the
//! growth of a fresh process that decodes one file once.

#[cfg(target_os = "macos")]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(target_os = "macos")]
fn main() {
    compare::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod compare {
    use std::{
        env, fs,
        hint::black_box,
        io::Cursor,
        path::Path,
        process::{self, Command},
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    use image::{ImageFormat, ImageReader};
    use visual_manager_media::{decode, probe, working_bytes};

    use crate::support::{Directory, Source, encode};

    const TARGETS: [u32; 5] = [128, 256, 512, 1024, 2048];
    /// Each case takes samples for this long, within the bounds below.
    const SAMPLING: Duration = Duration::from_millis(600);
    const SAMPLES: std::ops::Range<usize> = 5..50;

    pub fn main() {
        let arguments: Vec<String> = env::args().skip(1).collect();
        if let [decoder, path, target] = &arguments[..] {
            let before = footprint().0;
            run(decoder, Path::new(path), target.parse().unwrap());
            println!("{}", footprint().1.saturating_sub(before));
            return;
        }

        let directory = Directory::new();
        println!(
            "decoder,format,megapixels,encoded_mb,target,p50_ms,p95_ms,max_ms,samples,peak_mb,estimate_mb"
        );
        for (width, height) in [(4000, 3000), (6000, 4000)] {
            let rgba = photograph(width, height);
            for (kind, extension) in [
                ("public.jpeg", "jpg"),
                ("public.png", "png"),
                ("public.heic", "heic"),
                ("public.tiff", "tif"),
            ] {
                let bytes = encode(kind, &Source::opaque(width, height, &rgba));
                let path = directory.file(&format!("{width}.{extension}"), &bytes);
                for decoder in ["imageio", "image"] {
                    if decoder == "image" && !["jpg", "png"].contains(&extension) {
                        continue;
                    }
                    for target in TARGETS {
                        let [p50, p95, max, samples] = latency(decoder, &path, target);
                        println!(
                            "{decoder},{extension},{},{:.1},{target},{p50:.1},{p95:.1},{max:.1},{samples},{:.0},{:.0}",
                            width * height / 1_000_000,
                            megabytes(bytes.len() as u64),
                            megabytes(peak(decoder, &path, target)),
                            megabytes(working_bytes(
                                &probe(&path, &AtomicBool::new(false)).unwrap(),
                                target
                            )),
                        );
                    }
                }
            }
        }
    }

    fn run(decoder: &str, path: &Path, target: u32) {
        if decoder == "imageio" {
            black_box(decode(path, target, &AtomicBool::new(false)).unwrap());
            return;
        }
        // The current approach, without the limits that make it refuse files
        // over 8 MiB or 4096 pixels.
        let bytes = fs::read(path).unwrap();
        let format = ImageFormat::from_path(path).unwrap();
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        reader.no_limits();
        let image = reader.decode().unwrap().thumbnail(target, target);
        let mut rgba = image.into_rgba8();
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        black_box(rgba);
    }

    /// The median, 95th percentile and maximum in milliseconds, and the count.
    fn latency(decoder: &str, path: &Path, target: u32) -> [f64; 4] {
        run(decoder, path, target);
        let started = Instant::now();
        let mut samples = Vec::new();
        while samples.len() < SAMPLES.start
            || (samples.len() < SAMPLES.end && started.elapsed() < SAMPLING)
        {
            let start = Instant::now();
            run(decoder, path, target);
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        let rank = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
        [rank(50), rank(95), rank(100), samples.len() as f64]
    }

    /// Peak growth in bytes of a fresh process that runs one decode.
    fn peak(decoder: &str, path: &Path, target: u32) -> u64 {
        let output = Command::new(env::current_exe().unwrap())
            .args([decoder.as_ref(), path.as_os_str()])
            .arg(target.to_string())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// The current and the highest physical footprint of this process in bytes.
    fn footprint() -> (u64, u64) {
        // SAFETY: the structure is plain integers, for which zero is valid, and
        // its version matches the requested flavor.
        unsafe {
            let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
            let status = libc::proc_pid_rusage(
                process::id() as i32,
                libc::RUSAGE_INFO_V4,
                (&raw mut usage).cast(),
            );
            assert_eq!(status, 0);
            (
                usage.ri_phys_footprint,
                usage.ri_lifetime_max_phys_footprint,
            )
        }
    }

    fn megabytes(bytes: u64) -> f64 {
        bytes as f64 / 1e6
    }

    /// Smooth gradients with sensor-like noise, so that JPEG and PNG compress
    /// about as well as they do for photographs.
    fn photograph(width: u32, height: u32) -> Vec<u8> {
        let mut random = 1_u32;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            let vertical = (y as f32 / 230.).cos();
            for x in 0..width {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let noise = (random & 15) as f32 - 8.;
                let light = 128. + 90. * (x as f32 / 170.).sin() * vertical;
                rgba.extend([
                    (light + noise) as u8,
                    (light * 0.8 + 20. + noise) as u8,
                    (220. - light * 0.6 + noise) as u8,
                    255,
                ]);
            }
        }
        rgba
    }
}
