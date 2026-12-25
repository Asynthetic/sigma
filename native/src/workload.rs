//! A scripted session that measures drawing, for `--features workloads` builds.
//!
//! `VISUAL_MANAGER_OBJECTS=100000 VISUAL_MANAGER_IMAGES=64` fill the canvas without
//! any files; otherwise the folder argument is measured. One synthetic input event
//! per frame goes through GPUI's own dispatch, and each phase prints a CSV line.
//!
//! All times are GPUI's profiler events on the main thread. `submit` ends when
//! the command buffer is committed. When the GPU finishes and when the display
//! shows the frame is not visible here; use Instruments for those.

use std::{path::PathBuf, sync::Arc, time::Duration};

use gpui::{
    App, Entity, InputEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PinchEvent, Pixels, RenderImage, ScrollDelta, ScrollEvent, Window, point,
    profiler::{FrameEvent, FrameTiming, FrameTimingCollector, set_trace_enabled},
    px,
};
use image::{Frame, RgbaImage};

use crate::{thumbnail::Preview, view::WorkspaceView};

/// Frames per phase, two seconds at 120 Hz.
const FRAMES: usize = 240;
/// Frames before the first phase, while the window appears.
const SETTLE: usize = 60;

#[derive(Clone, Copy, Debug)]
enum Phase {
    /// Individual objects at 100% under a steady two-finger scroll.
    DetailPan,
    /// From 100% until everything is visible and back.
    ZoomSweep,
    /// As many individually drawn objects as the budget allows.
    BusyPan,
    /// Everything on screen.
    OverviewPan,
    RectangleSelect,
    MoveEverything,
}

const PHASES: [Phase; 6] = [
    Phase::DetailPan,
    Phase::ZoomSweep,
    Phase::BusyPan,
    Phase::OverviewPan,
    Phase::RectangleSelect,
    Phase::MoveEverything,
];

pub struct Options {
    objects: usize,
    images: usize,
}

/// Adds the options from the environment.
pub fn arguments(directory: Option<PathBuf>) -> (Option<PathBuf>, Options) {
    let option = |name: &str| {
        let value = std::env::var(format!("VISUAL_MANAGER_{name}")).ok()?;
        value.parse().ok()
    };
    let options = Options {
        objects: option("OBJECTS").unwrap_or(0),
        images: option("IMAGES").unwrap_or(0),
    };
    (directory, options)
}

pub fn start(view: &Entity<WorkspaceView>, options: Options, window: &mut Window, cx: &mut App) {
    if options.objects > 0 {
        let images: Vec<_> = (0..options.images).map(synthetic_image).collect();
        view.update(cx, |view, _| view.synthesize(options.objects, &images));
    }
    println!(
        "phase,objects,images,active,scale,frames,visible,drawn,areas,refresh_ms,\
         draw_p50,draw_p95,draw_p99,draw_max,submit_p50,submit_p99,\
         input_to_submit_p50,input_to_submit_p99,interval_p50,interval_p95,interval_p99,\
         interval_max,missed"
    );
    set_trace_enabled(true);
    let session = Session {
        view: view.clone(),
        images: options.images,
        frame: 0,
        collector: FrameTimingCollector::new(),
    };
    session.next(window);
}

struct Session {
    view: Entity<WorkspaceView>,
    images: usize,
    frame: usize,
    collector: FrameTimingCollector,
}

impl Session {
    fn next(self, window: &mut Window) {
        window.on_next_frame(move |window, cx| self.step(window, cx));
    }

    fn step(mut self, window: &mut Window, cx: &mut App) {
        let Some(frame) = self.frame.checked_sub(SETTLE) else {
            self.frame += 1;
            self.view.update(cx, |_, cx| cx.notify());
            return self.next(window);
        };
        // Each phase has one more frame to prepare it, which is not measured.
        let (phase, step) = (frame / (FRAMES + 1), frame % (FRAMES + 1));
        if step == 0 && phase > 0 {
            self.report(PHASES[phase - 1], window, cx);
        }
        let Some(&phase) = PHASES.get(phase) else {
            return cx.quit();
        };
        if step == 0 {
            self.prepare(phase, window, cx);
            // Leaves out the frame that is about to show the preparation.
            window.on_next_frame(move |window, cx| {
                self.collector = FrameTimingCollector::new();
                self.frame += 1;
                self.step(window, cx);
            });
        } else {
            self.drive(phase, step, window, cx);
            self.frame += 1;
            self.next(window);
        }
    }

    fn prepare(&self, phase: Phase, window: &mut Window, cx: &mut App) {
        let none = Modifiers::default();
        let release = MouseUpEvent {
            button: MouseButton::Left,
            position: center(window),
            modifiers: none,
            click_count: 1,
        };
        window.dispatch_event(release.to_platform_input(), cx);
        self.view.update(cx, |view, cx| {
            let scene = view.workspace.scene_mut();
            match phase {
                Phase::DetailPan | Phase::ZoomSweep => view.canvas.reset(),
                Phase::BusyPan => {
                    view.canvas.reset();
                    // About 12,000 slots in a window of 1200 x 800.
                    view.canvas.zoom_at(scene, Default::default(), 0.046);
                }
                Phase::OverviewPan | Phase::RectangleSelect => view.canvas.fit_all(scene),
                Phase::MoveEverything => {
                    view.canvas.fit_all(scene);
                    view.canvas.select_all(view.workspace.scene());
                }
            }
            cx.notify();
        });
        let press = |position| MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: none,
            click_count: 1,
            first_mouse: false,
        };
        match phase {
            Phase::RectangleSelect => {
                let corner = point(px(4.), px(44.));
                window.dispatch_event(press(corner).to_platform_input(), cx);
            }
            Phase::MoveEverything => {
                let on_object = self.view.read_with(cx, |view, _| {
                    let object = &view.workspace.scene().objects()[0];
                    let bounds = view.canvas.camera().project(object.bounds);
                    let middle = |start: f64, length: f64| (start + length / 2.0) as f32;
                    point(
                        px(middle(bounds.origin.x, bounds.width)),
                        px(middle(bounds.origin.y, bounds.height) + 40.),
                    )
                });
                window.dispatch_event(press(on_object).to_platform_input(), cx);
            }
            _ => {}
        }
    }

    fn drive(&self, phase: Phase, step: usize, window: &mut Window, cx: &mut App) {
        let position = center(window);
        let progress = step as f32 / FRAMES as f32;
        let scroll = |x: f32, y: f32| {
            let event = ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(x), px(y))),
                ..Default::default()
            };
            event.to_platform_input()
        };
        let drag = |x: f32, y: f32| {
            let event = MouseMoveEvent {
                position: point(px(x), px(y)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            };
            event.to_platform_input()
        };
        let event = match phase {
            Phase::DetailPan => scroll(-11., -7.),
            Phase::BusyPan | Phase::OverviewPan => {
                let direction = if step % 80 < 40 { 1. } else { -1. };
                scroll(-3. * direction, -2. * direction)
            }
            Phase::ZoomSweep => {
                let delta = if progress <= 0.5 { -0.0333 } else { 0.0345 };
                let event = PinchEvent {
                    position,
                    delta,
                    ..Default::default()
                };
                event.to_platform_input()
            }
            Phase::RectangleSelect => drag(
                progress * f32::from(window.viewport_size().width),
                44. + progress * (f32::from(window.viewport_size().height) - 80.),
            ),
            Phase::MoveEverything => {
                let angle = progress * std::f32::consts::TAU;
                drag(
                    f32::from(position.x) + 60. * angle.cos(),
                    f32::from(position.y) + 60. * angle.sin(),
                )
            }
        };
        window.dispatch_event(event, cx);
    }

    fn report(&mut self, phase: Phase, window: &Window, cx: &App) {
        let id = window.window_handle().window_id();
        let mut waiting: Option<FrameTiming> = None;
        let (mut draws, mut submits, mut latencies) = (Vec::new(), Vec::new(), Vec::new());
        let (mut ends, mut refresh) = (Vec::new(), Duration::ZERO);
        for event in self.collector.collect_unseen() {
            match event {
                FrameEvent::Draw(frame) if frame.window_id == id => {
                    refresh = frame.refresh_interval.unwrap_or_default();
                    draws.push(frame.draw_duration());
                    waiting = Some(frame);
                }
                FrameEvent::Present(present) if present.window_id == id => {
                    submits.push(present.present_duration());
                    ends.push(present.present_end);
                    if let Some(dirty) = waiting.take().and_then(|frame| frame.dirty_at) {
                        latencies.push(present.present_end - dirty);
                    }
                }
                _ => {}
            }
        }
        let mut intervals: Vec<_> = ends.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let missed = intervals
            .iter()
            .filter(|&&interval| interval > refresh.mul_f64(1.5))
            .count();
        let at = |samples: &mut Vec<Duration>, percent: usize| {
            samples.sort_unstable();
            let index = (samples.len() * percent).div_ceil(100).max(1) - 1;
            samples
                .get(index)
                .copied()
                .unwrap_or_default()
                .as_secs_f64()
                * 1e3
        };
        let cost = self.view.read(cx).cost;
        println!(
            "{phase:?},{},{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},\
             {:.2},{:.2},{:.2},{:.2},{:.2},{missed}",
            self.view.read(cx).workspace.scene().objects().len(),
            self.images,
            window.is_window_active(),
            window.scale_factor(),
            draws.len(),
            cost.visible,
            cost.drawn,
            cost.covered,
            refresh.as_secs_f64() * 1e3,
            at(&mut draws, 50),
            at(&mut draws, 95),
            at(&mut draws, 99),
            at(&mut draws, 100),
            at(&mut submits, 50),
            at(&mut submits, 99),
            at(&mut latencies, 50),
            at(&mut latencies, 99),
            at(&mut intervals, 50),
            at(&mut intervals, 95),
            at(&mut intervals, 99),
            at(&mut intervals, 100),
        );
    }
}

fn center(window: &Window) -> gpui::Point<Pixels> {
    let size = window.viewport_size();
    point(size.width / 2., size.height / 2.)
}

/// A gradient of 320 x 214, unlike any other index's.
fn synthetic_image(index: usize) -> Preview {
    let shade = (index * 37 % 256) as u8;
    let pixels = RgbaImage::from_fn(320, 214, |x, y| {
        image::Rgba([shade, (x * 255 / 320) as u8, (y * 255 / 214) as u8, 255])
    });
    Preview {
        image: Arc::new(RenderImage::new([Frame::new(pixels)])),
        aspect: 320. / 214.,
    }
}
