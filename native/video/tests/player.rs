//! Playback of small synthetic videos with a clock that the test turns.
#![cfg(target_os = "macos")]
#![expect(dead_code, reason = "the support module serves two tests")]

#[path = "support/playing.rs"]
mod playing;
mod support;

use std::{
    thread,
    time::{Duration, Instant},
};

use playing::{MS, first, quarters, settle, wait};
use support::{Copy, fixture};
use visual_manager_video::{
    MediaError,
    player::{Options, Player},
};

fn open(name: &str) -> Player {
    Player::open(fixture(name), Options::default())
}

#[test]
fn every_frame_is_shown_once_and_in_order() {
    // The trimmed file has 36 samples, and the first six are only for others.
    for (name, frames) in [("h264.mkv", 48), ("h264.mp4", 48), ("trimmed.mp4", 30)] {
        let mut player = open(name);
        let start = Instant::now();
        player.play(start);
        let mut times = vec![first(&mut player, start).time];
        for tick in 1..260 {
            settle(&player);
            let now = start + tick * 8 * MS;
            times.extend(player.advance(now).map(|picture| picture.time));
        }
        assert!(player.has_ended());
        assert_eq!(times.len(), frames, "{name}");
        assert_eq!(times[0], Duration::ZERO, "{name}");
        assert!(times.is_sorted_by(|a, b| a < b), "{name}: {times:?}");
        let stats = player.stats();
        assert_eq!((stats.dropped, stats.unordered, stats.failed), (0, 0, 0));
        assert_eq!((stats.shown, stats.stalls), (frames as u64, 0));
    }
}

#[test]
fn a_late_presenter_gets_the_newest_frame_that_is_due() {
    let mut player = open("h264.mkv");
    let start = Instant::now();
    player.play(start);
    first(&mut player, start);
    settle(&player);
    // Four frames are due by now.
    let picture = player.advance(start + 170 * MS).unwrap();
    assert_eq!(picture.time, 167 * MS);
    assert_eq!(player.stats().dropped, 3);
    assert!(player.advance(start + 171 * MS).is_none());
}

#[test]
fn a_pause_holds_the_frame_and_the_time() {
    let mut player = open("h264.mkv");
    let start = Instant::now();
    assert_eq!(first(&mut player, start).time, Duration::ZERO);
    settle(&player);
    // It opens paused.
    assert!(player.advance(start + 5_000 * MS).is_none());
    player.play(start);
    assert!(player.advance(start + 50 * MS).is_some());
    player.pause(start + 60 * MS);
    assert!(player.advance(start + 900 * MS).is_none());
    assert_eq!(player.position(start + 900 * MS), 60 * MS);
    player.play(start + 1_000 * MS);
    assert!(player.advance(start + 1_010 * MS).is_none());
    let picture = player.advance(start + 1_030 * MS).unwrap();
    assert_eq!(picture.time, 83 * MS);
}

#[test]
fn a_seek_shows_the_frame_of_that_time() {
    for name in ["h264.mkv", "live.mkv", "h264.mp4"] {
        let mut player = open(name);
        let now = Instant::now();
        first(&mut player, now);
        // Between two frames, on one, after the last one, and back at the start.
        for (target, expected) in [(1_270, 1_250), (500, 500), (60_000, 1_958), (0, 0)] {
            player.seek(target * MS);
            assert!(player.is_waiting());
            assert_eq!(player.position(now), target * MS);
            let time = first(&mut player, now).time;
            assert!(
                time.abs_diff(expected * MS) < MS,
                "{name} {target}: {time:?}"
            );
            assert!(!player.is_waiting());
        }
    }
}

#[test]
fn the_clock_starts_with_the_first_frame_after_a_seek() {
    let mut player = open("h264.mkv");
    let start = Instant::now();
    player.play(start);
    first(&mut player, start);
    player.seek(1_000 * MS);
    // The disk takes three seconds.
    let late = start + 3_000 * MS;
    assert_eq!(player.position(late), 1_000 * MS);
    assert_eq!(first(&mut player, late).time, 1_000 * MS);
    settle(&player);
    assert_eq!(player.position(late + 40 * MS), 1_040 * MS);
    assert_eq!(player.stats().dropped, 0);
}

#[test]
fn only_the_last_of_many_seeks_is_shown() {
    let mut player = open("h264.mkv");
    let now = Instant::now();
    player.play(now);
    for round in 0..200_u32 {
        player.seek(round * 7 % 1_900 * MS);
        if round % 5 == 0 {
            thread::sleep(MS);
            let _ = player.advance(now);
        }
    }
    player.seek(1_500 * MS);
    let picture = first(&mut player, now);
    assert_eq!((picture.time, picture.generation), (1_500 * MS, 201));
}

#[test]
fn a_long_delay_sets_the_clock_back_instead_of_dropping_on() {
    let mut player = open("h264.mkv");
    let start = Instant::now();
    player.play(start);
    first(&mut player, start);
    settle(&player);
    let late = start + 1_500 * MS;
    let time = player.advance(late).unwrap().time;
    assert!(time < 300 * MS);
    assert_eq!(player.position(late), time);
    assert_eq!(player.stats().stalls, 1);
}

#[test]
fn surfaces_have_the_colors_that_gpui_expects() {
    let upright = [[198, 35, 35], [35, 169, 73], [35, 72, 198], [139, 139, 139]];
    let left = [[35, 72, 198], [198, 35, 35], [139, 139, 139], [35, 169, 73]];
    for (name, expected) in [
        ("h264.mkv", upright),
        ("h264.mp4", upright),
        ("full-range.mp4", upright),
        ("hevc10.mkv", upright),
        ("turned-90.mov", left),
    ] {
        let mut player = open(name);
        let now = Instant::now();
        player.seek(700 * MS);
        let found = quarters(&first(&mut player, now));
        let close = found
            .iter()
            .flatten()
            .zip(expected.iter().flatten())
            .all(|(found, expected): (&u8, &u8)| found.abs_diff(*expected) <= 4);
        assert!(close, "{name}: {found:?} instead of {expected:?}");
    }
    // HDR looks like its poster.
    for name in ["pq.mkv", "hlg.mp4"] {
        let mut player = open(name);
        let found = quarters(&first(&mut player, Instant::now()));
        support::assert_close(
            &support::poster(&fixture(name), 4000).unwrap(),
            found,
            4,
            name,
        );
    }
}

#[test]
fn a_surface_is_no_larger_than_asked_for() {
    let options = Options {
        max_pixel: 100,
        ..Options::default()
    };
    let mut player = Player::open(fixture("turned-90.mov"), options);
    let picture = first(&mut player, Instant::now());
    assert_eq!(picture.size(), (60, 100));
}

#[test]
fn failures_reach_the_presenter() {
    let garbage = Copy::with("garbage.mkv", b"nothing that could be played");
    for (path, expected) in [
        (
            fixture("missing.mp4"),
            MediaError::Unavailable(std::io::ErrorKind::NotFound),
        ),
        (garbage.0.clone(), MediaError::Unsupported),
    ] {
        let mut player = Player::open(path, Options::default());
        wait("a failure", || player.failure().is_some());
        assert_eq!(player.failure(), Some(expected));
        assert!(player.advance(Instant::now()).is_none());
        player.seek(MS);
        player.play(Instant::now());
    }
}

/// Plays to the end with a clock that never outruns the decoder, and returns the
/// times of the frames.
fn play_through(player: &mut Player, start: Instant) -> Vec<Duration> {
    player.play(start);
    let mut times = vec![first(player, start).time];
    let mut now = start;
    while !player.has_ended() {
        settle(player);
        now += 8 * MS;
        times.extend(player.advance(now).map(|picture| picture.time));
        assert!(now < start + 60_000 * MS, "nothing moves after {times:?}");
    }
    times
}

#[test]
fn a_seek_into_a_long_frame_shows_that_frame() {
    // The last red frame starts at 0.97 seconds and the next one at 10.
    for name in ["hold.mp4", "hold.mkv"] {
        for playing in [false, true] {
            let mut player = open(name);
            let now = Instant::now();
            if playing {
                player.play(now);
            }
            first(&mut player, now);
            player.seek(5_000 * MS);
            let time = first(&mut player, now).time;
            assert!(time.abs_diff(967 * MS) < MS, "{name}: {time:?}");
            assert_eq!(player.position(now), 5_000 * MS);
        }
    }
}

#[test]
fn a_clip_cut_inside_a_long_frame_begins_with_that_frame() {
    let red = [[198, 35, 35]; 4];
    // The green frames start after five seconds, or not before the end.
    for (name, frames) in [("hold-part.mp4", 31), ("hold-still.mp4", 1)] {
        let mut player = open(name);
        let start = Instant::now();
        let picture = first(&mut player, start);
        assert_eq!(picture.time, Duration::ZERO, "{name}");
        let found = quarters(&picture);
        let mut levels = found.iter().flatten().zip(red.iter().flatten());
        assert!(levels.all(|(a, b)| a.abs_diff(*b) <= 5), "{found:?}");
        player.seek(Duration::ZERO);
        let times = play_through(&mut player, start);
        assert_eq!((times.len(), times[0]), (frames, Duration::ZERO), "{name}");
    }
}

#[test]
fn a_seek_beyond_the_end_of_a_cut_clip_shows_its_last_frame() {
    let mut player = open("cut-end.mp4");
    let now = Instant::now();
    first(&mut player, now);
    for target in [470, 500, 1_100, 60_000] {
        player.seek(target * MS);
        let time = first(&mut player, now).time;
        assert!(time.abs_diff(458 * MS) < MS, "{target}: {time:?}");
        wait("the end", || player.has_ended());
        assert_eq!(player.failure(), None);
    }
}

#[test]
fn nothing_is_decoded_after_the_end_of_a_cut_clip() {
    let mut player = open("cut-end.mp4");
    let times = play_through(&mut player, Instant::now());
    assert_eq!(times.len(), 12);
    assert!(times.is_sorted_by(|a, b| a < b), "{times:?}");
    let stats = player.stats();
    assert!(stats.decoded + stats.skipped <= 14, "{stats:?}");
}

#[test]
fn a_video_of_which_nothing_can_be_decoded_fails() {
    let mut player = open("spoiled.mp4");
    for _ in 0..2 {
        wait("a failure", || player.failure().is_some());
        assert_eq!(player.failure(), Some(MediaError::Corrupt));
        assert!(player.has_ended());
        assert!(player.advance(Instant::now()).is_none());
        // Another place is tried, and the same happens there.
        player.seek(1_000 * MS);
    }
}

#[test]
fn a_file_that_starts_late_moves_as_soon_as_it_is_played() {
    for (name, begin) in [("late.mkv", 10_000), ("late.mp4", 1_000)] {
        let mut player = open(name);
        let start = Instant::now();
        // The first frame is there before anybody presses play.
        assert_eq!(first(&mut player, start).time, begin * MS, "{name}");
        assert_eq!(player.position(start), begin * MS);
        settle(&player);
        player.play(start);
        let next = player.advance(start + 50 * MS).unwrap().time;
        assert!(next.abs_diff((begin + 42) * MS) < MS, "{name}: {next:?}");
    }
}

#[test]
fn a_recording_that_ends_in_zeros_or_within_a_frame_plays_to_its_end() {
    let whole = std::fs::read(fixture("live.mkv")).unwrap();
    let zeros = [&whole[..], &[0; 4096]].concat();
    for (bytes, frames) in [(&zeros[..], 48), (&whole[..whole.len() - 3], 47)] {
        let copy = Copy::with("interrupted.mkv", bytes);
        let mut player = Player::open(copy.0.clone(), Options::default());
        let start = Instant::now();
        assert_eq!(play_through(&mut player, start).len(), frames);
        assert_eq!(player.failure(), None);
        player.seek(200 * MS);
        let time = first(&mut player, start).time;
        assert!(time.abs_diff(167 * MS) < MS, "{time:?}");
        player.seek(60_000 * MS);
        assert!(first(&mut player, start).time > 1_900 * MS);
    }
}

#[test]
fn damage_in_the_middle_shows_what_is_before_and_a_seek_goes_on() {
    let mut bytes = std::fs::read(fixture("h264.mkv")).unwrap();
    // No element starts like this.
    let blocks: Vec<usize> = (40..bytes.len() - 6)
        .filter(|at| match bytes[*at..at + 4] {
            // Sizes of one and of two bytes, and then the track.
            [0xA3, 0x80..=0xFF, 0x81, _] | [0xA3, 0x40..0x80, _, 0x81] => true,
            _ => false,
        })
        .collect();
    assert_eq!(blocks.len(), 48);
    bytes[blocks[30]] = 0;
    let copy = Copy::with("damaged.mkv", &bytes);
    let mut player = Player::open(copy.0.clone(), Options::default());
    let start = Instant::now();
    player.play(start);
    let (mut shown, mut now) = (0, start);
    wait("the end", || {
        now += MS;
        shown += usize::from(player.advance(now).is_some());
        player.has_ended()
    });
    assert_eq!(shown, 30);
    assert_eq!(player.failure(), Some(MediaError::Corrupt));
    player.seek(500 * MS);
    assert_eq!(player.failure(), None);
    assert_eq!(first(&mut player, now).time, 500 * MS);
}

#[test]
fn closing_ends_the_thread_whatever_it_is_doing() {
    for delay in [0, 1, 3, 10, 40, 100] {
        let mut player = open("h264.mp4");
        thread::sleep(delay * MS);
        if delay % 2 == 0 {
            player.seek(1_000 * MS);
        }
        let start = Instant::now();
        let thread = player.close().unwrap();
        assert!(start.elapsed() < 5 * MS, "closing waited");
        wait("the thread", || thread.is_finished());
        thread.join().unwrap();
    }
}

/// A frame that was queued before the size changed stays on screen after a pause.
#[test]
fn a_still_frame_has_the_size_that_was_asked_for_last() {
    let options = Options {
        max_pixel: 480,
        ..Options::default()
    };
    let mut player = Player::open(fixture("count-h264-1080p30.mp4"), options);
    let start = Instant::now();
    player.play(start);
    assert_eq!(first(&mut player, start).size().0, 480);
    settle(&player);
    player.reshape(1920, 0, start);
    assert!(player.advance(start + 40 * MS).is_some());
    player.pause(start + 40 * MS);
    let still = first(&mut player, start);
    assert_eq!((still.size().0, still.time.as_millis()), (1920, 33));
    // Once, and not again and again.
    assert!(!player.is_waiting());
    player.pause(start);
    assert!(!player.is_waiting() && player.advance(start + 80 * MS).is_none());
}

#[test]
fn a_file_that_was_cut_short_has_changed_and_is_not_damaged() {
    let mut failed = 0;
    for name in [
        "cut-to-black.mp4",
        "count-h264-4k60.mp4",
        "count-h264-1080p60.mkv",
    ] {
        for round in 0..4 {
            let copy = Copy::with(name, &std::fs::read(fixture(name)).unwrap());
            let mut player = Player::open(copy.0.clone(), Options::default());
            let start = Instant::now();
            first(&mut player, start);
            player.play(start);
            thread::sleep(MS * round * 4);
            let file = std::fs::File::options().write(true).open(&copy.0);
            file.unwrap().set_len(100).unwrap();
            wait("the end", || {
                player.advance(start + start.elapsed() * 10);
                player.has_ended()
            });
            if let Some(error) = player.failure() {
                assert_eq!(error, MediaError::ChangedWhileReading, "{name} {round}");
                failed += 1;
            }
        }
    }
    // Some are in memory before they are cut.
    assert!(failed > 0);
}
