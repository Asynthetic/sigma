//! Which frame a seek shows, in every container, codec, size and rate, and what
//! happens to files that cannot be played or change meanwhile. The frames carry
//! their number, so a wrong picture with the right time is noticed as well.
#![cfg(target_os = "macos")]
#![expect(dead_code, reason = "the support modules serve several tests")]

#[path = "support/playing.rs"]
mod playing;
mod support;

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use objc2_core_video::{
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use playing::{MS, first, quarters, settle, wait};
use support::{Copy, fixture};
use visual_manager_video::{
    MediaError,
    player::{Options, Picture, Player},
};

/// Containers round to a millisecond, some of them down.
const ROUNDING: Duration = Duration::from_micros(1_500);

/// The number that a frame carries, if it is upright.
fn number(picture: &Picture) -> usize {
    let (width, height) = picture.size();
    let surface = &picture.surface;
    // SAFETY: the positions are inside the first plane, which is locked.
    unsafe {
        CVPixelBufferLockBaseAddress(surface, CVPixelBufferLockFlags::ReadOnly);
        let base = CVPixelBufferGetBaseAddressOfPlane(surface, 0).cast::<u8>();
        let row = CVPixelBufferGetBytesPerRowOfPlane(surface, 0) * (height as usize / 4);
        let bar = |bit: usize| *base.add(row + width as usize * (2 * bit + 1) / 16) > 128;
        let number = (0..8).map(|bit| usize::from(bar(bit)) << bit).sum();
        CVPixelBufferUnlockBaseAddress(surface, CVPixelBufferLockFlags::ReadOnly);
        number
    }
}

struct Clip {
    name: &'static str,
    frames: usize,
    start: fn(usize) -> Duration,
}

fn thirty(frame: usize) -> Duration {
    Duration::from_secs(1) * frame as u32 / 30
}

fn sixty(frame: usize) -> Duration {
    Duration::from_secs(1) * frame as u32 / 60
}

/// Alternately 60 and 20 ms.
fn varying(frame: usize) -> Duration {
    (frame * 40 + frame % 2 * 20) as u32 * MS
}

const CLIPS: [Clip; 7] = [
    clip("count-h264-1080p30.mp4", 60, thirty),
    clip("count-h264-1080p60.mkv", 120, sixty),
    clip("count-hevc-1080p60.mov", 120, sixty),
    clip("count-hevc-4k30.mkv", 30, thirty),
    clip("count-h264-4k60.mp4", 60, sixty),
    clip("count-vfr.mp4", 50, varying),
    clip("count-vfr.mkv", 50, varying),
];

const fn clip(name: &'static str, frames: usize, start: fn(usize) -> Duration) -> Clip {
    Clip {
        name,
        frames,
        start,
    }
}

fn open(path: &Path, max_pixel: u32) -> Player {
    let options = Options {
        max_pixel,
        ..Options::default()
    };
    Player::open(path.to_owned(), options)
}

#[test]
fn a_seek_shows_exactly_the_frame_of_its_time() {
    for clip in &CLIPS {
        let mut player = open(&fixture(clip.name), 640);
        let now = Instant::now();
        assert_eq!(number(&first(&mut player, now)), 0, "{}", clip.name);
        // Forward, back, over keyframes and to both ends.
        let frames = [1, 14, 15, 16, 29, 7, 28, 0, clip.frames - 1, 3];
        for frame in frames {
            let end = (clip.start)(frame + 1);
            for target in [(clip.start)(frame) + 2 * MS, end - 3 * MS] {
                player.seek(target);
                let picture = first(&mut player, now);
                let what = format!("{} at {target:?}", clip.name);
                assert_eq!(number(&picture), frame, "{what}");
                let off = picture.time.abs_diff((clip.start)(frame));
                assert!(off <= ROUNDING, "{what}: {:?}", picture.time);
            }
        }
    }
}

#[test]
fn every_frame_is_presented_at_its_time() {
    for clip in &CLIPS {
        let mut player = open(&fixture(clip.name), 640);
        let start = Instant::now();
        player.play(start);
        let mut shown = vec![number(&first(&mut player, start))];
        let mut now = start;
        while !player.has_ended() {
            settle(&player);
            now += 4 * MS;
            let clock = player.position(now);
            if let Some(picture) = player.advance(now) {
                let late = clock.saturating_sub((clip.start)(shown.len()));
                assert!(late < 6 * MS, "{}: {late:?} late", clip.name);
                shown.push(number(picture));
            }
        }
        assert!(shown.into_iter().eq(0..clip.frames), "{}", clip.name);
        let stats = player.stats();
        assert_eq!((stats.dropped, stats.stalls, stats.unordered), (0, 0, 0));
    }
}

#[test]
fn quarter_turns_add_to_the_rotation_of_the_file() {
    // Top left, top right, bottom left, bottom right.
    let clockwise = |[a, b, c, d]: [[u8; 3]; 4]| [c, a, d, b];
    for name in ["h264.mp4", "turned-90.mov", "turned-270.mov"] {
        let mut expected: Option<[[u8; 3]; 4]> = None;
        for turn in 0..4 {
            let options = Options {
                max_pixel: 160,
                turn,
                ..Options::default()
            };
            let mut player = Player::open(fixture(name), options);
            player.seek(700 * MS);
            let picture = first(&mut player, Instant::now());
            let found = quarters(&picture);
            let lies = (name == "h264.mp4") == (turn % 2 == 0);
            let size = if lies { (160, 96) } else { (96, 160) };
            assert_eq!(picture.size(), size, "{name} turned {turn}");
            if let Some(expected) = expected {
                let mut pairs = found.iter().flatten().zip(expected.iter().flatten());
                let close = pairs.all(|(a, b)| a.abs_diff(*b) <= 4);
                assert!(close, "{name} turned {turn}: {found:?}, not {expected:?}");
            }
            expected = Some(clockwise(found));
        }
    }
}

#[test]
fn a_seek_in_a_turned_file_shows_the_frame_of_its_time() {
    // Three more quarters put the bars upright again.
    let options = Options {
        max_pixel: 640,
        turn: 3,
        ..Options::default()
    };
    let mut player = Player::open(fixture("count-turned.mov"), options);
    for frame in [0, 45, 44, 7] {
        player.seek(thirty(frame) + 10 * MS);
        let picture = first(&mut player, Instant::now());
        assert_eq!((picture.size(), number(&picture)), ((640, 360), frame));
    }
}

#[test]
fn another_size_or_turn_needs_no_new_player() {
    let mut player = open(&fixture("count-h264-1080p30.mp4"), 320);
    let start = Instant::now();
    first(&mut player, start);
    player.seek(1_010 * MS);
    assert_eq!(first(&mut player, start).size(), (320, 180));

    // Paused, the same frame comes again.
    player.reshape(960, 0, start);
    let picture = first(&mut player, start);
    assert_eq!((picture.size(), number(&picture)), ((960, 540), 30));
    assert_eq!(player.position(start), 1_010 * MS);
    player.reshape(960, 0, start);
    assert!(!player.is_waiting(), "nothing has changed");

    // Playing, it goes on without a gap.
    player.play(start);
    settle(&player);
    player.reshape(480, 0, start);
    let (mut now, mut next, mut sizes) = (start, 31, vec![(960, 540)]);
    while next < 60 {
        settle(&player);
        now += 4 * MS;
        if let Some(picture) = player.advance(now) {
            assert_eq!(number(picture), next);
            sizes.push(picture.size());
            next += 1;
        }
    }
    sizes.dedup();
    assert_eq!(sizes, [(960, 540), (480, 270)]);

    player.reshape(480, 1, now);
    assert!(player.is_waiting(), "no frame may lie on its side");
    assert_eq!(first(&mut player, now).size(), (270, 480));
}

#[test]
fn a_file_that_changes_or_goes_away_is_a_failure() {
    let gone = MediaError::Unavailable(std::io::ErrorKind::NotFound);
    let bytes = fs::read(fixture("count-h264-1080p30.mp4")).unwrap();
    for (removed, expected) in [(false, MediaError::ChangedWhileReading), (true, gone)] {
        let copy = Copy::with("clip.mp4", &bytes);
        let mut player = open(&copy.0, 320);
        first(&mut player, Instant::now());
        match removed {
            true => fs::remove_file(&copy.0).unwrap(),
            false => fs::write(&copy.0, [&bytes[..], &[0; 16]].concat()).unwrap(),
        }
        for _ in 0..2 {
            player.seek(500 * MS);
            wait("a failure", || player.failure().is_some());
            assert_eq!(player.failure(), Some(expected));
            assert!(player.advance(Instant::now()).is_none());
        }
    }
}

#[test]
fn a_change_is_noticed_while_the_file_plays() {
    let bytes = fs::read(fixture("count-h264-1080p60.mkv")).unwrap();
    let copy = Copy::with("clip.mkv", &bytes);
    let mut player = open(&copy.0, 320);
    player.play(Instant::now());
    first(&mut player, Instant::now());
    fs::write(&copy.0, &bytes).unwrap();
    wait("a failure", || {
        let _ = player.advance(Instant::now());
        player.has_ended()
    });
    assert_eq!(player.failure(), Some(MediaError::ChangedWhileReading));
}

#[test]
fn what_macos_cannot_decode_is_unsupported() {
    for name in ["vp9.mkv", "dnxhr.mov"] {
        let player = open(&fixture(name), 640);
        wait("a failure", || player.failure().is_some());
        assert_eq!(player.failure(), Some(MediaError::Unsupported), "{name}");
    }
}

/// Overwrites the places of all chunks in the index.
fn without_places(mut bytes: Vec<u8>) -> Vec<u8> {
    let at = bytes.windows(4).position(|name| name == b"stco").unwrap();
    let size = u32::from_be_bytes(*bytes[at - 4..].first_chunk().unwrap()) as usize;
    bytes[at + 12..at - 4 + size].fill(0x7f);
    bytes
}

#[test]
fn damaged_files_show_what_is_left_or_fail_and_never_hang() {
    let whole = fs::read(fixture("count-h264-1080p30.mp4")).unwrap();
    let late_index = fs::read(fixture("count-h264-4k60.mp4")).unwrap();
    let matroska = fs::read(fixture("count-h264-1080p60.mkv")).unwrap();
    let half = |bytes: &[u8]| bytes[..bytes.len() / 2].to_vec();
    for (name, bytes, plays) in [
        ("half.mp4", half(&whole), true),
        ("no-index.mp4", half(&late_index), false),
        ("bad-index.mp4", without_places(whole), false),
        ("half.mkv", half(&matroska), true),
    ] {
        let copy = Copy::with(name, &bytes);
        let mut player = open(&copy.0, 320);
        let start = Instant::now();
        player.play(start);
        let (mut shown, mut now) = (0, start);
        wait(name, || {
            now += 4 * MS;
            shown += usize::from(player.advance(now).is_some());
            player.has_ended()
        });
        println!("{name}: {shown} frames, {:?}", player.failure());
        assert_eq!(shown > 0, plays, "{name}: {shown}");
        assert!(plays || player.failure().is_some(), "{name}");
        // Another place gives a frame or a reason.
        player.seek(1_500 * MS);
        wait(name, || {
            player.advance(now).is_some() || player.failure().is_some()
        });
        let thread = player.close().unwrap();
        wait("the thread", || thread.is_finished());
    }
}
