//! Shrinks an image while its rows arrive, so that the source never has to be in
//! memory as a whole.

/// Averages the area each pixel of the result covers.
pub struct Shrink {
    source: (usize, usize),
    result: (usize, usize),
    /// For each result column, its first and last source column and the share of
    /// those two. Columns in between count fully.
    columns: Vec<(usize, usize, f32, f32)>,
    /// Color counts by its alpha, so transparent pixels do not bleed.
    has_alpha: bool,
    row: usize,
    sums: Vec<f32>,
    pixels: Vec<u8>,
}

impl Shrink {
    /// Both sides of `result` are at least one and at most those of `source`.
    pub fn new(source: (u32, u32), result: (u32, u32), has_alpha: bool) -> Self {
        let size = |(width, height): (u32, u32)| (width as usize, height as usize);
        let (source, result) = (size(source), size(result));
        let columns = (0..result.0).map(|x| span(x, source.0, result.0)).collect();
        Self {
            source,
            result,
            columns,
            has_alpha,
            row: 0,
            sums: vec![0.0; result.0 * 4],
            pixels: Vec::with_capacity(result.0 * result.1 * 4),
        }
    }

    /// Adds the next row of tight, straight-alpha RGBA.
    pub fn push(&mut self, rgba: &[u8]) {
        debug_assert_eq!(rgba.len(), self.source.0 * 4);
        if self.source == self.result {
            self.pixels.extend_from_slice(rgba);
            return;
        }
        let y = self.row;
        self.row += 1;
        // A source row reaches into the next result row when it lies on the border.
        let target = self.pixels.len() / (self.result.0 * 4);
        if target == self.result.1 {
            return;
        }
        let (first, last, first_share, last_share) = span(target, self.source.1, self.result.1);
        let share = match y {
            _ if y == first => first_share,
            _ if y == last => last_share,
            _ => 1.0,
        };
        self.add(rgba, share);
        if y == last {
            self.finish_row();
            if target + 1 < self.result.1 {
                let (first, _, share, _) = span(target + 1, self.source.1, self.result.1);
                if first == y {
                    self.add(rgba, share);
                }
            }
        }
    }

    fn add(&mut self, rgba: &[u8], share: f32) {
        let (source, _) = rgba.as_chunks::<4>();
        let (sums, _) = self.sums.as_chunks_mut::<4>();
        for (sum, &(first, last, first_share, last_share)) in sums.iter_mut().zip(&self.columns) {
            let mut add = |pixel: &[u8; 4], share: f32| {
                let mut value = pixel.map(f32::from);
                if self.has_alpha {
                    let alpha = value[3] / 255.0;
                    value = [
                        value[0] * alpha,
                        value[1] * alpha,
                        value[2] * alpha,
                        value[3],
                    ];
                }
                for (sum, value) in sum.iter_mut().zip(value) {
                    *sum += value * share;
                }
            };
            add(&source[first], first_share * share);
            if last > first {
                for pixel in &source[first + 1..last] {
                    add(pixel, share);
                }
                add(&source[last], last_share * share);
            }
        }
    }

    fn finish_row(&mut self) {
        let area = (self.source.0 as f32 / self.result.0 as f32)
            * (self.source.1 as f32 / self.result.1 as f32);
        for sum in self.sums.as_chunks_mut::<4>().0 {
            let alpha = sum[3] / area;
            let by = match self.has_alpha {
                true if sum[3] > 0.0 => 255.0 / sum[3],
                true => 0.0,
                false => 1.0 / area,
            };
            // A cast from float saturates, so rounding errors cannot wrap.
            let color = |sum: f32| (sum * by + 0.5) as u8;
            let alpha = (alpha + 0.5) as u8;
            self.pixels
                .extend([color(sum[0]), color(sum[1]), color(sum[2]), alpha]);
            *sum = [0.0; 4];
        }
    }

    /// The RGBA result, unless rows are missing.
    pub fn finish(self) -> Option<Vec<u8>> {
        (self.pixels.len() == self.result.0 * self.result.1 * 4).then_some(self.pixels)
    }
}

/// The first and last source position under result position `at`, and the share
/// of each that lies under it. Whole numbers keep the borders exact.
fn span(at: usize, source: usize, result: usize) -> (usize, usize, f32, f32) {
    let (start, end) = (at * source, (at + 1) * source);
    let (first, last) = (start / result, (end - 1) / result);
    let share = |parts: usize| parts as f32 / result as f32;
    if first == last {
        return (first, last, share(end - start), 0.0);
    }
    (
        first,
        last,
        share((first + 1) * result - start),
        share(end - last * result),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shrink(source: (u32, u32), result: (u32, u32), alpha: bool, rgba: &[u8]) -> Vec<u8> {
        let mut shrink = Shrink::new(source, result, alpha);
        for row in rgba.chunks(source.0 as usize * 4) {
            shrink.push(row);
        }
        shrink.finish().unwrap()
    }

    #[test]
    fn a_flat_color_survives_every_ratio() {
        for source in 1..24 {
            for result in 1..=source {
                let rgba = [10, 200, 99, 255].repeat((source * source) as usize);
                let shrunk = shrink((source, source), (result, result), false, &rgba);
                assert_eq!(shrunk.len(), (result * result * 4) as usize);
                assert!(
                    shrunk.chunks(4).all(|p| p == [10, 200, 99, 255]),
                    "{source} to {result}"
                );
            }
        }
    }

    #[test]
    fn a_pixel_counts_by_the_area_it_covers() {
        // Three columns onto two: the middle one is shared.
        let row = [[0, 0, 0, 255], [90, 90, 90, 255], [255, 255, 255, 255]].concat();
        let shrunk = shrink((3, 1), (2, 1), false, &row);
        assert_eq!(shrunk, [[30, 30, 30, 255], [200, 200, 200, 255]].concat());
        // The same for rows.
        assert_eq!(shrink((1, 3), (1, 2), false, &row), shrunk);
    }

    #[test]
    fn transparent_pixels_do_not_color_their_neighbors() {
        let row = [[255, 0, 0, 255], [0, 255, 0, 0]].concat();
        assert_eq!(shrink((2, 1), (1, 1), true, &row), [255, 0, 0, 128]);
        assert_eq!(shrink((2, 1), (1, 1), true, &[9; 8]), [9; 4]);
        assert_eq!(shrink((2, 1), (1, 1), true, &[0; 8]), [0; 4]);
    }

    #[test]
    fn missing_rows_are_noticed() {
        let mut shrink = Shrink::new((4, 4), (2, 2), false);
        shrink.push(&[0; 16]);
        assert!(shrink.finish().is_none());
    }
}
