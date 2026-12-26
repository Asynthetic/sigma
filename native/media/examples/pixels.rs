//! Writes the pixels that the app shows for some files, for comparison with
//! another decoder by `native/scripts/compare-pictures.py`:
//!
//! `pixels <existing folder> <longest side> FILE...`
//!
//! Each picture is named after its place among the arguments, so names of
//! private files are not repeated. The error of a file is printed instead.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::{env, fs, path::Path, sync::atomic::AtomicBool};

    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let [folder, side, files @ ..] = &arguments[..] else {
        panic!("Usage: pixels <existing folder> <longest side> FILE...");
    };
    let side = side.to_str().and_then(|side| side.parse().ok());
    let side = side.expect("a number of pixels");
    for (index, file) in files.iter().enumerate() {
        let cancelled = AtomicBool::new(false);
        match visual_manager_media::decode(Path::new(file), side, &cancelled) {
            Ok(mut pixels) => {
                for pixel in pixels.bgra.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                let (width, height) = (pixels.width, pixels.height);
                let mut picture = format!(
                    "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\n\
                     TUPLTYPE RGB_ALPHA\nENDHDR\n"
                )
                .into_bytes();
                picture.extend(pixels.bgra);
                fs::write(Path::new(folder).join(format!("{index}.pam")), picture).unwrap();
            }
            Err(error) => println!("{index} {error:?}"),
        }
    }
}
