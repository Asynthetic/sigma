use std::{
    cell::Cell,
    collections::HashMap,
    path::PathBuf,
    process::ExitCode,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{
    Application, Bounds, Context, Div, FocusHandle, KeyBinding, Menu, MenuItem, MouseButton,
    MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, Render, RenderImage, ScrollEvent,
    Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, actions, div, img,
    prelude::*, px, rgb, size,
};
use gpui_platform_macos::MacPlatform;
use visual_manager_core::{
    discovery::{Discovery, Limits, Poll, Progress, QUEUE_BATCHES, ScanEnd},
    identity::{AssetId, Locator, MediaResourceId},
    spatial::{Camera, ObjectId, Point, Rect},
    workspace::{Ingestion, Tile, Workspace},
};

use crate::trace::Trace;

actions!(visual_manager, [Quit, CloseWindow, OpenFolder]);

const LIMITS: Limits = Limits {
    max_entries: 100_000,
    max_depth: 16,
};
/// Interval between checks for discovered files. Each check takes at most one
/// full queue, which bounds the work added to a frame.
const INGEST_INTERVAL: Duration = Duration::from_millis(16);
const THUMBNAIL_LIMIT: usize = 24;
const FOOTER_HEIGHT: f32 = 56.0;

/// Previews wanted for one opened folder.
struct PreviewRequest {
    sources: Vec<(MediaResourceId, Locator)>,
    cancelled: Arc<AtomicBool>,
}

struct WorkspaceView {
    workspace: Workspace,
    discovery: Discovery,
    camera: Camera,
    selection: Option<ObjectId>,
    drag_position: Option<Point>,
    folder_name: String,
    /// A problem outside discovery itself, shown until the next folder opens.
    notice: Option<String>,
    preview_sources: Vec<(MediaResourceId, Locator)>,
    previews: HashMap<MediaResourceId, Arc<RenderImage>>,
    /// Cancels preview work for the folder that is currently open.
    previews_cancelled: Arc<AtomicBool>,
    waiting_previews: Option<PreviewRequest>,
    decoding: bool,
    trace: Option<Trace>,
    focus: FocusHandle,
    _ingesting: Option<Task<()>>,
    _decoder: Option<Task<()>>,
    picker: Option<Task<()>>,
    _quit: Subscription,
}

impl WorkspaceView {
    fn new(directory: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut view = Self {
            workspace: Workspace::default(),
            discovery: Discovery::default(),
            camera: Camera::default(),
            selection: None,
            drag_position: None,
            folder_name: String::new(),
            notice: None,
            preview_sources: Vec::new(),
            previews: HashMap::new(),
            previews_cancelled: Arc::default(),
            waiting_previews: None,
            decoding: false,
            trace: None,
            focus,
            _ingesting: None,
            _decoder: None,
            picker: None,
            _quit: cx.on_app_quit(|view, _| {
                view.stop();
                std::future::ready(())
            }),
        };
        if let Some(directory) = directory {
            view.open(directory, cx);
        }
        view
    }

    /// Cancels background work. Nothing here waits for it to finish.
    fn stop(&mut self) {
        self.discovery.stop();
        self.previews_cancelled.store(true, Ordering::Relaxed);
        self.waiting_previews = None;
    }

    /// Replaces the workspace contents with those of another folder.
    fn open(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        self.stop();
        self.previews_cancelled = Arc::default();
        self.preview_sources.clear();
        for (_, preview) in self.previews.drain() {
            cx.drop_image(preview, None); // The window's atlas holds it as well.
        }
        self.selection = None;
        self.drag_position = None;
        self.camera = Camera::default();
        self.folder_name = Locator::new(directory.clone()).display_name().into_owned();
        self.notice = None;
        self.trace = Trace::from_env();
        match self.discovery.start(directory, LIMITS) {
            Ok(generation) => {
                self.workspace.begin(generation);
                self._ingesting = Some(cx.spawn(async move |view, cx| {
                    loop {
                        cx.background_executor().timer(INGEST_INTERVAL).await;
                        if !matches!(view.update(cx, Self::ingest), Ok(true)) {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.notice = Some(format!("Could not start reading: {error}")),
        }
        cx.notify();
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
                    let ended = batch.end.is_some();
                    if let Some(added) = self.workspace.apply(batch) {
                        self.collect_preview_sources(added, ended, cx);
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
        match &mut self.trace {
            Some(trace) => trace.applied(self.workspace.catalog().len(), running),
            None => running,
        }
    }

    /// Requests previews once per folder, for the first supported files found.
    fn collect_preview_sources(
        &mut self,
        added: Vec<AssetId>,
        ended: bool,
        cx: &mut Context<Self>,
    ) {
        let wanted = THUMBNAIL_LIMIT - self.preview_sources.len();
        if wanted == 0 {
            return;
        }
        let catalog = self.workspace.catalog();
        self.preview_sources.extend(
            added
                .into_iter()
                .filter_map(|id| Some((catalog.resource(id)?, catalog.get(id)?.locator.clone())))
                .filter(|(_, locator)| crate::thumbnail::format(locator.as_path()).is_some())
                .take(wanted),
        );
        if self.preview_sources.len() == THUMBNAIL_LIMIT
            || (ended && !self.preview_sources.is_empty())
        {
            self.waiting_previews = Some(PreviewRequest {
                sources: self.preview_sources.clone(),
                cancelled: self.previews_cancelled.clone(),
            });
            self.decode_previews(cx);
        }
    }

    /// Runs one preview batch at a time. A request made while the decoder is
    /// busy with an obsolete folder waits, and only the latest one is kept.
    fn decode_previews(&mut self, cx: &mut Context<Self>) {
        if self.decoding {
            return;
        }
        self.decoding = true;
        self._decoder = Some(cx.spawn(async move |view, cx| {
            loop {
                let request = view.update(cx, |view, _| {
                    let request = view.waiting_previews.take();
                    view.decoding = request.is_some();
                    request
                });
                let Ok(Some(PreviewRequest { sources, cancelled })) = request else {
                    return;
                };
                let decode_cancelled = cancelled.clone();
                let previews = cx
                    .background_executor()
                    .spawn(async move { crate::thumbnail::load_batch(sources, &decode_cancelled) })
                    .await;
                let published = view.update(cx, |view, cx| {
                    if !cancelled.load(Ordering::Relaxed) {
                        view.previews = previews;
                        cx.notify();
                    }
                });
                if published.is_err() {
                    return;
                }
            }
        }));
    }

    fn pick_folder(&mut self, _: &OpenFolder, _: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        self.picker = Some(cx.spawn(async move |view, cx| {
            let choice = choice.await;
            let _ = view.update(cx, |view, cx| {
                view.picker = None;
                match choice {
                    Ok(Ok(Some(paths))) => {
                        if let Some(directory) = paths.into_iter().next() {
                            view.open(directory, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        view.notice = Some(format!("Could not show the folder picker: {error}"));
                        cx.notify();
                    }
                    Ok(Ok(None)) | Err(_) => {} // Cancelled, or the panel went away.
                }
            });
        }));
    }

    fn status(&self) -> String {
        if let Some(notice) = &self.notice {
            return notice.clone();
        }
        match self.workspace.ingestion() {
            Ingestion::None => "Press Cmd+O to open a folder".into(),
            Ingestion::Running(progress) => {
                format!("Reading {} · {}", self.folder_name, summary(progress))
            }
            Ingestion::Ended(_, ScanEnd::RootUnavailable(reason)) => {
                format!("{} is unavailable: {reason}", self.folder_name)
            }
            Ingestion::Ended(progress, end) => {
                let outcome = match end {
                    ScanEnd::EntryLimit => {
                        format!(" · stopped at {} entries", LIMITS.max_entries)
                    }
                    ScanEnd::Interrupted => " · reading stopped unexpectedly".into(),
                    ScanEnd::Exhausted | ScanEnd::RootUnavailable(_) => String::new(),
                };
                format!("{} · {}{outcome}", self.folder_name, summary(progress))
            }
        }
    }

    fn select(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let point = screen_point(event.position);
        self.selection = self.workspace.scene().hit_test(self.camera.to_world(point));
        self.drag_position = Some(point);
        cx.notify();
    }

    fn move_pointer(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag_position = None;
            return;
        }
        let Some(previous) = self.drag_position else {
            return;
        };

        let point = screen_point(event.position);
        self.drag_position = Some(point);
        let delta = Point {
            x: point.x - previous.x,
            y: point.y - previous.y,
        };
        if let Some(id) = self.selection {
            let zoom = self.camera.zoom();
            self.workspace.move_object(
                id,
                Point {
                    x: delta.x / zoom,
                    y: delta.y / zoom,
                },
            );
        } else {
            self.camera.pan(delta);
        }
        cx.notify();
    }

    fn zoom(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let steps = (event.delta.pixel_delta(px(18.0)).y.as_f32() / 200.0).clamp(-1.0, 1.0);
        self.camera
            .zoom_at(screen_point(event.position), steps.exp());
        cx.notify();
    }

    fn viewport(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let size = window.viewport_size();
        let screen = Rect {
            origin: Point::default(),
            width: size.width.as_f32(),
            height: (size.height.as_f32() - FOOTER_HEIGHT).max(0.0),
        };
        let catalog = self.workspace.catalog();
        let tiles = self
            .workspace
            .scene()
            .visible(self.camera.world_viewport(screen))
            .map(|object| {
                let bounds = self.camera.project(object.bounds);
                let selected = self.selection == Some(object.id);
                let preview = match object.payload {
                    Tile::Asset(id) => catalog
                        .resource(id)
                        .and_then(|resource| self.previews.get(&resource))
                        .cloned(),
                    Tile::Sample(_) => None,
                };
                div()
                    .absolute()
                    .left(px(bounds.origin.x))
                    .top(px(bounds.origin.y))
                    .w(px(bounds.width))
                    .h(px(bounds.height))
                    .border_1()
                    .border_color(rgb(if selected { 0x84d0cc } else { 0x394953 }))
                    .bg(rgb(if selected { 0x244843 } else { 0x243039 }))
                    .text_color(rgb(0xf0f4f6))
                    .overflow_hidden()
                    .when(bounds.width >= 50.0, |tile| {
                        tile.flex()
                            .flex_col()
                            .px_2()
                            .py_1()
                            .child(
                                div()
                                    .truncate()
                                    .child(self.workspace.label(object.payload).into_owned()),
                            )
                            .when_some(preview, |tile, preview| {
                                tile.child(
                                    img(preview).w_full().h(px((bounds.height - 26.0).max(0.0))),
                                )
                            })
                    })
            });

        div()
            .relative()
            .flex_1()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::select))
            .on_mouse_move(cx.listener(Self::move_pointer))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, _| {
                    view.drag_position = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, _| {
                    view.drag_position = None;
                }),
            )
            .on_scroll(cx.listener(Self::zoom))
            .children(tiles)
    }
}

impl Drop for WorkspaceView {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(cx.listener(Self::pick_folder))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x151c21))
            .text_sm()
            .child(self.viewport(window, cx))
            .child(
                div()
                    .h(px(FOOTER_HEIGHT))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .px_4()
                    .border_t_1()
                    .border_color(rgb(0x394953))
                    .text_color(rgb(0xc6d2d9))
                    .child(div().truncate().child(self.status()))
                    .child(format!(
                        "{:.0}% · Scroll to zoom · Drag background to pan · Drag a tile to move",
                        self.camera.zoom() * 100.0
                    )),
            )
    }
}

fn summary(progress: &Progress) -> String {
    let mut text = format!(
        "{} files in {} folders",
        progress.files, progress.directories
    );
    for (count, label) in [
        (progress.skipped_links, "links skipped"),
        (progress.depth_limited, "folders too deep"),
        (progress.errors, "unreadable"),
    ] {
        if count > 0 {
            text.push_str(&format!(" · {count} {label}"));
        }
    }
    if let Some((locator, kind)) = &progress.first_error {
        text.push_str(&format!(" ({}: {kind})", locator.display_name()));
    }
    text
}

fn screen_point(p: gpui::Point<Pixels>) -> Point {
    Point {
        x: p.x.as_f32(),
        y: p.y.as_f32(),
    }
}

pub fn run() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let directory = args.next().map(PathBuf::from);
    if args.next().is_some() {
        eprintln!("Usage: visual-manager-native [directory]");
        return ExitCode::FAILURE;
    }
    let opened = Rc::new(Cell::new(false));
    let window_opened = opened.clone();
    Application::with_platform(Rc::new(MacPlatform::new(false))).run(move |cx| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-o", OpenFolder, None),
        ]);
        cx.set_menus([
            Menu::new("Visual Manager").items([MenuItem::action("Quit Visual Manager", Quit)]),
            Menu::new("File").items([
                MenuItem::action("Open Folder…", OpenFolder),
                MenuItem::action("Close Window", CloseWindow),
            ]),
        ]);

        let bounds = Bounds::centered(None, size(px(940.0), px(640.0)), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Visual Manager · Native prototype".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| WorkspaceView::new(directory, window, cx)),
        );
        cx.spawn(async move |cx| match result.await {
            Ok(_) => window_opened.set(true),
            Err(error) => {
                eprintln!("Could not open the Visual Manager window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    if opened.get() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, Modifiers, ScrollDelta, TestAppContext, VisualTestContext, point};
    use std::{fs, path::Path, sync::atomic::AtomicUsize, thread, time::Instant};

    /// Enough files to need several ingestion ticks.
    const MANY: usize = 256 * QUEUE_BATCHES * 3;
    const SAMPLES: usize = 6;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(files: usize) -> Self {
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

        fn image(&self, name: &str) {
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

    fn open_view(
        directory: Option<PathBuf>,
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &mut VisualTestContext) {
        cx.add_window_view(|window, cx| WorkspaceView::new(directory, window, cx))
    }

    /// Lets the reader threads run, then fires one ingestion timer.
    fn tick(cx: &mut VisualTestContext) {
        thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(INGEST_INTERVAL);
        cx.run_until_parked();
    }

    fn finish(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while view.read_with(cx, |view, _| {
            matches!(view.workspace.ingestion(), Ingestion::Running(_))
        }) {
            assert!(Instant::now() < deadline, "ingestion stalled");
            tick(cx);
        }
    }

    fn tiles(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |view, _| view.workspace.scene().len())
    }

    #[gpui::test]
    fn navigation_and_edits_survive_incremental_ingestion(cx: &mut TestAppContext) {
        let fixture = Fixture::new(MANY);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        tick(cx);
        let partial = tiles(&view, cx);
        assert!(partial > SAMPLES && partial < SAMPLES + MANY, "{partial}");
        assert!(
            view.read_with(cx, |view, _| view.status())
                .starts_with("Reading ")
        );

        // Drag the first tile, pan the background, then zoom about a point.
        let none = Modifiers::default();
        let left = Some(MouseButton::Left);
        cx.simulate_mouse_down(point(px(40.), px(40.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(45.), px(47.)), left, none);
        cx.simulate_mouse_up(point(px(45.), px(47.)), MouseButton::Left, none);
        let selected = view.read_with(cx, |view, _| view.selection);
        assert!(selected.is_some());
        cx.simulate_event(ScrollEvent {
            position: point(px(100.), px(100.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
            ..Default::default()
        });
        let state = |view: &Entity<WorkspaceView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let bounds = view
                    .workspace
                    .scene()
                    .get(selected.unwrap())
                    .unwrap()
                    .bounds;
                let origin = view.camera.to_world(Point::default());
                (view.selection, bounds, view.camera.zoom(), origin)
            })
        };
        let before = state(&view, cx);
        assert_eq!(before.1.origin, Point { x: 37., y: 39. });
        assert!(before.2 < 1.0);

        finish(&view, cx);
        assert_eq!(state(&view, cx), before);
        assert_eq!(tiles(&view, cx), SAMPLES + MANY);
        let status = view.read_with(cx, |view, _| view.status());
        assert!(
            status.ends_with(&format!("{MANY} files in 1 folders")),
            "{status}"
        );
    }

    #[gpui::test]
    fn the_picker_replaces_a_folder_that_is_still_being_read(cx: &mut TestAppContext) {
        let (old, new) = (Fixture::new(MANY), Fixture::new(2));
        let (view, cx) = open_view(Some(old.0.clone()), cx);
        tick(cx);
        cx.simulate_mouse_down(
            point(px(40.), px(40.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        let stale = view.read_with(cx, |view, _| view.selection).unwrap();

        // Dismissing the picker changes nothing, and a second request is ignored.
        cx.dispatch_action(OpenFolder);
        cx.dispatch_action(OpenFolder);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            None
        });
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_paths());
        assert!(tiles(&view, cx) > SAMPLES + 2);

        cx.dispatch_action(OpenFolder);
        cx.simulate_path_prompt_response(|_| Some(vec![new.0.clone()]));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.workspace.scene().len(), SAMPLES);
            assert_eq!((view.selection, view.drag_position), (None, None));
            assert!(view.workspace.scene().get(stale).is_none());
        });
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), SAMPLES + 2);
    }

    #[gpui::test]
    fn an_unavailable_folder_leaves_the_samples_usable(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        let (view, cx) = open_view(Some(fixture.0.join("missing")), cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), SAMPLES);
        let status = view.read_with(cx, |view, _| view.status());
        assert!(status.starts_with("missing is unavailable: "), "{status}");
    }

    #[gpui::test]
    fn previews_stay_within_the_limit_and_are_released_with_their_folder(cx: &mut TestAppContext) {
        let (images, plain) = (Fixture::new(3), Fixture::new(1));
        for index in 0..THUMBNAIL_LIMIT + 4 {
            images.image(&format!("image-{index:02}.png"));
        }
        let (view, cx) = open_view(Some(images.0.clone()), cx);
        finish(&view, cx);
        cx.run_until_parked();
        let preview = view.read_with(cx, |view, _| {
            assert_eq!(view.previews.len(), THUMBNAIL_LIMIT);
            assert!(!view.decoding);
            Arc::downgrade(view.previews.values().next().unwrap())
        });

        view.update(cx, |view, cx| view.open(plain.0.clone(), cx));
        finish(&view, cx);
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.previews.is_empty()));
        assert!(preview.upgrade().is_none(), "the window retained a preview");
    }

    #[gpui::test]
    fn a_corrupt_image_does_not_prevent_other_previews(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        fs::write(fixture.0.join("broken.png"), b"not a png").unwrap();
        fixture.image("valid.png");
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        cx.run_until_parked();
        assert_eq!(tiles(&view, cx), SAMPLES + 2);
        view.read_with(cx, |view, _| assert_eq!(view.previews.len(), 1));
    }

    #[gpui::test]
    fn closing_the_window_during_ingestion_releases_the_view(cx: &mut TestAppContext) {
        let fixture = Fixture::new(MANY);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        tick(cx);
        let cancelled = view.read_with(cx, |view, _| view.previews_cancelled.clone());
        let weak = view.downgrade();
        drop(view);
        cx.dispatch_action(CloseWindow);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
        assert!(cancelled.load(Ordering::Relaxed));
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
            assert!(view.previews_cancelled.load(Ordering::Relaxed));
        });
    }
}
