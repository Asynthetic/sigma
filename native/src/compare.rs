//! Comparing selected photos next to each other, in place of the canvas.
//!
//! While it lasts, the photo on the active side is what is selected, so flags,
//! turns and the information panel work on it as they always do. Commands that
//! need the canvas are unavailable. Leaving brings back the canvas as it was, with
//! its selection. The previews come from the same scheduler with the same limits.

use std::time::Instant;

use gpui::{
    Bounds, Context, CursorStyle, DispatchPhase, Entity, Hitbox, HitboxBehavior, IntoElement,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, ScrollEvent, SharedString,
    Window, div, fill, outline, prelude::*, px,
};
use visual_manager_core::{
    compare::{Comparison, Pane},
    geometry::{Point, Rect, Size},
    history::State,
    previews::TIERS,
    scene::{ObjectId, Selection},
    workspace::Workspace,
};

use crate::{
    canvas::{FrameCost, paint_flag, to_pixels, wheel_zoom},
    desktop::{
        ActualSize, CompareNext, ComparePrevious, FitAll, FitSelection, LinkSides, StopFinding,
        SwitchSide, ZoomIn, ZoomOut,
    },
    loader::Image,
    pictures,
    theme::Theme,
    view::{WorkspaceView, ZOOM_STEP},
};

const CAPTION_HEIGHT: f32 = 26.0;
const FLAG: f64 = 12.0;
/// Every frame looks at each of them, and nobody goes through more one by one.
const MAX_CANDIDATES: usize = 1_000;
/// How many selected objects are looked at to find them.
const MAX_LOOKED_AT: usize = 5_000;

pub struct Comparing {
    state: Comparison,
    /// What was selected on the canvas.
    before: Selection,
    /// Where the user looked. Flags can move the canvas behind the comparison.
    looked_at: (Point, f64),
    /// The state of the workspace at the beginning. What was done on the canvas
    /// before is not undone or redone while nobody sees it.
    began: State,
    /// Steps that were undone since then.
    undone: usize,
    /// Known since the first frame.
    viewport: Size,
    /// The side that is being dragged, and where the pointer was last.
    dragged: Option<(usize, Point)>,
}

impl WorkspaceView {
    /// The selected photos that can be compared.
    fn candidates(&self, selection: &Selection) -> impl Iterator<Item = ObjectId> {
        let ids = selection.ids().iter().copied().take(MAX_LOOKED_AT);
        let is_photo = |&object: &ObjectId| {
            let path = self.locator(object).map(|locator| locator.as_path());
            self.workspace.scene().is_shown(object)
                && path.is_some_and(|path| pictures::supported(path) && !pictures::is_video(path))
        };
        ids.filter(is_photo).take(MAX_CANDIDATES)
    }

    pub fn can_compare(&self) -> bool {
        self.comparing.is_some() || self.candidates(self.canvas.selection()).nth(1).is_some()
    }

    pub fn toggle_comparison(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparing.is_some() {
            self.leave_comparison();
        } else {
            self.release();
            let candidates = self.candidates(self.canvas.selection()).collect();
            if let Some(state) = Comparison::new(candidates) {
                self.stop_finding(&StopFinding, window, cx);
                self.comparing = Some(Comparing {
                    state,
                    before: self.canvas.selection().clone(),
                    looked_at: self.canvas.looks_at(),
                    began: self.workspace.state(),
                    undone: 0,
                    viewport: self.canvas.viewport(),
                    dragged: None,
                });
                self.follow_comparison();
            }
        }
        cx.notify();
    }

    /// Goes back to the canvas. Returns false if it is there already.
    pub fn leave_comparison(&mut self) -> bool {
        let Some(comparing) = self.comparing.take() else {
            return false;
        };
        self.canvas.select(comparing.before);
        self.canvas.prune(self.workspace.scene());
        let (center, zoom) = comparing.looked_at;
        if self.canvas.looks_at() != (center, zoom) {
            self.canvas.look_at(center, zoom);
        }
        true
    }

    /// Whether there is something to undo that can be seen now.
    pub fn can_undo(&self) -> bool {
        let is_seen = |it: &Comparing| self.workspace.state() != it.began;
        self.workspace.can_undo() && self.comparing.as_ref().is_none_or(is_seen)
    }

    pub fn can_redo(&self) -> bool {
        let is_seen = |it: &Comparing| it.undone > 0;
        self.workspace.can_redo() && self.comparing.as_ref().is_none_or(is_seen)
    }

    pub fn travel(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(comparing) = &mut self.comparing {
            comparing.undone = match forward {
                true => comparing.undone.saturating_sub(1),
                false => comparing.undone + 1,
            };
        }
        self.flag(
            cx,
            if forward {
                Workspace::redo
            } else {
                Workspace::undo
            },
        );
    }

    /// Runs with every frame. Photos can have been removed, hidden or brought back
    /// since the last one, and other commands can have selected something else.
    pub fn follow_comparison(&mut self) {
        let Some(comparing) = &self.comparing else {
            return;
        };
        let now: Vec<_> = self.candidates(&comparing.before).collect();
        let Some(comparing) = &mut self.comparing else {
            return;
        };
        if !comparing.state.follow(&now) {
            self.leave_comparison();
            return;
        }
        let active = comparing.state.shown()[comparing.state.active()];
        if self.canvas.selection().ids() != [active] {
            self.canvas.select([active].into_iter().collect());
        }
    }

    fn pane(&self, side: usize) -> Option<Pane> {
        let comparing = self.comparing.as_ref()?;
        Some(Pane {
            area: Comparison::areas(comparing.viewport)[side],
            // Square until the size is known.
            pixels: self.pixels(comparing.state.shown()[side]).unwrap_or((1, 1)),
        })
    }

    /// Runs a command on one side, or on the active one.
    fn compare(
        &mut self,
        side: Option<usize>,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Comparison, usize, Pane),
    ) {
        let active = self.comparing.as_ref().map(|it| it.state.active());
        if let Some(side) = side.or(active)
            && let Some(pane) = self.pane(side)
            && let Some(comparing) = &mut self.comparing
        {
            run(&mut comparing.state, side, pane);
            cx.notify();
        }
    }

    fn zoom_compared(&mut self, factor: f64, cx: &mut Context<Self>) {
        self.compare(None, cx, |state, side, pane| {
            let Rect {
                origin,
                width,
                height,
            } = pane.area;
            let middle = Point {
                x: origin.x + width / 2.0,
                y: origin.y + height / 2.0,
            };
            state.zoom_at(side, pane, middle, factor);
        });
    }

    fn step_compared(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.compare(None, cx, |state, _, _| {
            state.step(forward);
        });
    }

    fn switch_side(&mut self, cx: &mut Context<Self>) {
        self.compare(None, cx, |state, side, _| state.activate(1 - side));
    }

    fn link_sides(&mut self, cx: &mut Context<Self>) {
        self.compare(None, cx, |state, _, _| state.link(!state.is_linked()));
    }

    /// Adds the commands that take the place of those of the canvas.
    pub fn compare_commands<E: InteractiveElement>(&self, div: E, cx: &mut Context<Self>) -> E {
        let fit = |view: &mut Self, cx: &mut Context<Self>| {
            view.compare(None, cx, |state, side, pane| state.fit(side, pane));
        };
        div.on_action(cx.listener(|view, _: &CompareNext, _, cx| view.step_compared(true, cx)))
            .on_action(cx.listener(|view, _: &ComparePrevious, _, cx| {
                view.step_compared(false, cx);
            }))
            .on_action(cx.listener(|view, _: &SwitchSide, _, cx| view.switch_side(cx)))
            .on_action(cx.listener(|view, _: &LinkSides, _, cx| view.link_sides(cx)))
            .on_action(cx.listener(|view, _: &ZoomIn, _, cx| view.zoom_compared(ZOOM_STEP, cx)))
            .on_action(cx.listener(|view, _: &ZoomOut, _, cx| {
                view.zoom_compared(1.0 / ZOOM_STEP, cx);
            }))
            .on_action(cx.listener(|view, _: &ActualSize, window, cx| {
                let scale = window.scale_factor().into();
                view.compare(None, cx, |state, side, pane| {
                    state.actual_size(side, pane, scale);
                });
            }))
            .on_action(cx.listener(move |view, _: &FitAll, _, cx| fit(view, cx)))
            .on_action(cx.listener(move |view, _: &FitSelection, _, cx| fit(view, cx)))
    }

    /// What the toolbar has for a comparison, in place of what the canvas has.
    pub fn compare_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let comparing = self.comparing.as_ref()?;
        let (hover, accent) = (theme.hover, theme.accent);
        let button = |id: &'static str, label: &'static str| {
            let style = move |style: gpui::StyleRefinement| style.bg(hover);
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded_sm()
                .hover(style)
                .child(label)
        };
        let more = comparing.state.candidates().len() > 2;
        Some(
            div()
                .flex()
                .gap_1()
                .when(more, |bar| {
                    bar.child(
                        button("compare-previous", "Previous")
                            .on_click(cx.listener(|view, _, _, cx| view.step_compared(false, cx))),
                    )
                    .child(
                        button("compare-next", "Next")
                            .on_click(cx.listener(|view, _, _, cx| view.step_compared(true, cx))),
                    )
                })
                .child(
                    button("link-sides", "Linked")
                        .when(comparing.state.is_linked(), |button| {
                            button.bg(hover).text_color(accent)
                        })
                        .on_click(cx.listener(|view, _, _, cx| view.link_sides(cx))),
                )
                .child(button("end-comparison", "Done").on_click(
                    cx.listener(|view, _, window, cx| view.toggle_comparison(window, cx)),
                )),
        )
    }

    /// What a side shows, for its caption.
    fn describe_side(&self, side: usize, scale: f64) -> Option<String> {
        let comparing = self.comparing.as_ref()?;
        let object = comparing.state.shown()[side];
        let locator = self.locator(object)?;
        let mut text = locator.display_name().into_owned();
        let count = comparing.state.candidates().len();
        if count > 2 {
            let position = comparing.state.position(side) + 1;
            text = format!("{position} of {count} · {text}");
        }
        if let Some((width, height)) = self.pixels(object) {
            let place = comparing.state.place(side, self.pane(side)?);
            let part = place.width * scale / f64::from(width) * 100.0;
            text.push_str(&format!(" · {part:.0}% of {width} × {height}"));
            let largest = TIERS[TIERS.len() - 1];
            if width.max(height) > largest && place.width.max(place.height) * scale > largest.into()
            {
                text.push_str(&format!(", enlarged from {largest} pixels"));
            }
        }
        if pictures::is_raw(locator.as_path()) {
            text.push_str(" · embedded preview");
        }
        if let Some(remark) = self.remark(object) {
            text.push_str(&format!(" · {remark}"));
        }
        Some(text)
    }

    /// The part of the window that shows the photos.
    pub fn comparison(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let active = self.comparing.as_ref()?.state.active();
        let scale = window.scale_factor().into();
        let caption = |side: usize| {
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .truncate()
                .text_color(if side == active {
                    theme.text
                } else {
                    theme.muted
                })
                .child(SharedString::from(
                    self.describe_side(side, scale).unwrap_or_default(),
                ))
        };
        let captions = div()
            .h(px(CAPTION_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .text_xs()
            .bg(theme.panel)
            .children([caption(0), caption(1)]);
        Some(
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(sides(cx))
                .child(captions),
        )
    }

    /// Bounds of both pictures in points.
    fn places(&self) -> Vec<(ObjectId, Rect)> {
        let Some(comparing) = &self.comparing else {
            return Vec::new();
        };
        let place = |side: usize| {
            let place = comparing.state.place(side, self.pane(side)?);
            Some((comparing.state.shown()[side], place))
        };
        (0..2).filter_map(place).collect()
    }
}

fn sides(cx: &Context<WorkspaceView>) -> impl IntoElement + use<> {
    let (view, painted) = (cx.entity(), cx.entity());
    gpui::canvas(
        move |bounds, window, cx| {
            let scale = f64::from(window.scale_factor());
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            view.update(cx, |view, cx| {
                if let Some(comparing) = &mut view.comparing {
                    comparing.viewport = Size {
                        width: bounds.size.width.as_f32().into(),
                        height: bounds.size.height.as_f32().into(),
                    };
                }
                let places = view.places();
                view.demand_compared(&places, scale, cx);
                (hitbox, places)
            })
        },
        move |bounds, (hitbox, places), window, cx| {
            let start = Instant::now();
            listen(&painted, &hitbox, window);
            painted.update(cx, |view, cx| {
                let grabbed = view.comparing.as_ref().is_some_and(|c| c.dragged.is_some());
                let cursor = match grabbed {
                    true => CursorStyle::ClosedHand,
                    false => CursorStyle::OpenHand,
                };
                window.set_cursor_style(cursor, &hitbox);
                paint(view, &places, bounds, window);
                if view.previews.postponed() {
                    let view = cx.entity();
                    window.on_next_frame(move |_, cx| view.update(cx, |_, cx| cx.notify()));
                }
                view.cost = FrameCost {
                    visible: places.len(),
                    drawn: places.len(),
                    paint_micros: start.elapsed().as_micros(),
                    ..FrameCost::default()
                };
            });
        },
    )
    .flex_1()
    .w_full()
}

fn paint(
    view: &mut WorkspaceView,
    places: &[(ObjectId, Rect)],
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let theme = Theme::new(window.appearance());
    let scale = f64::from(window.scale_factor());
    view.flush_video(bounds.origin, window);
    window.paint_quad(fill(bounds, theme.canvas));
    let Some(comparing) = &view.comparing else {
        return;
    };
    let (areas, active) = (
        Comparison::areas(comparing.viewport),
        comparing.state.active(),
    );
    for (side, (&(object, place), area)) in places.iter().zip(areas).enumerate() {
        let image: Option<Image> = view.shown(object).and_then(|shown| {
            let pixels = place.width.max(place.height) * scale;
            view.previews.paint(shown, pixels).cloned()
        });
        let flagged = view
            .asset(object)
            .is_some_and(|a| view.workspace.is_flagged(a));
        let area = to_pixels(area, bounds.origin);
        let mask = gpui::ContentMask { bounds: area };
        window.with_content_mask(Some(mask), |window| {
            let picture = to_pixels(place, bounds.origin);
            let painted = image.is_some_and(|image| {
                let corners = gpui::Corners::default();
                let painted = window.paint_image(picture, picture, corners, image, 0, false);
                painted.is_ok()
            });
            if !painted {
                window.paint_quad(fill(picture, theme.tile));
            }
            if flagged {
                let right = f64::from((area.right() - bounds.origin.x).as_f32());
                let mark = Rect::new(right - 2.0 * FLAG, FLAG, FLAG, FLAG);
                window.paint_quad(paint_flag(to_pixels(mark, bounds.origin), &theme));
            }
            if side == active {
                let mut border = outline(area, theme.accent, Default::default());
                border.border_widths = px(2.0).into();
                window.paint_quad(border);
            }
        });
    }
}

/// Pointer input. A drag goes on wherever the pointer goes.
fn listen(view: &Entity<WorkspaceView>, hitbox: &Hitbox, window: &mut Window) {
    let origin = hitbox.origin;
    let locate = move |position: gpui::Point<Pixels>| Point {
        x: (position.x - origin.x).as_f32().into(),
        y: (position.y - origin.y).as_f32().into(),
    };
    let side = |view: &WorkspaceView, at: Point| {
        let comparing = view.comparing.as_ref()?;
        let right = Comparison::areas(comparing.viewport)[1];
        Some(usize::from(at.x >= right.origin.x))
    };

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.is_hovered(window) {
            return;
        }
        target.update(cx, |view, cx| {
            view.focus.focus(window, cx);
            view.spoil_tap();
            let at = locate(event.position);
            let side = side(view, at);
            if let (Some(side), Some(comparing)) = (side, &mut view.comparing) {
                comparing.state.activate(side);
                comparing.dragged = Some((side, at));
                cx.notify();
            }
        });
    });

    let target = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        target.update(cx, |view, cx| {
            let Some(comparing) = &mut view.comparing else {
                return;
            };
            let Some((side, from)) = comparing.dragged else {
                return;
            };
            if event.pressed_button.is_none() {
                // It came up without telling the window.
                comparing.dragged = None;
                return;
            }
            let at = locate(event.position);
            comparing.dragged = Some((side, at));
            let by = Point {
                x: at.x - from.x,
                y: at.y - from.y,
            };
            view.compare(Some(side), cx, |state, side, pane| {
                state.pan(side, pane, by)
            });
        });
    });

    let target = view.clone();
    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            target.update(cx, |view, cx| {
                let comparing = view.comparing.as_mut();
                if comparing.is_some_and(|comparing| comparing.dragged.take().is_some()) {
                    cx.notify();
                }
            });
        }
    });

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.should_handle_scroll(window) {
            return;
        }
        target.update(cx, |view, cx| {
            let at = locate(event.position);
            let side = side(view, at);
            view.compare(side, cx, |state, side, pane| match wheel_zoom(event) {
                Ok(factor) => state.zoom_at(side, pane, at, factor),
                Err(by) => state.pan(side, pane, by),
            });
        });
    });

    let (target, area) = (view.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !area.should_handle_scroll(window) {
            return;
        }
        target.update(cx, |view, cx| {
            let at = locate(event.position);
            let factor = f64::from(1.0 + event.delta).clamp(0.5, 2.0);
            let side = side(view, at);
            view.compare(side, cx, |state, side, pane| {
                state.zoom_at(side, pane, at, factor);
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{Fixture, finish, open_view, settle, tick};
    use gpui::{Modifiers, ScrollDelta, TestAppContext, VisualTestContext, point};
    use std::fs;
    use visual_manager_core::previews::Shown;

    fn opened<'a>(
        fixture: &Fixture,
        cx: &'a mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &'a mut VisualTestContext) {
        cx.update(|cx| cx.bind_keys(crate::desktop::key_bindings()));
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        finish(&view, cx);
        settle(&view, cx);
        (view, cx)
    }

    fn photos(count: usize) -> Fixture {
        let fixture = Fixture::new(2);
        fs::write(fixture.0.join("film.mov"), b"").unwrap();
        for index in 0..count {
            fixture.image(&format!("{index}.png"));
        }
        fixture
    }

    fn shown(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<[ObjectId; 2]> {
        view.read_with(cx, |view, _| Some(view.comparing.as_ref()?.state.shown()))
    }

    fn widths(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> [i64; 2] {
        let places = view.read_with(cx, |view, _| view.places());
        [0, 1].map(|side: usize| places[side].1.width.round() as i64)
    }

    #[gpui::test]
    fn comparing_leaves_the_canvas_as_it_was(cx: &mut TestAppContext) {
        let fixture = photos(4);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("c");
        assert_eq!(shown(&view, cx), None, "nothing is selected");
        cx.simulate_keystrokes("secondary-a secondary-=");
        let state = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let bounds = view.workspace.scene().objects().iter().map(|o| o.bounds);
                (
                    bounds.collect::<Vec<_>>(),
                    *view.canvas.camera(),
                    view.canvas.selection().clone(),
                    view.is_edited(),
                )
            })
        };
        let before = state(cx);
        cx.simulate_keystrokes("c");
        let first = shown(&view, cx).unwrap();
        let names = view.read_with(cx, |view, _| {
            assert_eq!(view.canvas.selection().ids(), [first[0]]);
            let ids = view.comparing.as_ref().unwrap().state.candidates();
            let name = |&id| view.locator(id).unwrap().display_name().into_owned();
            ids.iter().map(name).collect::<Vec<_>>()
        });
        assert_eq!(names.len(), 4, "only photos: {names:?}");

        // The keys of the canvas mean the candidates here.
        cx.simulate_keystrokes("right tab right right");
        let now = shown(&view, cx).unwrap();
        assert!(now[0] != first[0] && now[1] != first[1] && now[0] != now[1]);
        cx.simulate_keystrokes("secondary-= secondary-=");
        let [left, right] = widths(&view, cx);
        assert_eq!(left, right, "linked");
        cx.simulate_keystrokes("shift-l secondary-=");
        let [still, larger] = widths(&view, cx);
        assert!(still == left && larger > right);
        // Commands of the canvas do nothing.
        cx.simulate_keystrokes("secondary-a secondary-d secondary-l shift-f k");
        assert_eq!(shown(&view, cx), Some(now));

        cx.simulate_keystrokes("escape");
        assert_eq!(shown(&view, cx), None);
        assert_eq!(state(cx), before);
        for _ in 0..10 {
            cx.simulate_keystrokes("c c");
        }
        assert_eq!(state(cx), before);
    }

    #[gpui::test]
    fn flags_and_turns_reach_the_active_photo_and_can_be_undone(cx: &mut TestAppContext) {
        let fixture = photos(3);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("secondary-a c tab f r");
        let [left, right] = shown(&view, cx).unwrap();
        let flags = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                [left, right].map(|id| view.workspace.is_flagged(view.asset(id).unwrap()))
            })
        };
        assert_eq!(flags(cx), [false, true]);
        let [wide, narrow] = widths(&view, cx);
        assert!(narrow < wide, "turned: {narrow} {wide}");
        cx.simulate_keystrokes("secondary-z secondary-z");
        assert_eq!(flags(cx), [false, false]);
        assert_eq!(widths(&view, cx), [wide, wide]);
        assert_eq!(shown(&view, cx), Some([left, right]));
    }

    #[gpui::test]
    fn the_pointer_moves_what_it_is_over(cx: &mut TestAppContext) {
        let fixture = photos(2);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("secondary-a c shift-l");
        let size = cx.update(|window, _| window.viewport_size());
        let right = point(size.width * 0.75, size.height / 2.0);
        let before = widths(&view, cx);
        cx.simulate_event(ScrollEvent {
            position: right,
            delta: ScrollDelta::Lines(point(0.0, 10.0)),
            ..Default::default()
        });
        let after = widths(&view, cx);
        assert!(after[0] == before[0] && after[1] > before[1]);
        let left =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.places()[1].1.origin.x);
        let from = left(cx);
        let none = Modifiers::default();
        cx.simulate_mouse_down(right, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(
            right + point(px(25.0), px(0.0)),
            gpui::MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(right, gpui::MouseButton::Left, none);
        assert!((left(cx) - from - 25.0).abs() < 0.01);
        cx.simulate_mouse_move(right, None, none);
        assert!((left(cx) - from - 25.0).abs() < 0.01, "the button is up");
        let active = view.read_with(cx, |v, _| v.comparing.as_ref().unwrap().state.active());
        assert_eq!(active, 1, "the side that was pressed");
    }

    #[gpui::test]
    fn what_a_flag_hides_comes_back_and_the_canvas_stays(cx: &mut TestAppContext) {
        let fixture = photos(4);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("secondary-a f shift-f secondary-a");
        view.update(cx, |view, cx| {
            view.canvas.zoom_by(view.workspace.scene_mut(), 6.0);
            let by = Point { x: 900.0, y: 700.0 };
            view.canvas.pan(view.workspace.scene_mut(), by);
            cx.notify();
        });
        cx.run_until_parked();
        let looks_at = |cx: &mut VisualTestContext| {
            let ((center, zoom), selected) = view.read_with(cx, |view, _| {
                (view.canvas.looks_at(), view.canvas.selection().clone())
            });
            let places = [center.x, center.y, zoom].map(|it| (it * 1e6).round());
            (places, selected)
        };
        let count = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.comparing
                    .as_ref()
                    .map(|it| it.state.candidates().len())
            })
        };
        let before = looks_at(cx);
        // The video is flagged as well, but no candidate.
        cx.simulate_keystrokes("c");
        assert_eq!(count(cx), Some(4));
        cx.simulate_keystrokes("f");
        assert_eq!(count(cx), Some(3));
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(count(cx), Some(4));
        cx.simulate_keystrokes("escape");
        assert_eq!(looks_at(cx), before);
    }

    #[gpui::test]
    fn nothing_is_undone_behind_the_comparison(cx: &mut TestAppContext) {
        let fixture = photos(3);
        let (view, cx) = opened(&fixture, cx);
        let bounds = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let objects = view.workspace.scene().objects().iter();
                objects.map(|object| object.bounds).collect::<Vec<_>>()
            })
        };
        let first = bounds(cx);
        cx.simulate_keystrokes("secondary-a secondary-l");
        let sheet = bounds(cx);
        assert_ne!(first, sheet);
        cx.simulate_keystrokes("c secondary-z f secondary-z secondary-z secondary-z");
        assert_eq!(bounds(cx), sheet);
        let flagged =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.workspace.flagged());
        assert_eq!(flagged(cx), 0);
        cx.simulate_keystrokes("secondary-shift-z secondary-shift-z");
        assert_eq!((flagged(cx), bounds(cx)), (1, sheet.clone()));
        cx.simulate_keystrokes("escape secondary-z secondary-z");
        assert_eq!(bounds(cx), first);
        // There is a step to redo, but not one that can be seen.
        cx.simulate_keystrokes("c secondary-shift-z c");
        assert_eq!(bounds(cx), first);
        cx.simulate_keystrokes("secondary-shift-z");
        assert_eq!(bounds(cx), sheet);
    }

    #[gpui::test]
    fn missing_files_are_left_alone_and_a_lost_drag_moves_nothing(cx: &mut TestAppContext) {
        let fixture = photos(3);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("secondary-a c secondary-= secondary-= secondary-=");
        let x = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.places()[0].1.origin.x);
        let size = cx.update(|window, _| window.viewport_size());
        let (at, none) = (
            point(size.width * 0.25, size.height / 2.0),
            Modifiers::default(),
        );
        cx.simulate_mouse_down(at, gpui::MouseButton::Left, none);
        let from = x(cx);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.simulate_mouse_move(at + point(px(100.0), px(0.0)), None, none);
        assert_eq!(x(cx), from);

        cx.simulate_keystrokes("escape");
        for index in 0..3 {
            fs::remove_file(fixture.0.join(format!("{index}.png"))).unwrap();
        }
        cx.simulate_keystrokes("secondary-r");
        finish(&view, cx);
        settle(&view, cx);
        let probes =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.previews.stats().probes);
        view.update(cx, |view, cx| {
            view.previews.recheck();
            cx.notify();
        });
        settle(&view, cx);
        let before = probes(cx);
        cx.simulate_keystrokes("c");
        settle(&view, cx);
        assert!(shown(&view, cx).is_some());
        assert_eq!(probes(cx), before);
    }

    #[gpui::test]
    fn only_what_is_compared_is_loaded_and_too_few_photos_end_it(cx: &mut TestAppContext) {
        let fixture = photos(5);
        let (view, cx) = opened(&fixture, cx);
        cx.simulate_keystrokes("secondary-a c");
        settle(&view, cx);
        let on_screen = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let mut all: Vec<Shown> = view.previews.on_screen().map(|it| it.0).collect();
                all.sort();
                all
            })
        };
        let [a, b] = shown(&view, cx).unwrap();
        let mut both = view.read_with(cx, |v, _| [a, b].map(|id| v.shown(id).unwrap()));
        both.sort();
        assert_eq!(on_screen(cx), both);

        // Files that go away for good, one after the other.
        for left in (1..5).rev() {
            view.update(cx, |view, cx| {
                view.workspace.remove(&mut view.canvas);
                cx.notify();
            });
            tick(cx);
            assert_eq!(shown(&view, cx).is_some(), left > 1, "{left} photos");
        }

        // Another folder has nothing to do with it.
        let other = photos(2);
        cx.simulate_keystrokes("secondary-z secondary-a c");
        assert!(shown(&view, cx).is_some());
        view.update(cx, |view, cx| view.open(other.0.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown(&view, cx), None);
    }
}
