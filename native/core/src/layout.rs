//! Where newly discovered assets are placed.
//!
//! Assets fill pages of [`COLUMNS`] by [`ROWS`] slots in reading order, like
//! contact sheets. Pages in turn grow a square: each ring adds the column to its
//! right and the row below it. A slot depends only on its index, so arrivals never
//! move what is already placed, neighbours in the order stay close together, and
//! the whole stays roughly square at any size.

use crate::geometry::{Point, Rect};

pub const COLUMNS: usize = 8;
pub const ROWS: usize = 6;
/// Side of the square slot that an object is fitted into.
pub const SLOT: f64 = 160.0;
/// Free space below a slot, which leaves room for a caption.
pub const CAPTION: f64 = 24.0;
const GAP: f64 = 16.0;
/// Free space between things that do not belong together.
pub const PAGE_GAP: f64 = 64.0;

const PITCH_X: f64 = SLOT + GAP;
const PITCH_Y: f64 = SLOT + CAPTION + GAP;
const PAGE_X: f64 = COLUMNS as f64 * PITCH_X - GAP + PAGE_GAP;
const PAGE_Y: f64 = ROWS as f64 * PITCH_Y - GAP + PAGE_GAP;

/// The slot for the object at `index` in the order of arrival.
pub fn slot(index: usize) -> Rect {
    let (page, cell) = (index / (COLUMNS * ROWS), index % (COLUMNS * ROWS));
    let ring = page.isqrt();
    let step = page - ring * ring;
    let (page_x, page_y) = if step < ring {
        (ring, step)
    } else {
        (step - ring, ring)
    };
    Rect::new(
        page_x as f64 * PAGE_X + (cell % COLUMNS) as f64 * PITCH_X,
        page_y as f64 * PAGE_Y + (cell / COLUMNS) as f64 * PITCH_Y,
        SLOT,
        SLOT,
    )
}

/// A slot from which on none touches `extent`, unless it is so large that
/// objects placed there would hardly be found.
pub fn first_slot_beyond(extent: Rect) -> Option<usize> {
    const MOST_PAGES: f64 = 10_000.0;
    let pages = (extent.right() / PAGE_X).max(extent.bottom() / PAGE_Y);
    let ring = pages.ceil().max(0.0);
    // The slots of a ring lie to the right of or below all earlier rings.
    (ring <= MOST_PAGES).then(|| (ring as usize).pow(2) * COLUMNS * ROWS)
}

/// The places of a contact sheet, somewhat wider than high, from left to right and
/// then down. The first one is at the origin.
pub fn sheet(count: usize) -> impl ExactSizeIterator<Item = Rect> {
    /// Width over height of a sheet that is filled.
    const SHAPE: f64 = 1.5;
    let columns = (count as f64 * SHAPE * PITCH_Y / PITCH_X).sqrt().ceil();
    let columns = (columns as usize).clamp(1, count.max(1));
    (0..count).map(move |index| {
        let (x, y) = ((index % columns) as f64, (index / columns) as f64);
        Rect::new(x * PITCH_X, y * PITCH_Y, SLOT, SLOT)
    })
}

/// The upper left corners of where something of this size can go to be next to
/// `others`, the best first: right, below, left and above. Otherwise it stays as
/// close to `near` as it can.
pub fn beside(others: Rect, near: Point, width: f64, height: f64) -> [Point; 4] {
    let at = |x, y| Point { x, y };
    [
        at(others.right() + PAGE_GAP, near.y),
        at(near.x, others.bottom() + CAPTION + PAGE_GAP),
        at(others.origin.x - PAGE_GAP - width, near.y),
        at(near.x, others.origin.y - CAPTION - PAGE_GAP - height),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn slots_never_overlap_and_stay_compact_at_every_size() {
        // Slots sit on a fixed grid, so distinct origins cannot overlap.
        let mut origins = HashSet::new();
        let mut extent = slot(0);
        for index in 0..100_000 {
            let slot = slot(index);
            assert!(origins.insert((slot.origin.x as i64, slot.origin.y as i64)));
            extent = extent.union(slot);
            if index >= COLUMNS * ROWS {
                let aspect = extent.width / extent.height;
                assert!((0.55..=2.5).contains(&aspect), "{aspect} at {index}");
            }
        }
        let used = 100_000. * PITCH_X * PITCH_Y;
        assert!(extent.width * extent.height < used * 1.2);
    }

    #[test]
    fn slots_beyond_an_extent_do_not_touch_it() {
        for extent in [
            Rect::new(0., 0., 10., 10.),
            Rect::new(-500., 100., 9000., 3000.),
            Rect::new(5000., 70_000., 1., 1.),
            Rect::new(-9000., -9000., 10., 10.),
        ] {
            let first = first_slot_beyond(extent).unwrap();
            assert!((first..first + 5000).all(|index| !slot(index).intersects(extent)));
        }
        assert_eq!(first_slot_beyond(Rect::new(0., 0., 1e12, 1.)), None);
    }

    #[test]
    fn a_sheet_has_no_overlaps_and_a_handy_shape() {
        assert_eq!(sheet(0).len(), 0);
        for count in [1, 2, 3, 5, 48, 700, 10_000] {
            let places: Vec<_> = sheet(count).collect();
            assert_eq!(places.len(), count);
            let origins = places
                .iter()
                .map(|p| (p.origin.x as i64, p.origin.y as i64));
            assert_eq!(origins.collect::<HashSet<_>>().len(), count);
            let extent = places.into_iter().reduce(Rect::union).unwrap();
            assert_eq!(extent.origin, Point::default());
            let aspect = extent.width / extent.height;
            assert!((0.9..=3.4).contains(&aspect), "{aspect} for {count}");
        }
    }

    #[test]
    fn the_places_beside_something_do_not_touch_it() {
        let others = Rect::new(-50., 30., 900., 400.);
        let near = Point { x: 100., y: 100. };
        for corner in beside(others, near, 300., 200.) {
            let place = Rect::new(corner.x, corner.y, 300., 200.);
            assert!(!place.intersects(others), "{place:?}");
        }
    }

    #[test]
    fn a_page_reads_left_to_right_and_then_down() {
        let first = slot(0);
        assert!(slot(1).origin.x > first.right() && slot(1).origin.y == first.origin.y);
        assert!(slot(COLUMNS).origin.y > first.bottom());
        assert_eq!(slot(COLUMNS).origin.x, first.origin.x);
        // The second page is to the right, the third below.
        assert_eq!(slot(COLUMNS * ROWS).origin.y, 0.0);
        assert_eq!(slot(2 * COLUMNS * ROWS).origin.x, 0.0);
    }
}
