//! Opt-in timing of ingestion on the main thread, for qualification runs.
//!
//! Set `VISUAL_MANAGER_TRACE=1` to print one report to stderr per opened folder.
//! The ingestion timer doubles as a heartbeat: the time between two ticks beyond
//! the shortest observed gap is time the main thread or timer was unavailable.
//! The same heartbeat runs on after discovery ends to provide an idle control.

use std::time::{Duration, Instant};

const IDLE_TICKS: usize = 120;
const MAX_SAMPLES: usize = 10_000;

pub struct Trace {
    started: Instant,
    last_tick: Option<Instant>,
    first_asset: Option<Duration>,
    ended: Option<Duration>,
    active_gaps: Vec<Duration>,
    idle_gaps: Vec<Duration>,
    applies: Vec<Duration>,
}

impl Trace {
    pub fn from_env() -> Option<Self> {
        std::env::var_os("VISUAL_MANAGER_TRACE")?;
        Some(Self {
            started: Instant::now(),
            last_tick: None,
            first_asset: None,
            ended: None,
            active_gaps: Vec::new(),
            idle_gaps: Vec::new(),
            applies: Vec::new(),
        })
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        let gaps = match self.ended {
            None => &mut self.active_gaps,
            Some(_) => &mut self.idle_gaps,
        };
        if let Some(last) = self.last_tick.replace(now)
            && gaps.len() < MAX_SAMPLES
        {
            gaps.push(now - last);
        }
    }

    /// Call after each tick's work. Returns whether to keep ticking.
    pub fn applied(&mut self, assets: usize, running: bool) -> bool {
        let work = self.last_tick.map_or(Duration::ZERO, |tick| tick.elapsed());
        if assets > 0 {
            self.first_asset.get_or_insert(self.started.elapsed());
        }
        if self.ended.is_none() && self.applies.len() < MAX_SAMPLES {
            self.applies.push(work);
        }
        if !running {
            self.ended.get_or_insert(self.started.elapsed());
        }
        if self.idle_gaps.len() < IDLE_TICKS {
            return true;
        }
        self.report(assets);
        false
    }

    fn report(&mut self, assets: usize) {
        let milliseconds = |time: Option<Duration>| time.unwrap_or_default().as_secs_f64() * 1e3;
        eprintln!(
            "trace assets={assets} first_asset_ms={:.1} ended_ms={:.1}",
            milliseconds(self.first_asset),
            milliseconds(self.ended),
        );
        for (name, samples) in [
            ("apply", &mut self.applies),
            ("active_gap", &mut self.active_gaps),
            ("idle_gap", &mut self.idle_gaps),
        ] {
            samples.sort_unstable();
            let at = |percent: usize| {
                let index = (samples.len() * percent).div_ceil(100).max(1) - 1;
                milliseconds(samples.get(index).copied())
            };
            eprintln!(
                "trace {name} samples={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
                samples.len(),
                at(50),
                at(95),
                at(100),
            );
        }
    }
}
