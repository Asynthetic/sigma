//! Finds the embedded thumbnail of a HEIC file from the start of the file, and
//! puts it into a file of its own.
//!
//! ImageIO can decode the thumbnail where it is, but does not tell whether it
//! was made for the image as it is now, returns a picture even if its bytes are
//! missing, and spends three times as long on the rest of the metadata as on the
//! thumbnail. Anything unusual here means that the thumbnail is not used.

use crate::{MAX_SOURCE_PIXELS, container::number, same_shape};

/// More than any camera writes. Every loop below is bounded by it or by the
/// bytes that were read.
const MAX_ITEMS: u64 = 4096;

/// Thirty times what an iPhone stores.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// What an auxiliary picture is called if it holds the transparency. Others are
/// depth and gain maps.
const ALPHA: [&[u8]; 2] = [
    b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
    b"urn:mpeg:hevc:2015:auxid:1",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    /// The longest side.
    pub side: u32,
    /// The size of the image as stored.
    pub image: (u32, u32),
    /// Where it is in the file.
    pub start: u64,
    pub length: u64,
    /// The boxes that describe it, and whether a reader must understand them.
    properties: Vec<(bool, Vec<u8>)>,
}

/// The thumbnail of the primary image, if there is exactly one that can stand in
/// for it. It has to be stored in one piece inside a file of `size` bytes, have
/// the proportions of the image, and be rotated, mirrored and colored by the same
/// properties. That reveals an editor which changed those and kept the thumbnail.
/// New pixels of the same proportions behind an old thumbnail are not noticed.
///
/// An image that is cropped or transparent has none: a crop is given in pixels,
/// and the transparency is a picture of its own that belongs to the image.
pub fn thumbnail(head: &[u8], size: u64) -> Option<Thumbnail> {
    if head.get(4..8)? != b"ftyp" {
        return None;
    }
    let mut meta = None;
    let mut media = Vec::new();
    for (kind, start, end) in Boxes::top(head, size) {
        // Cut short, which decoding the image itself reports.
        if end > size {
            return None;
        }
        match &kind {
            b"meta" if meta.is_none() => meta = head.get(start as usize..end as usize),
            b"mdat" => media.push((start, end)),
            _ => {}
        }
    }
    // A full box: version and flags precede what it contains.
    let meta = meta?.get(4..)?;
    let part = |kind| find(meta, kind);

    let primary = part(b"pitm")?;
    let primary = number(primary, 4, id_size(primary)?, true)?;
    let item = only_thumbnail(part(b"iref")?, primary)?;
    if !is_hevc(part(b"iinf")?, item)? {
        return None;
    }

    let properties = part(b"iprp")?;
    let all: Vec<_> = Boxes::within(find(properties, b"ipco")?).collect();
    let of = |item| {
        let indices = associated(find(properties, b"ipma")?, item)?.into_iter();
        let property = |(essential, index): (bool, usize)| {
            let (kind, body) = all.get(index.checked_sub(1)?)?;
            Some((essential, *kind, *body))
        };
        indices.map(property).collect::<Option<Vec<_>>>()
    };
    let (own, shown) = (of(item)?, of(primary)?);
    if shown.iter().any(|property| &property.1 == b"clap") {
        return None;
    }
    for item in auxiliary(part(b"iref")?, primary)? {
        let properties = of(item)?;
        let role = properties.iter().find(|property| &property.1 == b"auxC");
        let role = role?.2.get(4..)?;
        if ALPHA.iter().any(|name| role.starts_with(name)) {
            return None;
        }
    }
    let presentation = |properties: &[(bool, [u8; 4], &[u8])]| -> Vec<_> {
        let kept = properties
            .iter()
            .map(|&(_, kind, body)| (kind, body.to_vec()));
        kept.filter(|(kind, _)| matches!(kind, b"irot" | b"imir" | b"colr" | b"clap"))
            .collect()
    };
    if presentation(&own) != presentation(&shown) {
        return None;
    }
    let size_of = |properties: &[(bool, [u8; 4], &[u8])]| -> Option<(u32, u32)> {
        let size = properties.iter().find(|property| &property.1 == b"ispe")?.2;
        let side = |at| u32::try_from(number(size, at, 4, true)?).ok();
        Some((side(4)?, side(8)?)).filter(|size| size.0 > 0 && size.1 > 0)
    };
    // Both as stored, and shown the same way.
    let (image, picture) = (size_of(&shown)?, size_of(&own)?);
    if !same_shape(picture, image) || u64::from(image.0) * u64::from(image.1) > MAX_SOURCE_PIXELS {
        return None;
    }

    let (start, length) = location(part(b"iloc")?, item)?;
    let end = start.checked_add(length)?;
    let inside = media.iter().any(|&(from, to)| from <= start && end <= to);
    ((1..=MAX_BYTES).contains(&length) && inside).then(|| Thumbnail {
        side: picture.0.max(picture.1),
        image,
        start,
        length,
        properties: own
            .into_iter()
            .map(|(essential, kind, body)| (essential, boxed(&kind, &[body])))
            .collect(),
    })
}

impl Thumbnail {
    /// A HEIC file with this thumbnail, whose bytes are `data`, as its image.
    pub fn into_file(self, data: &[u8]) -> Vec<u8> {
        const VERSION: &[u8] = &[0; 4];
        let mut associations = vec![0, 0, 0, 1, 0, 1, self.properties.len() as u8];
        for (index, (essential, _)) in (1..).zip(&self.properties) {
            associations.push(u8::from(*essential) << 7 | index);
        }
        let boxes: Vec<_> = self
            .properties
            .iter()
            .map(|(_, bytes)| &bytes[..])
            .collect();
        let properties = [
            boxed(b"ipco", &boxes),
            boxed(b"ipma", &[VERSION, &associations]),
        ];
        let entry = boxed(b"infe", &[&[2, 0, 0, 0, 0, 1, 0, 0], b"hvc1\0"]);
        let start = boxed(b"ftyp", &[b"heic", VERSION, b"mif1heic"]);
        let meta = |offset: u32| {
            let place = [offset, data.len() as u32].map(u32::to_be_bytes);
            boxed(
                b"meta",
                &[
                    VERSION,
                    &boxed(b"hdlr", &[&[0; 8], b"pict", &[0; 13]]),
                    &boxed(b"pitm", &[VERSION, &[0, 1]]),
                    &boxed(b"iinf", &[VERSION, &[0, 1], &entry]),
                    &boxed(b"iprp", &[&properties.concat()]),
                    // Offset and length take four bytes each.
                    &boxed(
                        b"iloc",
                        &[
                            VERSION,
                            &[0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1],
                            place.as_flattened(),
                        ],
                    ),
                ],
            )
        };
        let offset = start.len() + meta(0).len() + 8;
        [start, meta(offset as u32), boxed(b"mdat", &[data])].concat()
    }
}

fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
}

/// Whether the item is a picture in HEVC, rather than one put together from
/// others or in another encoding.
fn is_hevc(items: &[u8], item: u64) -> Option<bool> {
    let count = id_size(items)?;
    for (kind, entry) in Boxes::within(items.get(4 + count..)?) {
        // Earlier versions have no type.
        let id = match entry.first()? {
            2 => 2,
            3 => 4,
            _ => return None,
        };
        if &kind == b"infe" && number(entry, 4, id, true)? == item {
            // After a number that says whether it is encrypted.
            return Some(entry.get(4 + id..10 + id)? == b"\0\0hvc1");
        }
    }
    None
}

/// The one item that is a thumbnail of `primary`.
fn only_thumbnail(references: &[u8], primary: u64) -> Option<u64> {
    match referring(references, b"thmb", primary)?[..] {
        [item] => Some(item),
        _ => None,
    }
}

/// Pictures that add something to `primary`.
fn auxiliary(references: &[u8], primary: u64) -> Option<Vec<u64>> {
    referring(references, b"auxl", primary)
}

/// The items that refer to `primary` in this way.
fn referring(references: &[u8], how: &[u8; 4], primary: u64) -> Option<Vec<u64>> {
    let id = id_size(references)?;
    let mut found = Vec::new();
    for (kind, body) in Boxes::within(references.get(4..)?) {
        if &kind != how {
            continue;
        }
        let count = number(body, id, 2, true)? as usize;
        for index in 0..count {
            if number(body, id + 2 + index * id, id, true)? == primary {
                found.push(number(body, 0, id, true)?);
            }
        }
    }
    Some(found)
}

/// The properties of an item, as indices that count from one. The flag says
/// whether a reader must understand the property.
fn associated(table: &[u8], item: u64) -> Option<Vec<(bool, usize)>> {
    let id = id_size(table)?;
    let index = if table.get(3)? & 1 == 1 { 2 } else { 1 };
    let mut at = 8;
    for _ in 0..number(table, 4, 4, true)?.min(MAX_ITEMS) {
        let owner = number(table, at, id, true)?;
        let count = usize::from(*table.get(at + id)?);
        at += id + 1;
        if owner == item {
            let flag = 1 << (index * 8 - 1);
            let one = |n| {
                let value = number(table, at + n * index, index, true)?;
                Some((value & flag != 0, (value & !flag) as usize))
            };
            // Far fewer than what fits when they are written again.
            return (0..count).map(one).take(100).collect();
        }
        at += count * index;
    }
    None
}

/// Offset in the file and length of an item stored in one piece.
fn location(table: &[u8], item: u64) -> Option<(u64, u64)> {
    let version = *table.first()?;
    let id = if version < 2 { 2 } else { 4 };
    let sizes = number(table, 4, 2, true)? as usize;
    let field = |shift: usize| sizes >> shift & 15;
    let (offset, length, base) = (field(12), field(8), field(4));
    let index = if version == 0 { 0 } else { field(0) };
    if version > 2 || [offset, length, base, index].iter().any(|size| *size > 8) {
        return None;
    }
    let count = number(table, 6, id, true)?.min(MAX_ITEMS);
    let mut at = 6 + id;
    for _ in 0..count {
        let owner = number(table, at, id, true)?;
        at += id;
        let mut method = 0;
        if version > 0 {
            method = number(table, at, 2, true)? & 15;
            at += 2;
        }
        // Zero is this file.
        let elsewhere = number(table, at, 2, true)?;
        let start = number(table, at + 2, base, true)?;
        at += 2 + base;
        let extents = number(table, at, 2, true)? as usize;
        at += 2;
        if owner == item {
            if method != 0 || elsewhere != 0 || extents != 1 {
                return None;
            }
            let start = start.checked_add(number(table, at + index, offset, true)?)?;
            return Some((start, number(table, at + index + offset, length, true)?));
        }
        at += extents * (index + offset + length);
    }
    None
}

/// Bytes of an item number in the boxes whose version 0 has short ones.
fn id_size(full_box: &[u8]) -> Option<usize> {
    Some(if *full_box.first()? == 0 { 2 } else { 4 })
}

pub fn find<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    Boxes::within(bytes)
        .find(|found| &found.0 == kind)
        .map(|found| found.1)
}

/// Walks boxes that follow each other, in HEIC as in QuickTime.
pub struct Boxes<'a> {
    bytes: &'a [u8],
    at: u64,
    size: u64,
}

impl<'a> Boxes<'a> {
    /// The boxes of a file of which only the start is known.
    pub fn top(head: &'a [u8], size: u64) -> Self {
        Self {
            bytes: head,
            at: 0,
            size,
        }
    }

    /// The type and contents of the boxes in `bytes` that are whole.
    pub fn within(bytes: &'a [u8]) -> impl Iterator<Item = ([u8; 4], &'a [u8])> {
        Self::top(bytes, bytes.len() as u64).map_while(|(kind, start, end)| {
            Some((kind, bytes.get(start as usize..usize::try_from(end).ok()?)?))
        })
    }
}

impl Iterator for Boxes<'_> {
    /// Type, and where the contents start and end. The end may lie outside.
    type Item = ([u8; 4], u64, u64);

    fn next(&mut self) -> Option<Self::Item> {
        let at = usize::try_from(self.at).ok()?;
        let kind = self.bytes.get(at.checked_add(4)?..at.checked_add(8)?)?;
        let (header, length) = match number(self.bytes, at, 4, true)? {
            0 => (8, self.size.checked_sub(self.at)?),
            1 => (16, number(self.bytes, at + 8, 8, true)?),
            length => (8, length),
        };
        if length < header {
            return None;
        }
        let start = self.at + header;
        self.at = self.at.checked_add(length)?;
        Some((kind.try_into().ok()?, start, self.at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        super::boxed(kind, &[body])
    }

    /// A file whose image is item 1 and whose thumbnail is item 2. The lists name
    /// the properties of each: 1 and 2 are sizes, 3 and 4 rotations.
    fn file(image: &[u8], thumbnail: &[u8], length: u32) -> Vec<u8> {
        let size = |width: u32, height: u32| {
            let sides = [width.to_be_bytes(), height.to_be_bytes()].concat();
            boxed(b"ispe", &[&[0; 4][..], &sides].concat())
        };
        let properties = [
            size(4000, 3000),
            size(320, 240),
            boxed(b"irot", &[3]),
            boxed(b"irot", &[1]),
        ];
        let mut table = vec![0, 0, 0, 0, 0, 0, 0, 2];
        for (item, list) in [(1, image), (2, thumbnail)] {
            table.extend([0, item, list.len() as u8]);
            table.extend(list);
        }
        let meta = |offset: u32| {
            let mut places = vec![0, 0, 0, 0, 0x44, 0, 0, 1, 0, 2, 0, 0, 0, 1];
            places.extend([offset.to_be_bytes(), length.to_be_bytes()].concat());
            let parts = [
                boxed(b"pitm", &[0, 0, 0, 0, 0, 1]),
                boxed(
                    b"iref",
                    &[&[0; 4][..], &boxed(b"thmb", &[0, 2, 0, 1, 0, 1])].concat(),
                ),
                boxed(
                    b"iprp",
                    &[boxed(b"ipco", &properties.concat()), boxed(b"ipma", &table)].concat(),
                ),
                boxed(b"iloc", &places),
                boxed(
                    b"iinf",
                    &[
                        &[0, 0, 0, 0, 0, 1][..],
                        &boxed(b"infe", b"\x02\0\0\0\0\x02\0\0hvc1\0"),
                    ]
                    .concat(),
                ),
            ];
            boxed(b"meta", &[&[0; 4][..], &parts.concat()].concat())
        };
        let before = [boxed(b"ftyp", b"heic"), meta(0)].concat().len() as u32 + 8;
        let ftyp = boxed(b"ftyp", b"heic");
        [ftyp, meta(before), boxed(b"mdat", &[7; 100])].concat()
    }

    #[test]
    fn a_thumbnail_counts_only_if_it_is_presented_like_the_image() {
        let bytes = file(&[1, 3], &[2, 3], 60);
        let size = bytes.len() as u64;
        let found = thumbnail(&bytes, size).unwrap();
        assert_eq!(
            (found.side, found.start, found.length),
            (320, size - 100, 60)
        );
        // Reading stops inside the media data.
        let start = &bytes[..bytes.len() - 90];
        assert_eq!(thumbnail(start, size), Some(found));

        for (image, thumb) in [
            (&[1, 3][..], &[2][..]),
            (&[1], &[2, 3]),
            (&[1, 3], &[2, 4]),
            (&[1, 3], &[3]),
            (&[1, 3], &[2, 3, 0]),
            (&[1, 3], &[2, 3, 9]),
        ] {
            let bytes = file(image, thumb, 60);
            let found = thumbnail(&bytes, bytes.len() as u64);
            assert_eq!(found, None, "{image:?} {thumb:?}");
        }
        for length in [0, 101, u32::MAX] {
            let bytes = file(&[1, 3], &[2, 3], length);
            assert_eq!(thumbnail(&bytes, bytes.len() as u64), None, "{length}");
        }
        assert_eq!(thumbnail(&bytes, size - 1), None, "cut short");
    }

    #[test]
    fn altered_metadata_never_panics_or_leads_outside_the_file() {
        let mut random = 1_u32;
        let mut next = |below: usize| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as usize % below
        };
        let original = file(&[1, 3], &[2, 3], 60);
        for _ in 0..200_000 {
            let mut bytes = original.clone();
            for _ in 0..1 + next(4) {
                let at = next(bytes.len());
                bytes[at] = [0, 1, 0x7f, 0x80, 0xff, next(256) as u8][next(6)];
            }
            bytes.truncate(bytes.len() - next(2) * next(original.len()));
            let size = (bytes.len() + next(2) * next(1000)) as u64;
            if let Some(found) = thumbnail(&bytes, size) {
                assert!(found.start + found.length <= size && found.side > 0);
                assert!(found.into_file(&[7; 60]).len() < original.len() + 500);
            }
        }
    }
}
