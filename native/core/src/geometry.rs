//! World and screen geometry, and the camera that converts between them.
//!
//! - World coordinates place objects. They do not depend on the window.
//! - Screen coordinates are logical pixels from the canvas's top-left corner.
//! - Backing pixels are screen coordinates times the display's scale factor.
//!   Only drawing code and the choice of image resolution need them.
//!
//! [`Camera`] is the only conversion between world and screen. Everything is
//! `f64`: an anchored zoom solves for an offset far from the origin, where `f32`
//! visibly loses the point under the pointer.

pub const MIN_ZOOM: f64 = 1.0 / 512.0;
pub const MAX_ZOOM: f64 = 16.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// How far something is turned clockwise. Only right angles, so its bounds stay
/// upright and no pixel has to be made up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Turn {
    #[default]
    None,
    Right,
    Half,
    Left,
}

impl Turn {
    pub const ALL: [Self; 4] = [Self::None, Self::Right, Self::Half, Self::Left];

    pub fn degrees(self) -> u16 {
        self as u16 * 90
    }

    pub fn from_degrees(degrees: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|turn| turn.degrees() == degrees)
    }

    /// Both turns, one after the other.
    pub fn and(self, other: Self) -> Self {
        Self::ALL[(self as usize + other as usize) % 4]
    }

    /// What still has to be turned after `self` to get to `other`.
    pub fn until(self, other: Self) -> Self {
        Self::ALL[(4 + other as usize - self as usize) % 4]
    }

    /// Whether width and height trade places.
    pub fn is_sideways(self) -> bool {
        matches!(self, Self::Right | Self::Left)
    }

    /// The width and height of something of this size once it is turned.
    pub fn sides<N>(self, (width, height): (N, N)) -> (N, N) {
        match self.is_sideways() {
            true => (height, width),
            false => (width, height),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            origin: Point { x, y },
            width,
            height,
        }
    }

    /// The rectangle spanned by two opposite corners, in any order.
    pub fn between(a: Point, b: Point) -> Self {
        Self::new(
            a.x.min(b.x),
            a.y.min(b.y),
            (a.x - b.x).abs(),
            (a.y - b.y).abs(),
        )
    }

    pub fn right(self) -> f64 {
        self.origin.x + self.width
    }

    pub fn bottom(self) -> f64 {
        self.origin.y + self.height
    }

    pub fn middle(self) -> Point {
        Point {
            x: self.origin.x + self.width / 2.0,
            y: self.origin.y + self.height / 2.0,
        }
    }

    /// Finite, with a positive area.
    pub fn is_valid(self) -> bool {
        self.origin.is_finite()
            && self.right().is_finite()
            && self.bottom().is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    /// Whether the interiors overlap. Touching edges do not.
    pub fn intersects(self, other: Self) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && other.width > 0.0
            && other.height > 0.0
            && self.origin.x < other.right()
            && other.origin.x < self.right()
            && self.origin.y < other.bottom()
            && other.origin.y < self.bottom()
    }

    pub fn contains(self, point: Point) -> bool {
        point.x >= self.origin.x
            && point.x < self.right()
            && point.y >= self.origin.y
            && point.y < self.bottom()
    }

    pub fn union(self, other: Self) -> Self {
        let (x, y) = (
            self.origin.x.min(other.origin.x),
            self.origin.y.min(other.origin.y),
        );
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    pub fn translated(self, delta: Point) -> Self {
        Self::new(
            self.origin.x + delta.x,
            self.origin.y + delta.y,
            self.width,
            self.height,
        )
    }

    /// Scales the rectangle and its distance from `anchor` by `factor`.
    pub fn scaled_about(self, anchor: Point, factor: f64) -> Self {
        Self::new(
            anchor.x + (self.origin.x - anchor.x) * factor,
            anchor.y + (self.origin.y - anchor.y) * factor,
            self.width * factor,
            self.height * factor,
        )
    }

    /// Turned about its middle.
    pub fn turned(self, turn: Turn) -> Self {
        let (width, height) = turn.sides((self.width, self.height));
        Self::new(
            self.origin.x + (self.width - width) / 2.0,
            self.origin.y + (self.height - height) / 2.0,
            width,
            height,
        )
    }

    /// The largest centered rectangle with this width-to-height ratio that fits
    /// inside. Returns `self` unless the ratio is finite and positive.
    pub fn fit_aspect(self, aspect: f64) -> Self {
        if !(aspect.is_finite() && aspect > 0.0) {
            return self;
        }
        let longest = self.width.max(self.height);
        let (width, height) = (longest * aspect.min(1.0), longest / aspect.max(1.0));
        let fitted = Self::new(
            self.origin.x + (self.width - width) / 2.0,
            self.origin.y + (self.height - height) / 2.0,
            width,
            height,
        );
        if fitted.is_valid() { fitted } else { self }
    }
}

/// `screen = world * zoom + offset`, equally on both axes. No operation can
/// leave the offset or zoom non-finite; one that would is ignored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    offset: Point,
    zoom: f64,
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
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// Moves the contents by a distance in screen coordinates.
    pub fn pan(&mut self, delta: Point) {
        self.set(
            Point {
                x: self.offset.x + delta.x,
                y: self.offset.y + delta.y,
            },
            self.zoom,
        );
    }

    /// Moves the contents so that a world point appears at a screen point.
    pub fn hold(&mut self, world: Point, screen: Point) {
        self.zoom_to(world, screen, self.zoom);
    }

    /// Multiplies the zoom, keeping the world point under `anchor` in place.
    pub fn zoom_at(&mut self, anchor: Point, factor: f64) {
        self.set_zoom_at(anchor, self.zoom * factor);
    }

    /// Sets the zoom within its limits, keeping the point under `anchor` in place.
    pub fn set_zoom_at(&mut self, anchor: Point, zoom: f64) {
        self.zoom_to(self.to_world(anchor), anchor, zoom);
    }

    /// Centers `bounds` with a margin in screen coordinates on every side, as
    /// large as fits but no larger than `max_zoom`.
    pub fn fit(&mut self, bounds: Rect, viewport: Size, margin: f64, max_zoom: f64) {
        if !bounds.is_valid() {
            return;
        }
        let available = |length: f64| (length - 2.0 * margin).max(1.0);
        let zoom = (available(viewport.width) / bounds.width)
            .min(available(viewport.height) / bounds.height)
            .min(max_zoom);
        let world = Point {
            x: bounds.origin.x + bounds.width / 2.0,
            y: bounds.origin.y + bounds.height / 2.0,
        };
        let screen = Point {
            x: viewport.width / 2.0,
            y: viewport.height / 2.0,
        };
        self.zoom_to(world, screen, zoom);
    }

    pub fn to_world(&self, screen: Point) -> Point {
        Point {
            x: (screen.x - self.offset.x) / self.zoom,
            y: (screen.y - self.offset.y) / self.zoom,
        }
    }

    pub fn to_screen(&self, world: Point) -> Point {
        Point {
            x: world.x * self.zoom + self.offset.x,
            y: world.y * self.zoom + self.offset.y,
        }
    }

    pub fn project(&self, world: Rect) -> Rect {
        Rect {
            origin: self.to_screen(world.origin),
            width: world.width * self.zoom,
            height: world.height * self.zoom,
        }
    }

    /// The part of the world that a canvas of this size shows.
    pub fn visible_world(&self, viewport: Size) -> Rect {
        Rect {
            origin: self.to_world(Point::default()),
            width: viewport.width / self.zoom,
            height: viewport.height / self.zoom,
        }
    }

    fn zoom_to(&mut self, world: Point, screen: Point, zoom: f64) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.set(
            Point {
                x: screen.x - world.x * zoom,
                y: screen.y - world.y * zoom,
            },
            zoom,
        );
    }

    fn set(&mut self, offset: Point, zoom: f64) {
        if offset.is_finite() && zoom.is_finite() {
            *self = Self { offset, zoom };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_near(a: Point, b: Point, tolerance: f64) {
        assert!(
            (a.x - b.x).abs() <= tolerance && (a.y - b.y).abs() <= tolerance,
            "{a:?} is not {b:?}"
        );
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_even_at_the_limits() {
        let mut camera = Camera::default();
        camera.pan(Point { x: 30., y: -12. });
        let pointer = Point { x: 90., y: 100. };
        let world = camera.to_world(pointer);
        for (factor, zoom) in [(1e9, MAX_ZOOM), (1e-9, MIN_ZOOM), (1.0, MIN_ZOOM)] {
            camera.zoom_at(pointer, factor);
            assert_eq!(camera.zoom(), zoom);
            assert_near(camera.to_world(pointer), world, 1e-9);
        }
    }

    #[test]
    fn long_zoom_sessions_far_from_the_origin_do_not_drift() {
        let mut camera = Camera::default();
        camera.pan(Point { x: -4e6, y: 3e6 });
        let pointer = Point {
            x: 611.5,
            y: 283.25,
        };
        let world = camera.to_world(pointer);
        for step in 0..100_000 {
            let factor = f64::exp(0.13 * f64::from(step % 7 - 3));
            camera.zoom_at(pointer, factor);
        }
        assert_near(camera.to_screen(world), pointer, 1e-3);
        assert!((camera.zoom() - 1.0).abs() < 0.5, "{}", camera.zoom());
    }

    #[test]
    fn projection_preserves_proportions_and_inverts_at_every_zoom() {
        let bounds = Rect::new(-70_000.25, 41_000.5, 160., 90.);
        for zoom in [MIN_ZOOM, 0.017, 0.2, 1.0, 3.7, MAX_ZOOM] {
            let mut camera = Camera::default();
            camera.set_zoom_at(Point { x: 7., y: 9. }, zoom);
            let screen = camera.project(bounds);
            assert!((screen.width / screen.height - 160. / 90.).abs() < 1e-12);
            assert_near(camera.to_world(screen.origin), bounds.origin, 1e-6);
        }
    }

    #[test]
    fn non_finite_input_leaves_the_camera_unchanged() {
        let mut camera = Camera::default();
        camera.zoom_at(Point { x: 10., y: 20. }, 1.5);
        let before = camera;
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            camera.pan(Point { x: bad, y: 0. });
            camera.hold(Point { x: 0., y: bad }, Point::default());
            camera.zoom_at(Point { x: bad, y: 0. }, 2.0);
            camera.fit(Rect::new(0., bad, 1., 1.), Size::default(), 0., 1.);
        }
        camera.zoom_at(Point::default(), f64::NAN);
        assert_eq!(camera, before);
    }

    #[test]
    fn fitting_centers_the_bounds_inside_the_margin() {
        let viewport = Size {
            width: 900.,
            height: 600.,
        };
        let mut camera = Camera::default();
        camera.fit(Rect::new(-500., 200., 4000., 1000.), viewport, 50., 1.0);
        let screen = camera.project(Rect::new(-500., 200., 4000., 1000.));
        assert_near(screen.origin, Point { x: 50., y: 200. }, 1e-9);
        assert!((screen.width - 800.).abs() < 1e-9);

        // Small content is not magnified, and a tiny window still gives a zoom.
        camera.fit(Rect::new(0., 0., 10., 10.), viewport, 50., 1.0);
        assert_eq!(camera.zoom(), 1.0);
        camera.fit(Rect::new(0., 0., 10., 10.), Size::default(), 50., 1.0);
        assert!((camera.zoom() - 0.1).abs() < 1e-12);
    }

    #[test]
    fn four_quarter_turns_lead_back() {
        let photo = Rect::new(-10., 20., 160., 90.);
        let side = photo.turned(Turn::Right);
        assert_eq!(side, Rect::new(25., -15., 90., 160.));
        assert_eq!(side, photo.turned(Turn::Left));
        assert_eq!(side.turned(Turn::Left), photo);
        assert_eq!(photo.turned(Turn::Half), photo);
        for from in Turn::ALL {
            assert_eq!(Turn::from_degrees(from.degrees()), Some(from));
            for to in Turn::ALL {
                assert_eq!(from.and(from.until(to)), to);
            }
        }
        assert_eq!(Turn::Right.and(Turn::Right), Turn::Half);
        assert_eq!(Turn::Right.and(Turn::Left), Turn::None);
        assert_eq!([45, 360].map(Turn::from_degrees), [None, None]);
    }

    #[test]
    fn fitting_an_aspect_ratio_stays_centered_inside_the_box() {
        let square = Rect::new(10., 20., 160., 160.);
        assert_eq!(square.fit_aspect(2.0), Rect::new(10., 60., 160., 80.));
        assert_eq!(square.fit_aspect(0.5), Rect::new(50., 20., 80., 160.));
        // Turning a photo back and forth does not make it smaller.
        let photo = square.fit_aspect(1.6);
        assert_eq!(photo.fit_aspect(0.625).fit_aspect(1.6), photo);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(square.fit_aspect(bad), square);
        }
    }
}
