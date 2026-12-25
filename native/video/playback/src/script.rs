//! Drives the window without a user and prints what each step took.
//!
//! "Drawn" is when the frame was handed to GPUI while the window was painted. The
//! display shows it later, after the GPU and up to three queued drawables; see
//! `native/scripts/display-trace.py` for that part.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    App, AsyncWindowContext, Entity, Window,
    profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled},
};

use crate::{
    measure::{decoders, milliseconds, own, spread, thread_time},
    stage::{Shown, Stage},
};

const PLAY: Duration = Duration::from_secs(6);
/// Places to seek to, as parts of the length, back and forth.
const SEEKS: [f64; 12] = [
    0.5, 0.1, 0.9, 0.3, 0.7, 0.05, 0.95, 0.42, 0.61, 0.22, 0.83, 0.33,
];
const REOPEN: usize = 10;

pub fn start(stage: &Entity<Stage>, runs: Vec<Vec<PathBuf>>, window: &mut Window, cx: &mut App) {
    let stage = stage.clone();
    set_trace_enabled(true);
    window
        .spawn(cx, async move |cx| {
            let mut script = Script { stage, cx };
            // The window appears and the shaders are compiled.
            script.sleep(1_000).await;
            for (index, files) in runs.iter().enumerate() {
                if script.run(index + 1, files).await.is_none() {
                    println!("  gave up");
                }
            }
            let _ = script.cx.update(|_, cx| cx.quit());
        })
        .detach();
}

struct Script<'a> {
    stage: Entity<Stage>,
    cx: &'a mut AsyncWindowContext,
}

impl Script<'_> {
    async fn sleep(&self, milliseconds: u64) {
        let time = Duration::from_millis(milliseconds);
        self.cx.background_executor().timer(time).await;
    }

    fn with<T>(
        &mut self,
        act: impl FnOnce(&mut Stage, &mut Window, &mut gpui::Context<Stage>) -> T,
    ) -> Option<T> {
        self.stage
            .update_in(self.cx, |stage, window, cx| act(stage, window, cx))
            .ok()
    }

    /// Waits until every player has drawn a frame of its last seek and returns
    /// when the last of them did.
    async fn drawn(&mut self, since: Instant) -> Option<Duration> {
        loop {
            let failure =
                self.with(|stage, _, _| stage.tiles.iter().find_map(|tile| tile.player.failure()))?;
            if let Some(failure) = failure {
                println!("  failed: {failure:?}");
                return None;
            }
            let drawn: Vec<Option<Instant>> = self.with(|stage, _, _| {
                let tiles = stage.tiles.iter();
                tiles
                    .map(|tile| {
                        let generation = tile.player.shown()?.generation;
                        if tile.player.is_waiting() {
                            return None;
                        }
                        let shown = tile.shown.borrow();
                        let first = shown.iter().find(|shown| shown.generation == generation)?;
                        Some(first.at)
                    })
                    .collect()
            })?;
            if let Some(last) = drawn.into_iter().collect::<Option<Vec<_>>>() {
                return Some(last.into_iter().max()? - since);
            }
            if since.elapsed() > Duration::from_secs(20) {
                println!("  no frame after 20 seconds");
                return None;
            }
            self.sleep(1).await;
        }
    }

    async fn run(&mut self, number: usize, files: &[PathBuf]) -> Option<()> {
        let idle = own();
        let decoding = decoders();
        let start = Instant::now();
        self.with(|stage, window, cx| stage.open(files, window, cx))?;
        let first = self.drawn(start).await?;
        let (length, stats) = self.with(|stage, _, _| {
            let probes = stage.tiles.iter().map(|tile| tile.player.probe());
            let probes: Vec<_> = probes.map(|probe| probe.expect("it has a frame")).collect();
            for probe in &probes {
                println!(
                    "run {number}: {:?} {:?} {}x{} turned {} {:?} {:.2} fps {:.0} s",
                    probe.container,
                    probe.codec,
                    probe.width,
                    probe.height,
                    probe.rotation,
                    probe.color.transfer,
                    probe.frame_rate.unwrap_or(0.),
                    probe.duration.unwrap_or_default().as_secs_f64(),
                );
            }
            let length = probes.iter().filter_map(|probe| probe.duration).min();
            (length, stage.tiles[0].player.stats())
        })?;
        println!(
            "  first frame drawn after {:.1} ms; hardware decoder {}, shared pool {}",
            milliseconds(first),
            stats.hardware,
            stats.shared_pool
        );
        let length = length.unwrap_or(Duration::from_secs(10));

        // Longer than the queue takes to fill, and nothing may move.
        self.sleep(500).await;
        let still = self.with(|stage, _, _| stage.tiles[0].shown.borrow().len())?;
        assert_eq!(still, 1, "a paused video moved");

        self.play(length).await?;
        self.pause().await?;
        self.seeks(length).await?;
        self.scrub(length).await?;

        let start = Instant::now();
        self.with(|stage, window, cx| stage.play(window, cx))?;
        self.sleep(1_000).await;
        let resumed = self.with(|stage, _, _| stage.tiles[0].player.position(Instant::now()))?;
        println!(
            "  resumed; after {:.0} ms the clock is at {:.3} s",
            milliseconds(start.elapsed()),
            resumed.as_secs_f64()
        );
        let playing = own();
        println!("  {}", self.close().await?);

        let mut firsts = Vec::new();
        let mut footprints = Vec::new();
        for _ in 0..REOPEN {
            let start = Instant::now();
            self.with(|stage, window, cx| {
                stage.open(files, window, cx);
                stage.play(window, cx);
            })?;
            firsts.push(milliseconds(self.drawn(start).await?));
            self.sleep(300).await;
            self.close().await?;
            footprints.push(own().footprint);
        }
        self.sleep(2_000).await;
        let mb = |bytes: u64| bytes as f64 / 1e6;
        println!("  opened again: first frame {}", spread(&mut firsts));
        println!(
            "  footprint: before {:.0}, playing {:.0}, after each of {REOPEN} closes {:?}, \
             2 s later {:.0}, peak {:.0} MB",
            mb(idle.footprint),
            mb(playing.footprint),
            footprints
                .iter()
                .map(|bytes| mb(*bytes).round())
                .collect::<Vec<_>>(),
            mb(own().footprint),
            mb(own().peak),
        );
        for (process, after) in decoders() {
            let before = decoding.iter().find(|before| before.0 == process);
            let before = before.map(|before| before.1).unwrap_or_default();
            let cpu = after.cpu.saturating_sub(before.cpu);
            if cpu > Duration::from_millis(5) {
                println!(
                    "  decoder process: {:.0} ms cpu during the run, footprint {:.0} MB before, \
                     {:.0} MB after",
                    milliseconds(cpu),
                    mb(before.footprint),
                    mb(after.footprint)
                );
            }
        }
        Some(())
    }

    /// Plays for a while and compares when frames were drawn with their times.
    async fn play(&mut self, length: Duration) -> Option<()> {
        let mut collector = FrameTimingCollector::new();
        let before = self.with(|stage, window, cx| {
            stage.play(window, cx);
            stage.ticks = 0;
            stage.painting.borrow_mut().clear();
            stage.tiles.iter_mut().for_each(|tile| tile.copying.clear());
            stage.tiles[0].player.stats()
        })?;
        let (usage, thread, decoding) = (own(), thread_time(), decoders());
        let start = Instant::now();
        let time = PLAY.min(length.saturating_sub(Duration::from_millis(300)));
        self.sleep(time.as_millis() as u64).await;
        let elapsed = start.elapsed();
        let (after, main) = (own(), thread_time() - thread);
        let mut others = Duration::ZERO;
        for (process, now) in decoders() {
            let then = decoding.iter().find(|then| then.0 == process);
            others += now
                .cpu
                .saturating_sub(then.map_or(Duration::ZERO, |then| then.1.cpu));
        }
        let (shown, ticks, stats, mut painting, mut copying) = self.with(|stage, _, _| {
            let shown: Vec<Vec<Shown>> = stage
                .tiles
                .iter()
                .map(|tile| {
                    let shown = tile.shown.borrow();
                    shown
                        .iter()
                        .filter(|shown| shown.at >= start)
                        .copied()
                        .collect()
                })
                .collect();
            let copying: Vec<f64> = stage
                .tiles
                .iter()
                .flat_map(|tile| tile.copying.clone())
                .collect();
            let painting = stage.painting.borrow().clone();
            let stats: Vec<_> = stage.tiles.iter().map(|tile| tile.player.stats()).collect();
            (shown, stage.ticks, stats, painting, copying)
        })?;
        let active = self.cx.update(|window, _| window.is_window_active()).ok()?;
        let percent = |cpu: Duration| 100. * cpu.as_secs_f64() / elapsed.as_secs_f64();
        println!(
            "  playing {:.1} s, window active {active}: {ticks} display ticks; cpu {:.1}% of one core (main thread \
             {:.1}%), decoder processes {:.1}%, footprint {:.0} MB",
            elapsed.as_secs_f64(),
            percent(after.cpu - usage.cpu),
            percent(main),
            percent(others),
            after.footprint as f64 / 1e6,
        );
        for (index, shown) in shown.iter().enumerate() {
            let stats = stats[index];
            let gaps = |of: fn(&Shown, &Shown) -> f64| -> Vec<f64> {
                shown
                    .windows(2)
                    .map(|pair| of(&pair[0], &pair[1]))
                    .collect()
            };
            let mut intervals = gaps(|a, b| milliseconds(b.at - a.at));
            // How far apart two frames were drawn, against how far apart they are.
            let mut errors = gaps(|a, b| {
                (milliseconds(b.at - a.at) - milliseconds(b.time.saturating_sub(a.time))).abs()
            });
            println!(
                "    stream {index}: {} frames, dropped {}, stalls {}, failed {}, unordered {}",
                shown.len(),
                stats.dropped - if index == 0 { before.dropped } else { 0 },
                stats.stalls,
                stats.failed,
                stats.unordered,
            );
            println!("      between frames {}", spread(&mut intervals));
            println!("      off by         {}", spread(&mut errors));
            println!(
                "      converting {:.2} ms per frame, at most {:.1}; waited {:.1} ms for surfaces",
                milliseconds(stats.converting) / stats.decoded.max(1) as f64,
                milliseconds(stats.longest_conversion),
                milliseconds(stats.starved),
            );
        }
        let (mut draws, mut submits) = (Vec::new(), Vec::new());
        for event in collector.collect_unseen() {
            match event {
                FrameEvent::Draw(frame) => draws.push(milliseconds(frame.draw_duration())),
                FrameEvent::Present(frame) => submits.push(milliseconds(frame.present_duration())),
            }
        }
        println!("    window drawn  {}", spread(&mut draws));
        println!("    submitted     {}", spread(&mut submits));
        println!(
            "    handing over  {:.3} ms on average, {}",
            mean(&painting),
            spread(&mut painting)
        );
        if !copying.is_empty() {
            println!("    copying       {}", spread(&mut copying));
        }
        Some(())
    }

    async fn pause(&mut self) -> Option<()> {
        self.with(|stage, _, _| stage.pause())?;
        self.sleep(50).await;
        let count = |script: &mut Self| {
            script.with(|stage, _, _| (stage.tiles[0].shown.borrow().len(), stage.ticks))
        };
        let before = count(self)?;
        let usage = own();
        self.sleep(1_000).await;
        let after = count(self)?;
        println!(
            "  paused for 1 s: {} frames, {} ticks, cpu {:.1}%",
            after.0 - before.0,
            after.1 - before.1,
            (own().cpu - usage.cpu).as_secs_f64() * 100.
        );
        Some(())
    }

    async fn seeks(&mut self, length: Duration) -> Option<()> {
        let stats = |script: &mut Self| script.with(|stage, _, _| stage.tiles[0].player.stats());
        let before = stats(self)?;
        let (mut all, mut shown) = (Vec::new(), String::new());
        for place in SEEKS {
            let start = Instant::now();
            self.with(|stage, window, cx| stage.seek(length.mul_f64(place), window, cx))?;
            let time = milliseconds(self.drawn(start).await?);
            shown += &format!(" {time:.0}");
            all.push(time);
            self.sleep(100).await;
        }
        let after = stats(self)?;
        println!("  seeks while paused {}", spread(&mut all));
        println!("    in order:{shown}");
        print!(
            "    per seek {:.0} samples only for others and {:.0} frames",
            (after.skipped - before.skipped) as f64 / SEEKS.len() as f64,
            (after.decoded - before.decoded) as f64 / SEEKS.len() as f64,
        );
        match (before.read_bytes, after.read_bytes) {
            (Some(before), Some(after)) => println!(
                ", {:.1} MB read",
                (after - before) as f64 / SEEKS.len() as f64 / 1e6
            ),
            _ => println!(),
        }
        Some(())
    }

    /// Drags through the whole length faster than frames can follow.
    async fn scrub(&mut self, length: Duration) -> Option<()> {
        let before = self.with(|stage, _, _| {
            let tile = &stage.tiles[0];
            (tile.player.stats(), tile.shown.borrow().len())
        })?;
        const STEPS: u32 = 120;
        for step in 0..STEPS {
            let to = length.mul_f64(0.05 + 0.85 * f64::from(step) / f64::from(STEPS));
            self.with(|stage, window, cx| stage.seek(to, window, cx))?;
            self.sleep(16).await;
        }
        let last = Instant::now();
        self.with(|stage, window, cx| stage.seek(length.mul_f64(0.5), window, cx))?;
        let settled = self.drawn(last).await?;
        let after = self.with(|stage, _, _| {
            let tile = &stage.tiles[0];
            (tile.player.stats(), tile.shown.borrow().len())
        })?;
        println!(
            "  scrubbing with {STEPS} seeks in 2 s: {} frames drawn, {} thrown away as stale, \
             last seek {:.0} ms",
            after.1 - before.1,
            after.0.stale - before.0.stale,
            milliseconds(settled)
        );
        Some(())
    }

    async fn close(&mut self) -> Option<String> {
        let start = Instant::now();
        let threads = self.with(|stage, window, cx| stage.close(window, cx))?;
        let returned = start.elapsed();
        while !threads.iter().all(|thread| thread.is_finished()) {
            self.sleep(1).await;
        }
        let text = format!(
            "closed: the call took {:.2} ms, the threads ended after {:.0} ms",
            milliseconds(returned),
            milliseconds(start.elapsed())
        );
        for thread in threads {
            thread.join().expect("the decoding thread panicked");
        }
        Some(text)
    }
}

fn mean(samples: &[f64]) -> f64 {
    samples.iter().sum::<f64>() / samples.len().max(1) as f64
}
