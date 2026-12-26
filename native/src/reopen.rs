//! Measures how a saved workspace opens, for `--features workloads` builds.
//!
//! `VISUAL_MANAGER_REOPEN=1` opens the folder argument, saves the result to a
//! temporary file, and then opens that file several times. The folder is only
//! read. `first_ms` lasts until a frame has shown all objects, `survey_ms` until
//! every file has been looked for, and `gap_ms` is the longest time between two
//! frames meanwhile.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{App, Entity, Window};
use visual_manager_core::{
    store::{self, Replace},
    workspace::Ingestion,
};

use crate::view::WorkspaceView;

const ROUNDS: usize = 7;
/// Frames without work before each round.
const PAUSE: usize = 60;

struct Session {
    view: Entity<WorkspaceView>,
    file: PathBuf,
    objects: usize,
    round: usize,
    /// Frames since the window was emptied.
    paused: usize,
    opened: Option<Instant>,
    last: Instant,
    first: Option<Duration>,
    gap: Duration,
}

pub fn is_requested() -> bool {
    std::env::var_os("VISUAL_MANAGER_REOPEN").is_some()
}

pub fn start(view: &Entity<WorkspaceView>, window: &mut Window) {
    let name = format!("vm-reopen-{}.vmanager", std::process::id());
    let session = Session {
        view: view.clone(),
        file: std::env::temp_dir().join(name),
        objects: 0,
        round: 0,
        paused: 0,
        opened: None,
        last: Instant::now(),
        first: None,
        gap: Duration::ZERO,
    };
    println!("round,objects,mib,first_ms,survey_ms,gap_ms,active");
    window.on_next_frame(move |window, cx| session.step(window, cx));
}

impl Session {
    fn step(mut self, window: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let (ended, objects) = self.view.read_with(cx, |view, _| {
            let ended = matches!(view.workspace.ingestion(), Ingestion::Ended(..));
            (ended, view.workspace.scene().objects().len())
        });
        if self.objects == 0 {
            if ended {
                self.objects = objects;
                let look = |view: &WorkspaceView| view.workspace.snapshot(view.canvas.looks_at());
                let document = self.view.read_with(cx, |view, _| look(view));
                store::save(&document, &self.file, Replace::Nothing).expect("a temporary file");
                self.view.update(cx, |view, cx| view.empty(cx));
            }
        } else if let Some(opened) = self.opened {
            self.gap = self.gap.max(now - self.last);
            if objects == self.objects {
                self.first.get_or_insert(now - opened);
            }
            if ended && self.first.is_some() {
                self.report(now - opened, window);
                self.round += 1;
                if self.round == ROUNDS {
                    let _ = std::fs::remove_file(&self.file);
                    return cx.quit();
                }
                self.view.update(cx, |view, cx| view.empty(cx));
                (self.opened, self.first, self.gap, self.paused) = (None, None, Duration::ZERO, 0);
            }
        } else if self.paused < PAUSE {
            self.paused += 1;
        } else {
            self.opened = Some(now);
            let file = self.file.clone();
            self.view
                .update(cx, |view, cx| view.open_path(file, window, cx));
        }
        self.last = now;
        self.view.update(cx, |_, cx| cx.notify());
        window.on_next_frame(move |window, cx| self.step(window, cx));
    }

    fn report(&self, survey: Duration, window: &Window) {
        let millis = |time: Duration| time.as_secs_f64() * 1e3;
        let bytes = std::fs::metadata(&self.file).map_or(0, |metadata| metadata.len());
        println!(
            "{},{},{:.2},{:.1},{:.1},{:.1},{}",
            self.round,
            self.objects,
            bytes as f64 / (1 << 20) as f64,
            millis(self.first.unwrap_or_default()),
            millis(survey),
            millis(self.gap),
            window.is_window_active(),
        );
    }
}
