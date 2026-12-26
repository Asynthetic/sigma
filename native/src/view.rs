//! The workspace window: its state, commands, toolbar and status bar.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Context, FocusHandle, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, MouseButton,
    Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use visual_manager_core::{
    cache::Cache,
    canvas::{Canvas, Hint, Side},
    density::Plan,
    discovery::{self, Discovery, Poll, Progress, QUEUE_BATCHES, ScanEnd},
    geometry::{Point, Rect, Turn},
    identity::{AssetId, Locator},
    previews::{Demand, Failure, JobId, Outcome, Previews, Shown},
    scene::ObjectId,
    survey::{Absence, Known},
    workspace::{Filter, Ingestion, Presence, Sheet, Workspace},
};

use crate::{
    canvas::{FrameCost, canvas},
    compare::Comparing,
    desktop::{
        ActualSize, Cancel, CheckFiles, ClearCache, CloseWindow, Duplicate, FitAll, FitSelection,
        LayOut, LayOutCopies, LocateFile, New, Open, OpenFile, Quit, RecoverWork, Redo, Remove,
        RemoveFlag, Reveal, Save, SaveAs, SelectAll, SelectDown, SelectLeft, SelectRight, SelectUp,
        ShowFlagged, ToggleComparison, ToggleDiagnostics, ToggleFlag, ToggleInspector, TurnBack,
        TurnLeft, TurnRight, Undo, ZoomIn, ZoomOut, describe_cleared,
    },
    files::{self, Files, Ready},
    find::Find,
    inspect::Inspector,
    loader::{self, Batch, Image, LIMITS},
    platform::{OPEN_SHORTCUT, UNANSWERED},
    playback::Playback,
    theme::Theme,
    trace::Trace,
};

const DISCOVERY_LIMITS: discovery::Limits = discovery::Limits {
    max_entries: 100_000,
    max_depth: 16,
};
/// Interval between checks for discovered files. Each check takes at most one
/// full queue, which bounds the work added to a frame.
const INGEST_INTERVAL: Duration = Duration::from_millis(16);
/// How long a folder may take to answer before the window says what may be wrong.
const PATIENCE: Duration = Duration::from_secs(2);
/// Objects with a longest side of fewer physical pixels are drawn as plain tiles.
/// At 2x scale these are the smallest that are drawn one by one.
const MIN_PREVIEW_PIXELS: f64 = 8.0;
/// Files around the screen that are read ahead at a time. None are when even
/// more are on screen.
const MAX_READ_AHEAD: usize = 256;
/// Previews turned while the window waits, in bytes per frame. This takes less than
/// a millisecond, and what the user just turned does not go blank until the sharp
/// one is there.
const TURN_AT_ONCE: u64 = 1 << 20;
/// One step of the zoom commands.
pub const ZOOM_STEP: f64 = 1.25;

pub struct WorkspaceView {
    pub workspace: Workspace,
    pub canvas: Canvas,
    /// The button that started the gesture in progress.
    pub pressed: Option<MouseButton>,
    /// While the space bar is down, dragging pans no matter what it starts on.
    pub space_held: bool,
    /// Escape ended a gesture and is still down. Its repeats must not go on to
    /// clear the selection.
    escape_spent: bool,
    /// What the pointer was last seen over.
    pub hint: Hint,
    pub cost: FrameCost,
    show_diagnostics: bool,
    discovery: Discovery,
    /// Of the workspace: its file, or the folder that it shows.
    pub name: String,
    pub files: Files,
    /// The bar for finding files, while it is open.
    pub finding: Option<Find>,
    /// The panel about the selected file.
    pub inspector: Inspector,
    /// Photos that take the place of the canvas.
    pub comparing: Option<Comparing>,
    /// When the open folder was asked for its first entry, until it has answered.
    asked: Option<Instant>,
    /// The folder has not answered for longer than [`PATIENCE`].
    unanswered: bool,
    /// A problem outside discovery itself, shown until the next one opens.
    pub notice: Option<String>,
    /// What clearing the cache did, until something else is opened.
    cleared: Option<String>,
    /// Files in the open folder that may have a preview, by their extension.
    images: HashSet<AssetId>,
    pub previews: Previews<Image, Shown>,
    /// Something was shown turned since the workspace was opened.
    any_turned: bool,
    /// Previews on disk, shared with the jobs that read and write them.
    pub cache: Arc<Cache>,
    pub playback: Playback,
    trace: Option<Trace>,
    pub focus: FocusHandle,
    _ingesting: Option<Task<()>>,
    /// Looks for more previews to load when none has returned for a while.
    retry: Option<Task<()>>,
    /// Running batches of several jobs.
    batches: Vec<Arc<Batch>>,
    /// Waits to take back what a slow batch has not begun.
    overdue: Option<Task<()>>,
    _subscriptions: [Subscription; 3],
}

impl WorkspaceView {
    pub fn new(path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            // Closes the window itself once unsaved work is dealt with.
            weak.update(cx, |view, cx| view.close(window, cx)).is_err()
        });
        let mut view = Self {
            workspace: Workspace::default(),
            canvas: Canvas::default(),
            pressed: None,
            space_held: false,
            escape_spent: false,
            hint: Hint::Background,
            cost: FrameCost::default(),
            show_diagnostics: false,
            discovery: Discovery::default(),
            name: String::new(),
            files: Files::default(),
            finding: None,
            inspector: Inspector::default(),
            comparing: None,
            asked: None,
            unanswered: false,
            notice: None,
            cleared: None,
            images: HashSet::new(),
            previews: Previews::new(LIMITS),
            any_turned: false,
            cache: Arc::new(loader::cache()),
            playback: Playback::new(window, cx),
            trace: None,
            focus,
            _ingesting: None,
            retry: None,
            batches: Vec::new(),
            overdue: None,
            _subscriptions: [
                cx.on_app_quit(|view, cx| {
                    view.quit(cx);
                    view.stop();
                    std::future::ready(())
                }),
                // Neither the end of a drag nor of a key press is delivered to
                // an inactive window. What is on screen stays as it is.
                cx.observe_window_activation(window, |view, window, cx| {
                    if !window.is_window_active() {
                        view.release();
                        view.release_video();
                        view.spoil_tap();
                        view.space_held = false;
                        view.escape_spent = false;
                    } else {
                        // Files may have been edited in another app.
                        view.previews.recheck();
                        view.inspector.recheck();
                    }
                    cx.notify();
                }),
                cx.observe_window_appearance(window, |_, _, cx| cx.notify()),
            ],
        };
        view.arrived(None);
        match path {
            Some(path) if files::names_file(&path) => view.open_path(path, window, cx),
            Some(directory) => view.open(directory, cx),
            None => {}
        }
        view
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let close = |_: &mut Self, window: &mut Window, _: &mut Context<Self>| {
            window.remove_window();
        };
        self.leave(Box::new(close), window, cx);
    }

    /// Quits once unsaved work is dealt with.
    pub fn ask_to_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quit = |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| cx.quit();
        self.leave(Box::new(quit), window, cx);
    }

    /// Cancels background work. Nothing here waits for it to finish.
    fn stop(&mut self) {
        self.playback.stop();
        self.discovery.stop();
        self.images.clear();
        self.previews.clear();
        self.inspector.reset();
        self.any_turned = false;
        self.retry = None;
        self.overdue = None;
    }

    /// Prepares for other contents.
    fn turn_over(&mut self, name: String) {
        self.stop();
        self.comparing = None;
        self.canvas.reset();
        self.pressed = None;
        self.hint = Hint::Background;
        self.name = name;
        if let Some(find) = &mut self.finding {
            find.reset();
        }
        self.notice = None;
        self.cleared = None;
        self.trace = Trace::from_env();
    }

    /// Replaces the contents with those of a folder. Whoever calls this has
    /// dealt with unsaved work.
    pub fn open(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        // A saved workspace has to find it from anywhere.
        let directory = std::path::absolute(&directory).unwrap_or(directory);
        let locator = Locator::new(directory.clone());
        self.turn_over(locator.display_name().into_owned());
        match self.discovery.start(directory.clone(), DISCOVERY_LIMITS) {
            Ok(generation) => {
                self.workspace.begin(generation, directory);
                self.listen(cx);
            }
            Err(error) => {
                self.workspace.close();
                self.notice = Some(format!("Could not start reading: {error}"));
            }
        }
        self.arrived(None);
        cx.notify();
    }

    /// Like [`WorkspaceView::open`], but with no contents.
    pub fn empty(&mut self, cx: &mut Context<Self>) {
        self.turn_over(String::new());
        self.workspace.close();
        self.arrived(None);
        cx.notify();
    }

    /// Like [`WorkspaceView::open`], but for a workspace that was saved.
    pub fn restore(&mut self, ready: Ready, cx: &mut Context<Self>) {
        self.turn_over(ready.name);
        let before = std::mem::replace(&mut self.workspace, ready.workspace);
        // Freeing a large one takes longer than a frame.
        let free = cx.background_executor().spawn(async move { drop(before) });
        free.detach();
        self.images = ready.images;
        self.survey(ready.known, cx);
        cx.notify();
    }

    /// Finds out what has become of the files, and which ones are new.
    fn survey(&mut self, known: Vec<Known>, cx: &mut Context<Self>) {
        let root = self.workspace.root().filter(|root| root.scan);
        let root = root.map(|root| root.path.clone());
        let volumes = self.workspace.volumes().to_vec();
        let survey = self
            .discovery
            .survey(root, DISCOVERY_LIMITS, known, volumes);
        match survey {
            Ok(generation) => {
                self.workspace.resume(generation);
                self.listen(cx);
            }
            Err(error) => self.notice = Some(format!("Could not look for the files: {error}")),
        }
    }

    /// Collects what discovery finds, until it has ended.
    fn listen(&mut self, cx: &mut Context<Self>) {
        self.asked = Some(Instant::now());
        self.unanswered = false;
        self._ingesting = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(INGEST_INTERVAL).await;
                if !matches!(view.update(cx, Self::ingest), Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Applies what has been discovered since the last call and returns whether
    /// to keep checking.
    fn ingest(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(trace) = &mut self.trace {
            trace.tick();
        }
        let mut running = true;
        for _ in 0..QUEUE_BATCHES {
            match self.discovery.poll() {
                Poll::Batch(batch) => {
                    if let Some(applied) = self.workspace.apply(batch) {
                        self.collect_images(applied.added);
                        if !applied.changed.is_empty() {
                            self.recheck(applied.changed);
                        }
                        cx.notify();
                    }
                }
                Poll::Pending => break,
                Poll::Idle => {
                    running = false;
                    break;
                }
            }
        }
        self.watch(cx);
        match &mut self.trace {
            Some(trace) => trace.applied(self.workspace.catalog().len(), running),
            None => running,
        }
    }

    /// Notices a folder that does not answer. The system call that opens it waits
    /// for as long as macOS asks the user whether the app may read the disk.
    fn watch(&mut self, cx: &mut Context<Self>) {
        let Some(asked) = self.asked else { return };
        let silent = matches!(
            self.workspace.ingestion(),
            Ingestion::Running(progress) if progress.entries == 0
        );
        if !silent {
            self.asked = None;
        }
        let unanswered = silent && asked.elapsed() >= PATIENCE;
        if self.unanswered != unanswered {
            self.unanswered = unanswered;
            cx.notify();
        }
    }

    fn collect_images(&mut self, added: impl IntoIterator<Item = AssetId>) {
        let catalog = self.workspace.catalog();
        let image = |&id: &AssetId| {
            let asset = catalog.get(id);
            asset.is_some_and(|asset| files::has_pictures(&asset.locator))
        };
        self.images.extend(added.into_iter().filter(image));
    }

    /// These assets have another file now, or the same one somewhere else.
    pub fn recheck(&mut self, changed: impl IntoIterator<Item = AssetId>) {
        let changed: Vec<_> = changed.into_iter().collect();
        for asset in &changed {
            self.images.remove(asset);
        }
        self.collect_images(changed);
        self.previews.recheck();
        self.inspector.recheck();
    }

    /// Whether an asset may have a preview.
    fn has_picture(&self, asset: AssetId) -> bool {
        self.images.contains(&asset)
            && !matches!(self.workspace.presence(asset), Some(Presence::Absent(_)))
    }

    /// Asks for previews of what a frame shows, then for what lies around it.
    /// `scale` is the number of physical pixels per point.
    pub fn demand_previews(&mut self, plan: &Plan, scale: f64, cx: &mut Context<Self>) {
        let (scene, camera) = (self.workspace.scene(), self.canvas.camera());
        let viewport = self.canvas.viewport();
        let demand = |shown, bounds: Rect, selected, visible| Demand {
            asset: shown,
            pixels: bounds.width.max(bounds.height) * scale,
            distance: (bounds.origin.x + (bounds.width - viewport.width) / 2.0)
                .hypot(bounds.origin.y + (bounds.height - viewport.height) / 2.0),
            selected,
            visible,
        };
        let shown = plan.drawn.iter().filter_map(|drawn| {
            let shown = scene.get(drawn.id)?.payload.shown();
            let demand = demand(shown, drawn.bounds, drawn.selected, true);
            (self.has_picture(shown.asset) && demand.pixels >= MIN_PREVIEW_PIXELS).then_some(demand)
        });
        // Files change what is around while they arrive, and reading them ahead
        // would compete with finding them.
        let ahead = self.previews.is_settled()
            && plan.drawn.len() <= MAX_READ_AHEAD
            && matches!(self.workspace.ingestion(), Ingestion::Ended(..));
        let around = ahead.then(|| {
            let area = Rect::new(
                -viewport.width / 2.0,
                -viewport.height / 2.0,
                viewport.width * 2.0,
                viewport.height * 2.0,
            );
            let corner = |x, y| camera.to_world(Point { x, y });
            let area = Rect::between(
                corner(area.origin.x, area.origin.y),
                corner(area.right(), area.bottom()),
            );
            let on_screen = Rect::new(0.0, 0.0, viewport.width, viewport.height);
            let mut nearby: Vec<_> = scene
                .visible(area)
                .filter(|object| self.has_picture(object.payload.asset))
                .map(|object| (object.payload.shown(), camera.project(object.bounds)))
                .filter(|(_, bounds)| !bounds.intersects(on_screen))
                .map(|(shown, bounds)| demand(shown, bounds, false, false))
                .filter(|demand| demand.pixels >= MIN_PREVIEW_PIXELS)
                .collect();
            if nearby.len() > MAX_READ_AHEAD {
                let nearer = |a: &Demand<_>, b: &Demand<_>| a.distance.total_cmp(&b.distance);
                nearby.select_nth_unstable_by(MAX_READ_AHEAD, nearer);
                nearby.truncate(MAX_READ_AHEAD);
            }
            nearby
        });
        let wanted = shown.chain(around.into_iter().flatten()).collect();
        self.demand(wanted, cx);
    }

    /// Asks for previews of the photos that are compared, which can be larger than
    /// the window, and for nothing else.
    pub fn demand_compared(
        &mut self,
        places: &[(ObjectId, Rect)],
        scale: f64,
        cx: &mut Context<Self>,
    ) {
        let demand = |&(object, bounds): &(ObjectId, Rect)| {
            Some(Demand {
                asset: self.shown(object).filter(|it| self.has_picture(it.asset))?,
                pixels: bounds.width.max(bounds.height) * scale,
                distance: 0.0,
                selected: false,
                visible: true,
            })
        };
        let wanted: Vec<_> = places.iter().filter_map(demand).collect();
        self.demand(wanted, cx);
    }

    fn demand(&mut self, wanted: Vec<Demand<Shown>>, cx: &mut Context<Self>) {
        self.any_turned |= wanted.iter().any(|demand| demand.asset.turn != Turn::None);
        if self.any_turned {
            self.turn_previews(&wanted);
        }
        self.previews.want(wanted);
        self.load_previews(cx);
    }

    /// Lets what is shown turned for the first time begin with what is known about
    /// its file, and with a small picture if there is one.
    fn turn_previews(&mut self, wanted: &[Demand<Shown>]) {
        let new = wanted.iter().map(|demand| demand.asset);
        let new: Vec<_> = new.filter(|&shown| !self.previews.knows(shown)).collect();
        // The same for each, so that they do not appear in different ways.
        let share = TURN_AT_ONCE / new.len().max(1) as u64;
        for shown in new {
            for other in shown.others() {
                let by = other.turn.until(shown.turn);
                let turned = |image: &Image| loader::turned(image, by);
                self.previews.adopt(shown, other, share, turned);
            }
        }
    }

    /// Starts as many jobs as the limits allow.
    fn load_previews(&mut self, cx: &mut Context<Self>) {
        loop {
            let mut jobs = Vec::new();
            for job in self.previews.dispatch_batch() {
                match self.workspace.catalog().get(job.asset.asset) {
                    Some(asset) => {
                        let mut others = job.asset.others();
                        let near = others.find_map(|other| {
                            let image = self.previews.held(other, &job)?.clone();
                            Some((image, other.turn.until(job.asset.turn)))
                        });
                        jobs.push((job, asset.locator.clone(), near));
                    }
                    None => {
                        let failed = Outcome::Failed(Failure::Unavailable);
                        self.previews.complete(job.id, failed);
                    }
                }
            }
            if jobs.is_empty() {
                break;
            }
            let shared = jobs.len() > 1;
            let batch = Arc::new(Batch::new(jobs));
            if shared {
                self.batches.push(batch.clone());
            }
            let (cache, working) = (self.cache.clone(), batch.clone());
            let work = cx
                .background_executor()
                .spawn(async move { working.run(&cache) });
            cx.spawn(async move |view, cx| {
                let (cheap, time) = work.await;
                // Without a view there is nobody to show it to.
                let _ = view.update(cx, |view, cx| {
                    view.batches.retain(|other| !Arc::ptr_eq(other, &batch));
                    if cheap > 0 {
                        view.previews.pace(cheap, time);
                    }
                    view.finish_batch(&batch, cx);
                    view.load_previews(cx);
                });
            })
            .detach();
        }
        if !self.batches.is_empty() && self.overdue.is_none() {
            self.overdue = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(loader::BATCH_PATIENCE).await;
                let _ = view.update(cx, |view, cx| {
                    view.overdue = None;
                    let is_late = |batch: &mut Arc<Batch>| batch.is_late();
                    for batch in view.batches.extract_if(.., is_late).collect::<Vec<_>>() {
                        view.previews.pace(1, loader::BATCH_PATIENCE);
                        view.finish_batch(&batch, cx);
                    }
                    view.load_previews(cx);
                });
            }));
        }
        if self.previews.is_blocked() && self.retry.is_none() {
            self.retry = Some(cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(loader::LIMITS.patience)
                    .await;
                let _ = view.update(cx, |view, cx| {
                    view.retry = None;
                    view.load_previews(cx);
                });
            }));
        }
    }

    fn finish_batch(&mut self, batch: &Batch, cx: &mut Context<Self>) {
        for (id, shown, outcome) in batch.collect() {
            self.finish_preview(id, shown, outcome, cx);
        }
    }

    fn finish_preview(
        &mut self,
        id: JobId,
        shown: Shown,
        outcome: Outcome<Image>,
        cx: &mut Context<Self>,
    ) {
        let probed = matches!(outcome, Outcome::Probed(_) | Outcome::Found { .. });
        let changed = self.previews.complete(id, outcome);
        if changed
            && probed
            && let Some(source) = self.previews.source(shown)
        {
            let (width, height) = (source.width, source.height);
            self.workspace
                .learn_size(&mut self.canvas, shown.asset, width, height);
        }
        // Its other turns may still be those of an older file.
        if let Some(source) = self.previews.source(shown).copied() {
            for other in shown.others() {
                self.previews.outdate(other, source.fingerprint);
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// The folder that is read, by name.
    fn folder(&self) -> String {
        let root = self.workspace.root().map(|root| root.path.clone());
        let name = root.map(|path| Locator::new(path).display_name().into_owned());
        name.unwrap_or_default()
    }

    /// Previews in memory stay. Those of files that are decoded later are stored.
    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        let cache = self.cache.clone();
        let clearing = cx.background_executor().spawn(async move { cache.clear() });
        cx.spawn(async move |view, cx| {
            let cleared = match clearing.await {
                Ok(removed) => describe_cleared(&removed),
                Err(error) => format!("Could not clear the preview cache: {error}"),
            };
            let _ = view.update(cx, |view, cx| {
                view.cleared = Some(cleared);
                cx.notify();
            });
        })
        .detach();
    }

    fn status(&self) -> String {
        if let Some(notice) = self.notice.as_ref().or(self.cleared.as_ref()) {
            return notice.clone();
        }
        let scanned = self.workspace.root().is_some_and(|root| root.scan);
        let files = self.workspace.catalog().len();
        let found = |progress: &Progress| match scanned {
            true => summary(progress),
            false => plural(files, "file"),
        };
        let mut status = match self.workspace.ingestion() {
            Ingestion::None => return String::new(),
            // A folder that is read for the first time fills the canvas meanwhile.
            Ingestion::Running(progress) => {
                format!("Reading {} · {}", self.folder(), found(progress))
            }
            Ingestion::Ended(_, ScanEnd::RootUnavailable(reason)) => {
                format!("{} is unavailable: {reason}", self.folder())
            }
            Ingestion::Ended(progress, end) => {
                let outcome = match end {
                    ScanEnd::EntryLimit => {
                        format!(" · stopped at {} entries", DISCOVERY_LIMITS.max_entries)
                    }
                    ScanEnd::Interrupted => " · reading stopped unexpectedly".into(),
                    ScanEnd::Exhausted | ScanEnd::RootUnavailable(_) => String::new(),
                };
                format!("{} · {}{outcome}", self.folder(), found(progress))
            }
        };
        let absences = self.workspace.absences();
        for (absence, reason) in [
            (Absence::Missing, "missing"),
            (Absence::Disconnected, "on a disk that is not connected"),
            (Absence::Denied, "without permission to read"),
            (Absence::Unknown, "that cannot be read"),
        ] {
            if let Some(count) = absences.get(&absence) {
                status.push_str(&format!(" · {count} {reason}"));
            }
        }
        match self.workspace.exchanged() {
            0 => {}
            count => status.push_str(&format!(
                " · {} replaced since this was saved",
                plural(count, "file")
            )),
        }
        if self.is_saving() {
            status.push_str(" · Saving…");
        }
        if let Some(reason) = self.unprotected() {
            status.push_str(&format!(" · Changes would not survive a crash: {reason}"));
        }
        status
    }

    /// Fills the workspace without a filesystem. The first `images` files have a
    /// preview, which the loader draws instead of reading it.
    #[cfg(feature = "workloads")]
    pub fn synthesize(&mut self, objects: usize, images: usize) {
        use visual_manager_core::{discovery::Batch, identity::Observation};
        let empty = PathBuf::from("/var/empty");
        let generation = self
            .discovery
            .start(empty, DISCOVERY_LIMITS)
            .expect("a reader");
        self.discovery.stop();
        self.workspace
            .begin(generation, crate::workload::SYNTHETIC.into());
        let observation = |index| {
            let kind = if index < images { "jpg" } else { "txt" };
            Observation {
                locator: Locator::new(
                    format!("{}/{index:06}.{kind}", crate::workload::SYNTHETIC).into(),
                ),
                file_key: None,
                revision: None,
            }
        };
        let applied = self.workspace.apply(Batch {
            generation,
            observations: (0..objects).map(observation).collect(),
            findings: Vec::new(),
            volumes: Vec::new(),
            progress: Progress::default(),
            flushed_at: std::time::Instant::now(),
            end: Some(ScanEnd::Exhausted),
        });
        self.collect_images(applied.expect("the current generation").added);
        self.arrived(None);
    }

    pub fn asset(&self, object: ObjectId) -> Option<AssetId> {
        Some(self.workspace.scene().get(object)?.payload.asset)
    }

    /// What an object shows, and which way up.
    pub fn shown(&self, object: ObjectId) -> Option<Shown> {
        Some(self.workspace.scene().get(object)?.payload.shown())
    }

    /// Size of the media the way that an object shows it, once known.
    pub fn pixels(&self, object: ObjectId) -> Option<(u32, u32)> {
        let shown = self.shown(object)?;
        Some(shown.turn.sides(self.workspace.pixels(shown.asset)?))
    }

    /// Why an object has no preview, unless it may still get one.
    pub fn remark(&self, object: ObjectId) -> Option<&'static str> {
        let asset = self.asset(object)?;
        if let Some(Presence::Absent(absence)) = self.workspace.presence(asset) {
            return Some(match absence {
                Absence::Missing => "missing",
                Absence::Disconnected => "disk not connected",
                Absence::Denied => "no permission",
                Absence::Unknown => "unreadable",
            });
        }
        let failure = match self.images.contains(&asset) {
            true => self.previews.failure(self.shown(object)?)?,
            false => Failure::Unsupported,
        };
        Some(loader::describe(failure))
    }

    pub fn locator(&self, object: ObjectId) -> Option<&Locator> {
        self.workspace.locator(object)
    }

    /// Ends the gesture in progress and keeps its result.
    pub fn release(&mut self) {
        self.canvas.release(self.workspace.scene());
        self.pressed = None;
        self.commit();
    }

    /// Records what finished gestures have changed.
    pub fn commit(&mut self) {
        for edit in self.canvas.take_edits() {
            self.workspace.commit(edit);
        }
    }

    /// Updates the cursor hint and returns whether it changed.
    pub fn point_at(&mut self, at: Point) -> bool {
        let hint = self.canvas.hint(self.workspace.scene(), at);
        std::mem::replace(&mut self.hint, hint) != hint
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.canvas.is_idle() && self.escape_spent {
            return;
        }
        if self.cancel_video() || self.leave_comparison() {
            self.escape_spent = true;
            return cx.notify();
        }
        self.escape_spent = !self.canvas.is_idle();
        self.canvas.cancel(self.workspace.scene_mut());
        self.pressed = None;
        cx.notify();
    }

    /// Runs a command on the canvas and redraws it.
    fn command(&mut self, cx: &mut Context<Self>, run: impl FnOnce(&mut Canvas, &mut Workspace)) {
        run(&mut self.canvas, &mut self.workspace);
        cx.notify();
    }

    /// Runs a command that changes the workspace, once the gesture in progress
    /// has ended.
    fn edit(
        &mut self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Workspace, &mut Canvas) -> bool,
    ) {
        self.release();
        run(&mut self.workspace, &mut self.canvas);
        cx.notify();
    }

    /// Runs a command that can change which objects are flagged.
    pub fn flag(
        &mut self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Workspace, &mut Canvas) -> bool,
    ) {
        self.edit(cx, run);
        if self.workspace.filter() != Filter::All && self.finding.is_some() {
            self.search_again(cx);
        }
    }

    /// Shows only what is flagged, or everything again.
    fn show_flagged(&mut self, cx: &mut Context<Self>) {
        self.release();
        let filter = match self.workspace.filter() {
            Filter::All => Filter::Flagged,
            Filter::Flagged => Filter::All,
        };
        self.workspace.show(&mut self.canvas, filter);
        if self.finding.is_some() {
            self.search_again(cx);
        }
        cx.notify();
    }

    /// Whether everything that is selected is flagged.
    fn selection_is_flagged(&self) -> bool {
        let selected = self.canvas.selection().ids();
        let flagged = |&id| self.asset(id).is_some_and(|a| self.workspace.is_flagged(a));
        !selected.is_empty() && selected.iter().all(flagged)
    }

    /// Selects the next object on one side.
    fn step(&mut self, side: Side, cx: &mut Context<Self>) {
        self.release();
        self.command(cx, |canvas, w| canvas.step(w.scene_mut(), side));
    }

    fn reveal(&mut self, _: &Reveal, _: &mut Window, cx: &mut Context<Self>) {
        if let &[object] = self.canvas.selection().ids()
            && let Some(locator) = self.locator(object)
        {
            cx.reveal_path(locator.as_path());
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // macOS does not report the release of a key while Command is down.
        if event.keystroke.key == "space"
            && !event.keystroke.modifiers.platform
            && !std::mem::replace(&mut self.space_held, true)
        {
            if !event.keystroke.modifiers.modified() {
                self.space_down(cx);
            }
            cx.notify();
        }
    }

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.modifiers.platform && std::mem::take(&mut self.space_held) {
            self.spoil_tap();
            cx.notify();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "space" => {
                self.space_held = false;
                self.space_up(cx);
                cx.notify();
            }
            "escape" => self.escape_spent = false,
            _ => {}
        }
    }

    /// Adds the commands that need the canvas on screen.
    fn canvas_commands<E: InteractiveElement + FluentBuilder>(
        &self,
        div: E,
        cx: &mut Context<Self>,
    ) -> E {
        div.when(!self.canvas.selection().ids().is_empty(), |div| {
            div.on_action(cx.listener(|view, _: &LayOut, _, cx| {
                view.edit(cx, |w, canvas| w.lay_out(canvas, Sheet::Move));
            }))
            .on_action(cx.listener(|view, _: &LayOutCopies, _, cx| {
                view.edit(cx, |w, canvas| w.lay_out(canvas, Sheet::Copy));
            }))
            .on_action(cx.listener(|view, _: &Duplicate, _, cx| {
                view.edit(cx, Workspace::duplicate);
            }))
            .on_action(cx.listener(|view, _: &Remove, _, cx| {
                view.edit(cx, Workspace::remove);
            }))
        })
        .on_action(cx.listener(|view, _: &SelectAll, _, cx| {
            view.command(cx, |canvas, w| canvas.select_all(w.scene()));
        }))
        .on_action(cx.listener(|view, _: &ShowFlagged, _, cx| view.show_flagged(cx)))
        .on_action(cx.listener(Self::find))
        .on_action(cx.listener(|view, _: &SelectLeft, _, cx| view.step(Side::Left, cx)))
        .on_action(cx.listener(|view, _: &SelectRight, _, cx| view.step(Side::Right, cx)))
        .on_action(cx.listener(|view, _: &SelectUp, _, cx| view.step(Side::Up, cx)))
        .on_action(cx.listener(|view, _: &SelectDown, _, cx| view.step(Side::Down, cx)))
        .on_action(cx.listener(|view, _: &ZoomIn, _, cx| {
            view.command(cx, |canvas, w| canvas.zoom_by(w.scene_mut(), ZOOM_STEP));
        }))
        .on_action(cx.listener(|view, _: &ZoomOut, _, cx| {
            view.command(cx, |canvas, w| {
                canvas.zoom_by(w.scene_mut(), 1.0 / ZOOM_STEP)
            });
        }))
        .on_action(cx.listener(|view, _: &ActualSize, _, cx| {
            view.command(cx, |canvas, w| canvas.reset_zoom(w.scene_mut()));
        }))
        .on_action(cx.listener(|view, _: &FitAll, _, cx| {
            view.command(cx, |canvas, w| canvas.fit_all(w.scene_mut()));
        }))
        .on_action(cx.listener(|view, _: &FitSelection, _, cx| {
            view.command(cx, |canvas, w| canvas.fit_selection(w.scene_mut()));
        }))
    }

    fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = theme.hover;
        let button = |id: &'static str, label: SharedString| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded_sm()
                .hover(move |style| style.bg(hover))
                .child(label)
        };
        let any = self.workspace.scene().shown().next().is_some();
        let filtered = self.workspace.filter() != Filter::All;
        let comparing = self.comparing.is_some();
        let selected = self.canvas.selection().ids().len();
        let zoom = self.canvas.camera().zoom() * 100.0;
        // Below 10%, whole numbers would hide most of the change.
        let digits = if zoom < 10.0 { 1 } else { 0 };
        div()
            .h(px(40.0))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .bg(theme.panel)
            .border_b_1()
            .border_color(theme.border)
            .child(
                button("open", "Open…".into())
                    .on_click(cx.listener(|view, _, window, cx| view.choose(false, window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .truncate()
                    .child(match self.is_edited() {
                        true => format!("{} — Edited", self.name),
                        false => self.name.clone(),
                    }),
            )
            // After a start from the Finder nobody has been asked, and copies expire.
            .when(self.can_recover(), |bar| {
                bar.child(
                    button("recover", "Recover Unsaved Work…".into())
                        .debug_selector(|| "RECOVER".into())
                        .text_color(theme.accent)
                        .on_click(
                            cx.listener(|view, _, window, cx| view.offer_recovery(window, cx)),
                        ),
                )
            })
            .when(self.is_edited(), |bar| {
                bar.child(
                    button("save", "Save".into())
                        .on_click(cx.listener(|view, _, window, cx| view.save(None, window, cx))),
                )
            })
            .children(self.find_bar(theme, cx))
            .when(selected > 0, |bar| {
                bar.when(!comparing, |bar| {
                    bar.child(
                        div()
                            .px_2()
                            .text_color(theme.muted)
                            .child(format!("{selected} selected")),
                    )
                })
                .child({
                    let label = match self.selection_is_flagged() {
                        true => "Unflag",
                        false => "Flag",
                    };
                    button("flag", label.into()).on_click(cx.listener(|view, _, _, cx| {
                        view.flag(cx, Workspace::toggle_flag);
                    }))
                })
                .child(
                    button("rotate", "Rotate".into()).on_click(cx.listener(|view, _, _, cx| {
                        view.edit(cx, |workspace, canvas| workspace.turn(canvas, Turn::Right));
                    })),
                )
                .when(selected > 1, |bar| {
                    bar.child(
                        button("lay-out", "Contact Sheet".into()).on_click(cx.listener(
                            |view, _, _, cx| {
                                view.edit(cx, |w, canvas| w.lay_out(canvas, Sheet::Move));
                            },
                        )),
                    )
                })
                .when(!comparing && self.can_compare(), |bar| {
                    bar.child(button("compare", "Compare".into()).on_click(
                        cx.listener(|view, _, window, cx| view.toggle_comparison(window, cx)),
                    ))
                })
                .when(!comparing, |bar| {
                    bar.child(button("fit-selection", "Fit Selection".into()).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.command(cx, |canvas, w| canvas.fit_selection(w.scene_mut()))
                        }),
                    ))
                })
            })
            .when(
                !comparing && (filtered || self.workspace.flagged() > 0),
                |bar| {
                    let label = format!("Flagged · {}", self.workspace.flagged());
                    bar.child(
                        button("show-flagged", label.into())
                            .when(filtered, |button| button.bg(hover).text_color(theme.accent))
                            .on_click(cx.listener(|view, _, _, cx| view.show_flagged(cx))),
                    )
                },
            )
            .when(any && !comparing, |bar| {
                bar.child(button("fit-all", "Fit All".into()).on_click(cx.listener(
                    |view, _, _, cx| view.command(cx, |canvas, w| canvas.fit_all(w.scene_mut())),
                )))
            })
            .child(
                button("info", "Info".into())
                    .when(self.inspector.is_open, |button| {
                        button.bg(hover).text_color(theme.accent)
                    })
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_inspector(cx))),
            )
            .children(self.compare_bar(theme, cx))
            .when(!comparing, |bar| {
                bar.child(
                    button("zoom-out", "−".into()).on_click(cx.listener(|view, _, _, cx| {
                        view.command(cx, |canvas, w| {
                            canvas.zoom_by(w.scene_mut(), 1.0 / ZOOM_STEP)
                        });
                    })),
                )
                .child(
                    button("zoom", format!("{zoom:.digits$}%").into())
                        .min_w(px(56.0))
                        .text_center()
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.command(cx, |canvas, w| canvas.reset_zoom(w.scene_mut()));
                        })),
                )
                .child(
                    button("zoom-in", "+".into()).on_click(cx.listener(|view, _, _, cx| {
                        view.command(cx, |canvas, w| canvas.zoom_by(w.scene_mut(), ZOOM_STEP));
                    })),
                )
            })
    }

    fn status_bar(&self, theme: &Theme) -> impl IntoElement + use<> {
        let cost = self.cost;
        div()
            .h(px(26.0))
            .flex_none()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .bg(theme.panel)
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted)
            .child(div().flex_1().min_w_0().truncate().child(self.status()))
            .children(self.describe_selection())
            .when(self.show_diagnostics, |bar| {
                let stats = self.previews.stats();
                let bar = bar.child(format!(
                    "{} previews · {} MiB · {} running · {} waiting{}",
                    stats.held,
                    stats.held_bytes >> 20,
                    stats.running,
                    stats.waiting,
                    self.explain_selection(),
                ));
                let bar = bar.child(self.video_diagnostics());
                // The cost is that of the previous frame.
                bar.child(format!(
                    "{} objects · {} visible · {} drawn · {} areas · plan {} µs · paint {} µs",
                    self.workspace.scene().objects().len(),
                    cost.visible,
                    cost.drawn,
                    cost.covered,
                    cost.plan_micros,
                    cost.paint_micros,
                ))
            })
    }

    /// The file of the only selected object, and what is known about it.
    fn describe_selection(&self) -> Option<String> {
        let &[object] = self.canvas.selection().ids() else {
            return None;
        };
        let mut text = self.locator(object)?.display_name().into_owned();
        if let Some((width, height)) = self.pixels(object) {
            text.push_str(&format!(" · {width} × {height}"));
        }
        if let Some(remark) = self.remark(object) {
            text.push_str(&format!(" · {remark}"));
        }
        if self.selection_is_flagged() {
            text.push_str(" · flagged");
        }
        if let Some(remark) = self.video_remark(object) {
            text.push_str(&format!(" · {remark}"));
        }
        Some(text)
    }

    /// Which resolutions the only selected object has and wants.
    fn explain_selection(&self) -> String {
        let &[object] = self.canvas.selection().ids() else {
            return String::new();
        };
        let Some(shown) = self.shown(object) else {
            return String::new();
        };
        if let Some(remark) = self.remark(object) {
            return format!(" · selected: {remark}");
        }
        let (held, wanted) = self.previews.tiers(shown);
        let wanted = wanted.map_or("nothing".into(), |side| format!("{side} px"));
        format!(" · selected: has {held:?} px, wants {wanted}")
    }

    /// Shown in the middle of a canvas without objects.
    fn message(&self, theme: &Theme) -> Option<AnyElement> {
        if self.workspace.scene().shown().next().is_some() {
            return None;
        }
        let (title, detail) = match self.workspace.ingestion() {
            // The flags of files whose objects were removed are kept.
            _ if !self.workspace.scene().objects().is_empty() => (
                match self.workspace.flagged() {
                    0 => "Nothing is flagged",
                    _ => "Nothing on the canvas is flagged",
                },
                "Press ⇧F to show everything, and F to flag what is selected.".into(),
            ),
            _ if self.notice.is_some() => ("Something went wrong", self.status()),
            Ingestion::None => (
                "Open a folder to see its files, or a workspace",
                format!("Press {OPEN_SHORTCUT}. Files are only read, never changed."),
            ),
            Ingestion::Running(_) if self.unanswered => (
                "Waiting for the disk",
                format!("{} has not answered yet. {UNANSWERED}", self.folder()),
            ),
            Ingestion::Running(_) => ("Reading…", String::new()),
            Ingestion::Ended(_, ScanEnd::RootUnavailable(_)) => {
                ("The folder could not be read", self.status())
            }
            Ingestion::Ended(..) => ("No files here", self.status()),
        };
        let message = div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .child(title)
            .child(div().text_color(theme.muted).child(detail));
        Some(message.into_any_element())
    }
}

impl Drop for WorkspaceView {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.attend(window, cx);
        self.follow_comparison();
        self.follow_video(window, cx);
        self.inspect(cx);
        let theme = Theme::new(window.appearance());
        div()
            .track_focus(&self.focus)
            .key_context(match self.comparing {
                Some(_) => "Workspace Comparing",
                None => "Workspace",
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .on_action(cx.listener(|view, _: &Quit, window, cx| view.ask_to_quit(window, cx)))
            .on_action(cx.listener(|view, _: &CloseWindow, window, cx| view.close(window, cx)))
            .on_action(cx.listener(|view, _: &New, window, cx| view.new_workspace(window, cx)))
            .on_action(cx.listener(|view, _: &Open, window, cx| view.choose(false, window, cx)))
            .on_action(cx.listener(|view, _: &OpenFile, window, cx| view.choose(true, window, cx)))
            // The menu shows commands without a listener as unavailable.
            .when(self.can_save(), |div| {
                div.on_action(cx.listener(|view, _: &Save, window, cx| {
                    view.save(None, window, cx);
                }))
                .on_action(cx.listener(|view, _: &SaveAs, window, cx| {
                    view.save_as(None, window, cx);
                }))
                .on_action(cx.listener(|view, _: &CheckFiles, _, cx| {
                    view.release();
                    // The preview of a file may have failed while it was away.
                    view.previews.recheck();
                    view.inspector.recheck();
                    view.survey(view.workspace.known(), cx);
                    cx.notify();
                }))
            })
            .when(self.can_recover(), |div| {
                div.on_action(cx.listener(|view, _: &RecoverWork, window, cx| {
                    view.offer_recovery(window, cx);
                }))
            })
            .when(self.can_undo(), |div| {
                div.on_action(cx.listener(|view, _: &Undo, _, cx| view.travel(false, cx)))
            })
            .when(self.can_redo(), |div| {
                div.on_action(cx.listener(|view, _: &Redo, _, cx| view.travel(true, cx)))
            })
            .when(!self.canvas.selection().ids().is_empty(), |div| {
                div.on_action(cx.listener(|view, _: &ToggleFlag, _, cx| {
                    view.flag(cx, Workspace::toggle_flag);
                }))
                .on_action(cx.listener(|view, _: &RemoveFlag, _, cx| {
                    view.flag(cx, |workspace, canvas| workspace.flag(canvas, false));
                }))
                .on_action(cx.listener(|view, _: &TurnRight, _, cx| {
                    view.edit(cx, |workspace, canvas| workspace.turn(canvas, Turn::Right));
                }))
                .on_action(cx.listener(|view, _: &TurnLeft, _, cx| {
                    view.edit(cx, |workspace, canvas| workspace.turn(canvas, Turn::Left));
                }))
                .on_action(cx.listener(|view, _: &TurnBack, _, cx| {
                    view.edit(cx, Workspace::turn_back);
                }))
            })
            .when(self.canvas.selection().ids().len() == 1, |div| {
                div.on_action(cx.listener(Self::reveal))
            })
            .when(self.lost().is_some(), |div| {
                div.on_action(cx.listener(|view, _: &LocateFile, window, cx| {
                    view.locate(window, cx);
                }))
            })
            .map(|div| self.video_commands(div, cx))
            .map(|div| match self.comparing {
                Some(_) => self.compare_commands(div, cx),
                None => self.canvas_commands(div, cx),
            })
            .when(self.can_compare(), |div| {
                div.on_action(cx.listener(|view, _: &ToggleComparison, window, cx| {
                    view.toggle_comparison(window, cx);
                }))
            })
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|view, _: &ToggleInspector, _, cx| view.toggle_inspector(cx)))
            .on_action(cx.listener(|view, _: &ClearCache, _, cx| view.clear_cache(cx)))
            .on_action(cx.listener(|view, _: &ToggleDiagnostics, _, cx| {
                view.show_diagnostics = !view.show_diagnostics;
                cx.notify();
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .text_sm()
            .text_color(theme.text)
            .child(self.toolbar(&theme, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div().relative().flex_1().min_w_0().flex().flex_col().map(
                            |area| match self.comparison(&theme, window, cx) {
                                Some(sides) => area.child(sides),
                                None => area.child(canvas(cx)).children(self.message(&theme)),
                            },
                        ),
                    )
                    .children(self.inspector_panel(&theme, window)),
            )
            .child(self.status_bar(&theme))
    }
}

fn plural(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

fn summary(progress: &Progress) -> String {
    let mut text = format!(
        "{} in {}",
        plural(progress.files, "file"),
        plural(progress.directories, "folder")
    );
    for (count, label) in [
        (progress.skipped_links, "skipped link"),
        (progress.depth_limited, "skipped deep folder"),
    ] {
        if count > 0 {
            text.push_str(&format!(" · {}", plural(count, label)));
        }
    }
    if progress.errors > 0 {
        text.push_str(&format!(" · {} unreadable", progress.errors));
    }
    if let Some((locator, kind)) = &progress.first_error {
        text.push_str(&format!(" ({}: {kind})", locator.display_name()));
    }
    text
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use gpui::{
        Entity, Modifiers, PinchEvent, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext,
        point, size,
    };
    use std::{
        fs,
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Instant,
    };
    use visual_manager_core::{
        layout,
        previews::{Job, Limits, TIERS},
    };

    /// Enough files to need several ingestion ticks.
    const MANY: usize = 256 * QUEUE_BATCHES * 3;
    /// Height of the toolbar, which is above the canvas.
    const TOP: f64 = 40.0;

    pub struct Fixture(pub PathBuf);

    impl Fixture {
        pub fn new(files: usize) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vm-desktop-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            for index in 0..files {
                fs::File::create(path.join(format!("{index:05}"))).unwrap();
            }
            Self(path)
        }

        pub fn image(&self, name: &str) {
            let source =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/fixtures/mock-image.png");
            fs::copy(source, self.0.join(name)).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn open_view(
        directory: Option<PathBuf>,
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        cx.add_window_view(|window, cx| WorkspaceView::new(directory, window, cx))
    }

    /// Lets the reader threads run, then fires one ingestion timer.
    pub fn tick(cx: &mut VisualTestContext) {
        thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(INGEST_INTERVAL);
        cx.run_until_parked();
    }

    pub fn finish(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while view.read_with(cx, |view, _| {
            matches!(view.workspace.ingestion(), Ingestion::Running(_))
        }) {
            assert!(Instant::now() < deadline, "ingestion stalled");
            tick(cx);
        }
    }

    pub fn tiles(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |view, _| view.workspace.scene().objects().len())
    }

    /// A window position for a point on the canvas.
    fn at(x: f64, y: f64) -> gpui::Point<gpui::Pixels> {
        point(px(x as f32), px((y + TOP) as f32))
    }

    /// The window position of the center of the object at `index`.
    pub fn center(
        view: &Entity<WorkspaceView>,
        index: usize,
        cx: &mut VisualTestContext,
    ) -> gpui::Point<gpui::Pixels> {
        let bounds = view.read_with(cx, |view, _| {
            let bounds = view.workspace.scene().objects()[index].bounds;
            view.canvas.camera().project(bounds)
        });
        at(
            bounds.origin.x + bounds.width / 2.,
            bounds.origin.y + bounds.height / 2.,
        )
    }

    pub fn drag(
        cx: &mut VisualTestContext,
        button: MouseButton,
        from: gpui::Point<gpui::Pixels>,
        by: (f32, f32),
    ) {
        let none = Modifiers::default();
        cx.simulate_mouse_down(from, button, none);
        for step in [0.5, 1.0] {
            let to = from + point(px(by.0 * step), px(by.1 * step));
            cx.simulate_mouse_move(to, button, none);
        }
    }

    fn selected(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |view, _| view.canvas.selection().ids().len())
    }

    /// A finished folder of plain files with its window.
    fn opened(
        files: usize,
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        let fixture = Fixture::new(files);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        (view, cx)
    }

    #[gpui::test]
    fn navigation_and_edits_survive_incremental_ingestion(cx: &mut TestAppContext) {
        let fixture = Fixture::new(MANY);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        // On a busy machine the first batch may take a while.
        let deadline = Instant::now() + Duration::from_secs(20);
        while tiles(&view, cx) == 0 && Instant::now() < deadline {
            tick(cx);
        }
        let partial = tiles(&view, cx);
        assert!(partial > 0 && partial < MANY, "{partial}");
        assert!(
            view.read_with(cx, |view, _| view.status())
                .starts_with("Reading ")
        );

        // Move the first object, then pan and zoom, and leave a drag unfinished.
        let first = center(&view, 0, cx);
        drag(cx, MouseButton::Left, first, (40., 24.));
        cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
        cx.simulate_event(ScrollEvent {
            position: at(100., 100.),
            delta: ScrollDelta::Pixels(point(px(-30.), px(-10.))),
            ..Default::default()
        });
        cx.simulate_event(PinchEvent {
            position: at(100., 100.),
            delta: -0.25,
            ..Default::default()
        });
        let second = center(&view, 1, cx);
        drag(cx, MouseButton::Left, second, (0., 30.));
        let state = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let objects = &view.workspace.scene().objects()[..partial];
                let bounds: Vec<_> = objects.iter().map(|object| object.bounds).collect();
                (
                    bounds,
                    view.canvas.selection().clone(),
                    *view.canvas.camera(),
                )
            })
        };
        let before = state(&view, cx);
        let origin = layout::slot(0).origin;
        assert_eq!(
            before.0[0].origin,
            Point {
                x: origin.x + 40.,
                y: origin.y + 24.
            }
        );
        assert_eq!(before.0[1].origin.y, layout::slot(1).origin.y + 40.);
        assert_eq!(before.2.zoom(), 0.75);

        finish(&view, cx);
        assert_eq!(state(&view, cx), before);
        assert!(view.read_with(cx, |view, _| !view.canvas.is_idle()));
        assert_eq!(tiles(&view, cx), MANY);
        let status = view.read_with(cx, |view, _| view.status());
        assert!(
            status.ends_with(&format!("{MANY} files in 1 folder")),
            "{status}"
        );
    }

    #[gpui::test]
    fn pointer_and_keyboard_select_move_resize_and_cancel(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys([gpui::KeyBinding::new("escape", Cancel, None)]));
        let (view, cx) = opened(12, cx);
        let none = Modifiers::default();
        let bounds = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| -> Vec<Rect> {
            view.read_with(cx, |view, _| {
                let objects = view.workspace.scene().objects();
                objects.iter().map(|object| object.bounds).collect()
            })
        };
        let start = bounds(&view, cx);

        // A rectangle from the background over the first two columns and rows.
        drag(cx, MouseButton::Left, at(8., 8.), (260., 300.));
        assert_eq!(selected(&view, cx), 4);
        cx.simulate_mouse_up(at(268., 308.), MouseButton::Left, none);
        let third = center(&view, 2, cx);
        cx.simulate_click(third, Modifiers::shift());
        assert_eq!(selected(&view, cx), 5);
        cx.simulate_click(third, Modifiers::shift());
        assert_eq!(selected(&view, cx), 4);

        // The drag goes on over the toolbar and outside the window.
        let first = center(&view, 0, cx);
        drag(cx, MouseButton::Left, first, (0., -400.));
        let moved = bounds(&view, cx);
        assert_eq!(moved[0].origin.y, start[0].origin.y - 400.);
        assert_eq!(moved[9].origin.y, start[9].origin.y - 400.);
        assert_eq!(moved[2], start[2]);
        cx.simulate_keystrokes("escape");
        cx.simulate_event(KeyUpEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
        });
        assert_eq!(bounds(&view, cx), start);
        cx.simulate_mouse_up(first, MouseButton::Left, none);
        assert_eq!(selected(&view, cx), 4);

        // Drag the bottom right corner of the frame around the selection.
        let corner = view.read_with(cx, |view, _| {
            let (frame, _) = view.canvas.frame(view.workspace.scene()).unwrap();
            at(frame.right(), frame.bottom())
        });
        drag(cx, MouseButton::Left, corner, (336., 360.));
        cx.simulate_mouse_up(corner, MouseButton::Left, none);
        let resized = bounds(&view, cx);
        assert_eq!(resized[0].origin, start[0].origin);
        assert!((resized[0].width - 320.).abs() < 1e-6, "{:?}", resized[0]);
        assert_eq!(resized[0].width, resized[0].height);

        cx.simulate_keystrokes("escape");
        assert_eq!(selected(&view, cx), 0);
    }

    #[gpui::test]
    fn panning_works_over_objects_with_the_space_bar_or_another_button(cx: &mut TestAppContext) {
        let (view, cx) = opened(12, cx);
        let origin = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.canvas.camera().to_screen(Point::default())
            })
        };
        let start = origin(&view, cx);
        let first = center(&view, 0, cx);
        drag(cx, MouseButton::Middle, first, (50., 20.));
        cx.simulate_mouse_up(first, MouseButton::Middle, Modifiers::default());
        assert_eq!(
            origin(&view, cx),
            Point {
                x: start.x + 50.,
                y: start.y + 20.
            }
        );

        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        drag(cx, MouseButton::Left, first, (-50., -20.));
        cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
        assert_eq!(origin(&view, cx), start);
        assert_eq!(selected(&view, cx), 0);

        // A wheel zooms about the pointer instead of panning.
        let world = view.read_with(cx, |view, _| {
            view.canvas.camera().to_world(Point { x: 200., y: 100. })
        });
        cx.simulate_event(ScrollEvent {
            position: at(200., 100.),
            delta: ScrollDelta::Lines(point(0., 3.)),
            ..Default::default()
        });
        view.read_with(cx, |view, _| {
            assert!(view.canvas.camera().zoom() > 1.0);
            let held = view.canvas.camera().to_screen(world);
            assert!((held.x - 200.).abs() < 1e-9 && (held.y - 100.).abs() < 1e-9);
        });
    }

    #[gpui::test]
    fn losing_the_window_or_the_button_ends_a_drag_where_it_is(cx: &mut TestAppContext) {
        let (view, cx) = opened(3, cx);
        let first = center(&view, 0, cx);
        cx.update(|window, _| window.activate_window());
        for lose_window in [true, false] {
            drag(cx, MouseButton::Left, first, (10., 0.));
            assert!(view.read_with(cx, |view, _| !view.canvas.is_idle()));
            if lose_window {
                cx.deactivate_window();
                assert!(view.read_with(cx, |view, _| view.canvas.is_idle()));
            }
            // Moving without a button must not continue the drag.
            cx.simulate_mouse_move(first + point(px(500.), px(0.)), None, Modifiers::default());
            assert!(view.read_with(cx, |view, _| view.canvas.is_idle()));
        }
        view.read_with(cx, |view, _| {
            let moved = view.workspace.scene().objects()[0].bounds.origin.x;
            assert_eq!(moved, layout::slot(0).origin.x + 20.);
        });
    }

    #[gpui::test]
    fn control_and_repeated_keys_do_not_leave_a_gesture_behind(cx: &mut TestAppContext) {
        let (view, cx) = opened(3, cx);
        let first = center(&view, 0, cx);
        let idle = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.canvas.is_idle());
        // Control was pressed during the drag, so another button is released.
        drag(cx, MouseButton::Left, first, (10., 0.));
        cx.simulate_mouse_up(first, MouseButton::Right, Modifiers::control());
        assert!(idle(cx));

        // Holding Escape cancels the drag but keeps the restored selection.
        drag(cx, MouseButton::Left, first, (30., 0.));
        cx.dispatch_action(Cancel);
        assert!(idle(cx));
        cx.dispatch_action(Cancel);
        assert_eq!(selected(&view, cx), 1);
        let key = |key: &'static str| gpui::Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyUpEvent {
            keystroke: key("escape"),
        });
        cx.dispatch_action(Cancel);
        assert_eq!(selected(&view, cx), 0);

        // The release of the space bar is not reported while Command is down.
        cx.simulate_event(KeyDownEvent {
            keystroke: key("space"),
            is_held: false,
            prefer_character_input: false,
        });
        assert!(view.read_with(cx, |view, _| view.space_held));
        cx.simulate_modifiers_change(Modifiers::command());
        assert!(!view.read_with(cx, |view, _| view.space_held));
    }

    #[gpui::test]
    fn unusual_file_names_can_be_drawn(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        std::fs::write(fixture.0.join("two\nlines.a\tb"), []).unwrap();
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 1);
    }

    #[gpui::test]
    fn the_empty_window_explains_itself_and_commands_do_no_harm(cx: &mut TestAppContext) {
        let (view, cx) = open_view(None, cx);
        cx.dispatch_action(FitAll);
        cx.dispatch_action(FitSelection);
        cx.dispatch_action(SelectAll);
        cx.dispatch_action(ZoomIn);
        cx.dispatch_action(Cancel);
        drag(cx, MouseButton::Left, at(50., 50.), (100., 100.));
        cx.simulate_mouse_up(at(150., 150.), MouseButton::Left, Modifiers::default());
        assert_eq!((tiles(&view, cx), selected(&view, cx)), (0, 0));
        view.read_with(cx, |view, _| {
            assert_eq!(view.canvas.camera().zoom(), ZOOM_STEP);
            assert!(view.message(&Theme::new(Default::default())).is_some());
        });
    }

    #[gpui::test]
    fn the_picker_replaces_a_folder_that_is_still_being_read(cx: &mut TestAppContext) {
        let (old, new) = (Fixture::new(MANY), Fixture::new(2));
        let (view, cx) = open_view(Some(old.0.clone()), cx);
        tick(cx);
        let first = center(&view, 0, cx);
        drag(cx, MouseButton::Left, first, (30., 30.));
        let stale = view.read_with(cx, |view, _| view.canvas.selection().ids()[0]);

        // Dismissing the picker changes nothing, and a second request is ignored.
        cx.dispatch_action(Open);
        cx.dispatch_action(Open);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && options.files && !options.multiple);
            None
        });
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_paths());
        assert!(tiles(&view, cx) > 2);

        cx.dispatch_action(Open);
        cx.simulate_path_prompt_response(|_| Some(vec![new.0.clone()]));
        cx.run_until_parked();
        cx.simulate_prompt_answer("Don’t Save");
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.workspace.scene().objects().len(), 0);
            assert!(view.canvas.is_idle() && view.canvas.selection().ids().is_empty());
            assert!(view.workspace.scene().get(stale).is_none());
        });
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 2);
    }

    #[gpui::test]
    fn clearing_the_cache_says_so_and_changes_nothing_else(cx: &mut TestAppContext) {
        let fixture = Fixture::new(1);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        settle(&view, cx);
        view.update(cx, |view, cx| view.clear_cache(cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.status(),
                "Could not clear the preview cache: it is turned off"
            );
            assert!(!view.is_edited());
        });
        assert_eq!(tiles(&view, cx), 1);
    }

    #[gpui::test]
    fn an_unavailable_folder_is_reported(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        let (view, cx) = open_view(Some(fixture.0.join("missing")), cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 0);
        let status = view.read_with(cx, |view, _| view.status());
        assert!(status.starts_with("missing is unavailable: "), "{status}");
    }

    /// Draws and loads until nothing on screen is missing.
    pub fn settle(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        finish(view, cx);
        for _ in 0..20 {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
        assert!(view.read_with(cx, |view, _| view.previews.is_settled()));
    }

    /// Sizes of the previews that the object at `index` has.
    fn held(view: &Entity<WorkspaceView>, index: usize, cx: &mut VisualTestContext) -> Vec<u32> {
        view.read_with(cx, |view, _| {
            let object = &view.workspace.scene().objects()[index];
            view.previews.tiers(object.payload.shown()).0
        })
    }

    #[gpui::test]
    fn previews_follow_the_screen_and_are_released_with_their_folder(cx: &mut TestAppContext) {
        let (images, plain) = (Fixture::new(0), Fixture::new(1));
        for index in 0..400 {
            images.image(&format!("image-{index:03}.png"));
        }
        let (view, cx) = open_view(Some(images.0.clone()), cx);
        cx.simulate_resize(size(px(800.), px(600.)));
        settle(&view, cx);
        assert!(!held(&view, 0, cx).is_empty());
        assert_eq!(held(&view, 399, cx), [0; 0], "far from the screen");

        // Bring the last one into view.
        view.update(cx, |view, cx| {
            let bounds = view.workspace.scene().objects()[399].bounds;
            let delta = Point {
                x: 100. - bounds.origin.x,
                y: 100. - bounds.origin.y,
            };
            view.canvas.pan(view.workspace.scene_mut(), delta);
            cx.notify();
        });
        settle(&view, cx);
        let before = held(&view, 399, cx);
        assert_eq!(before.len(), 1);

        // Zooming in adds a sharper one, up to the size of the file.
        view.update(cx, |view, cx| {
            let at = Point { x: 180., y: 180. };
            view.canvas.zoom_at(view.workspace.scene_mut(), at, 4.0);
            cx.notify();
        });
        settle(&view, cx);
        let after = held(&view, 399, cx);
        assert!(after.last() > before.last(), "{after:?}");

        let image = view.update(cx, |view, _| {
            let asset = view.workspace.scene().objects()[399].payload.shown();
            Arc::downgrade(view.previews.paint(asset, 100.).unwrap())
        });
        view.update(cx, |view, cx| view.open(plain.0.clone(), cx));
        settle(&view, cx);
        assert_eq!(view.read_with(cx, |view, _| view.previews.stats().held), 0);
        assert!(image.upgrade().is_none(), "the window retained a preview");
    }

    #[gpui::test]
    fn the_nearest_images_are_read_ahead(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        for index in 0..1200 {
            fixture.image(&format!("image-{index:04}.png"));
        }
        // Without a size, nothing is on screen until the folder has been read.
        let (view, cx) = open_view(None, cx);
        cx.simulate_resize(size(px(800.), px(666.)));
        view.update(cx, |view, cx| {
            view.open(fixture.0.clone(), cx);
            // Too small to show, so nothing is loaded for now.
            view.canvas.zoom_by(view.workspace.scene_mut(), 1.0 / 64.0);
        });
        settle(&view, cx);
        view.update(cx, |view, cx| {
            let stats = view.previews.stats();
            assert_eq!((stats.probes, stats.decodes), (0, 0));

            // Look at the middle of the field.
            let scene = view.workspace.scene_mut();
            view.canvas
                .zoom_by(scene, 0.25 / view.canvas.camera().zoom());
            let field = view.canvas.camera().project(scene.extent().unwrap());
            let delta = Point {
                x: 400. - field.origin.x - field.width / 2.,
                y: 300. - field.origin.y - field.height / 2.,
            };
            view.canvas.pan(scene, delta);
            cx.notify();
        });
        settle(&view, cx);

        view.read_with(cx, |view, _| {
            let screen = view.canvas.viewport();
            let (mut loaded, mut missing) = (Vec::new(), Vec::new());
            for object in view.workspace.scene().objects() {
                let bounds = view.canvas.camera().project(object.bounds);
                if bounds.intersects(Rect::new(0., 0., screen.width, screen.height)) {
                    continue;
                }
                let x = bounds.origin.x + (bounds.width - screen.width) / 2.;
                let y = bounds.origin.y + (bounds.height - screen.height) / 2.;
                match view.previews.tiers(object.payload.shown()).0.is_empty() {
                    true => missing.push(x.hypot(y)),
                    false => loaded.push(x.hypot(y)),
                }
            }
            assert_eq!(loaded.len(), MAX_READ_AHEAD);
            let farthest = loaded.into_iter().fold(0., f64::max);
            let nearest = missing.into_iter().fold(f64::INFINITY, f64::min);
            assert!(farthest <= nearest + 1e-6, "{farthest} before {nearest}");
        });
    }

    #[gpui::test]
    fn files_without_a_preview_say_why_and_do_not_affect_others(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fs::write(fixture.0.join("a.png"), b"not a png").unwrap();
        fs::write(fixture.0.join("b.mov"), b"").unwrap();
        fixture.image("c.png");
        let whole = fs::read(fixture.0.join("c.png")).unwrap();
        fs::write(fixture.0.join("d.png"), &whole[..whole.len() / 2]).unwrap();
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        settle(&view, cx);
        view.read_with(cx, |view, _| {
            let of = |index: usize| {
                let object = &view.workspace.scene().objects()[index];
                let aspect = object.bounds.width / object.bounds.height;
                (view.remark(object.id), (aspect * 100.).round())
            };
            // Only files that could be probed take on their proportions.
            assert_eq!(of(0), (Some("no preview"), 100.));
            // Not every platform can read videos.
            let video = match crate::pictures::is_video("b.mov".as_ref()) {
                true => "damaged",
                false => "no preview",
            };
            assert_eq!(of(1), (Some(video), 100.));
            assert_eq!(of(2), (None, 178.));
            assert_eq!(of(3), (Some("damaged"), 178.));
        });
    }

    #[gpui::test]
    fn a_file_edited_elsewhere_is_read_again_when_the_window_returns(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fixture.image("a.png");
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        let image = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| {
            view.update(cx, |view, _| {
                let asset = view.workspace.scene().objects()[0].payload.shown();
                view.previews.paint(asset, 100.).map(|image| image.id)
            })
        };
        let first = image(&view, cx);
        assert!(first.is_some());

        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        assert_eq!(image(&view, cx), first, "nothing changed");

        cx.deactivate_window();
        let path = fixture.0.join("a.png");
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend([0; 16]);
        fs::write(&path, bytes).unwrap();
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        assert_ne!(image(&view, cx), first);

        // A deleted file keeps the last preview that was seen.
        let last = image(&view, cx);
        cx.deactivate_window();
        fs::remove_file(path).unwrap();
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        assert_eq!(image(&view, cx), last);
        let failure = view.read_with(cx, |view, _| {
            view.remark(view.workspace.scene().objects()[0].id)
        });
        assert_eq!(failure, Some("unavailable"));
    }

    #[gpui::test]
    fn a_batch_that_hangs_gives_back_its_other_files(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        for name in ["a.png", "b.png", "c.png"] {
            fixture.image(name);
        }
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        settle(&view, cx);
        view.update(cx, |view, cx| {
            view.previews = Previews::new(loader::LIMITS);
            // Quick files so far, so the next ones share a thread.
            for _ in 0..3 {
                view.previews.pace(100, Duration::from_micros(1));
            }
            let objects = view.workspace.scene().objects();
            let ids: Vec<_> = objects
                .iter()
                .map(|object| object.payload.shown())
                .collect();
            view.previews.want(ids.iter().map(|&asset| Demand {
                asset,
                pixels: 100.0,
                distance: 0.0,
                selected: false,
                visible: true,
            }));
            let locator = |job: &Job<Shown>| {
                let asset = view.workspace.catalog().get(job.asset.asset);
                asset.unwrap().locator.clone()
            };
            let jobs = view.previews.dispatch_batch().into_iter();
            let jobs: Vec<_> = jobs.map(|job| (locator(&job), job)).collect();
            assert_eq!(jobs.len(), 3);
            // Its thread never gets anywhere.
            let jobs = jobs.into_iter().map(|(locator, job)| (job, locator, None));
            view.batches.push(Arc::new(Batch::new(jobs.collect())));
            view.load_previews(cx);
        });
        cx.run_until_parked();
        assert_eq!(held(&view, 0, cx), [0; 0]);
        thread::sleep(loader::BATCH_PATIENCE);
        cx.executor().advance_clock(loader::BATCH_PATIENCE);
        cx.run_until_parked();
        for index in 0..3 {
            assert_ne!(held(&view, index, cx), [0; 0], "{index}");
        }
    }

    #[gpui::test]
    fn a_read_that_never_returns_does_not_stop_the_others(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fixture.image("a.png");
        fixture.image("b.png");
        // One gray pixel, which needs less memory than the others.
        let png = b"\x89PNG\r\n\x1a\n\
            \0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0:~\x9bU\
            \0\0\0\nIDATx\xdac`\0\0\0\x02\0\x01\xe5\'\xde\xfc\
            \0\0\0\0IEND\xaeB`\x82";
        fs::write(fixture.0.join("c.png"), png).unwrap();
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        settle(&view, cx);
        let second = center(&view, 1, cx);
        cx.simulate_click(second, Modifiers::default());
        assert_eq!(selected(&view, cx), 1, "it comes before the third");

        // Start over with the first image being read from a volume that does not
        // answer, and with too little memory for the second beside it.
        let patience = Duration::from_secs(1);
        let hung = view.update(cx, |view, cx| {
            let ids: Vec<_> = {
                let objects = view.workspace.scene().objects();
                objects
                    .iter()
                    .map(|object| object.payload.shown())
                    .collect()
            };
            let need = |id| {
                let source = view.previews.source(id).unwrap();
                u64::from(source.decode_mib[TIERS.len() - 1]) << 20
            };
            let (large, small) = (need(ids[0]), need(ids[2]));
            assert!(small < large);
            view.previews = Previews::new(Limits {
                working_bytes: large + small,
                patience,
                ..loader::LIMITS
            });
            view.previews.want(ids.iter().map(|&asset| Demand {
                asset,
                pixels: 4096.0,
                distance: 0.0,
                selected: asset == ids[0],
                visible: true,
            }));
            for _ in &ids {
                let job = view.previews.dispatch().unwrap();
                let path = view.workspace.catalog().get(job.asset.asset).unwrap();
                let outcome = loader::run(&job, path.locator.as_path(), None, &view.cache);
                view.previews.complete(job.id, outcome);
            }
            let hung = view.previews.dispatch().unwrap();
            assert_eq!(hung.asset, ids[0]);
            cx.notify();
            hung
        });
        cx.run_until_parked();
        assert_eq!(held(&view, 1, cx), [0; 0], "no memory");
        assert_eq!(held(&view, 2, cx), [0; 0], "must not overtake");

        // No frame, input or finished job follows, only the timer.
        thread::sleep(patience);
        cx.executor().advance_clock(LIMITS.patience);
        cx.run_until_parked();
        assert_eq!(held(&view, 1, cx), [0; 0]);
        assert_eq!(held(&view, 2, cx).len(), 1, "fits beside the hung read");

        // The timer goes on until the second image has had its turn.
        view.update(cx, |view, cx| {
            let failed = Outcome::Failed(Failure::Unsupported);
            view.finish_preview(hung.id, hung.asset, failed, cx);
        });
        cx.run_until_parked();
        assert_eq!(held(&view, 1, cx).len(), 1);
        cx.executor().advance_clock(LIMITS.patience);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.previews.is_settled());
            assert!(view.retry.is_none(), "keeps waking up");
        });
    }

    #[gpui::test]
    fn every_shortcut_reaches_its_command(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let (view, cx) = opened(3, cx);
        cx.update(|window, _| window.activate_window());
        let shown =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.show_diagnostics);
        cx.simulate_keystrokes("secondary-shift-d");
        assert!(shown(cx));
        cx.simulate_keystrokes("secondary-shift-d");
        assert!(!shown(cx));

        let zoom =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.canvas.camera().zoom());
        cx.simulate_keystrokes("secondary-=");
        assert!(zoom(cx) > 1.0);
        cx.simulate_keystrokes("secondary-0");
        assert_eq!(zoom(cx), 1.0);
        cx.simulate_keystrokes("secondary--");
        assert!(zoom(cx) < 1.0);
        cx.simulate_keystrokes("secondary-a");
        assert_eq!(selected(&view, cx), 3);
        cx.simulate_keystrokes("secondary-2");
        let fitted = zoom(cx);
        cx.simulate_keystrokes("secondary-0 secondary-1");
        assert_eq!(zoom(cx), fitted, "everything is selected");
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(&view, cx), 0);
    }

    #[gpui::test]
    fn a_folder_that_does_not_answer_is_explained(cx: &mut TestAppContext) {
        let (view, cx) = open_view(None, cx);
        let first = Fixture::new(1);
        view.update(cx, |view, cx| {
            view.open(first.0.clone(), cx);
            view.watch(cx);
            assert!(!view.unanswered, "just asked");

            // As if the first entry were still on its way.
            view.asked = Instant::now().checked_sub(PATIENCE);
            view.watch(cx);
            assert!(view.unanswered);
            view.watch(cx);
            assert!(view.unanswered, "goes on until there is an answer");
        });
        finish(&view, cx);
        view.read_with(cx, |view, _| {
            assert!(!view.unanswered, "it has answered");
            assert!(view.asked.is_none(), "keeps watching");
        });

        view.update(cx, |view, cx| {
            view.open(first.0.clone(), cx);
            view.asked = Instant::now().checked_sub(PATIENCE);
            view.watch(cx);
            view.open(first.0.clone(), cx);
            assert!(!view.unanswered, "another folder starts over");
        });
    }

    #[gpui::test]
    fn closing_the_window_during_ingestion_releases_the_view(cx: &mut TestAppContext) {
        let fixture = Fixture::new(MANY);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        tick(cx);
        let weak = view.downgrade();
        drop(view);
        cx.dispatch_action(CloseWindow);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
    }

    #[gpui::test]
    fn quitting_during_ingestion_stops_discovery(cx: &mut TestAppContext) {
        let fixture = Fixture::new(MANY);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        tick(cx);
        let start = Instant::now();
        cx.cx.update(|cx| cx.shutdown());
        assert!(start.elapsed() < Duration::from_secs(1));
        view.update(&mut cx.cx, |view, _| {
            assert!(matches!(view.discovery.poll(), Poll::Idle));
            let stats = view.previews.stats();
            assert_eq!((stats.held, stats.running - stats.abandoned), (0, 0));
        });
    }

    /// Selects objects by their index and returns the view for assertions.
    fn choose_objects(view: &Entity<WorkspaceView>, indices: &[usize], cx: &mut VisualTestContext) {
        view.update(cx, |view, _| {
            let objects = view.workspace.scene().objects();
            let chosen = indices.iter().map(|&index| objects[index].id).collect();
            view.canvas.select(chosen);
        });
    }

    #[gpui::test]
    fn flags_and_the_filter_follow_their_keys(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let fixture = Fixture::new(6);
        fixture.image("a.png");
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        finish(&view, cx);
        let state = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let scene = view.workspace.scene();
                (
                    view.workspace.flagged(),
                    scene.shown().count(),
                    view.is_edited(),
                )
            })
        };
        choose_objects(&view, &[1, 2], cx);
        cx.simulate_keystrokes("f");
        assert_eq!(state(cx), (2, 7, true));
        cx.simulate_keystrokes("shift-f");
        assert_eq!(state(cx), (2, 2, true));
        // Only what is shown can be selected, and so removed.
        cx.simulate_keystrokes("secondary-a");
        view.read_with(cx, |view, _| {
            assert_eq!(view.canvas.selection().ids().len(), 2)
        });
        cx.simulate_keystrokes("shift-f secondary-z");
        assert_eq!(state(cx), (0, 7, false));

        // In the search field they are letters.
        cx.simulate_keystrokes("secondary-f f shift-f");
        assert_eq!(state(cx), (0, 7, false));
        cx.simulate_keystrokes("escape");
        choose_objects(&view, &[0], cx);
        cx.simulate_keystrokes("f");
        assert_eq!(state(cx), (1, 7, true));
    }

    #[gpui::test]
    fn a_turned_photo_that_went_away_says_so_and_is_left_alone(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fixture.image("a.png");
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        settle(&view, cx);
        view.update(cx, |view, cx| {
            view.canvas.select_all(view.workspace.scene());
            view.edit(cx, |workspace, canvas| workspace.turn(canvas, Turn::Right));
        });
        settle(&view, cx);
        std::fs::write(fixture.0.join("a.png"), b"no picture").unwrap();
        let probes =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.previews.stats().probes);
        let before = probes(cx);
        view.update(cx, |view, cx| {
            view.previews.recheck();
            cx.notify();
        });
        for _ in 0..1_000 {
            cx.executor().tick();
        }
        assert!(probes(cx) - before < 10, "{}", probes(cx) - before);
        view.read_with(cx, |view, _| {
            let id = view.workspace.scene().objects()[0].id;
            assert!(view.remark(id).is_some());
        });
    }

    #[gpui::test]
    fn turning_follows_the_keys_and_never_shows_an_empty_tile(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let fixture = Fixture::new(0);
        fixture.image("a.png");
        fixture.image("b.png");
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        let turns = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let objects = view.workspace.scene().objects().iter();
                objects
                    .map(|object| object.payload.turn.degrees())
                    .collect::<Vec<_>>()
            })
        };
        let picture = |cx: &mut VisualTestContext| {
            view.update(cx, |view, _| {
                let shown = view.workspace.scene().objects()[0].payload.shown();
                let size = view.previews.paint(shown, 100.).unwrap().size(0);
                (size.width.0, size.height.0)
            })
        };
        let upright = picture(cx);
        assert!(upright.0 > upright.1);

        // In the very frame that follows, before anything ran in the background.
        choose_objects(&view, &[0], cx);
        view.update(cx, |view, cx| {
            view.edit(cx, |workspace, canvas| workspace.turn(canvas, Turn::Left));
            let plan = Plan::new(
                view.workspace.scene(),
                view.canvas.camera(),
                view.canvas.viewport(),
                view.canvas.selection(),
                100,
            );
            let before = view.previews.stats().probes;
            view.demand_previews(&plan, 1.0, cx);
            let shown = view.workspace.scene().objects()[0].payload.shown();
            let size = view.previews.paint(shown, 100.).unwrap().size(0);
            assert!(size.width.0 < size.height.0);
            assert_eq!(view.previews.stats().probes, before);
        });
        settle(&view, cx);
        assert_eq!(picture(cx), (upright.1, upright.0));
        view.read_with(cx, |view, _| {
            let first = view.workspace.scene().objects()[0].id;
            let (width, height) = view.pixels(first).unwrap();
            assert!(width < height, "as it is seen");
        });

        cx.simulate_keystrokes("secondary-a r r");
        assert_eq!(turns(cx), [90, 180]);
        cx.simulate_keystrokes("shift-r");
        assert_eq!(turns(cx), [0, 90]);
        cx.simulate_keystrokes("secondary-z secondary-z");
        assert_eq!(turns(cx), [0, 90]);
        // In the search field they are letters.
        cx.simulate_keystrokes("secondary-f r shift-r escape");
        assert_eq!(turns(cx), [0, 90]);
        settle(&view, cx);
        assert_eq!(picture(cx), upright);
    }

    #[gpui::test]
    fn a_contact_sheet_is_one_step_from_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let (view, cx) = opened(12, cx);
        cx.update(|window, _| window.activate_window());
        choose_objects(&view, &[9, 1, 4], cx);
        cx.simulate_keystrokes("secondary-l");
        let count = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let objects = view.workspace.scene().objects().len();
                (objects, view.canvas.selection().ids().len())
            })
        };
        assert_eq!(count(cx), (12, 3));
        assert!(view.read_with(cx, |view, _| view.is_edited()));
        cx.simulate_keystrokes("shift-secondary-l");
        assert_eq!(count(cx), (15, 3));
        cx.simulate_keystrokes("secondary-z secondary-z");
        assert_eq!(count(cx).0, 12);
        assert!(!view.read_with(cx, |view, _| view.is_edited()));
    }

    #[gpui::test]
    fn the_panel_tells_about_the_selected_file_and_nothing_else(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fixture.image("a.png");
        fs::write(fixture.0.join("b.png"), b"not a png").unwrap();
        fs::write(fixture.0.join("c.txt"), b"text").unwrap();
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        let text = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                tick(cx);
                let text = view.read_with(cx, |view, _| view.inspected_text());
                if !text.contains("Reading…") {
                    return text;
                }
                assert!(Instant::now() < deadline, "{text}");
            }
        };
        // They are in the order in which the folder listed them.
        let click = |name: &str, cx: &mut VisualTestContext| {
            let index = view.read_with(cx, |view, _| {
                let objects = view.workspace.scene().objects();
                let named = |id| view.locator(id).unwrap().display_name() == name;
                objects.iter().position(|object| named(object.id)).unwrap()
            });
            let center = center(&view, index, cx);
            cx.simulate_click(center, Modifiers::default());
        };
        let camera = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| *v.canvas.camera());
        let before = camera(cx);
        cx.simulate_keystrokes("i");
        assert_eq!(text(&view, cx), "", "nothing is selected");
        click("a.png", cx);
        let first = text(&view, cx);
        assert!(first.starts_with("a.png; Kind=PNG; File size="), "{first}");
        assert!(
            first.contains("Size=640 × 360; Taken=?; Camera=?"),
            "{first}"
        );
        assert!(
            first.contains("Loaded preview=") && first.contains("On screen="),
            "{first}"
        );
        cx.simulate_keystrokes("r f");
        let turned = text(&view, cx);
        assert!(
            turned.contains("On the canvas=Turned 90° right; Flag=Flagged"),
            "{turned}"
        );
        assert!(
            turned.contains("Size=640 × 360"),
            "the file is as it was: {turned}"
        );
        assert_eq!(camera(cx), before, "the panel does not move the canvas");

        // The panel does not pass clicks on to the canvas behind it.
        let size = cx.update(|window, _| window.viewport_size());
        let inside = point(size.width - px(20.), size.height / 2.);
        cx.simulate_click(inside, Modifiers::default());
        assert_eq!(selected(&view, cx), 1);

        click("b.png", cx);
        let damaged = text(&view, cx);
        assert!(
            damaged.starts_with("b.png; No picture can be shown"),
            "{damaged}"
        );
        assert!(
            !damaged.contains("PNG"),
            "nothing of the last one: {damaged}"
        );
        click("c.txt", cx);
        assert!(text(&view, cx).starts_with("c.txt; No picture can be shown"));

        // A file that changes is read again when the window returns.
        click("b.png", cx);
        assert!(text(&view, cx).starts_with("b.png; No picture"));
        cx.deactivate_window();
        fixture.image("b.png");
        cx.update(|window, _| window.activate_window());
        settle(&view, cx);
        let repaired = text(&view, cx);
        assert!(repaired.contains("b.png; Kind=PNG"), "{repaired}");

        cx.simulate_keystrokes("secondary-a");
        assert_eq!(text(&view, cx), "", "several are selected");
        cx.simulate_keystrokes("i");
        assert!(view.read_with(cx, |view, _| !view.inspector.is_open));
    }

    #[gpui::test]
    fn hidden_pictures_are_not_loaded(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        for name in ["a.png", "b.png", "c.png"] {
            fixture.image(name);
        }
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        choose_objects(&view, &[1], cx);
        view.update(cx, |view, cx| {
            view.flag(cx, Workspace::toggle_flag);
            view.show_flagged(cx);
            view.previews.clear();
        });
        settle(&view, cx);
        view.read_with(cx, |view, _| {
            let on_screen: Vec<_> = view.previews.on_screen().map(|(asset, ..)| asset).collect();
            let flagged = view.workspace.scene().objects()[1].payload.shown();
            assert_eq!(on_screen, [flagged]);
            assert_eq!(view.previews.stats().held, 1);
        });
    }
}
