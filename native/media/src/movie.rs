//! Reads the content identifier of a QuickTime movie.

use crate::{
    MediaError,
    container::number,
    heif::{Boxes, find},
    tiff::ReadAt,
    unavailable,
};

/// Boxes passed on the way, at each of the two levels.
const MAX_BOXES: usize = 256;
/// The metadata of an iPhone takes less than 4 KiB.
const MAX_METADATA: u64 = 64 * 1024;

/// The value of `com.apple.quicktime.content.identifier`, which a Live Photo
/// shares with its still image.
pub fn content_identifier(file: &dyn ReadAt, size: u64) -> Result<Option<String>, MediaError> {
    let Some((start, end)) = find_in_file(file, 0, size, b"moov")? else {
        return Ok(None);
    };
    let Some((start, end)) = find_in_file(file, start, end, b"meta")? else {
        return Ok(None);
    };
    if end - start > MAX_METADATA {
        return Ok(None);
    }
    let mut metadata = vec![0; (end - start) as usize];
    let read = read(file, &mut metadata, start)?;
    metadata.truncate(read);
    Ok(identifier(&metadata))
}

/// Where the contents of the first box of this type start and end.
fn find_in_file(
    file: &dyn ReadAt,
    mut at: u64,
    end: u64,
    wanted: &[u8; 4],
) -> Result<Option<(u64, u64)>, MediaError> {
    for _ in 0..MAX_BOXES {
        let mut header = [0; 16];
        let length = read(file, &mut header, at)?;
        // The size of the rest makes a box without a size end where it should.
        let next = Boxes::top(&header[..length], end.saturating_sub(at)).next();
        let Some((kind, start, stop)) = next.filter(|found| found.2 <= end - at) else {
            return Ok(None);
        };
        if &kind == wanted {
            return Ok(Some((at + start, at + stop)));
        }
        at += stop;
    }
    Ok(None)
}

fn read(file: &dyn ReadAt, buffer: &mut [u8], at: u64) -> Result<usize, MediaError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read_at(&mut buffer[filled..], at + filled as u64) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(unavailable(error)),
        }
    }
    Ok(filled)
}

/// Keys are listed once, and each value refers to its key by position.
fn identifier(metadata: &[u8]) -> Option<String> {
    // MP4 puts a version in front, QuickTime does not.
    let metadata = match metadata.get(4..8)? {
        b"hdlr" | b"keys" => metadata,
        _ => &metadata[4..],
    };
    let mut keys = Boxes::within(find(metadata, b"keys")?.get(8..)?);
    let wanted = b"com.apple.quicktime.content.identifier";
    let position = keys.position(|(_, name)| name == wanted)? as u32 + 1;
    let value = find(find(metadata, b"ilst")?, &position.to_be_bytes())?;
    let data = find(value, b"data")?;
    // Type 1 is UTF-8.
    (number(data, 0, 4, true)? == 1).then_some(())?;
    let text = std::str::from_utf8(data.get(8..)?).ok()?;
    (!text.is_empty()).then(|| text.to_owned())
}
