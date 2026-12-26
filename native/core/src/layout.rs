//! Where newly discovered assets are placed.
//!
//! Assets fill pages of [`COLUMNS`] by [`ROWS`] slots in reading order, like
//! contact sheets. Pages in turn grow a square: each ring adds the column to its
//! right and the row below it. A slot depends only on its index, so arrivals never
//! move what is already placed, neighbours in the order stay close together, and
//! the whole stays roughly square at any size.

use crate::geometry::Rect;

pub const COLUMNS: usize = 8;
pub const ROWS: usize = 6;
/// Side of the square slot that an object is fitted into.
pub const SLOT: f64 = 160.0;
/// Free space below a slot, which leaves room for a caption.
pub const CAPTION: f64 = 24.0;
const GAP: f64 = 16.0;
const PAGE_GAP: f64 = 64.0;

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
