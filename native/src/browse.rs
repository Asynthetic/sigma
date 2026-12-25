//! Measures how previews arrive while a real folder is browsed, for
//! `--features workloads` builds. The folder is only read.
//!
//! A preview is on time when it is in memory at the frame that first shows its
//! object. Otherwise the wait is counted from that frame, in steps of one frame.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use gpui::{
    App, Entity, InputEvent, PinchEvent, ScrollDelta, ScrollEvent, Window, point,
    profiler::{FrameTimingCollector, set_trace_enabled},
    px,
};
use visual_manager_core::{identity::AssetId, previews::Stats, workspace::Ingestion};

use crate::{
    view::WorkspaceView,
    workload::{Frames, at, center},
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// From opening the folder until everything on screen is sharp.
    Open,
    /// One and a half screens per second in changing directions.
    Browse,
    /// Fifteen screens per second, faster than anything can be read.
    Rush,
    /// The rest after the rush.
    Arrive,
    /// Everything at once.
    Overview,
    /// Into one image in half a second.
    ZoomIn,
    /// Opens the folder again every 100 ms.
    Reopen,
    /// Another empty look at the last folder, to see what remains in memory.
    Rest,
}

const PHASES: [(Phase, usize); 8] = [
    (Phase::Open, 0),
    (Phase::Browse, 360),
    (Phase::Rush, 200),
    (Phase::Arrive, 0),
    (Phase::Overview, 0),
    (Phase::ZoomIn, 60),
    (Phase::Reopen, 240),
    (Phase::Rest, 0),
];

struct Session {
    view: Entity<WorkspaceView>,
    folder: PathBuf,
    phase: usize,
    step: usize,
    started: Instant,
    collector: FrameTimingCollector,
    before: Stats,
    seen: Seen,
}

/// When previews of what is on screen arrived in one phase.
#[derive(Default)]
struct Seen {
    /// Another app was in front for a while. macOS then draws covered windows at
    /// a quarter of the rate, so the phase says nothing about speed.
    inactive: bool,
    blank_since: HashMap<AssetId, Instant>,
    blurred_since: HashMap<AssetId, Instant>,
    shown: HashSet<AssetId>,
    on_time: usize,
    first: Option<Duration>,
    blank: Vec<Duration>,
    blurred: Vec<Duration>,
    most_waiting: usize,
    longest_abandoned: Duration,
    abandoned_since: Option<Instant>,
}

pub fn start(view: &Entity<WorkspaceView>, window: &mut Window) {
    let folder = std::env::args_os().nth(1).map(PathBuf::from);
    let Some(folder) = folder else {
        eprintln!("Name a folder, or set VISUAL_MANAGER_OBJECTS.");
        return;
    };
    println!(
        "phase,ms,frames,missed,draw_p50,draw_p99,draw_max,first_ms,shown,on_time,\
         blank_p50,blank_p95,blank_max,sharp_p50,sharp_p95,sharp_max,waiting_max,abandoned_ms,\
         probes,decodes,cancelled,stale,failed,evicted,held,held_mib,peak_mib,footprint_mib,active"
    );
    set_trace_enabled(true);
    let session = Session {
        view: view.clone(),
        folder,
        phase: 0,
        step: 0,
        started: Instant::now(),
        collector: FrameTimingCollector::new(),
        before: Stats::default(),
        seen: Seen::default(),
    };
    window.on_next_frame(move |window, cx| session.step(window, cx));
}

impl Session {
    fn step(mut self, window: &mut Window, cx: &mut App) {
        let (phase, steps) = PHASES[self.phase];
        self.observe(cx);
        // The window is not active yet when it appears.
        let appearing = phase == Phase::Open && self.step <= 10;
        self.seen.inactive |= !appearing && !window.is_window_active();
        let settled = self.view.read_with(cx, |view, _| {
            matches!(view.workspace.ingestion(), Ingestion::Ended(..))
                && view.previews.is_settled()
                && view.previews.stats().abandoned == 0
        });
        // A phase without steps lasts until nothing is missing.
        let done = match steps {
            0 => {
                // The rush can end beyond the last image of a small folder, and in
                // an overview of a large one every image is too small to show.
                let shown =
                    !self.seen.shown.is_empty() || matches!(phase, Phase::Arrive | Phase::Overview);
                settled && shown && self.step > 10
                    || self.started.elapsed() > Duration::from_secs(30)
            }
            _ => self.step >= steps,
        };
        if done {
            self.report(phase, window, cx);
            self.phase += 1;
            self.step = 0;
            let Some(&(next, _)) = PHASES.get(self.phase) else {
                return cx.quit();
            };
            self.prepare(next, cx);
            self.seen = Seen::default();
            self.collector = FrameTimingCollector::new();
            self.started = Instant::now();
        } else {
            self.drive(phase, window, cx);
            self.step += 1;
        }
        self.view.update(cx, |_, cx| cx.notify());
        window.on_next_frame(move |window, cx| self.step(window, cx));
    }

    fn prepare(&self, phase: Phase, cx: &mut App) {
        self.view.update(cx, |view, _| match phase {
            Phase::Browse => view.canvas.reset(),
            Phase::Overview => view.canvas.fit_all(view.workspace.scene_mut()),
            _ => {}
        });
    }

    fn drive(&self, phase: Phase, window: &mut Window, cx: &mut App) {
        let position = center(window);
        let size = window.viewport_size();
        let scroll = |screens: f32| {
            // Around a square, which ends where it began.
            let (x, y) = match self.step / 40 % 4 {
                0 => (-1., 0.),
                1 => (0., -1.),
                2 => (1., 0.),
                _ => (0., 1.),
            };
            let delta = point(size.width * (x * screens), size.height * (y * screens));
            let event = ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(delta),
                ..Default::default()
            };
            event.to_platform_input()
        };
        let event = match phase {
            Phase::Browse => scroll(0.0125),
            Phase::Rush => scroll(0.125),
            Phase::ZoomIn => {
                let event = PinchEvent {
                    position: point(position.x + px(20.), position.y + px(20.)),
                    delta: 0.08,
                    ..Default::default()
                };
                event.to_platform_input()
            }
            Phase::Reopen if self.step.is_multiple_of(12) => {
                let folder = self.folder.clone();
                return self.view.update(cx, |view, cx| view.open(folder, cx));
            }
            _ => return,
        };
        window.dispatch_event(event, cx);
    }

    fn observe(&mut self, cx: &App) {
        let view = self.view.read(cx);
        let (now, seen) = (Instant::now(), &mut self.seen);
        let stats = view.previews.stats();
        seen.most_waiting = seen.most_waiting.max(stats.waiting);
        match (stats.abandoned > 0, seen.abandoned_since) {
            (true, None) => seen.abandoned_since = Some(now),
            (false, Some(since)) => {
                seen.longest_abandoned = seen.longest_abandoned.max(now - since);
                seen.abandoned_since = None;
            }
            _ => {}
        }
        // Waiting ends when an object leaves the screen.
        let visible: HashSet<_> = view.previews.on_screen().map(|shown| shown.0).collect();
        seen.blank_since.retain(|asset, _| visible.contains(asset));
        seen.blurred_since
            .retain(|asset, _| visible.contains(asset));
        for (asset, held, wanted) in view.previews.on_screen() {
            if held.is_some() && !seen.shown.contains(&asset) {
                seen.shown.insert(asset);
                seen.first.get_or_insert(now - self.started);
                match seen.blank_since.remove(&asset) {
                    Some(since) => seen.blank.push(now - since),
                    None => seen.on_time += 1,
                }
            } else if held.is_none() && view.previews.failure(asset).is_none() {
                seen.blank_since.entry(asset).or_insert(now);
            }
            if held.is_some() && wanted.is_some_and(|wanted| held < Some(wanted)) {
                seen.blurred_since.entry(asset).or_insert(now);
            } else if held.is_some()
                && let Some(since) = seen.blurred_since.remove(&asset)
            {
                seen.blurred.push(now - since);
            }
        }
    }

    fn report(&mut self, phase: Phase, window: &Window, cx: &App) {
        let elapsed = self.started.elapsed().as_secs_f64() * 1e3;
        let mut frames = Frames::collect(&mut self.collector, window);
        let stats = self.view.read(cx).previews.stats();
        let (seen, before) = (&mut self.seen, &self.before);
        println!(
            "{phase:?},{elapsed:.0},{},{},{:.2},{:.2},{:.2},{:.0},{},{},{:.0},{:.0},{:.0},{:.0},\
             {:.0},{:.0},{},{:.0},{},{},{},{},{},{},{},{},{},{},{}",
            frames.draws.len(),
            frames.missed(),
            at(&mut frames.draws, 50),
            at(&mut frames.draws, 99),
            at(&mut frames.draws, 100),
            seen.first.unwrap_or_default().as_secs_f64() * 1e3,
            seen.shown.len(),
            seen.on_time,
            at(&mut seen.blank, 50),
            at(&mut seen.blank, 95),
            at(&mut seen.blank, 100),
            at(&mut seen.blurred, 50),
            at(&mut seen.blurred, 95),
            at(&mut seen.blurred, 100),
            seen.most_waiting,
            seen.longest_abandoned.as_secs_f64() * 1e3,
            stats.probes - before.probes,
            stats.decodes - before.decodes,
            stats.cancelled - before.cancelled,
            stats.stale - before.stale,
            stats.failed - before.failed,
            stats.evicted - before.evicted,
            stats.held,
            stats.held_bytes >> 20,
            stats.peak_bytes >> 20,
            footprint(),
            !seen.inactive,
        );
        self.before = stats;
    }
}

/// Physical footprint of this process in MiB, which includes GPU memory.
fn footprint() -> String {
    let pid = std::process::id().to_string();
    let output = Command::new("/usr/bin/footprint")
        .args(["-f", "bytes", &pid])
        .output();
    let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    let bytes = text.unwrap_or_default().lines().find_map(|line| {
        let value = line.trim().strip_prefix("phys_footprint: ")?;
        value.split(' ').next()?.parse::<u64>().ok()
    });
    bytes.map_or("?".into(), |bytes| (bytes >> 20).to_string())
}
