//! Reads the directories of a TIFF file in small pieces.
//!
//! RAW files are TIFF files whose directories lie anywhere, next to pixels that
//! are not needed. Every offset, count and length comes from the file and may
//! be wrong, so all of them go through [`Tiff::bytes`], which bounds each read and
//! their sum.

use std::{fs::File, io, os::unix::fs::FileExt};

use crate::MediaError;

/// Largest single read. A directory of a RAW file takes about 1 KiB.
const MAX_READ: usize = 64 * 1024;
/// Smaller reads get this much, because what follows is usually next.
const MIN_READ: usize = 16 * 1024;
/// All reads for one file together.
pub const MAX_TOTAL: usize = 2 * 1024 * 1024;

pub trait ReadAt {
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;
}

impl ReadAt for File {
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        FileExt::read_at(self, buffer, offset)
    }
}

pub struct Tiff<'a> {
    file: &'a dyn ReadAt,
    pub size: u64,
    big_endian: bool,
    /// The latest read and where it came from.
    window: Vec<u8>,
    start: u64,
    /// Bytes read so far.
    pub total: usize,
}

#[derive(Clone, Copy)]
pub struct Entry {
    pub tag: u16,
    kind: u16,
    count: u32,
    /// Where the values are.
    at: u64,
}

pub struct Directory {
    entries: Vec<Entry>,
    /// Offset of the directory after this one, or zero.
    pub next: u32,
}

impl Directory {
    pub fn get(&self, tag: u16) -> Option<Entry> {
        self.entries.iter().find(|entry| entry.tag == tag).copied()
    }
}

impl<'a> Tiff<'a> {
    /// The file and the offset of its first directory, or nothing if it is not a
    /// TIFF. BigTIFF is not recognized.
    pub fn open(file: &'a dyn ReadAt, size: u64) -> Result<Option<(Self, u32)>, MediaError> {
        let mut tiff = Self {
            file,
            size,
            big_endian: false,
            window: Vec::new(),
            start: 0,
            total: 0,
        };
        if size < 8 {
            return Ok(None);
        }
        tiff.big_endian = match tiff.bytes(0, 4)? {
            b"II*\0" => false,
            b"MM\0*" => true,
            _ => return Ok(None),
        };
        let first = tiff.u32(4)?;
        Ok(Some((tiff, first)))
    }

    /// Bytes at an offset. They are corrupt if they are not in the file, and if
    /// one file asks for unreasonably many.
    pub fn bytes(&mut self, at: u64, length: usize) -> Result<&[u8], MediaError> {
        let end = at.checked_add(length as u64).ok_or(MediaError::Corrupt)?;
        if end > self.size || length > MAX_READ {
            return Err(MediaError::Corrupt);
        }
        if at < self.start || end > self.start + self.window.len() as u64 {
            let wanted = (length.max(MIN_READ) as u64).min(self.size - at) as usize;
            if self.total + wanted > MAX_TOTAL {
                return Err(MediaError::Corrupt);
            }
            self.window.resize(wanted, 0);
            self.start = at;
            let mut filled = 0;
            while filled < wanted {
                match self
                    .file
                    .read_at(&mut self.window[filled..], at + filled as u64)
                {
                    Ok(0) => break,
                    Ok(count) => filled += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        self.window.clear();
                        return Err(crate::unavailable(error));
                    }
                }
            }
            self.total += filled;
            self.window.truncate(filled);
        }
        let from = (at - self.start) as usize;
        // Shorter than the size promised, so the file changed.
        self.window
            .get(from..from + length)
            .ok_or(MediaError::Corrupt)
    }

    fn u16(&mut self, at: u64) -> Result<u16, MediaError> {
        let big_endian = self.big_endian;
        let bytes = self.bytes(at, 2)?.try_into().expect("two bytes");
        Ok(match big_endian {
            true => u16::from_be_bytes(bytes),
            false => u16::from_le_bytes(bytes),
        })
    }

    fn u32(&mut self, at: u64) -> Result<u32, MediaError> {
        let big_endian = self.big_endian;
        let bytes = self.bytes(at, 4)?.try_into().expect("four bytes");
        Ok(match big_endian {
            true => u32::from_be_bytes(bytes),
            false => u32::from_le_bytes(bytes),
        })
    }

    pub fn directory(&mut self, at: u32) -> Result<Directory, MediaError> {
        let at = u64::from(at);
        let count = self.u16(at)?;
        let end = at + 2 + u64::from(count) * 12;
        // Reads all of it at once, and refuses a count that is out of reach.
        self.bytes(at, usize::from(count) * 12 + 6)?;
        let mut entries = Vec::with_capacity(count.into());
        for index in 0..u64::from(count) {
            let at = at + 2 + index * 12;
            let (tag, kind, count) = (self.u16(at)?, self.u16(at + 2)?, self.u32(at + 4)?);
            let size = match kind {
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            };
            let at = match u64::from(count) * size {
                ..=4 => at + 8,
                _ => u64::from(self.u32(at + 8)?),
            };
            entries.push(Entry {
                tag,
                kind,
                count,
                at,
            });
        }
        Ok(Directory {
            entries,
            next: self.u32(end)?,
        })
    }

    /// The integers of an entry, or nothing if there are more than `most` or
    /// they have another type.
    pub fn integers(&mut self, entry: Entry, most: u32) -> Result<Vec<u32>, MediaError> {
        if entry.count > most {
            return Ok(Vec::new());
        }
        let count = u64::from(entry.count);
        let read = |index| match entry.kind {
            1 => self.bytes(entry.at + index, 1).map(|byte| byte[0].into()),
            3 => self.u16(entry.at + index * 2).map(u32::from),
            _ => self.u32(entry.at + index * 4),
        };
        match entry.kind {
            1 | 3 | 4 | 13 => (0..count).map(read).collect(),
            _ => Ok(Vec::new()),
        }
    }

    /// The bytes of an entry, up to what is read at once.
    pub fn data(&mut self, entry: Entry) -> Result<Vec<u8>, MediaError> {
        let length = (entry.count as usize).min(MAX_READ);
        self.bytes(entry.at, length).map(<[u8]>::to_vec)
    }

    /// The text of an entry, or nothing if it is empty or unusually long.
    pub fn text(&mut self, entry: Entry) -> Result<Option<String>, MediaError> {
        if entry.kind != 2 || entry.count > 256 {
            return Ok(None);
        }
        let bytes = self.bytes(entry.at, entry.count as usize)?;
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end_matches('\0').trim();
        Ok((!text.is_empty()).then(|| text.to_owned()))
    }
}
