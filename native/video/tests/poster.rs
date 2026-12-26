//! Probes and posters of small synthetic videos, checked against the colors they
//! were made from and against AVFoundation's own image generator.
#![cfg(target_os = "macos")]

mod support;

use std::{fs, sync::atomic::AtomicBool, thread, time::Duration};

use support::{Copy, assert_close, fixture, poster, reference};
use visual_manager_video::{
    self as video, Codec, Color, Container, Matrix, MediaError, Primaries, Probe, Transfer,
    details, supported, working_bytes,
};

const RED: [u8; 3] = [198, 35, 35];
const GREEN: [u8; 3] = [35, 169, 73];
const BLUE: [u8; 3] = [35, 72, 198];
const GRAY: [u8; 3] = [139, 139, 139];
const UPRIGHT: [[u8; 3]; 4] = [RED, GREEN, BLUE, GRAY];

fn probe(name: &str) -> Result<Probe, MediaError> {
    video::probe(&fixture(name), &AtomicBool::new(false))
}

#[test]
fn only_video_extensions_are_supported() {
    for name in ["a.mp4", "b.MOV", "c.m4v", "d.mkv"] {
        assert!(supported(name.as_ref()), "{name}");
    }
    for name in ["a.webm", "b.avi", "mp4", "c.jpg", ".mkv", ""] {
        assert!(!supported(name.as_ref()), "{name}");
    }
}

#[test]
fn both_containers_describe_a_stream_the_same_way() {
    let bt709 = Color {
        primaries: Primaries::Bt709,
        transfer: Transfer::Bt709,
        matrix: Matrix::Bt709,
        full_range: false,
    };
    for (name, container) in [
        ("h264.mp4", Container::Movie),
        ("h264.mov", Container::Movie),
        ("h264.mkv", Container::Matroska),
    ] {
        let probe = probe(name).unwrap();
        assert_eq!((probe.width, probe.height), (320, 192), "{name}");
        assert_eq!((probe.coded_width, probe.coded_height), (320, 192));
        assert_eq!((probe.container, probe.codec), (container, Codec::H264));
        assert_eq!((probe.color, probe.rotation), (bt709, 0));
        assert_eq!(probe.duration, Some(Duration::from_secs(2)));
        assert!((probe.frame_rate.unwrap() - 24.0).abs() < 0.001);
    }
    // Only what the edit list shows counts.
    let trimmed = probe("trimmed.mp4").unwrap().duration.unwrap();
    assert!(trimmed.abs_diff(Duration::from_millis(1_250)) < Duration::from_millis(2));
    // Nobody knows how long a recording is that was never finished.
    assert_eq!(probe("live.mkv").unwrap().duration, None);
}

#[test]
fn hdr_range_and_codec_are_recognized() {
    for (name, codec, transfer) in [
        ("pq.mkv", Codec::Hevc, Transfer::Pq),
        ("pq.mp4", Codec::Hevc, Transfer::Pq),
        ("hlg.mkv", Codec::Hevc, Transfer::Hlg),
        ("hlg.mp4", Codec::Hevc, Transfer::Hlg),
    ] {
        let probe = probe(name).unwrap();
        assert_eq!((probe.codec, probe.color.transfer), (codec, transfer));
        assert_eq!(probe.color.primaries, Primaries::Bt2020);
        assert_eq!(probe.color.matrix, Matrix::Bt2020);
        assert!(probe.color.is_hdr());
    }
    assert!(probe("full-range.mp4").unwrap().color.full_range);
    assert_eq!(probe("av1.mkv").unwrap().codec, Codec::Av1);
    assert!(!probe("hevc10.mkv").unwrap().color.is_hdr());
}

#[test]
fn a_poster_skips_the_black_start_and_keeps_the_colors() {
    for name in [
        "h264.mp4",
        "h264.mov",
        "h264.mkv",
        "live.mkv",
        // Black until its 12th frame, and only the first is a keyframe.
        "one-key.mp4",
        "full-range.mp4",
        "hevc10.mkv",
        "untagged-wide.mp4",
        "untagged-wide.mkv",
    ] {
        assert_close(&poster(&fixture(name), 4000).unwrap(), UPRIGHT, 3, name);
    }
    if poster(&fixture("av1.mkv"), 64).err() == Some(MediaError::Unsupported) {
        eprintln!("SKIPPED av1.mkv: this Mac has no AV1 decoder");
    } else {
        let picture = poster(&fixture("av1.mkv"), 4000).unwrap();
        assert_close(&picture, UPRIGHT, 3, "av1.mkv");
    }
}

#[test]
fn a_poster_is_upright() {
    let half = [GRAY, BLUE, GREEN, RED];
    let left = [BLUE, RED, GRAY, GREEN];
    let right = [GREEN, GRAY, RED, BLUE];
    for (name, size, expected) in [
        ("turned-90.mov", (192, 320), left),
        ("turned-90.mkv", (192, 320), left),
        ("turned-180.mov", (320, 192), half),
        ("turned-270.mov", (192, 320), right),
    ] {
        let probe = probe(name).unwrap();
        assert_eq!((probe.width, probe.height), size, "{name}");
        let picture = poster(&fixture(name), 4000).unwrap();
        assert_eq!((picture.width, picture.height), size, "{name}");
        assert_close(&picture, expected, 3, name);
    }
}

#[test]
fn wide_pixels_become_square() {
    // In the last one only the stream says so, and the container says nothing.
    for name in ["untagged-wide.mp4", "untagged-wide.mkv", "stream-wide.mkv"] {
        let probe = probe(name).unwrap();
        assert_eq!((probe.width, probe.height), (512, 288), "{name}");
        assert_eq!((probe.coded_width, probe.coded_height), (352, 288));
        let picture = poster(&fixture(name), 256).unwrap();
        assert_eq!((picture.width, picture.height), (256, 144));
    }
}

#[test]
fn posters_look_like_those_of_avfoundation() {
    for name in [
        "h264.mp4",
        "trimmed.mp4",
        "turned-90.mov",
        "turned-180.mov",
        "turned-270.mov",
        "full-range.mp4",
        "pq.mp4",
        "hlg.mp4",
    ] {
        let expected = reference(&fixture(name));
        let picture = poster(&fixture(name), 4000).unwrap();
        assert_eq!(
            (picture.width, picture.height),
            (expected.width, expected.height)
        );
        assert_close(&picture, expected.quarters(), 3, name);
    }
    // The same stream gets the same treatment in the other container.
    for name in ["pq", "hlg"] {
        let movie = poster(&fixture(&format!("{name}.mp4")), 4000).unwrap();
        let matroska = poster(&fixture(&format!("{name}.mkv")), 4000).unwrap();
        assert_close(&matroska, movie.quarters(), 1, name);
    }
}

#[test]
fn a_poster_never_shows_what_was_cut_away() {
    // The bright bars before the cut would win against a black clip.
    for name in ["cut-bars.mp4", "cut-to-black.mp4", "hold-part.mp4"] {
        let expected = reference(&fixture(name)).quarters();
        assert_close(&poster(&fixture(name), 4000).unwrap(), expected, 3, name);
    }
    // All of this clip is one frame, which begins before the cut.
    let red = [RED; 4];
    let picture = poster(&fixture("hold-still.mp4"), 4000).unwrap();
    assert_close(&picture, red, 5, "hold-still.mp4");
    // The cut is too far from the only keyframe.
    let result = poster(&fixture("cut-late.mp4"), 64).err();
    assert_eq!(result, Some(MediaError::TooLarge));
}

#[test]
fn a_recording_without_a_duration_gets_no_black_poster() {
    let name = "black-live.mkv";
    assert_eq!(probe(name).unwrap().duration, None);
    assert_close(&poster(&fixture(name), 4000).unwrap(), UPRIGHT, 3, name);
}

#[test]
fn what_the_file_crops_is_neither_shown_nor_squeezed() {
    // The track header of the second one gives the size with the frame around it.
    for name in ["cropped.mp4", "cropped-full-size.mp4", "cropped.mkv"] {
        let probe = probe(name).unwrap();
        assert_eq!((probe.width, probe.height), (320, 192), "{name}");
        assert_eq!((probe.coded_width, probe.coded_height), (352, 240));
        let picture = poster(&fixture(name), 4000).unwrap();
        assert_eq!((picture.width, picture.height), (320, 192), "{name}");
        assert_close(&picture, UPRIGHT, 3, name);
        // The colors reach into the corners, so the frame around them is gone.
        let corner = |x: u32, y: u32| {
            let at = (y * picture.width + x) as usize * 4;
            [2, 1, 0].map(|channel| picture.bgra[at + channel])
        };
        let corners = [(3, 3), (316, 3), (3, 188), (316, 188)].map(|(x, y)| corner(x, y));
        for (found, expected) in corners.iter().flatten().zip(UPRIGHT.iter().flatten()) {
            assert!(found.abs_diff(*expected) <= 6, "{name}: {corners:?}");
        }
    }
    for name in ["cropped.mp4", "cropped-full-size.mp4"] {
        let expected = reference(&fixture(name));
        assert_eq!((expected.width, expected.height), (320, 192));
        assert_close(&expected, UPRIGHT, 3, "AVFoundation");
    }
}

#[test]
fn a_size_that_no_frame_could_have_is_not_believed() {
    let probe = probe("huge.mp4").unwrap();
    assert_eq!((probe.width, probe.height), (320, 192));
    let picture = poster(&fixture("huge.mp4"), 4000).unwrap();
    let expected = reference(&fixture("huge.mp4"));
    assert_eq!(
        (picture.width, picture.height),
        (expected.width, expected.height)
    );
}

#[test]
fn the_primaries_of_pal_and_ntsc_are_told_apart() {
    for (name, movie, primaries) in [
        ("pal.mp4", "pal.mp4", Primaries::Bt601Pal),
        ("pal.mkv", "pal.mp4", Primaries::Bt601Pal),
        ("ntsc.mp4", "ntsc.mp4", Primaries::Bt601),
    ] {
        assert_eq!(probe(name).unwrap().color.primaries, primaries, "{name}");
        let expected = reference(&fixture(movie)).quarters();
        assert_close(&poster(&fixture(name), 4000).unwrap(), expected, 3, name);
    }
}

#[test]
fn opening_a_file_can_be_cancelled_and_does_not_read_all_of_it() {
    // An EBML header, and then nothing but empty elements.
    let mut bytes = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80];
    bytes.extend([0xEC, 0x80].repeat(16 << 20));
    let copy = Copy::with("empty-elements.mkv", &bytes);
    let start = std::time::Instant::now();
    let result = video::probe(&copy.0, &AtomicBool::new(false));
    assert_eq!(result.err(), Some(MediaError::Corrupt));
    assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn the_longest_side_is_limited_and_never_enlarged() {
    for (name, side, size) in [
        ("h264.mkv", 100, (100, 60)),
        ("turned-90.mov", 100, (60, 100)),
        ("h264.mp4", 9000, (320, 192)),
        ("h264.mp4", 0, (1, 1)),
    ] {
        let picture = poster(&fixture(name), side).unwrap();
        assert_eq!((picture.width, picture.height), size, "{name} at {side}");
    }
}

#[test]
fn failures_are_told_apart() {
    let missing = MediaError::Unavailable(std::io::ErrorKind::NotFound);
    assert_eq!(poster(&fixture("missing.mp4"), 64).err(), Some(missing));
    assert_eq!(poster(&fixture("missing.mkv"), 64).err(), Some(missing));
    // Files with only sound are not damaged.
    for name in ["sound-only.mp4", "sound-only.mkv", "generate.sh"] {
        let unsupported = Some(MediaError::Unsupported);
        assert_eq!(probe(name).err(), unsupported, "{name}");
        assert_eq!(poster(&fixture(name), 64).err(), unsupported, "{name}");
    }
    let whole = fs::read(fixture("sound-only.mp4")).unwrap();
    let cut = Copy::with("cut.mp4", &whole[..whole.len() / 2]);
    assert_eq!(poster(&cut.0, 64).err(), Some(MediaError::Corrupt));
    // Neither is what its name says.
    let text = Copy::with("not-a-movie.mkv", b"plain text, and long enough to look at");
    assert_eq!(poster(&text.0, 64).err(), Some(MediaError::Unsupported));
    let text = Copy::with("not-a-movie.mp4", b"plain text, and long enough to look at");
    assert_eq!(poster(&text.0, 64).err(), Some(MediaError::Corrupt));
    let empty = Copy::with("empty.mkv", b"");
    assert_eq!(poster(&empty.0, 64).err(), Some(MediaError::Corrupt));

    let stopped = AtomicBool::new(true);
    for name in ["h264.mp4", "h264.mkv"] {
        let result = video::poster(&fixture(name), 64, &stopped);
        assert_eq!(result.err(), Some(MediaError::Cancelled));
        let result = video::probe(&fixture(name), &stopped);
        assert_eq!(result.err(), Some(MediaError::Cancelled));
    }
}

#[test]
fn links_are_not_followed() {
    for name in ["h264.mp4", "h264.mkv"] {
        let link = Copy::with(name, b"");
        fs::remove_file(&link.0).unwrap();
        std::os::unix::fs::symlink(fixture(name), &link.0).unwrap();
        assert_eq!(poster(&link.0, 64).err(), Some(MediaError::Unsupported));
    }
}

#[test]
fn a_file_that_changes_meanwhile_gives_no_poster() {
    for name in ["h264.mp4", "h264.mkv"] {
        let copy = Copy::with(name, &fs::read(fixture(name)).unwrap());
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    // Changes the times and nothing that is read.
                    let file = fs::File::options().append(true).open(&copy.0).unwrap();
                    std::io::Write::write_all(&mut &file, &[0]).unwrap();
                    thread::sleep(Duration::from_micros(200));
                }
            });
            let result = poster(&copy.0, 64);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(result.err(), Some(MediaError::ChangedWhileReading));
        });
        assert!(poster(&copy.0, 64).is_ok());
    }
}

/// Damages whole files, so that CoreMedia and the decoder see it too. They may
/// refuse or show something, but must return.
#[test]
fn damaged_files_end_in_an_answer() {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let mut answers = [0; 2];
    for name in [
        "h264.mkv",
        "hevc10.mkv",
        "h264.mp4",
        "pq.mp4",
        "one-key.mp4",
    ] {
        let whole = fs::read(fixture(name)).unwrap();
        for _ in 0..60 {
            let mut bytes = whole.clone();
            for _ in 0..=random(12) {
                let at = random(bytes.len());
                bytes[at] = random(256) as u8;
            }
            if random(4) == 0 {
                bytes.truncate(random(whole.len()) + 1);
            }
            let copy = Copy::with(name, &bytes);
            let _ = video::probe(&copy.0, &AtomicBool::new(false));
            answers[usize::from(poster(&copy.0, 64).is_ok())] += 1;
        }
    }
    assert!(answers[0] > 20 && answers[1] > 20, "{answers:?}");
}

#[test]
fn a_large_poster_stays_within_the_estimate() {
    let path = support::repository("fixtures/generated-lod-test-1080p.mp4");
    let probe = video::probe(&path, &AtomicBool::new(false)).unwrap();
    assert_eq!((probe.width, probe.height), (1920, 1080));
    let picture = poster(&path, 512).unwrap();
    assert_eq!((picture.width, picture.height), (512, 288));
    let small = working_bytes(&probe, 256);
    let large = working_bytes(&probe, 4096);
    assert!(small < large && large < 128 << 20, "{small} {large}");
}

#[test]
fn a_video_is_described_by_its_headers() {
    use visual_manager_media::Origin;
    let lines = |name: &str| {
        let details = details(&fixture(name), &AtomicBool::new(false)).unwrap();
        assert_eq!(details.origin, Origin::Frame);
        let lines = details.lines().into_iter();
        let lines = lines.map(|line| format!("{}: {}", line.label, line.value.unwrap_or_default()));
        lines.collect::<Vec<_>>().join("; ")
    };
    let mp4 = lines("h264.mp4");
    assert!(mp4.starts_with("Kind: MPEG-4 video; Size: "), "{mp4}");
    assert!(
        mp4.contains("Codec: H.264") && mp4.contains("Length: 0:0"),
        "{mp4}"
    );
    assert!(lines("h264.mov").contains("QuickTime"));
    assert!(lines("hlg.mkv").contains("HDR shown as SDR"));
}
