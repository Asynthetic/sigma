//! Measures playback of the selected video, for `--features workloads` builds. The
//! files are only read.
//!
//! `VISUAL_MANAGER_WATCH` names a video or a folder. `VISUAL_MANAGER_SECONDS` says
//! for how long, a minute by default; `1800` makes an endurance run. Each round
//! takes the next video: it selects it, plays, pauses, clicks on [`SEEKS`] places of
//! the track, and goes on to the next one, whose player opens while this one still
//! closes. A line of CSV follows each round and one everything.
//!
//! - `first` is the time from the command until the first frame is handed to GPUI,
//!   `seek` that from a click. Both are seen at frames of the display, so they are
//!   up to one of these too long. When the display shows the frame is not visible
//!   here.
//! - `jitter` is how much later or earlier than its time stamp a frame came after
//!   the one before. The display alone causes up to one of its frames.
//! - `footprint_mib` contains `previews_mib`, which grow with every video seen.
//!   Compare the difference in the first line, before anything has played, with that
//!   in the last, after everything was closed.
//! - `draw` is GPUI's work on the main thread for one frame of the window.
//!
//! Keep the window in front. macOS asks for no frames while it is covered, so the
//! session stands still then.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    App, Entity, InputEvent, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Window,
    profiler::{FrameTimingCollector, set_trace_enabled},
};
use visual_manager_core::{scene::ObjectId, workspace::Ingestion};
use visual_manager_video::player::{Player, Stats};

use crate::{
    browse::footprint,
    pictures,
    view::WorkspaceView,
    workload::{Frames, at},
};

/// Clicks on the track per round.
const SEEKS: usize = 10;
const PLAY: Duration = Duration::from_secs(4);
const PAUSE: Duration = Duration::from_millis(300);
/// Nothing may take longer than this. The round ends then.
const PATIENCE: Duration = Duration::from_secs(20);
/// Until threads have ended and Metal has let go of the last frames.
const REST: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Until the folder has been read.
    Read,
    /// Until the selected video has its poster.
    Poster,
    /// Until the first frame.
    First,
    Play,
    Pause,
    /// Until the frame of this click has arrived.
    Seek(usize),
    Rest,
}

/// What a round, or all of them, came to.
#[derive(Clone, Default)]
struct Measured {
    first: Vec<Duration>,
    seeks: Vec<Duration>,
    jitter: Vec<Duration>,
    draws: Vec<Duration>,
    shown: u64,
    dropped: u64,
    late_draws: usize,
}

struct Watch {
    view: Entity<WorkspaceView>,
    /// Only this one, if a file was named.
    only: Option<PathBuf>,
    videos: Vec<ObjectId>,
    round: usize,
    phase: Phase,
    /// When the phase began.
    since: Instant,
    started: Instant,
    length: Duration,
    /// When the last frame came, its time and its generation.
    last: Option<(Instant, Duration, u64)>,
    measured: Measured,
    total: Measured,
    collector: FrameTimingCollector,
    random: u64,
    inactive: bool,
}

fn requested() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("VISUAL_MANAGER_WATCH")?);
    Some(std::path::absolute(&path).unwrap_or(path))
}

/// The folder to open, if this session is asked for.
pub fn folder() -> Option<PathBuf> {
    let path = requested()?;
    match path.is_dir() {
        true => Some(path),
        false => Some(path.parent()?.into()),
    }
}

/// Returns whether this session was asked for.
pub fn start(view: &Entity<WorkspaceView>, window: &mut Window) -> bool {
    let Some(path) = requested() else {
        return false;
    };
    let seconds = std::env::var("VISUAL_MANAGER_SECONDS").ok();
    let seconds = seconds.and_then(|value| value.parse().ok()).unwrap_or(60);
    println!(
        "round,video,seconds,width,height,rate,surface,first_ms,seek_p50,seek_p95,seek_p99,\
         seek_max,shown,dropped,jitter_p50,jitter_p95,jitter_p99,draw_p50,draw_p99,draw_max,\
         late_draws,open,closing,previews_mib,footprint_mib,active,end"
    );
    set_trace_enabled(true);
    let now = Instant::now();
    let watch = Watch {
        view: view.clone(),
        only: path.is_file().then_some(path),
        videos: Vec::new(),
        round: 0,
        phase: Phase::Read,
        since: now,
        started: now,
        length: Duration::from_secs(seconds),
        last: None,
        measured: Measured::default(),
        total: Measured::default(),
        collector: FrameTimingCollector::new(),
        random: 1,
        inactive: false,
    };
    watch.next(window);
    true
}

impl Watch {
    fn next(self, window: &mut Window) {
        window.on_next_frame(move |window, cx| self.step(window, cx));
    }

    fn enter(&mut self, phase: Phase) {
        (self.phase, self.since) = (phase, Instant::now());
    }

    fn step(mut self, window: &mut Window, cx: &mut App) {
        self.observe(cx);
        self.inactive |= self.phase != Phase::Read && !window.is_window_active();
        let elapsed = self.since.elapsed();
        let view = self.view.read(cx);
        let trouble = view.playback.trouble();
        let player = view.playback.player();
        let arrived = player.is_some_and(|player| !player.is_waiting());
        let playing = player.is_some_and(Player::is_playing);
        match self.phase {
            Phase::Read => {
                let read = matches!(view.workspace.ingestion(), Ingestion::Ended(..));
                if read {
                    self.videos = self.find(cx);
                    if self.videos.is_empty() {
                        eprintln!("There is no video to watch.");
                        return cx.quit();
                    }
                    self.select(cx);
                } else if elapsed > PATIENCE {
                    eprintln!("The folder does not answer.");
                    return cx.quit();
                }
            }
            Phase::Poster => {
                if view.has_controls() && view.previews.is_settled() {
                    if self.round == 0 {
                        self.report("before", &mut Measured::default(), "", cx);
                    }
                    self.collector = FrameTimingCollector::new();
                    self.toggle(cx);
                    self.enter(Phase::First);
                } else if elapsed > PATIENCE || view.is_unplayable() {
                    self.finish("no poster", window, cx);
                }
            }
            Phase::First if arrived => {
                self.measured.first.push(elapsed);
                self.enter(Phase::Play);
            }
            Phase::Play if elapsed >= PLAY && playing => {
                self.toggle(cx);
                self.enter(Phase::Pause);
            }
            // A short one starts over.
            Phase::Play if player.is_some() && !playing => self.toggle(cx),
            Phase::Pause if elapsed >= PAUSE => self.seek(0, window, cx),
            Phase::Seek(index) if arrived => {
                self.measured.seeks.push(elapsed);
                match index + 1 {
                    SEEKS => self.finish("done", window, cx),
                    next => self.seek(next, window, cx),
                }
            }
            Phase::Rest if elapsed >= REST => {
                let mut total = std::mem::take(&mut self.total);
                self.report("all", &mut total, "done", cx);
                return cx.quit();
            }
            Phase::Rest => {}
            _ => {
                if let Some(reason) = trouble {
                    self.finish(reason, window, cx);
                } else if elapsed > PATIENCE {
                    self.finish("too slow", window, cx);
                }
            }
        }
        self.next(window);
    }

    /// The videos on the canvas, or the one that was named.
    fn find(&self, cx: &App) -> Vec<ObjectId> {
        let workspace = &self.view.read(cx).workspace;
        let objects = workspace.scene().objects().iter().map(|object| object.id);
        let is_wanted = |object: &ObjectId| {
            workspace.locator(*object).is_some_and(|locator| {
                let path = locator.as_path();
                pictures::is_video(path) && self.only.as_ref().is_none_or(|only| only == path)
            })
        };
        objects.filter(is_wanted).collect()
    }

    /// Selects the video of this round, enlarged as far as it fits.
    fn select(&mut self, cx: &mut App) {
        let video = self.videos[self.round % self.videos.len()];
        self.view.update(cx, |view, cx| {
            if view.canvas.selection().ids() == [video] {
                // The only one. Its player has to go, too.
                view.playback.stop();
            }
            view.canvas.select([video].into_iter().collect());
            let scene = view.workspace.scene_mut();
            view.canvas.fit_selection(scene);
            let (bounds, screen) = (scene.get(video).map(|it| it.bounds), view.canvas.viewport());
            if let Some(bounds) = bounds {
                let zoom = (screen.width / bounds.width).min(screen.height / bounds.height);
                let factor = 0.9 * zoom / view.canvas.camera().zoom();
                view.canvas.zoom_by(scene, factor);
            }
            cx.notify();
        });
        self.last = None;
        self.enter(Phase::Poster);
    }

    fn toggle(&self, cx: &mut App) {
        self.view.update(cx, |view, cx| view.toggle_video(cx));
    }

    /// Clicks on a place of the track that is the same in every session.
    fn seek(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        // Knuth's MMIX constants. The high bits are the good ones.
        let next = self.random.wrapping_mul(6_364_136_223_846_793_005);
        self.random = next.wrapping_add(1_442_695_040_888_963_407);
        let part = (self.random >> 40) as f64 / f64::from(1 << 24);
        let Some(position) = self.view.read(cx).on_track(part) else {
            return self.finish("no track", window, cx);
        };
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        let press = MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        };
        let release = MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        };
        self.enter(Phase::Seek(index));
        window.dispatch_event(press.to_platform_input(), cx);
        window.dispatch_event(release.to_platform_input(), cx);
        // The player learns of it now instead of with the next frame, so that it is
        // not taken for one that has arrived.
        self.view
            .update(cx, |view, cx| view.follow_video(window, cx));
    }

    /// Notes a new frame.
    fn observe(&mut self, cx: &App) {
        let player = self.view.read(cx).playback.player();
        let Some(shown) = player.and_then(Player::shown) else {
            return;
        };
        let (now, playing) = (Instant::now(), player.is_some_and(Player::is_playing));
        match self.last {
            Some((_, time, generation)) if (time, generation) == (shown.time, shown.generation) => {
                return;
            }
            Some((then, time, generation)) if generation == shown.generation && playing => {
                let due = shown.time.saturating_sub(time);
                self.measured.jitter.push((now - then).abs_diff(due));
            }
            _ => {}
        }
        self.last = Some((now, shown.time, shown.generation));
    }

    /// Reports the round and begins the next one, or rests if time is up.
    fn finish(&mut self, end: &str, window: &mut Window, cx: &mut App) {
        let mut measured = std::mem::take(&mut self.measured);
        let frames = Frames::collect(&mut self.collector, window);
        // Only those that took longer than the display waits. While a video plays,
        // most frames of the display have nothing new, so intervals say nothing.
        let refresh = frames.refresh;
        let is_late = |draw: &&Duration| !refresh.is_zero() && **draw > refresh;
        measured.late_draws = frames.draws.iter().filter(is_late).count();
        measured.draws = frames.draws;
        let player = self.view.read(cx).playback.player();
        let Stats { shown, dropped, .. } = player.map(Player::stats).unwrap_or_default();
        (measured.shown, measured.dropped) = (shown, dropped);
        self.report(&self.round.to_string(), &mut measured, end, cx);

        let total = &mut self.total;
        total.first.append(&mut measured.first);
        total.seeks.append(&mut measured.seeks);
        total.jitter.append(&mut measured.jitter);
        total.draws.append(&mut measured.draws);
        total.shown += measured.shown;
        total.dropped += measured.dropped;
        total.late_draws += measured.late_draws;
        self.round += 1;
        if self.started.elapsed() < self.length {
            return self.select(cx);
        }
        self.view.update(cx, |view, cx| {
            view.canvas.select(std::iter::empty().collect());
            cx.notify();
        });
        self.enter(Phase::Rest);
    }

    fn report(&self, round: &str, measured: &mut Measured, end: &str, cx: &App) {
        let view = self.view.read(cx);
        let player = view.playback.player();
        let probe = player.and_then(Player::probe);
        let (width, height) = probe.map_or((0, 0), |probe| (probe.width, probe.height));
        let rate = probe.and_then(|probe| probe.frame_rate).unwrap_or_default();
        let surface = player.and_then(Player::shown).map(|shown| shown.size());
        let (across, down) = surface.unwrap_or_default();
        let (open, closing) = view.playback.players();
        // Names of files stay out of it.
        println!(
            "{round},{},{:.0},{width},{height},{rate:.2},{across}x{down},{:.1},{:.1},{:.1},{:.1},\
             {:.1},{},{},{:.1},{:.1},{:.1},{:.2},{:.2},{:.2},{},{open},{closing},{},{},{},{end}",
            self.round % self.videos.len(),
            self.started.elapsed().as_secs_f64(),
            at(&mut measured.first, 50),
            at(&mut measured.seeks, 50),
            at(&mut measured.seeks, 95),
            at(&mut measured.seeks, 99),
            at(&mut measured.seeks, 100),
            measured.shown,
            measured.dropped,
            at(&mut measured.jitter, 50),
            at(&mut measured.jitter, 95),
            at(&mut measured.jitter, 99),
            at(&mut measured.draws, 50),
            at(&mut measured.draws, 99),
            at(&mut measured.draws, 100),
            measured.late_draws,
            view.previews.stats().held_bytes >> 20,
            footprint(),
            !self.inactive,
        );
    }
}
