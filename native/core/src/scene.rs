//! The objects on the canvas and which of them are selected.

use crate::geometry::{Point, Rect};

/// A session-local identity for one placement on the canvas. The payload refers
/// to whatever is placed, so several objects can show the same asset. A
/// [`Scene`] never reuses an ID, and IDs ascend in paint order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(usize);

#[derive(Debug)]
pub struct Object<T> {
    pub id: ObjectId,
    pub bounds: Rect,
    pub payload: T,
}

/// Objects in paint order, which is the order they were inserted.
///
/// Every query is a linear scan. `native/core/examples/baseline.rs` compares it
/// with a grid index; `docs/visual-manager/BENCHMARKS.md` records why it stays.
#[derive(Debug)]
pub struct Scene<T> {
    /// ID of `objects[0]`. Advances on `clear` so that IDs are never reused.
    first_id: usize,
    objects: Vec<Object<T>>,
}

impl<T> Default for Scene<T> {
    fn default() -> Self {
        Self {
            first_id: 0,
            objects: Vec::new(),
        }
    }
}

impl<T> Scene<T> {
    pub fn insert(&mut self, bounds: Rect, payload: T) -> ObjectId {
        debug_assert!(bounds.is_valid());
        let id = ObjectId(self.first_id + self.objects.len());
        self.objects.push(Object {
            id,
            bounds,
            payload,
        });
        id
    }

    pub fn get(&self, id: ObjectId) -> Option<&Object<T>> {
        self.objects.get(id.0.checked_sub(self.first_id)?)
    }

    /// Replaces an object's bounds unless the ID is stale or the bounds invalid.
    pub fn set_bounds(&mut self, id: ObjectId, bounds: Rect) {
        let index = id.0.checked_sub(self.first_id);
        if bounds.is_valid()
            && let Some(object) = index.and_then(|index| self.objects.get_mut(index))
        {
            object.bounds = bounds;
        }
    }

    /// All objects in paint order.
    pub fn objects(&self) -> &[Object<T>] {
        &self.objects
    }

    /// Removes every object. IDs issued earlier stay invalid.
    pub fn clear(&mut self) {
        self.first_id += self.objects.len();
        self.objects = Vec::new();
    }

    /// Objects that overlap an area of the world, in paint order.
    pub fn visible(&self, area: Rect) -> impl DoubleEndedIterator<Item = &Object<T>> {
        self.objects
            .iter()
            .filter(move |object| object.bounds.intersects(area))
    }

    /// The topmost object at a point.
    pub fn hit_test(&self, point: Point) -> Option<ObjectId> {
        self.objects
            .iter()
            .rev()
            .find(|object| object.bounds.contains(point))
            .map(|object| object.id)
    }

    /// The smallest rectangle around the given objects, ignoring stale IDs.
    pub fn bounds_of(&self, ids: impl IntoIterator<Item = ObjectId>) -> Option<Rect> {
        ids.into_iter()
            .filter_map(|id| Some(self.get(id)?.bounds))
            .reduce(Rect::union)
    }

    /// The smallest rectangle around everything.
    pub fn extent(&self) -> Option<Rect> {
        self.objects
            .iter()
            .map(|object| object.bounds)
            .reduce(Rect::union)
    }
}

/// A set of objects, kept in paint order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection(Vec<ObjectId>);

impl Selection {
    pub fn ids(&self) -> &[ObjectId] {
        &self.0
    }

    pub fn contains(&self, id: ObjectId) -> bool {
        self.0.binary_search(&id).is_ok()
    }

    pub fn toggle(&mut self, id: ObjectId) {
        match self.0.binary_search(&id) {
            Ok(index) => {
                self.0.remove(index);
            }
            Err(index) => self.0.insert(index, id),
        }
    }

    /// The objects in exactly one of the two selections.
    pub fn symmetric_difference(&self, other: &Self) -> Self {
        let (mut left, mut right) = (self.0.as_slice(), other.0.as_slice());
        let mut result = Vec::with_capacity(left.len() + right.len());
        while let ([a, rest_left @ ..], [b, rest_right @ ..]) = (left, right) {
            if a <= b {
                left = rest_left;
            }
            if b <= a {
                right = rest_right;
            }
            if a != b {
                result.push(*a.min(b));
            }
        }
        result.extend_from_slice(left);
        result.extend_from_slice(right);
        Self(result)
    }
}

impl FromIterator<ObjectId> for Selection {
    fn from_iter<I: IntoIterator<Item = ObjectId>>(ids: I) -> Self {
        let mut ids: Vec<_> = ids.into_iter().collect();
        if !ids.is_sorted() {
            ids.sort_unstable();
        }
        ids.dedup();
        Self(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn culling_excludes_touching_edges_and_hit_testing_prefers_the_top_object() {
        let mut scene = Scene::default();
        let back = scene.insert(Rect::new(0., 0., 20., 20.), "back");
        let front = scene.insert(Rect::new(10., 10., 20., 20.), "front");
        let edge = scene.insert(Rect::new(20., 0., 20., 20.), "edge");

        let area = Rect::new(0., 0., 20., 20.);
        let visible = |scene: &Scene<_>| scene.visible(area).map(|o| o.id).collect::<Vec<_>>();
        assert_eq!(scene.visible(Rect::new(12., 12., 0., 20.)).count(), 0);
        assert_eq!(visible(&scene), [back, front]);
        assert_eq!(scene.hit_test(Point { x: 15., y: 15. }), Some(front));

        scene.set_bounds(front, Rect::new(35., 10., 20., 20.));
        assert_eq!(scene.get(front).unwrap().payload, "front");
        assert_eq!(visible(&scene), [back]);
        assert_eq!(scene.hit_test(Point { x: 15., y: 15. }), Some(back));
        assert_eq!(scene.hit_test(Point { x: 20., y: 0. }), Some(edge));
        assert_eq!(scene.extent(), Some(Rect::new(0., 0., 55., 30.)));
        assert_eq!(
            scene.bounds_of([front, edge]),
            Some(Rect::new(20., 0., 35., 30.))
        );
    }

    #[test]
    fn clearing_never_reuses_an_object_id() {
        let mut scene = Scene::default();
        let bounds = Rect::new(0., 0., 10., 10.);
        let stale = scene.insert(bounds, "old");
        scene.clear();
        let current = scene.insert(bounds, "new");
        assert_ne!(stale, current);
        assert!(scene.get(stale).is_none());
        scene.set_bounds(stale, Rect::new(5., 0., 10., 10.));
        scene.set_bounds(current, Rect::new(f64::NAN, 0., 10., 10.));
        scene.set_bounds(current, Rect::new(0., 0., 0., 10.));
        assert_eq!(scene.get(current).unwrap().bounds, bounds);
        assert_eq!(scene.bounds_of([stale]), None);
    }

    #[test]
    fn selections_behave_as_ordered_sets() {
        let select = |ids: &[usize]| ids.iter().map(|&id| ObjectId(id)).collect::<Selection>();
        let mut selection = select(&[5, 1, 5, 3]);
        assert_eq!(selection, select(&[1, 3, 5]));
        assert_eq!(
            selection.symmetric_difference(&select(&[0, 3, 4, 9])),
            select(&[0, 1, 4, 5, 9])
        );
        assert_eq!(selection.symmetric_difference(&selection), select(&[]));
        selection.toggle(ObjectId(3));
        selection.toggle(ObjectId(2));
        assert_eq!(selection, select(&[1, 2, 5]));
        assert!(selection.contains(ObjectId(2)) && !selection.contains(ObjectId(3)));
    }
}
