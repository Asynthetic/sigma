//! RAW files put together by hand around small JPEGs, because no RAW file can be
//! encoded and none may be committed.

/// Entry types.
pub const ASCII: u16 = 2;
pub const SHORT: u16 = 3;
pub const LONG: u16 = 4;
/// Given as two numbers for each value.
pub const RATIO: u16 = 5;

pub struct Tiff {
    pub bytes: Vec<u8>,
    big_endian: bool,
}

pub type Entry = (u16, u16, Vec<u32>);

impl Tiff {
    pub fn new(big_endian: bool) -> Self {
        let start = if big_endian { *b"MM\0*" } else { *b"II*\0" };
        Self {
            bytes: [start, [0; 4]].concat(),
            big_endian,
        }
    }

    pub fn number(&self, value: u32, size: usize) -> Vec<u8> {
        match self.big_endian {
            true => value.to_be_bytes()[4 - size..].to_vec(),
            false => value.to_le_bytes()[..size].to_vec(),
        }
    }

    /// Appends data and returns its offset.
    pub fn data(&mut self, data: &[u8]) -> u32 {
        self.bytes.resize(self.bytes.len().next_multiple_of(2), 0);
        self.bytes.extend(data);
        (self.bytes.len() - data.len()) as u32
    }

    /// Appends a directory and returns its offset. Text is given as one number
    /// per character.
    pub fn directory(&mut self, entries: &[Entry], next: u32) -> u32 {
        let mut directory = self.number(entries.len() as u32, 2);
        for (tag, kind, values) in entries {
            let size = match *kind {
                ASCII => 1,
                SHORT => 2,
                _ => 4,
            };
            let mut data: Vec<_> = values.iter().flat_map(|v| self.number(*v, size)).collect();
            if data.len() > 4 {
                let at = self.data(&data);
                data = self.number(at, 4);
            }
            data.resize(4, 0);
            directory.extend(self.number((*tag).into(), 2));
            directory.extend(self.number((*kind).into(), 2));
            let count = match *kind {
                RATIO => values.len() / 2,
                _ => values.len(),
            };
            directory.extend(self.number(count as u32, 4));
            directory.extend(data);
        }
        directory.extend(self.number(next, 4));
        self.data(&directory)
    }

    pub fn finish(mut self, first: u32) -> Vec<u8> {
        let first = self.number(first, 4);
        self.bytes[4..8].copy_from_slice(&first);
        self.bytes
    }
}

/// Structured like the files of a Sony camera: a preview in the first directory,
/// lossless data in a subdirectory, and a thumbnail in the second directory.
pub fn arw(orientation: u32, preview: &[u8], thumbnail: &[u8]) -> Vec<u8> {
    let mut tiff = Tiff::new(false);
    let sensor = tiff.data(&[0x55; 4096]);
    let raw = tiff.directory(
        &[
            (254, LONG, vec![0]),
            (256, SHORT, vec![3968]),
            (257, SHORT, vec![2648]),
            (259, SHORT, vec![32767]),
            (262, SHORT, vec![32803]),
            (273, LONG, vec![sensor]),
            (279, LONG, vec![4096]),
        ],
        0,
    );
    let small = tiff.data(thumbnail);
    let second = tiff.directory(
        &[
            (254, LONG, vec![1]),
            (259, SHORT, vec![6]),
            (274, SHORT, vec![orientation]),
            (513, LONG, vec![small]),
            (514, LONG, vec![thumbnail.len() as u32]),
        ],
        0,
    );
    let large = tiff.data(preview);
    let exif = tiff.directory(&exif_entries(), 0);
    let first = tiff.directory(
        &[
            (254, LONG, vec![1]),
            (259, SHORT, vec![6]),
            (271, ASCII, text("Maker")),
            (272, ASCII, text("Model 1")),
            (274, SHORT, vec![orientation]),
            (330, LONG, vec![raw]),
            (513, LONG, vec![large]),
            (514, LONG, vec![preview.len() as u32]),
            (34665, LONG, vec![exif]),
        ],
        second,
    );
    tiff.finish(first)
}

/// Structured like the files of a converter: an uncompressed thumbnail in the
/// first directory, and the sensor data and previews in subdirectories.
/// `color_space` is that of the previews, 2 for sRGB and 3 for Adobe RGB.
pub fn dng(orientation: u32, previews: &[&[u8]], color_space: u32) -> Vec<u8> {
    let mut tiff = Tiff::new(true);
    // Lossless JPEG, which has the same compression number as the preview.
    let lossless = [
        0xff, 0xd8, 0xff, 0xc3, 0, 11, 14, 15, 184, 23, 160, 1, 1, 17, 0, 0xff, 0xd9,
    ];
    let sensor = tiff.data(&lossless);
    let mut parts = vec![tiff.directory(
        &[
            (254, LONG, vec![0]),
            (259, SHORT, vec![7]),
            (262, SHORT, vec![32803]),
            (273, LONG, vec![sensor]),
            (279, LONG, vec![lossless.len() as u32]),
        ],
        0,
    )];
    for preview in previews {
        let at = tiff.data(preview);
        parts.push(tiff.directory(
            &[
                (254, LONG, vec![1]),
                (259, SHORT, vec![7]),
                (262, SHORT, vec![6]),
                (273, LONG, vec![at]),
                (279, LONG, vec![preview.len() as u32]),
                (50970, LONG, vec![color_space]),
            ],
            0,
        ));
    }
    let thumbnail = tiff.data(&[0; 18 * 12 * 3]);
    let first = tiff.directory(
        &[
            (254, LONG, vec![1]),
            (256, LONG, vec![18]),
            (257, LONG, vec![12]),
            (259, SHORT, vec![1]),
            (262, SHORT, vec![2]),
            (273, LONG, vec![thumbnail]),
            (274, SHORT, vec![orientation]),
            (279, LONG, vec![18 * 12 * 3]),
            (330, LONG, parts),
        ],
        0,
    );
    tiff.finish(first)
}

pub fn exif_entries() -> Vec<Entry> {
    vec![
        (0x9003, ASCII, text("2026:01:02 03:04:05")),
        (0x9291, ASCII, text("678")),
    ]
}

/// With the terminating zero.
pub fn text(value: &str) -> Vec<u32> {
    value.bytes().chain([0]).map(u32::from).collect()
}
