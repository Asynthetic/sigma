//! Draws the canvas and routes pointer input to it.
//!
//! Objects are painted directly instead of becoming elements, so a frame costs
//! what it shows and involves no layout. An object's bounds are the only thing
//! that scales with the zoom. Outlines, handles and captions are decorations of
//! constant screen size around them, so they cannot distort the media.

use std::time::Instant;

use gpui::{
    App, Bounds, Context, CursorStyle, DispatchPhase, Entity, Hitbox, HitboxBehavior, Hsla,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels,
    ScrollDelta, ScrollEvent, SharedString, Styled, TextAlign, TextRun, TruncateFrom, Window, fill,
    outline, point, px, size,
};
use visual_manager_core::{
    canvas::{Corner, Hint, Press},
    density::{Drawn, Plan},
    geometry::{Point, Rect, Size},
    layout,
};

use crate::{loader::Image, pictures, theme::Theme, view::WorkspaceView};

/// Objects drawn individually in one frame. See the measurements in
/// `docs/visual-manager/BENCHMARKS.md` before raising it.
const DRAW_BUDGET: usize = 12_000;
const CAPTION_SIZE: Pixels = px(11.0);
const CAPTION_LINE_HEIGHT: f64 = 16.0;
const CAPTION_LINE: Pixels = px(CAPTION_LINE_HEIGHT as f32);
/// Objects narrower than this on screen have no text.
const MIN_TEXT_WIDTH: f64 = 40.0;
/// The topmost objects that can have text or hide the text of others.
const MAX_LABELS: usize = 1_000;
const CAPTION_GAP: f64 = 4.0;
const HANDLE: f64 = 7.0;
/// Pictures of videos below this width have no mark.
const MIN_BADGE_WIDTH: f64 = 40.0;
const BADGE_GAP: f64 = 4.0;
/// Marks of flagged objects, from the largest that fits: the width that an object
/// needs on screen, and the diameter.
const FLAGS: [(f64, f64); 3] = [(64.0, 12.0), (24.0, 8.0), (8.0, 4.0)];
/// Lines that one notch of a mouse wheel stands for.
const WHEEL_LINE: Pixels = px(18.0);

/// What the last frame drew, for the diagnostics in the status bar.
#[derive(Clone, Copy, Default)]
pub struct FrameCost {
    pub visible: usize,
    pub drawn: usize,
    /// How many of these had a preview.
    #[cfg(feature = "workloads")]
    pub pictures: usize,
    pub covered: usize,
    pub plan_micros: u128,
    pub paint_micros: u128,
}

pub fn canvas(cx: &Context<WorkspaceView>) -> impl IntoElement + use<> {
    let (view, painted) = (cx.entity(), cx.entity());
    gpui::canvas(
        move |bounds, window, cx| {
            let scale = f64::from(window.scale_factor());
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            let start = Instant::now();
            let plan = view.update(cx, |view, cx| {
                view.canvas.set_viewport(Size {
                    width: bounds.size.width.as_f32().into(),
                    height: bounds.size.height.as_f32().into(),
                });
                let canvas = &view.canvas;
                let plan = Plan::new(
                    view.workspace.scene(),
                    canvas.camera(),
                    canvas.viewport(),
                    canvas.selection(),
                    DRAW_BUDGET,
                );
                view.demand_previews(&plan, scale, cx);
                view.cost.plan_micros = start.elapsed().as_micros();
                plan
            });
            (hitbox, plan)
        },
        move |bounds, (hitbox, plan), window, cx| {
            let start = Instant::now();
            listen(&painted, &hitbox, window);
            painted.read_with(cx, |view, _| {
                window.set_cursor_style(cursor(view.hint, view.space_held), &hitbox);
            });
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                painted.update(cx, |view, cx| {
                    let pictures = pictures(view, &plan, window.scale_factor().into());
                    paint(view, &plan, &pictures, bounds, window, cx);
                    #[cfg(feature = "workloads")]
                    {
                        view.cost.pictures = pictures.iter().flatten().count();
                    }
                });
            });
            if painted.read(cx).previews.postponed() {
                let view = painted.clone();
                window.on_next_frame(move |_, cx| view.update(cx, |_, cx| cx.notify()));
            }
            painted.update(cx, |view, _| {
                view.cost = FrameCost {
                    visible: plan.visible,
                    drawn: plan.drawn.len(),
                    covered: plan.coverage.len() + plan.selected_coverage.len(),
                    paint_micros: start.elapsed().as_micros(),
                    ..view.cost
                };
            });
        },
    )
    .flex_1()
    .w_full()
}

/// The preview to show for each drawn object, if there is one.
fn pictures(view: &mut WorkspaceView, plan: &Plan, scale: f64) -> Vec<Option<Image>> {
    let picture = |drawn: &Drawn| {
        let shown = view.shown(drawn.id)?;
        let pixels = drawn.bounds.width.max(drawn.bounds.height) * scale;
        view.previews.paint(shown, pixels).cloned()
    };
    plan.drawn.iter().map(picture).collect()
}

fn paint(
    view: &mut WorkspaceView,
    plan: &Plan,
    pictures: &[Option<Image>],
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = Theme::new(window.appearance());
    let place = |rect: Rect| to_pixels(rect, bounds.origin);
    view.flush_video(bounds.origin, window);
    window.paint_quad(fill(bounds, theme.canvas));

    // Primitives in one layer share a place in the drawing order, which saves
    // sorting them by overlap. Quads keep their order within it. Images would be
    // drawn above every quad, so only objects without one can share a layer.
    window.paint_layer(|window| {
        for &rect in &plan.coverage {
            window.paint_quad(fill(place(rect), theme.tile));
        }
    });
    let (mut rest, mut images) = (plan.drawn.as_slice(), pictures);
    while let Some(first) = rest.first() {
        if view.playback.shows(first.id) {
            let shown = contain(first.bounds, view.video_size(first.id));
            if shown != first.bounds {
                window.paint_quad(fill(place(first.bounds), theme.tile));
            }
            view.paint_video(first.id, place(shown), window);
            if let Some(mark) = flag_area(view, first) {
                window.paint_quad(paint_flag(place(mark), &theme));
            }
            (rest, images) = (&rest[1..], &images[1..]);
            continue;
        }
        if let Some(image) = &images[0] {
            let shown = contain(first.bounds, view.pixels(first.id));
            if shown != first.bounds {
                window.paint_quad(fill(place(first.bounds), theme.tile));
            }
            let (area, corners) = (place(shown), gpui::Corners::default());
            // The only failure is a full image atlas; the tile stays empty.
            if window
                .paint_image(area, area, corners, image.clone(), 0, false)
                .is_err()
            {
                window.paint_quad(fill(area, theme.tile));
            }
            if let Some(mark) = flag_area(view, first) {
                window.paint_quad(paint_flag(place(mark), &theme));
            }
            (rest, images) = (&rest[1..], &images[1..]);
            continue;
        }
        let mut both = rest.iter().zip(images);
        let plain = both.position(|(it, image)| image.is_some() || view.playback.shows(it.id));
        let (group, remaining) = rest.split_at(plain.unwrap_or(rest.len()));
        images = &images[group.len()..];
        window.paint_layer(|window| {
            for drawn in group {
                window.paint_quad(fill(place(drawn.bounds), theme.tile));
                if let Some(mark) = flag_area(view, drawn) {
                    window.paint_quad(paint_flag(place(mark), &theme));
                }
            }
        });
        rest = remaining;
    }

    paint_text(view, plan, pictures, &theme, bounds, window, cx);
    paint_selection(view, plan, &theme, bounds, window);
    view.paint_controls(bounds.origin, window, cx);
}

/// Where the mark of a flagged object goes: its upper right corner. It is painted
/// right after the object, so that whatever covers the object covers the mark.
fn flag_area(view: &WorkspaceView, drawn: &Drawn) -> Option<Rect> {
    if !view.workspace.is_flagged(view.asset(drawn.id)?) {
        return None;
    }
    let bounds = drawn.bounds;
    let side = bounds.width.min(bounds.height);
    let (_, diameter) = FLAGS.into_iter().find(|&(needed, _)| side >= needed)?;
    let gap = diameter / 2.0;
    Some(Rect::new(
        bounds.right() - diameter - gap,
        bounds.origin.y + gap,
        diameter,
        diameter,
    ))
}

/// The dark edge keeps it visible on a picture of the same color.
pub fn paint_flag(area: Bounds<Pixels>, theme: &Theme) -> gpui::PaintQuad {
    let mut quad = fill(area, theme.flag);
    quad.corner_radii = (area.size.width / 2.0).into();
    quad.border_widths = px(1.0).into();
    quad.border_color = gpui::black().opacity(0.6);
    quad
}

/// Where a picture goes in bounds that need not have its proportions: a file can
/// be replaced by another one after its object was arranged.
fn contain(bounds: Rect, pixels: Option<(u32, u32)>) -> Rect {
    let Some((width, height)) = pixels else {
        return bounds;
    };
    let aspect = f64::from(width) / f64::from(height);
    let (width, height) = (bounds.height * aspect, bounds.width / aspect);
    let (width, height) = match width < bounds.width {
        true => (width, bounds.height),
        false => (bounds.width, height),
    };
    // Dragging a corner leaves differences too small to see.
    if bounds.width - width < 1.0 && bounds.height - height < 1.0 {
        return bounds;
    }
    Rect::new(
        bounds.origin.x + (bounds.width - width) / 2.0,
        bounds.origin.y + (bounds.height - height) / 2.0,
        width,
        height,
    )
}

/// Captions below objects, and the file type on those without an image. Text is
/// painted last, so whatever lies under another object has to be left out.
fn paint_text(
    view: &WorkspaceView,
    plan: &Plan,
    pictures: &[Option<Image>],
    theme: &Theme,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let font = window.text_style().font();
    let run = |text: &str, color: Hsla| TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let captions = layout::CAPTION * view.canvas.camera().zoom() >= CAPTION_LINE.as_f32().into();
    let mut wrapper = cx.text_system().line_wrapper(font.clone(), CAPTION_SIZE);
    let text = window.text_system().clone();
    let mut above: Vec<Rect> = Vec::new();
    let objects = plan.drawn.iter().zip(pictures);
    for (drawn, picture) in objects.rev().take(MAX_LABELS) {
        let hidden = |label: Rect| above.iter().any(|object| object.intersects(label));
        let (label, caption) = label_areas(drawn);
        let (label_hidden, caption_hidden) = match drawn.bounds.width >= MIN_TEXT_WIDTH {
            true => (hidden(label), hidden(caption)),
            false => (true, true),
        };
        let above_badge = hidden(badge_area(drawn.bounds));
        above.push(drawn.bounds);
        if label_hidden && caption_hidden && above_badge {
            continue;
        }
        let Some(locator) = view.locator(drawn.id) else {
            continue;
        };
        let area = to_pixels(drawn.bounds, bounds.origin);
        let mut line = |label: SharedString, color, top, window: &mut Window| {
            let label: SharedString = match label.contains(char::is_control) {
                true => label.replace(char::is_control, " ").into(),
                false => label,
            };
            let runs = [run(&label, color)];
            let (label, runs) =
                wrapper.truncate_line(label, area.size.width, "…", &runs, TruncateFrom::Middle);
            let shaped = text.shape_line(label, CAPTION_SIZE, &runs, None);
            let left = area.origin.x + (area.size.width - shaped.width()) / 2.0;
            // Glyphs that cannot be rasterized are skipped; nothing to recover.
            let _ = shaped.paint(
                point(left, top),
                CAPTION_LINE,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        };
        if !label_hidden
            && picture.is_none()
            && !view.playback.shows(drawn.id)
            && drawn.bounds.height >= f64::from(CAPTION_LINE.as_f32())
            && let Some(kind) = locator.as_path().extension()
        {
            let middle = area.origin.y + (area.size.height - CAPTION_LINE) / 2.0;
            let mut kind = kind.to_string_lossy().to_uppercase();
            if let Some(remark) = view.remark(drawn.id) {
                kind = format!("{kind} · {remark}");
            }
            line(kind.into(), theme.muted, middle, window);
        }
        if captions && !caption_hidden {
            let color = if drawn.selected {
                theme.text
            } else {
                theme.muted
            };
            let below = area.bottom() + px(CAPTION_GAP as f32);
            let name = locator.display_name().into_owned();
            line(name.into(), color, below, window);
        }
        // A frame of a video looks like any photo.
        if picture.is_some()
            && drawn.bounds.width >= MIN_BADGE_WIDTH
            && !above_badge
            && !(drawn.selected && view.has_controls())
            && pictures::is_video(locator.as_path())
        {
            paint_badge(area, &run("▶", gpui::white()), window, cx);
        }
    }
}

/// The lower left corner of an object.
fn badge_area(bounds: Rect) -> Rect {
    let side = CAPTION_LINE_HEIGHT;
    Rect::new(
        bounds.origin.x + BADGE_GAP,
        bounds.bottom() - side - BADGE_GAP,
        side,
        side,
    )
}

fn paint_badge(object: Bounds<Pixels>, run: &TextRun, window: &mut Window, cx: &mut App) {
    let side = CAPTION_LINE;
    let gap = px(BADGE_GAP as f32);
    let origin = point(object.origin.x + gap, object.bottom() - side - gap);
    let mut back = fill(
        Bounds::new(origin, size(side, side)),
        gpui::black().opacity(0.6),
    );
    back.corner_radii = px(3.0).into();
    window.paint_quad(back);
    let text = window.text_system().clone();
    let mark = text.shape_line("▶".into(), px(9.0), std::slice::from_ref(run), None);
    let left = origin.x + (side - mark.width()) / 2.0;
    // Glyphs that cannot be rasterized are skipped; nothing to recover.
    let _ = mark.paint(
        point(left, origin.y),
        side,
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

/// Screen areas of the file type in the middle of an object and of its caption.
fn label_areas(drawn: &Drawn) -> (Rect, Rect) {
    let bounds = drawn.bounds;
    let line = |top| Rect::new(bounds.origin.x, top, bounds.width, CAPTION_LINE_HEIGHT);
    let middle = bounds.origin.y + (bounds.height - CAPTION_LINE_HEIGHT) / 2.0;
    (line(middle), line(bounds.bottom() + CAPTION_GAP))
}

fn paint_selection(
    view: &WorkspaceView,
    plan: &Plan,
    theme: &Theme,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let canvas = &view.canvas;
    let place = |rect: Rect| to_pixels(rect, bounds.origin);
    let border = |rect: Rect, width: f64| {
        let grown = Rect::new(
            rect.origin.x - width,
            rect.origin.y - width,
            rect.width + 2.0 * width,
            rect.height + 2.0 * width,
        );
        let mut quad = outline(place(grown), theme.accent, Default::default());
        quad.border_widths = px(width as f32).into();
        quad
    };
    window.paint_layer(|window| {
        // Above everything, so that a larger object cannot hide what is selected.
        for &rect in &plan.selected_coverage {
            window.paint_quad(fill(place(rect), theme.accent));
        }
        for drawn in plan.drawn.iter().filter(|drawn| drawn.selected) {
            window.paint_quad(border(drawn.bounds, 2.0));
        }
        let Some((frame, resizable)) = canvas.frame(view.workspace.scene()) else {
            return;
        };
        if canvas.selection().ids().len() > 1 {
            window.paint_quad(border(frame, 1.0));
        }
        if resizable && canvas.selection_rectangle().is_none() {
            for corner in Corner::ALL {
                let Point { x, y } = corner.of(frame);
                let handle = Rect::new(x - HANDLE / 2.0, y - HANDLE / 2.0, HANDLE, HANDLE);
                window.paint_quad(fill(place(handle), gpui::white()));
                window.paint_quad(outline(place(handle), theme.accent, Default::default()));
            }
        }
    });
    if let Some(rect) = canvas.selection_rectangle() {
        window.paint_layer(|window| {
            window.paint_quad(fill(place(rect), theme.accent.opacity(0.15)));
            window.paint_quad(outline(place(rect), theme.accent, Default::default()));
        });
    }
}

/// Pointer input. Presses, scrolls and pinches count when they are over the
/// canvas. A gesture that began there continues wherever the pointer goes.
fn listen(view: &Entity<WorkspaceView>, hitbox: &Hitbox, window: &mut Window) {
    let origin = hitbox.origin;
    let to_canvas = move |position: gpui::Point<Pixels>| Point {
        x: (position.x - origin.x).as_f32().into(),
        y: (position.y - origin.y).as_f32().into(),
    };

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.is_hovered(window) {
            return;
        }
        target.update(cx, |view, cx| {
            view.focus.focus(window, cx);
            let press = Press {
                extend: event.modifiers.shift,
                pan: view.space_held || event.button != MouseButton::Left,
            };
            let at = to_canvas(event.position);
            view.spoil_tap();
            if !press.pan && view.canvas.is_idle() && view.press_video(at, cx) {
                return cx.notify();
            }
            view.canvas.press(view.workspace.scene(), at, press);
            view.commit(); // Of a gesture that this press has ended.
            view.pressed = Some(event.button);
            view.point_at(at);
            cx.notify();
        });
    });

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        target.update(cx, |view, cx| {
            let at = to_canvas(event.position);
            if view.drag_video(at, event.pressed_button.is_some()) {
                cx.notify();
            } else if !view.canvas.is_idle() {
                if event.pressed_button.is_some() {
                    view.canvas.drag(view.workspace.scene_mut(), at);
                } else {
                    view.release(); // The button came up without telling the window.
                }
                view.point_at(at);
                cx.notify();
            } else if area.is_hovered(window) && view.point_at(at) {
                cx.notify();
            }
        });
    });

    let target = view.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        target.update(cx, |view, cx| {
            if same(MouseButton::Left, event.button) && view.release_video() {
                cx.notify();
            } else if view
                .pressed
                .is_some_and(|pressed| same(pressed, event.button))
            {
                view.release();
                view.point_at(to_canvas(event.position));
                cx.notify();
            }
        });
    });

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.should_handle_scroll(window) {
            return;
        }
        target.update(cx, |view, cx| {
            let scene = view.workspace.scene_mut();
            match wheel_zoom(event) {
                Ok(factor) => view
                    .canvas
                    .zoom_at(scene, to_canvas(event.position), factor),
                Err(by) => view.canvas.pan(scene, by),
            }
            cx.notify();
        });
    });

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.should_handle_scroll(window) {
            return;
        }
        target.update(cx, |view, cx| {
            let factor = f64::from(1.0 + event.delta).clamp(0.5, 2.0);
            let scene = view.workspace.scene_mut();
            view.canvas
                .zoom_at(scene, to_canvas(event.position), factor);
            cx.notify();
        });
    });
}

/// The factor that a scroll zooms by, or else the distance that it pans.
pub fn wheel_zoom(event: &ScrollEvent) -> Result<f64, Point> {
    let delta = event.delta.pixel_delta(WHEEL_LINE);
    let (x, y) = (f64::from(delta.x.as_f32()), f64::from(delta.y.as_f32()));
    let wheel = matches!(event.delta, ScrollDelta::Lines(_)) && y != 0.0;
    match wheel || event.modifiers.platform || event.modifiers.control {
        true => Ok((y / 200.0).clamp(-1.0, 1.0).exp()),
        false => Err(Point { x, y }),
    }
}

/// macOS reports the left button as the right one while Control is held, which
/// can change between press and release.
fn same(a: MouseButton, b: MouseButton) -> bool {
    let primary = |button| matches!(button, MouseButton::Left | MouseButton::Right);
    a == b || (primary(a) && primary(b))
}

fn cursor(hint: Hint, space_held: bool) -> CursorStyle {
    match hint {
        Hint::Panning => CursorStyle::ClosedHand,
        _ if space_held => CursorStyle::OpenHand,
        Hint::Corner(Corner::TopLeft | Corner::BottomRight) => CursorStyle::ResizeUpLeftDownRight,
        Hint::Corner(Corner::TopRight | Corner::BottomLeft) => CursorStyle::ResizeUpRightDownLeft,
        Hint::Background | Hint::Object => CursorStyle::Arrow,
    }
}

pub fn to_pixels(rect: Rect, origin: gpui::Point<Pixels>) -> Bounds<Pixels> {
    Bounds {
        origin: origin + point(px(rect.origin.x as f32), px(rect.origin.y as f32)),
        size: size(px(rect.width as f32), px(rect.height as f32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_keeps_its_proportions_in_any_bounds() {
        let square = Rect::new(10., 20., 100., 100.);
        assert_eq!(contain(square, None), square);
        let shown = contain(square, Some((3000, 1500)));
        assert_eq!(shown, Rect::new(10., 45., 100., 50.));
        let shown = contain(square, Some((10, 40)));
        assert_eq!(shown, Rect::new(47.5, 20., 25., 100.));
        assert_eq!(contain(square, Some((1000, 1005))), square);
    }
}
