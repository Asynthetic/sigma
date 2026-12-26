//! Two pictures next to each other, out of a set of candidates.
//!
//! This is a way to look at a workspace and not a part of it: nothing here is saved
//! or moves an object. Each side keeps its own zoom and place. While the sides are
//! linked, what changes one of them also changes the other, so that the same part
//! of two similar pictures stays in view.

use std::collections::HashSet;

use crate::{
    geometry::{Point, Rect, Size},
    scene::ObjectId,
};

/// Between the two sides, in points.
const GAP: f64 = 2.0;
/// Relative to a picture that just fits.
const MAX_ZOOM: f64 = 64.0;

/// Which part of a picture is in view.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    /// 1 if the whole picture just fits.
    zoom: f64,
    /// The place in the middle of the side, from 0 to 1 along both sides of the
    /// picture. So it means the same in pictures of different sizes.
    center: Point,
}

const WHOLE: Look = Look {
    zoom: 1.0,
    center: Point { x: 0.5, y: 0.5 },
};

/// A side of the window and the size of the picture in it, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pane {
    pub area: Rect,
    pub pixels: (u32, u32),
}

impl Pane {
    /// Size of the whole picture when it just fits.
    fn fitted(&self) -> Size {
        let side = |pixels: u32| f64::from(pixels.max(1));
        let (width, height) = (side(self.pixels.0), side(self.pixels.1));
        let scale = f64::min(self.area.width / width, self.area.height / height);
        Size {
            width: width * scale,
            height: height * scale,
        }
    }

    /// Keeps a picture in the middle where it fits, and else its edges outside.
    fn limit(&self, look: Look) -> Look {
        let zoom = look.zoom.clamp(1.0, MAX_ZOOM);
        let Size { width, height } = self.fitted();
        let limit = |center: f64, picture: f64, area: f64| {
            let half = area / (picture * zoom) / 2.0;
            match half < 0.5 {
                true => center.clamp(half, 1.0 - half),
                false => 0.5,
            }
        };
        Look {
            zoom,
            center: Point {
                x: limit(look.center.x, width, self.area.width),
                y: limit(look.center.y, height, self.area.height),
            },
        }
    }

    /// Where the picture goes, which can be far beyond the side.
    fn place(&self, look: Look) -> Rect {
        let Look { zoom, center } = self.limit(look);
        let fitted = self.fitted();
        let (width, height) = (fitted.width * zoom, fitted.height * zoom);
        let area = self.area;
        Rect::new(
            area.origin.x + area.width / 2.0 - center.x * width,
            area.origin.y + area.height / 2.0 - center.y * height,
            width,
            height,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    candidates: Vec<ObjectId>,
    /// Positions of what the sides show. Never the same twice.
    shown: [usize; 2],
    active: usize,
    looks: [Look; 2],
    linked: bool,
}

impl Comparison {
    /// Begins with the first two. Nothing if there is nothing to compare.
    pub fn new(candidates: Vec<ObjectId>) -> Option<Self> {
        (candidates.len() > 1).then_some(Self {
            candidates,
            shown: [0, 1],
            active: 0,
            looks: [WHOLE; 2],
            linked: true,
        })
    }

    /// The left and the right half of a window.
    pub fn areas(viewport: Size) -> [Rect; 2] {
        let width = ((viewport.width - GAP) / 2.0).max(1.0);
        let area = |x| Rect::new(x, 0.0, width, viewport.height.max(1.0));
        [area(0.0), area(width + GAP)]
    }

    pub fn candidates(&self) -> &[ObjectId] {
        &self.candidates
    }

    pub fn shown(&self) -> [ObjectId; 2] {
        self.shown.map(|index| self.candidates[index])
    }

    /// Position of what a side shows among the candidates, from 0.
    pub fn position(&self, side: usize) -> usize {
        self.shown[side]
    }

    /// The side that commands act on, 0 or 1.
    pub fn active(&self) -> usize {
        self.active
    }

    pub fn activate(&mut self, side: usize) {
        self.active = side.min(1);
    }

    pub fn is_linked(&self) -> bool {
        self.linked
    }

    /// Linking takes over the view of the active side.
    pub fn link(&mut self, linked: bool) {
        self.linked = linked;
        if linked {
            self.looks = [self.looks[self.active]; 2];
        }
    }

    /// Shows the next candidate on the active side, or the one before, and leaves
    /// out the one on the other side. Returns whether there is another.
    pub fn step(&mut self, forward: bool) -> bool {
        let count = self.candidates.len();
        if count < 3 {
            return false;
        }
        let other = self.shown[1 - self.active];
        let next = |index: usize| match forward {
            true => (index + 1) % count,
            false => (index + count - 1) % count,
        };
        let mut index = next(self.shown[self.active]);
        if index == other {
            index = next(index);
        }
        self.shown[self.active] = index;
        true
    }

    /// Takes over the candidates that there are now. What is shown stays if it is
    /// among them, and those that follow take the place of what is gone. Returns
    /// false if too few remain.
    pub fn follow(&mut self, now: &[ObjectId]) -> bool {
        if self.candidates == now {
            return true;
        }
        let count = now.len();
        if count < 2 {
            return false;
        }
        let there: HashSet<_> = now.iter().copied().collect();
        let place = |index: usize| {
            let kept = now.iter().position(|&id| id == self.candidates[index]);
            let before = self.candidates[..index].iter();
            let next = before.filter(|id| there.contains(id)).count() % count;
            (kept.unwrap_or(next), kept.is_some())
        };
        let [(left, left_kept), (right, _)] = self.shown.map(place);
        self.shown = match (left == right, left_kept) {
            (false, _) => [left, right],
            (true, true) => [left, (right + 1) % count],
            (true, false) => [(left + 1) % count, right],
        };
        self.candidates = now.to_vec();
        true
    }

    /// Where the picture of a side goes.
    pub fn place(&self, side: usize, pane: Pane) -> Rect {
        pane.place(self.looks[side])
    }

    fn look(&mut self, side: usize, pane: Pane, look: Look) {
        let (before, now) = (pane.limit(self.looks[side]), pane.limit(look));
        self.looks[side] = now;
        if self.linked {
            // The other one moves as far. In a picture of another shape, the middle
            // can be somewhere else, because the edges are.
            let other = &mut self.looks[1 - side];
            other.zoom = now.zoom;
            let moved = |at: f64, from: f64, to: f64| (at + to - from).clamp(0.0, 1.0);
            other.center = Point {
                x: moved(other.center.x, before.center.x, now.center.x),
                y: moved(other.center.y, before.center.y, now.center.y),
            };
        }
    }

    /// Moves the picture of a side by a distance in points.
    pub fn pan(&mut self, side: usize, pane: Pane, by: Point) {
        if !by.is_finite() {
            return;
        }
        let (place, look) = (self.place(side, pane), pane.limit(self.looks[side]));
        let center = Point {
            x: look.center.x - by.x / place.width,
            y: look.center.y - by.y / place.height,
        };
        self.look(side, pane, Look { center, ..look });
    }

    /// Magnifies the picture of a side, and keeps what is at `at` there.
    pub fn zoom_at(&mut self, side: usize, pane: Pane, at: Point, factor: f64) {
        if !at.is_finite() || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let (place, look) = (self.place(side, pane), pane.limit(self.looks[side]));
        let zoom = (look.zoom * factor).clamp(1.0, MAX_ZOOM);
        let factor = zoom / look.zoom;
        // The place in the picture under the pointer, and its way from the middle.
        let shift = |at: f64, start: f64, length: f64, middle: f64| {
            (at - start) / length - (at - middle) / (length * factor)
        };
        let area = pane.area;
        let (middle_x, middle_y) = (
            area.origin.x + area.width / 2.0,
            area.origin.y + area.height / 2.0,
        );
        let center = Point {
            x: shift(at.x, place.origin.x, place.width, middle_x),
            y: shift(at.y, place.origin.y, place.height, middle_y),
        };
        self.look(side, pane, Look { zoom, center });
    }

    /// Shows whole pictures again.
    pub fn fit(&mut self, side: usize, pane: Pane) {
        self.look(side, pane, WHOLE);
        if self.linked {
            self.looks = [WHOLE; 2];
        }
    }

    /// Shows each pixel of the picture as one on screen. `scale` is the number of
    /// those per point. A picture that is smaller than its side stays fitted.
    pub fn actual_size(&mut self, side: usize, pane: Pane, scale: f64) {
        let zoom = f64::from(pane.pixels.0) / (pane.fitted().width * scale);
        let look = self.looks[side];
        self.look(side, pane, Look { zoom, ..look });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Scene;

    fn ids(count: usize) -> Vec<ObjectId> {
        let mut scene = Scene::default();
        (0..count)
            .map(|_| scene.insert(Rect::new(0.0, 0.0, 1.0, 1.0), ()))
            .collect()
    }

    fn panes(left: (u32, u32), right: (u32, u32)) -> [Pane; 2] {
        let [a, b] = Comparison::areas(Size {
            width: 1002.0,
            height: 400.0,
        });
        [
            Pane {
                area: a,
                pixels: left,
            },
            Pane {
                area: b,
                pixels: right,
            },
        ]
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn both_sides_show_whole_pictures_without_distortion() {
        let compared = Comparison::new(ids(2)).unwrap();
        let [left, right] = panes((3000, 2000), (2000, 3000));
        let place = compared.place(0, left);
        assert_eq!((place.origin.x, place.width), (0.0, 500.0));
        assert!(close(place.origin.y, 100.0 / 3.0) && close(place.height, 1000.0 / 3.0));
        let place = compared.place(1, right);
        assert_eq!(place.height, 400.0);
        assert!(close(place.width / place.height, 2.0 / 3.0));
        assert!(close(place.origin.x + place.width / 2.0, 502.0 + 250.0));
        assert!(Comparison::new(ids(1)).is_none());
    }

    #[test]
    fn linked_sides_show_the_same_part_and_others_their_own() {
        let mut compared = Comparison::new(ids(2)).unwrap();
        let panes = panes((6000, 4000), (1500, 1000));
        let at = Point { x: 100.0, y: 80.0 };
        let part = |compared: &Comparison, side: usize, at: Point| {
            let place = compared.place(side, panes[side]);
            let x = (at.x - place.origin.x) / place.width;
            (x, (at.y - place.origin.y) / place.height)
        };
        let before = part(&compared, 0, at);
        compared.zoom_at(0, panes[0], at, 4.0);
        let after = part(&compared, 0, at);
        assert!(close(before.0, after.0) && close(before.1, after.1));
        let other = Point {
            x: at.x + 502.0,
            ..at
        };
        let there = part(&compared, 1, other);
        assert!(close(there.0, after.0) && close(there.1, after.1));

        compared.pan(1, panes[1], Point { x: -40.0, y: 30.0 });
        let (a, b) = (part(&compared, 0, at), part(&compared, 1, other));
        assert!(close(a.0, b.0) && close(a.1, b.1) && a.0 > after.0);

        compared.link(false);
        let left = compared.place(0, panes[0]);
        compared.zoom_at(1, panes[1], other, 2.0);
        assert_eq!(compared.place(0, panes[0]), left);
        compared.activate(1);
        compared.link(true);
        assert!(
            compared.place(0, panes[0]).width > left.width,
            "as the active one"
        );
    }

    #[test]
    fn linked_pictures_of_other_shapes_never_jump() {
        let mut compared = Comparison::new(ids(2)).unwrap();
        let panes = panes((2000, 3000), (3000, 2000));
        let top = Point { x: 250.0, y: 1.0 };
        compared.zoom_at(0, panes[0], top, 2.0);
        let before = compared.place(0, panes[0]);
        compared.pan(1, panes[1], Point { x: 0.0, y: -1.0 });
        let after = compared.place(0, panes[0]);
        let moved = (after.origin.y - before.origin.y).abs();
        assert!(moved < 3.0, "{moved}");
    }

    #[test]
    fn a_picture_never_leaves_its_side_and_never_gets_smaller_than_it() {
        let mut compared = Comparison::new(ids(2)).unwrap();
        let [pane, _] = panes((3000, 2000), (3000, 2000));
        let whole = compared.place(0, pane);
        compared.zoom_at(0, pane, Point { x: 1.0, y: 1.0 }, 0.01);
        compared.pan(0, pane, Point { x: 900.0, y: 900.0 });
        assert_eq!(compared.place(0, pane), whole);
        for far in [-1e9, 1e9, f64::NAN, f64::INFINITY] {
            compared.zoom_at(0, pane, Point { x: 250.0, y: 200.0 }, 3.0);
            compared.pan(0, pane, Point { x: far, y: far });
            compared.zoom_at(0, pane, Point { x: far, y: 0.0 }, 1.5);
            compared.zoom_at(0, pane, Point { x: 0.0, y: 0.0 }, far);
            let place = compared.place(0, pane);
            assert!(
                place.origin.x <= 1e-6 && place.right() >= 500.0 - 1e-6,
                "{place:?}"
            );
            assert!(
                place.origin.y <= 1e-6 && place.bottom() >= 400.0 - 1e-6,
                "{place:?}"
            );
        }
        // One pixel for each on a Retina display.
        compared.actual_size(0, pane, 2.0);
        assert!(close(compared.place(0, pane).width, 1500.0));
        compared.fit(0, pane);
        assert_eq!(compared.place(0, pane), whole);
        let [small, _] = panes((100, 80), (1, 1));
        compared.actual_size(0, small, 2.0);
        assert_eq!(compared.place(0, small).height, 400.0);
        let nothing = Pane {
            pixels: (0, 0),
            ..pane
        };
        assert!(compared.place(0, nothing).width > 0.0);
    }

    #[test]
    fn stepping_visits_every_other_candidate_and_never_the_same_twice() {
        let all = ids(4);
        let mut compared = Comparison::new(all.clone()).unwrap();
        compared.activate(1);
        let mut seen = vec![compared.shown()[1]];
        for _ in 0..2 {
            assert!(compared.step(true));
            assert_eq!(compared.shown()[0], all[0]);
            seen.push(compared.shown()[1]);
        }
        assert_eq!(seen, all[1..]);
        compared.step(true);
        assert_eq!(compared.shown()[1], all[1], "around");
        compared.step(false);
        assert_eq!(compared.shown()[1], all[3]);
        let mut pair = Comparison::new(ids(2)).unwrap();
        assert!(!pair.step(true));
    }

    #[test]
    fn candidates_that_vanish_leave_two_different_ones() {
        let all = ids(4);
        for left in 0..4 {
            for right in (0..4).filter(|&right| right != left) {
                for gone in 0_usize..16 {
                    let mut compared = Comparison::new(all.clone()).unwrap();
                    compared.shown = [left, right];
                    let is_there = |id| {
                        let index = all.iter().position(|&other| other == id).unwrap();
                        gone & (1 << index) == 0
                    };
                    let before = compared.shown();
                    let remain = all.iter().filter(|&&id| is_there(id)).count();
                    let now: Vec<_> = all.iter().copied().filter(|&id| is_there(id)).collect();
                    assert_eq!(compared.follow(&now), remain > 1);
                    if remain < 2 {
                        continue;
                    }
                    let now = compared.shown();
                    assert_ne!(now[0], now[1]);
                    assert!(now.iter().all(|&id| is_there(id)));
                    for side in 0..2 {
                        if is_there(before[side]) {
                            assert_eq!(now[side], before[side], "{left} {right} {gone:b}");
                        }
                    }
                    assert!(compared.follow(&all), "they are back");
                    assert_eq!(compared.shown(), now);
                }
            }
        }
    }
}
