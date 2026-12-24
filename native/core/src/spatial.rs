#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn intersects(self, other: Self) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && other.width > 0.0
            && other.height > 0.0
            && self.origin.x < other.origin.x + other.width
            && other.origin.x < self.origin.x + self.width
            && self.origin.y < other.origin.y + other.height
            && other.origin.y < self.origin.y + self.height
    }

    pub fn contains(self, point: Point) -> bool {
        point.x >= self.origin.x
            && point.x < self.origin.x + self.width
            && point.y >= self.origin.y
            && point.y < self.origin.y + self.height
    }
}

#[derive(Debug)]
pub struct Camera {
    offset: Point,
    zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            offset: Point::default(),
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn pan(&mut self, delta: Point) {
        self.offset.x += delta.x;
        self.offset.y += delta.y;
    }

    pub fn zoom_at(&mut self, anchor: Point, factor: f32) {
        let world = self.to_world(anchor);
        self.zoom = (self.zoom * factor).clamp(0.2, 4.0);
        self.offset = Point {
            x: anchor.x - world.x * self.zoom,
            y: anchor.y - world.y * self.zoom,
        };
    }

    pub fn to_world(&self, screen: Point) -> Point {
        Point {
            x: (screen.x - self.offset.x) / self.zoom,
            y: (screen.y - self.offset.y) / self.zoom,
        }
    }

    pub fn project(&self, world: Rect) -> Rect {
        Rect {
            origin: Point {
                x: world.origin.x * self.zoom + self.offset.x,
                y: world.origin.y * self.zoom + self.offset.y,
            },
            width: world.width * self.zoom,
            height: world.height * self.zoom,
        }
    }

    pub fn world_viewport(&self, screen: Rect) -> Rect {
        Rect {
            origin: self.to_world(screen.origin),
            width: screen.width / self.zoom,
            height: screen.height / self.zoom,
        }
    }
}

/// A session-local identity for one placement on the canvas. The payload refers
/// to whatever is placed, so several objects can show the same asset. A
/// [`Scene`] never reuses an ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectId(usize);

#[derive(Debug)]
pub struct Object<T> {
    pub id: ObjectId,
    pub bounds: Rect,
    pub payload: T,
}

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

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Removes every object. IDs issued earlier stay invalid.
    pub fn clear(&mut self) {
        self.first_id += self.objects.len();
        self.objects = Vec::new();
    }

    pub fn translate(&mut self, id: ObjectId, delta: Point) {
        let index = id.0.checked_sub(self.first_id);
        if let Some(object) = index.and_then(|index| self.objects.get_mut(index)) {
            object.bounds.origin.x += delta.x;
            object.bounds.origin.y += delta.y;
        }
    }

    /// Linear reference query in paint order. An index must preserve these results.
    pub fn visible(&self, viewport: Rect) -> impl Iterator<Item = &Object<T>> {
        self.objects
            .iter()
            .filter(move |object| object.bounds.intersects(viewport))
    }

    pub fn hit_test(&self, point: Point) -> Option<ObjectId> {
        self.objects
            .iter()
            .rev()
            .find(|object| object.bounds.contains(point))
            .map(|object| object.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            origin: Point { x, y },
            width,
            height,
        }
    }

    #[test]
    fn zoom_preserves_the_world_point_under_the_pointer_even_when_clamped() {
        let mut camera = Camera::default();
        camera.pan(Point { x: 30., y: -12. });
        let pointer = Point { x: 90., y: 100. };
        let world = camera.to_world(pointer);
        camera.zoom_at(pointer, 100.);
        assert_eq!(camera.zoom(), 4.0);
        assert_eq!(camera.to_world(pointer), world);
        let bounds = rect(20., 30., 100., 200.);
        assert_eq!(camera.world_viewport(camera.project(bounds)), bounds);
    }

    #[test]
    fn culling_excludes_touching_edges_and_hit_testing_prefers_the_top_object() {
        let mut scene = Scene::default();
        let back = scene.insert(rect(0., 0., 20., 20.), "back");
        let front = scene.insert(rect(10., 10., 20., 20.), "front");
        let edge = scene.insert(rect(20., 0., 20., 20.), "edge");

        let viewport = rect(0., 0., 20., 20.);
        assert_eq!(scene.visible(rect(12., 12., 0., 20.)).count(), 0);
        assert_eq!(
            scene
                .visible(viewport)
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            [back, front]
        );
        assert_eq!(scene.hit_test(Point { x: 15., y: 15. }), Some(front));

        scene.translate(front, Point { x: 25., y: 0. });
        assert_eq!(scene.get(front).unwrap().payload, "front");
        assert_eq!(scene.visible(viewport).count(), 1);
        assert_eq!(scene.hit_test(Point { x: 15., y: 15. }), Some(back));
        assert_eq!(scene.hit_test(Point { x: 20., y: 0. }), Some(edge));
    }

    #[test]
    fn clearing_never_reuses_an_object_id() {
        let mut scene = Scene::default();
        let stale = scene.insert(rect(0., 0., 10., 10.), "old");
        scene.clear();
        let current = scene.insert(rect(0., 0., 10., 10.), "new");
        assert_ne!(stale, current);
        assert!(scene.get(stale).is_none());
        scene.translate(stale, Point { x: 5., y: 0. });
        assert_eq!(scene.get(current).unwrap().bounds, rect(0., 0., 10., 10.));
    }
}
