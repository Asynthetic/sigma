//! The objects on the canvas and which of them are selected.

use crate::geometry::{Point, Rect};

/// A session-local identity for one placement on the canvas. The payload refers
/// to whatever is placed, so several objects can show the same asset. A
/// [`Scene`] never reuses an ID, and IDs ascend in order of insertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(usize);

impl ObjectId {
    /// Not higher than any other, for searching ordered collections.
    pub(crate) const FIRST: Self = Self(0);
}

#[derive(Debug)]
pub struct Object<T> {
    pub id: ObjectId,
    pub bounds: Rect,
    pub payload: T,
    /// Left out of what the user sees and can point at. See [`Scene::hide`].
    hidden: bool,
}

/// Objects in the order they were inserted, which is also how they are painted,
/// except that objects raised later come last.
///
/// Every query is a linear scan. `native/core/examples/baseline.rs` compares it
/// with a grid index; `docs/visual-manager/BENCHMARKS.md` records why it stays.
#[derive(Debug)]
pub struct Scene<T> {
    /// The lowest ID in use. Advances on `clear` so that IDs are never reused.
    first_id: usize,
    next_id: usize,
    /// Sorted by ID. Without removals, an object's index is its ID minus the first.
    objects: Vec<Object<T>>,
    /// Objects painted after all others, from back to front.
    raised: Vec<ObjectId>,
    /// Whether `objects[index]` is in `raised`. Empty while nothing is.
    is_raised: Vec<bool>,
}

impl<T> Default for Scene<T> {
    fn default() -> Self {
        Self {
            first_id: 0,
            next_id: 0,
            objects: Vec::new(),
            raised: Vec::new(),
            is_raised: Vec::new(),
        }
    }
}

impl<T> Scene<T> {
    pub fn insert(&mut self, bounds: Rect, payload: T) -> ObjectId {
        debug_assert!(bounds.is_valid());
        let id = ObjectId(self.next_id);
        self.next_id += 1;
        self.objects.push(Object {
            id,
            bounds,
            payload,
            hidden: false,
        });
        id
    }

    pub fn get(&self, id: ObjectId) -> Option<&Object<T>> {
        self.objects.get(self.index(id)?)
    }

    /// Position of an object in [`Scene::objects`].
    pub fn index(&self, id: ObjectId) -> Option<usize> {
        let index = id.0.checked_sub(self.first_id)?;
        if self
            .objects
            .get(index)
            .is_some_and(|object| object.id == id)
        {
            return Some(index);
        }
        // Each removed object moved the ones after it down by one place.
        let removed = self.next_id - self.first_id - self.objects.len();
        let end = index.min(self.objects.len());
        let start = index.saturating_sub(removed).min(end);
        let nearby = &self.objects[start..end];
        let found = nearby.binary_search_by_key(&id, |object| object.id).ok()?;
        Some(start + found)
    }

    pub fn payload_mut(&mut self, id: ObjectId) -> Option<&mut T> {
        let index = self.index(id)?;
        Some(&mut self.objects[index].payload)
    }

    /// Takes objects out. Those that were raised lose their place in the paint
    /// order, which [`Scene::raised`] tells beforehand.
    pub fn remove(&mut self, selection: &Selection) -> Vec<Object<T>> {
        let (removed, kept) = std::mem::take(&mut self.objects)
            .into_iter()
            .partition(|object| selection.contains(object.id));
        self.objects = kept;
        self.set_raised(self.raised.clone());
        removed
    }

    /// Puts removed objects back under their earlier IDs.
    pub fn put_back(&mut self, objects: Vec<Object<T>>) {
        debug_assert!(
            objects
                .iter()
                .all(|object| object.id.0 < self.next_id && self.index(object.id).is_none())
        );
        self.objects.extend(objects);
        self.objects.sort_by_key(|object| object.id);
        self.set_raised(self.raised.clone());
    }

    /// Replaces an object's bounds unless the ID is stale or the bounds invalid.
    pub fn set_bounds(&mut self, id: ObjectId, bounds: Rect) {
        if bounds.is_valid()
            && let Some(index) = self.index(id)
        {
            self.objects[index].bounds = bounds;
        }
    }

    /// All objects in the order they were inserted, also hidden ones.
    pub fn objects(&self) -> &[Object<T>] {
        &self.objects
    }

    /// Hides the objects that this names and shows all others. A hidden object
    /// keeps its ID, bounds and place in the paint order, but no query finds it.
    /// Has to be called again when objects were added or put back.
    pub fn hide(&mut self, is_hidden: impl Fn(&Object<T>) -> bool) {
        for object in &mut self.objects {
            object.hidden = is_hidden(object);
        }
    }

    /// The objects that are not hidden, in the order they were inserted.
    pub fn shown(&self) -> impl Iterator<Item = &Object<T>> {
        self.objects.iter().filter(|object| !object.hidden)
    }

    /// Whether an object exists and is not hidden.
    pub fn is_shown(&self, id: ObjectId) -> bool {
        self.get(id).is_some_and(|object| !object.hidden)
    }

    /// Removes every object. IDs issued earlier stay invalid.
    pub fn clear(&mut self) {
        self.first_id = self.next_id;
        self.objects = Vec::new();
        self.set_raised(Vec::new());
    }

    /// An empty scene for later, which shares no ID with this one unless this one
    /// grows by billions of objects until then.
    pub fn successor(&self) -> Self {
        let first = self.next_id + (1 << 32);
        Self {
            first_id: first,
            next_id: first,
            ..Self::default()
        }
    }

    /// Paints the selected objects in front of all others, in their current order.
    pub fn raise(&mut self, selection: &Selection) {
        let raised = self.raised.iter().copied();
        let (moving, mut order): (Vec<_>, Vec<_>) = raised.partition(|&id| selection.contains(id));
        let first = selection.ids().iter().copied();
        order.extend(first.filter(|&id| !self.is_raised(id)));
        order.extend(moving);
        self.set_raised(order);
    }

    /// The objects painted last, from back to front.
    pub fn raised(&self) -> &[ObjectId] {
        &self.raised
    }

    /// Restores an earlier value of [`Scene::raised`].
    pub fn set_raised(&mut self, mut order: Vec<ObjectId>) {
        self.is_raised.clear();
        if !order.is_empty() {
            self.is_raised.resize(self.objects.len(), false);
        }
        order.retain(|&id| {
            let index = self.index(id);
            index.is_some_and(|index| !std::mem::replace(&mut self.is_raised[index], true))
        });
        self.raised = order;
    }

    fn is_raised(&self, id: ObjectId) -> bool {
        self.index(id)
            .and_then(|index| self.is_raised.get(index))
            .is_some_and(|&raised| raised)
    }

    /// All objects from back to front, also hidden ones.
    pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = &Object<T>> {
        let rest = self.objects.iter();
        rest.filter(|object| self.raised.is_empty() || !self.is_raised(object.id))
            .chain(self.raised.iter().filter_map(|&id| self.get(id)))
    }

    /// Objects that overlap an area of the world, in paint order.
    pub fn visible(&self, area: Rect) -> impl DoubleEndedIterator<Item = &Object<T>> {
        self.occupying(area).filter(|object| !object.hidden)
    }

    /// Like [`Scene::visible`], but with hidden objects. Whatever looks for a free
    /// place has to ask this, because hidden objects return to theirs.
    pub fn occupying(&self, area: Rect) -> impl DoubleEndedIterator<Item = &Object<T>> {
        self.paint_order()
            .filter(move |object| object.bounds.intersects(area))
    }

    /// The topmost object at a point.
    pub fn hit_test(&self, point: Point) -> Option<ObjectId> {
        self.paint_order()
            .rev()
            .find(|object| !object.hidden && object.bounds.contains(point))
            .map(|object| object.id)
    }

    /// The smallest rectangle around the given objects, ignoring stale IDs.
    pub fn bounds_of(&self, ids: impl IntoIterator<Item = ObjectId>) -> Option<Rect> {
        ids.into_iter()
            .filter_map(|id| Some(self.get(id)?.bounds))
            .reduce(Rect::union)
    }

    /// The smallest rectangle around everything that is not hidden.
    pub fn extent(&self) -> Option<Rect> {
        self.shown().map(|object| object.bounds).reduce(Rect::union)
    }

    /// The smallest rectangle around everything, also hidden objects.
    pub fn full_extent(&self) -> Option<Rect> {
        self.objects
            .iter()
            .map(|object| object.bounds)
            .reduce(Rect::union)
    }
}

/// A set of objects, kept in order of insertion.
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
    fn raised_objects_are_painted_and_hit_last_first() {
        let mut scene = Scene::default();
        let area = Rect::new(0., 0., 10., 10.);
        let [a, b, c, d] = [(); 4].map(|()| scene.insert(area, ()));
        let select = |ids: &[ObjectId]| ids.iter().copied().collect::<Selection>();
        let order = |scene: &Scene<_>| scene.visible(area).map(|o| o.id).collect::<Vec<_>>();
        scene.raise(&select(&[a]));
        assert_eq!(order(&scene), [b, c, d, a]);
        let before = scene.raised().to_vec();
        scene.raise(&select(&[a, c]));
        assert_eq!(order(&scene), [b, d, c, a]);
        assert_eq!(scene.hit_test(Point { x: 5., y: 5. }), Some(a));
        // Later arrivals go behind what was raised.
        let e = scene.insert(area, ());
        assert_eq!(order(&scene), [b, d, e, c, a]);
        scene.set_raised(before);
        assert_eq!(order(&scene), [b, c, d, e, a]);
        scene.clear();
        assert!(scene.raised().is_empty());
    }

    #[test]
    fn removed_objects_can_be_put_back_where_they_were() {
        let area = Rect::new(0., 0., 10., 10.);
        // Every subset of six objects, so that each index shift occurs.
        for subset in 0..64_usize {
            let mut scene = Scene::default();
            scene.insert(area, 99);
            scene.clear();
            let ids: Vec<_> = (0..6).map(|index| scene.insert(area, index)).collect();
            let select = |ids: &[ObjectId]| ids.iter().copied().collect::<Selection>();
            scene.raise(&select(&[ids[1], ids[4]]));
            let raised = scene.raised().to_vec();
            let order = |scene: &Scene<_>| scene.paint_order().map(|o| o.id).collect::<Vec<_>>();
            let before = order(&scene);

            let chosen: Vec<_> = (0..6).filter(|bit| subset >> bit & 1 == 1).collect();
            let gone = select(&chosen.iter().map(|&index| ids[index]).collect::<Vec<_>>());
            let removed = scene.remove(&gone);
            assert_eq!(removed.len(), chosen.len());
            for (index, &id) in ids.iter().enumerate() {
                let found = scene.get(id).map(|object| object.payload);
                assert_eq!(found, (!gone.contains(id)).then_some(index), "{subset:b}");
            }
            let left: Vec<_> = before
                .iter()
                .filter(|id| !gone.contains(**id))
                .copied()
                .collect();
            assert_eq!(order(&scene), left);

            let later = scene.insert(area, 6);
            scene.put_back(removed);
            scene.set_raised(raised);
            for (index, &id) in ids.iter().chain([&later]).enumerate() {
                assert_eq!(scene.get(id).map(|object| object.payload), Some(index));
            }
            let mut expected = before;
            expected.insert(4, later);
            assert_eq!(order(&scene), expected);
        }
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
