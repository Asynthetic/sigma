//! Compares decoders on one file, one per process so that peaks are separate.
//!
//! `compare <decoder> <file> <side>` prints a line of CSV: the decoder, the side,
//! the median and slowest time of fifteen runs after two warm-ups, the peak of
//! resident memory above what the process had before, and the crate's estimate.
//! `ours` is this crate. The others decode to RGBA of at most `side` pixels
//! without orientation, color conversion or checks of the file.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{fs, io::Cursor, path::Path, sync::atomic::AtomicBool, time::Instant};

    use image::{RgbImage, RgbaImage, imageops};
    use visual_manager_media_linux as media;
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{colorspace::ColorSpace, options::DecoderOptions},
    };

    fn fit(width: u32, height: u32, side: u32) -> (u32, u32) {
        let longest = width.max(height);
        let scale = |length: u32| (length * side.min(longest)).div_ceil(longest).max(1);
        (scale(width), scale(height))
    }

    /// `thumbnail` averages areas too, but needs the whole image.
    fn shrink_rgb(width: u32, height: u32, rgb: Vec<u8>, side: u32) -> usize {
        let image = RgbImage::from_raw(width, height, rgb).unwrap();
        let (w, h) = fit(width, height, side);
        if (w, h) == (width, height) {
            return image.pixels().flat_map(|p| [p[0], p[1], p[2], 255]).count();
        }
        let small = imageops::thumbnail(&image, w, h);
        small.pixels().flat_map(|p| [p[0], p[1], p[2], 255]).count()
    }

    fn zune_jpeg(bytes: &[u8], side: u32) -> usize {
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
        let mut decoder = JpegDecoder::new_with_options(Cursor::new(bytes), options);
        let rgb = decoder.decode().unwrap();
        let info = decoder.info().unwrap();
        shrink_rgb(info.width.into(), info.height.into(), rgb, side)
    }

    fn jpeg_decoder(bytes: &[u8], side: u32) -> usize {
        let mut decoder = jpeg_decoder::Decoder::new(bytes);
        decoder.read_info().unwrap();
        let info = decoder.info().unwrap();
        let (w, h) = fit(info.width.into(), info.height.into(), side);
        let (w, h) = decoder.scale(w as u16, h as u16).unwrap();
        let rgb = decoder.decode().unwrap();
        shrink_rgb(w.into(), h.into(), rgb, side)
    }

    fn zune_png(bytes: &[u8], side: u32) -> usize {
        let mut decoder = zune_png::PngDecoder::new(Cursor::new(bytes));
        let pixels = decoder.decode_raw().unwrap();
        let (width, height) = decoder.dimensions().unwrap();
        let (width, height) = (width as u32, height as u32);
        if pixels.len() as u32 == width * height * 3 {
            return shrink_rgb(width, height, pixels, side);
        }
        let image = RgbaImage::from_raw(width, height, pixels).unwrap();
        let (w, h) = fit(width, height, side);
        imageops::thumbnail(&image, w, h).into_raw().len()
    }

    fn status(field: &str) -> u64 {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with(field)).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    pub fn main() {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let [decoder, path, side] = args.as_slice() else {
            panic!("Usage: compare <ours|zune-jpeg|jpeg-decoder|zune-png> <file> <side>");
        };
        let (path, side): (&Path, u32) = (path.as_ref(), side.parse().unwrap());
        let live = AtomicBool::new(false);
        let probe = media::probe(path, &live).unwrap();
        let run = || match decoder.as_str() {
            "ours" => media::decode(path, side, &live).unwrap().bgra.len(),
            "zune-jpeg" => zune_jpeg(&fs::read(path).unwrap(), side),
            "jpeg-decoder" => jpeg_decoder(&fs::read(path).unwrap(), side),
            "zune-png" => zune_png(&fs::read(path).unwrap(), side),
            other => panic!("unknown decoder {other}"),
        };
        let before = status("VmRSS");
        let mut times = Vec::new();
        for sample in 0..17 {
            let start = Instant::now();
            assert!(run() > 0);
            if sample >= 2 {
                times.push(start.elapsed().as_secs_f64() * 1e3);
            }
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{decoder},{},{side},{:.1},{:.1},{:.0},{:.0}",
            path.file_name().unwrap().display(),
            times[times.len() / 2],
            times[times.len() - 1],
            (status("VmHWM") - before) as f64 / 1024.0,
            media::working_bytes(&probe, side) as f64 / 1048576.0,
        );
    }
}
