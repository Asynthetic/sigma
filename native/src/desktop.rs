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
};

use gpui::{
    Application, Bounds, Context, Div, FocusHandle, KeyBinding, Menu, MenuItem, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Render, RenderImage, ScrollEvent, Task,
    TitlebarOptions, Window, WindowBounds, WindowOptions, actions, div, img, prelude::*, px, rgb,
    size,
};
use gpui_platform_macos::MacPlatform;
use visual_manager_core::{
    discovery::{ScanEnd, scan},
    spatial::{Camera, ObjectId, Point, Rect, Scene},
};

actions!(visual_manager, [Quit, CloseWindow]);

const SCAN_LIMIT: usize = 512;
const THUMBNAIL_LIMIT: usize = 24;
const FOOTER_HEIGHT: f32 = 56.0;

enum Tile {
    Sample(usize),
    File(PathBuf),
}

impl Tile {
    fn label(&self) -> String {
        match self {
            Self::Sample(index) => format!("Sample {index}"),
            Self::File(path) => path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        }
    }
}

struct Workspace {
    scene: Scene<Tile>,
    camera: Camera,
    selection: Option<ObjectId>,
    drag_position: Option<Point>,
    scan_status: String,
    thumbnails: HashMap<PathBuf, Arc<RenderImage>>,
    focus: FocusHandle,
    cancelled: Arc<AtomicBool>,
    _loading: Option<Task<()>>,
}

impl Workspace {
    fn new(
        directory: Option<PathBuf>,
        cancelled: Arc<AtomicBool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut workspace = Self {
            scene: Scene::default(),
            camera: Camera::default(),
            selection: None,
            drag_position: None,
            scan_status: "Pass a directory to show local files".into(),
            thumbnails: HashMap::new(),
            focus,
            cancelled,
            _loading: None,
        };

        for index in 1..=6 {
            workspace.insert_tile(Tile::Sample(index));
        }

        if let Some(directory) = directory {
            workspace.scan_status = "Reading directory…".into();
            let cancelled = workspace.cancelled.clone();
            let executor = cx.background_executor().clone();
            let scan_cancelled = cancelled.clone();
            let enumeration =
                executor.spawn(async move { scan(&directory, SCAN_LIMIT, &scan_cancelled) });

            workspace._loading = Some(cx.spawn(async move |entity, cx| {
                let result = enumeration.await;
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let candidates = entity.update(cx, |workspace, cx| {
                    let mut candidates = Vec::new();
                    match result {
                        Ok(result) => {
                            workspace.scan_status = format!(
                                "{} files · {} links skipped · {} entry errors",
                                result.files.len(),
                                result.skipped_links,
                                result.entry_errors
                            );
                            if result.end == ScanEnd::EntryLimit {
                                workspace.scan_status.push_str(" · entry limit reached");
                            }
                            for file in result.files {
                                if candidates.len() < THUMBNAIL_LIMIT
                                    && crate::thumbnail::format(&file).is_some()
                                {
                                    candidates.push(file.clone());
                                }
                                workspace.insert_tile(Tile::File(file));
                            }
                        }
                        Err(error) => {
                            workspace.scan_status = format!("Directory unavailable: {error}");
                        }
                    }
                    cx.notify();
                    candidates
                });
                let Ok(candidates) = candidates else { return };
                if candidates.is_empty() {
                    return;
                }
                let thumbnail_cancelled = cancelled.clone();
                let thumbnails =
                    executor
                        .spawn(async move {
                            crate::thumbnail::load_batch(candidates, &thumbnail_cancelled)
                        })
                        .await;
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let _ = entity.update(cx, |workspace, cx| {
                    workspace.thumbnails = thumbnails;
                    cx.notify();
                });
            }));
        }

        workspace
    }

    fn insert_tile(&mut self, tile: Tile) {
        let index = self.scene.len();
        self.scene.insert(
            Rect {
                origin: Point {
                    x: 32.0 + (index % 5) as f32 * 172.0,
                    y: 32.0 + (index / 5) as f32 * 106.0,
                },
                width: 152.0,
                height: 88.0,
            },
            tile,
        );
    }

    fn select(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let point = screen_point(event.position);
        self.selection = self.scene.hit_test(self.camera.to_world(point));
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
            self.scene.translate(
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
        let tiles = self
            .scene
            .visible(self.camera.world_viewport(screen))
            .map(|object| {
                let bounds = self.camera.project(object.bounds);
                let selected = self.selection == Some(object.id);
                let preview = match &object.payload {
                    Tile::File(path) => self.thumbnails.get(path).cloned(),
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
                            .child(div().truncate().child(object.payload.label()))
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
                cx.listener(|workspace, _, _, _| {
                    workspace.drag_position = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|workspace, _, _, _| {
                    workspace.drag_position = None;
                }),
            )
            .on_scroll(cx.listener(Self::zoom))
            .children(tiles)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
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
                    .child(div().truncate().child(self.scan_status.clone()))
                    .child(format!(
                        "{:.0}% · Scroll to zoom · Drag background to pan · Drag a tile to move",
                        self.camera.zoom() * 100.0
                    )),
            )
    }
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let quit_cancelled = cancelled.clone();
        cx.on_app_quit(move |_| {
            quit_cancelled.store(true, Ordering::Relaxed);
            std::future::ready(())
        })
        .detach();
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
        ]);
        cx.set_menus([
            Menu::new("Visual Manager").items([MenuItem::action("Quit Visual Manager", Quit)]),
            Menu::new("File").items([MenuItem::action("Close Window", CloseWindow)]),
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
            move |window, cx| cx.new(|cx| Workspace::new(directory, cancelled, window, cx)),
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
