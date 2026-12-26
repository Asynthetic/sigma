//! Reads the video track of a Matroska file: headers, the index, and packets.
//!
//! Covers what a poster, a seek and playback of H.264, HEVC and AV1 need, and
//! nothing else. Every size and offset in the file is untrusted. Elements are
//! read from positions inside the file, buffers have fixed limits, and each loop
//! either moves forward or gives up. Damage ends in an error, never in a panic.
//!
//! No part of it depends on a platform or a decoder, so that it can be tested on
//! every system.

use std::{io, ops::Range};

type Result<T> = std::result::Result<T, Error>;

/// Why a file cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input failed. It may work later.
    Unavailable(io::ErrorKind),
    /// Not Matroska, or without a video track that this can read.
    Unsupported,
    Corrupt,
    /// Beyond one of the limits below.
    TooLarge,
    Cancelled,
}

/// Something that can be read at any position, so tests can use memory.
#[allow(clippy::len_without_is_empty)]
pub trait Input {
    fn len(&self) -> u64;
    /// Reads up to `buffer.len()` bytes, fewer only at the end of the input.
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;
}

/// Read from the file at once while looking for elements. Audio between two
/// video packets is usually smaller.
const WINDOW: usize = 64 * 1024;
/// The same while passing whole clusters or packets, whose bodies are not wanted.
const SKIM_WINDOW: usize = 4 * 1024;
/// Largest `Tracks`, `Info` or `SeekHead`. Codec headers are a few hundred
/// bytes, and fonts are stored elsewhere.
const MAX_HEADER: u64 = 4 << 20;
/// Largest index. Four hours with a cue for every frame take about 8 MiB.
const MAX_CUES: u64 = 16 << 20;
/// Largest packet, far above a keyframe of an 8K video.
const MAX_PACKET: u64 = 64 << 20;
/// Elements in front of the segment, and in it in front of the first cluster.
/// Files have about ten.
const MAX_HEADERS: u32 = 1_000;
/// Bytes searched for the start of a cluster. Writers begin one after 5 MB or less.
const MAX_SEARCH: u64 = 8 << 20;
/// Elements passed without finding a packet before the file counts as damaged.
const MAX_ELEMENTS: u32 = 100_000;
/// Clusters searched for a keyframe by a seek in a file without an index.
const MAX_CLUSTERS: usize = 4_096;
/// The part of such a file that a seek passes cluster by cluster.
const REACH: u64 = 4 << 20;

mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const INFO: u32 = 0x1549_A966;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const CHAPTERS: u32 = 0x1043_A770;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
    pub const TAGS: u32 = 0x1254_C367;
    pub const TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const REFERENCE_BLOCK: u32 = 0xFB;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

/// The video track, as its header describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    number: u64,
    pub codec: Codec,
    /// `avcC`, `hvcC` or `av1C` contents.
    pub private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Pixels to cut off at the left, top, right and bottom.
    pub crop: [u32; 4],
    /// Size to show after that, from the container. Zero when absent or unknown.
    pub display: (u32, u32),
    /// Clockwise, a multiple of 90.
    pub rotation: u16,
    pub frame_ns: Option<u64>,
    /// ISO/IEC 23091-2 code points for primaries, transfer and matrix. 2 means
    /// unspecified.
    pub color: [u64; 3],
    /// Bytes removed from the start of every packet.
    stripped: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub pts_ns: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Element {
    id: u32,
    body: u64,
    /// `None` when the writer did not know it, as in a live recording.
    size: Option<u64>,
}

#[derive(Clone, Copy)]
struct Cue {
    pts_ns: i64,
    cluster: u64,
}

#[derive(Clone, Copy)]
struct Cluster {
    end: Option<u64>,
    time: i64,
}

pub struct Matroska<I> {
    input: I,
    window: Vec<u8>,
    window_at: u64,
    window_size: usize,
    read_bytes: u64,
    segment: u64,
    end: u64,
    scale: u64,
    pub duration_ns: Option<u64>,
    pub track: Track,
    first_cluster: u64,
    cues_at: Option<u64>,
    cues: Option<Vec<Cue>>,
    position: u64,
    cluster: Option<Cluster>,
}

impl<I: Input> Matroska<I> {
    /// Reads the headers up to the first cluster.
    pub fn open(input: I, stop: &dyn Fn() -> bool) -> Result<Self> {
        let end = input.len();
        let mut this = Self {
            input,
            window: Vec::new(),
            window_at: 0,
            window_size: WINDOW,
            read_bytes: 0,
            segment: 0,
            end,
            scale: 1_000_000,
            duration_ns: None,
            track: Track {
                number: 0,
                codec: Codec::H264,
                private: Vec::new(),
                width: 0,
                height: 0,
                crop: [0; 4],
                display: (0, 0),
                rotation: 0,
                frame_ns: None,
                color: [2; 3],
                stripped: Vec::new(),
            },
            first_cluster: 0,
            cues_at: None,
            cues: None,
            position: 0,
            cluster: None,
        };
        let header = this.element(0)?.ok_or(Error::Corrupt)?;
        if header.id != id::EBML {
            return Err(Error::Unsupported);
        }
        let mut at = this.after(header)?;
        let mut segment = None;
        for _ in 0..MAX_HEADERS {
            if stop() {
                return Err(Error::Cancelled);
            }
            let element = this.element(at)?.ok_or(Error::Corrupt)?;
            if element.id == id::SEGMENT {
                segment = Some(element);
                break;
            }
            at = this.after(element)?;
        }
        let segment = segment.ok_or(Error::Corrupt)?;
        this.segment = segment.body;
        if let Some(size) = segment.size {
            this.end = this.end.min(segment.body.saturating_add(size));
        }
        this.headers(stop)?;
        Ok(this)
    }

    /// Bytes requested from the input so far.
    pub fn read_bytes(&self) -> u64 {
        self.read_bytes
    }

    fn headers(&mut self, stop: &dyn Fn() -> bool) -> Result<()> {
        let (mut track, mut tracks_at, mut duration) = (None, None, None);
        let mut at = self.segment;
        for _ in 0..MAX_HEADERS {
            if stop() {
                return Err(Error::Cancelled);
            }
            let Some(element) = self.element(at)? else {
                break;
            };
            match element.id {
                id::CLUSTER => {
                    self.first_cluster = at;
                    break;
                }
                id::SEEK_HEAD => {
                    let body = self.body(element, MAX_HEADER)?;
                    for seek in children(&body).filter(|child| child.0 == 0x4DBB) {
                        let target = unsigned(find(seek.1, 0x53AB).unwrap_or_default());
                        let Some(position) = find(seek.1, 0x53AC).map(unsigned) else {
                            continue;
                        };
                        let position = self.segment.saturating_add(position);
                        match u32::try_from(target) {
                            Ok(id::CUES) => self.cues_at = Some(position),
                            Ok(id::TRACKS) => tracks_at = Some(position),
                            _ => {}
                        }
                    }
                }
                id::INFO => {
                    let body = self.body(element, MAX_HEADER)?;
                    if let Some(scale) = find(&body, 0x2A_D7B1).map(unsigned) {
                        // Zero is invalid, and a second per tick is absurd.
                        self.scale = scale.clamp(1, 1_000_000_000);
                    }
                    duration = find(&body, 0x4489).and_then(float);
                }
                id::TRACKS => track = Some(video_track(&self.body(element, MAX_HEADER)?)?),
                id::CUES => self.cues_at = Some(at),
                _ => {}
            }
            at = self.after(element)?;
        }
        if let (None, Some(at)) = (&track, tracks_at) {
            let element = self.element(at)?.filter(|found| found.id == id::TRACKS);
            let body = self.body(element.ok_or(Error::Corrupt)?, MAX_HEADER)?;
            track = Some(video_track(&body)?);
        }
        self.track = track.ok_or(Error::Corrupt)?;
        self.duration_ns = duration
            .map(|ticks| ticks * self.scale as f64)
            .filter(|ns| ns.is_finite() && *ns > 0.0 && *ns < i64::MAX as f64)
            .map(|ns| ns as u64);
        if self.first_cluster == 0 {
            return Err(Error::Corrupt);
        }
        self.rewind();
        Ok(())
    }

    /// Starts again at the first packet.
    pub fn rewind(&mut self) {
        self.position = self.first_cluster;
        self.cluster = None;
    }

    /// Moves to the last keyframe at or before `pts_ns`, so that the next packet
    /// is that keyframe. Without an index it searches the file, and starts at the
    /// beginning if there is no keyframe in [`MAX_CLUSTERS`] before the target.
    pub fn seek(&mut self, pts_ns: i64, stop: &dyn Fn() -> bool) -> Result<()> {
        self.load_cues();
        self.window_size = SKIM_WINDOW;
        let result = self.find_keyframe(pts_ns, stop);
        self.window_size = WINDOW;
        result
    }

    /// Moves to the first keyframe after a part of the file, from 0 to 1, or to the
    /// first one of all. It stands for a part of the time if that is not known.
    pub fn seek_part(&mut self, part: f64, stop: &dyn Fn() -> bool) -> Result<()> {
        let length = self.end - self.first_cluster;
        let from = self.first_cluster + (length as f64 * part) as u64;
        self.window_size = SKIM_WINDOW;
        let result = self.keyframe_after(from, stop);
        self.window_size = WINDOW;
        if !result? {
            self.rewind();
        }
        Ok(())
    }

    fn keyframe_after(&mut self, from: u64, stop: &dyn Fn() -> bool) -> Result<bool> {
        let Some(at) = self.find_cluster(from, stop)? else {
            return Ok(false);
        };
        (self.position, self.cluster) = (at, None);
        for _ in 0..MAX_ELEMENTS {
            if stop() {
                return Err(Error::Cancelled);
            }
            let before = (self.position, self.cluster);
            match self.step(true)? {
                None => break,
                Some(Some(packet)) if packet.key => {
                    (self.position, self.cluster) = before;
                    return Ok(true);
                }
                Some(_) => {}
            }
        }
        Ok(false)
    }

    /// The first cluster at or after `from`, found by its ID. Other data can look
    /// like one, so it must have a timestamp as well.
    fn find_cluster(&mut self, from: u64, stop: &dyn Fn() -> bool) -> Result<Option<u64>> {
        let wanted = id::CLUSTER.to_be_bytes();
        let limit = self.end.min(from.saturating_add(MAX_SEARCH));
        let mut chunk = vec![0; WINDOW];
        let mut at = from;
        while at < limit {
            if stop() {
                return Err(Error::Cancelled);
            }
            let got = self.fetch(at, &mut chunk)?;
            let bytes = chunk[..got].windows(wanted.len());
            for (start, _) in bytes.enumerate().filter(|(_, bytes)| *bytes == wanted) {
                let place = at + start as u64;
                let time = match self.element(place) {
                    Ok(Some(cluster)) => self.cluster_time(cluster),
                    other => other.map(|_| None),
                };
                match time {
                    Ok(Some(_)) => return Ok(Some(place)),
                    Err(error @ Error::Unavailable(_)) => return Err(error),
                    Ok(None) | Err(_) => {}
                }
            }
            if got < chunk.len() {
                break;
            }
            // An ID may lie across two chunks.
            at += (got - (wanted.len() - 1)) as u64;
        }
        Ok(None)
    }

    fn find_keyframe(&mut self, pts_ns: i64, stop: &dyn Fn() -> bool) -> Result<()> {
        let cues = self.cues.as_deref().unwrap_or_default();
        let indexed = !cues.is_empty();
        let index = cues.partition_point(|cue| cue.pts_ns <= pts_ns);
        // A cue can point at damage or at a cluster without a keyframe.
        let candidates: Vec<Cue> = cues[..index].iter().rev().take(4).copied().collect();
        for cue in &candidates {
            match self.keyframe_in(cue.cluster, cue.pts_ns, pts_ns, stop) {
                Ok(true) => return Ok(()),
                Err(error @ (Error::Cancelled | Error::Unavailable(_))) => {
                    return Err(error);
                }
                Ok(false) | Err(_) => {}
            }
        }
        if index > 0 || !indexed {
            return self.walk(pts_ns, stop);
        }
        self.rewind();
        Ok(())
    }

    /// Finds the keyframe without an index: first the place in the file, and from
    /// there back until there is a keyframe.
    fn walk(&mut self, pts_ns: i64, stop: &dyn Fn() -> bool) -> Result<()> {
        let mut from = self.cluster_near(pts_ns, stop)?;
        let (mut end, mut back, mut tried) = (self.end, REACH, 0);
        loop {
            let clusters = self.clusters(from..end, pts_ns, stop)?;
            for cluster in clusters.into_iter().rev() {
                if self.keyframe_in(cluster, i64::MAX, pts_ns, stop)? {
                    return Ok(());
                }
                tried += 1;
            }
            if from <= self.first_cluster || tried > MAX_CLUSTERS {
                break;
            }
            end = from;
            from = match from.saturating_sub(back) {
                earlier if earlier > self.first_cluster => self.find_cluster(earlier, stop)?,
                _ => None,
            }
            .unwrap_or(self.first_cluster);
            back = back.saturating_mul(4);
        }
        self.rewind();
        Ok(())
    }

    /// A cluster that starts at or before `pts_ns`, with about [`REACH`] or less up
    /// to the last such one. Halves the file, whose clusters are in order of time.
    fn cluster_near(&mut self, pts_ns: i64, stop: &dyn Fn() -> bool) -> Result<u64> {
        let (mut low, mut high) = (self.first_cluster, self.end);
        while high - low > REACH {
            let middle = low + (high - low) / 2;
            let found = self.find_cluster(middle, stop)?.filter(|at| *at < high);
            let time = match found.map(|at| self.element(at)).transpose()?.flatten() {
                Some(cluster) => self.cluster_time(cluster)?,
                None => None,
            };
            match (found, time) {
                (Some(at), Some(time)) if self.nanoseconds(time) <= pts_ns => low = at,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// The clusters in a part of the file up to the last one that starts at or
    /// before `pts_ns`.
    fn clusters(
        &mut self,
        part: Range<u64>,
        pts_ns: i64,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<u64>> {
        let mut clusters = Vec::new();
        let mut at = part.start;
        for _ in 0..MAX_ELEMENTS {
            if stop() {
                return Err(Error::Cancelled);
            }
            if at >= part.end {
                break;
            }
            // Damage ends the search, because all in front of it is still good.
            let Some(element) = or_damaged(self.element(at))? else {
                break;
            };
            if element.id != id::CLUSTER {
                // A child of a cluster of unknown size is passed the same way.
                let Ok(next) = self.after(element) else {
                    break;
                };
                at = next;
                continue;
            }
            if or_damaged(self.cluster_time(element))?
                .is_some_and(|time| self.nanoseconds(time) > pts_ns)
            {
                break;
            }
            clusters.push(at);
            at = match element.size {
                Some(_) => self.after(element)?,
                None => element.body,
            };
        }
        Ok(clusters)
    }

    /// The timestamp is the first element of a cluster, or the second after a
    /// checksum.
    fn cluster_time(&mut self, cluster: Element) -> Result<Option<i64>> {
        let mut at = cluster.body;
        for _ in 0..4 {
            let Some(element) = self.element(at)? else {
                break;
            };
            if element.id == id::TIMESTAMP {
                let value = unsigned(&self.body(element, 8)?);
                return Ok(i64::try_from(value).ok());
            }
            at = self.after(element)?;
        }
        Ok(None)
    }

    /// Finds the last keyframe of one cluster at or before `pts_ns` and stops in
    /// front of it. One at `enough` or later ends the search.
    fn keyframe_in(
        &mut self,
        at: u64,
        enough: i64,
        pts_ns: i64,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let Some(cluster) = self
            .element(at)?
            .filter(|element| element.id == id::CLUSTER)
        else {
            return Ok(false);
        };
        self.enter(cluster)?;
        let mut found = None;
        for _ in 0..MAX_ELEMENTS {
            if stop() {
                return Err(Error::Cancelled);
            }
            let before = (self.position, self.cluster);
            let block = match self.block(true) {
                Ok(Some(block)) => block,
                // Keyframes in front of the damage are still good.
                Ok(None) | Err(Error::Corrupt) => break,
                Err(error) => return Err(error),
            };
            if let Some(packet) = block
                && packet.key
                && packet.pts_ns <= pts_ns
            {
                found = Some(before);
                if packet.pts_ns >= enough {
                    break;
                }
            }
        }
        if let Some((position, cluster)) = found {
            self.position = position;
            self.cluster = cluster;
        }
        Ok(found.is_some())
    }

    /// The next packet of the video track in decoding order, or `None` at the end
    /// of the file. A file that was cut off, or whose rest was never written, ends
    /// at its last complete packet.
    pub fn next_packet(&mut self, stop: &dyn Fn() -> bool) -> Result<Option<Packet>> {
        for _ in 0..MAX_ELEMENTS {
            if stop() {
                return Err(Error::Cancelled);
            }
            match self.step(false) {
                Ok(None) => return Ok(None),
                Ok(Some(None)) => {}
                Ok(Some(packet)) => return Ok(packet),
                Err(Error::Corrupt) if self.is_behind_all(stop)? => {
                    (self.position, self.cluster) = (self.end, None);
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::Corrupt)
    }

    /// Whether damage at the current position is only what follows the last cluster,
    /// such as the zeros of a file that grew before a power failure.
    fn is_behind_all(&mut self, stop: &dyn Fn() -> bool) -> Result<bool> {
        if self.cluster.is_some_and(|cluster| self.holds(cluster)) {
            return Ok(false);
        }
        let (position, end) = (self.position, self.end);
        let mut cues = self.cues.iter().flatten();
        if cues.any(|cue| (position..end).contains(&cue.cluster)) {
            return Ok(false);
        }
        Ok(self.find_cluster(position + 1, stop)?.is_none())
    }

    /// Whether the file contains the whole of a cluster of known size.
    fn holds(&self, cluster: Cluster) -> bool {
        cluster.end.is_some_and(|end| end <= self.end)
    }

    /// Passes one element, in a cluster or between two, and returns the packet if
    /// it held one of the video track. `None` means the end of the file.
    fn step(&mut self, skim: bool) -> Result<Option<Option<Packet>>> {
        if self.cluster.is_some() {
            return Ok(Some(self.block(skim)?.flatten()));
        }
        let Some(element) = self.element(self.position)? else {
            return Ok(None);
        };
        match element.id {
            id::CLUSTER => self.enter(element)?,
            _ => self.position = self.after(element)?,
        }
        Ok(Some(None))
    }

    fn enter(&mut self, cluster: Element) -> Result<()> {
        self.position = cluster.body;
        self.cluster = Some(Cluster {
            end: cluster.size.map(|size| cluster.body.saturating_add(size)),
            time: 0,
        });
        Ok(())
    }

    /// Passes one element of the current cluster and returns the packet if it held
    /// one of the video track. `None` means that the cluster has ended. With
    /// `skim`, packets come without their data, which is not read.
    fn block(&mut self, skim: bool) -> Result<Option<Option<Packet>>> {
        let Some(mut cluster) = self.cluster else {
            return Ok(None);
        };
        if cluster.end.is_some_and(|end| self.position >= end) {
            self.cluster = None;
            return Ok(None);
        }
        let Some(element) = self.element(self.position)? else {
            self.cluster = None;
            self.position = self.end;
            return Ok(None);
        };
        let top_level = [
            id::CLUSTER,
            id::CUES,
            id::TAGS,
            id::SEEK_HEAD,
            id::INFO,
            id::TRACKS,
            id::CHAPTERS,
            id::ATTACHMENTS,
        ];
        if top_level.contains(&element.id) {
            // Only an element of the segment ends a cluster of unknown size.
            self.cluster = None;
            return Ok(None);
        }
        let next = self.after(element)?;
        if next > self.end {
            // Damage, unless the file was cut off here.
            if self.holds(cluster) {
                return Err(Error::Corrupt);
            }
            self.cluster = None;
            self.position = self.end;
            return Ok(None);
        }
        let packet = match element.id {
            id::TIMESTAMP => {
                cluster.time = i64::try_from(unsigned(&self.body(element, 8)?)).unwrap_or(0);
                self.cluster = Some(cluster);
                None
            }
            id::SIMPLE_BLOCK => self.packet(element, cluster.time, None, skim)?,
            id::BLOCK_GROUP => self.group(element, cluster.time, skim)?,
            _ => None,
        };
        self.position = next;
        Ok(Some(packet))
    }

    fn group(&mut self, group: Element, time: i64, skim: bool) -> Result<Option<Packet>> {
        let end = self.after(group)?;
        let (mut at, mut block, mut key) = (group.body, None, true);
        for _ in 0..64 {
            if at >= end {
                break;
            }
            let Some(element) = self.element(at)? else {
                break;
            };
            match element.id {
                id::BLOCK => block = Some(element),
                id::REFERENCE_BLOCK => key = false,
                _ => {}
            }
            at = self.after(element)?;
        }
        match block {
            Some(block) => self.packet(block, time, Some(key), skim),
            None => Ok(None),
        }
    }

    fn packet(
        &mut self,
        block: Element,
        time: i64,
        key: Option<bool>,
        skim: bool,
    ) -> Result<Option<Packet>> {
        let size = block.size.ok_or(Error::Corrupt)?;
        let mut head = [0; 12];
        let got = self.peek(block.body, &mut head)?.min(size as usize);
        let (number, length) = number(&head[..got], false).ok_or(Error::Corrupt)?;
        let [high, low, flags] = *head[..got]
            .get(length..length + 3)
            .and_then(|rest| rest.first_chunk::<3>())
            .ok_or(Error::Corrupt)?;
        if number != self.track.number {
            return Ok(None);
        }
        // Lacing packs several frames into a block. Writers use it for audio.
        if flags & 0x06 != 0 {
            return Err(Error::Unsupported);
        }
        if size > MAX_PACKET {
            return Err(Error::TooLarge);
        }
        let start = length as u64 + 3;
        let ticks = time.saturating_add(i16::from_be_bytes([high, low]).into());
        let mut data = Vec::new();
        if !skim {
            let stripped = self.track.stripped.len();
            data = vec![0; stripped + (size - start) as usize];
            data[..stripped].copy_from_slice(&self.track.stripped);
            let rest = &mut data[stripped..];
            if self.read(block.body + start, rest)? < rest.len() {
                return Err(Error::Corrupt);
            }
        }
        Ok(Some(Packet {
            pts_ns: self.nanoseconds(ticks),
            key: key.unwrap_or(flags & 0x80 != 0),
            data,
        }))
    }

    fn nanoseconds(&self, ticks: i64) -> i64 {
        ticks.saturating_mul(self.scale as i64)
    }

    fn load_cues(&mut self) {
        if self.cues.is_some() {
            return;
        }
        // A damaged index only makes seeking slower.
        self.cues = Some(self.read_cues().unwrap_or_default());
    }

    fn read_cues(&mut self) -> Result<Vec<Cue>> {
        let Some(at) = self.cues_at else {
            return Ok(Vec::new());
        };
        let element = self.element(at)?.filter(|element| element.id == id::CUES);
        let body = self.body(element.ok_or(Error::Corrupt)?, MAX_CUES)?;
        let mut cues = Vec::new();
        for (_, point) in children(&body).filter(|child| child.0 == 0xBB) {
            let Some(time) = find(point, 0xB3).map(unsigned) else {
                continue;
            };
            for (_, place) in children(point).filter(|child| child.0 == 0xB7) {
                let track = find(place, 0xF7).map(unsigned);
                let (Some(position), true) = (
                    find(place, 0xF1).map(unsigned),
                    track == Some(self.track.number),
                ) else {
                    continue;
                };
                cues.push(Cue {
                    pts_ns: self.nanoseconds(i64::try_from(time).unwrap_or(i64::MAX)),
                    cluster: self.segment.saturating_add(position),
                });
            }
        }
        cues.sort_by_key(|cue| cue.pts_ns);
        Ok(cues)
    }

    /// Reads the header of the element at `at`, or `None` at the end.
    fn element(&mut self, at: u64) -> Result<Option<Element>> {
        if at >= self.end {
            return Ok(None);
        }
        let mut head = [0; 12];
        let got = self.peek(at, &mut head)?;
        let head = &head[..got];
        let Some((id, id_length)) = number(head, true) else {
            return Err(Error::Corrupt);
        };
        let id = u32::try_from(id).map_err(|_| Error::Corrupt)?;
        let Some((size, size_length)) = number(&head[id_length..], false) else {
            // The file ends within the header.
            return match got < 12 {
                true => Ok(None),
                false => Err(Error::Corrupt),
            };
        };
        let unknown = size == (1 << (7 * size_length)) - 1;
        Ok(Some(Element {
            id,
            body: at + (id_length + size_length) as u64,
            size: (!unknown).then_some(size),
        }))
    }

    fn after(&self, element: Element) -> Result<u64> {
        let size = element.size.ok_or(Error::Corrupt)?;
        element.body.checked_add(size).ok_or(Error::Corrupt)
    }

    fn body(&mut self, element: Element, limit: u64) -> Result<Vec<u8>> {
        let size = element.size.ok_or(Error::Corrupt)?;
        if size > limit {
            return Err(Error::TooLarge);
        }
        if element.body.saturating_add(size) > self.input.len() {
            return Err(Error::Corrupt);
        }
        let mut body = vec![0; size as usize];
        match self.read(element.body, &mut body)? == body.len() {
            true => Ok(body),
            false => Err(Error::Corrupt),
        }
    }

    /// Fills `buffer` from the window, which moves to `at` if needed.
    fn peek(&mut self, at: u64, buffer: &mut [u8]) -> Result<usize> {
        let from = |this: &Self, buffer: &mut [u8]| {
            let start = usize::try_from(at.checked_sub(this.window_at)?).ok()?;
            let bytes = this.window.get(start..)?;
            let count = bytes.len().min(buffer.len());
            buffer[..count].copy_from_slice(&bytes[..count]);
            Some(count)
        };
        if let Some(count) = from(self, buffer)
            && count == buffer.len()
        {
            return Ok(count);
        }
        let mut window = std::mem::take(&mut self.window);
        window.resize(self.window_size, 0);
        let count = self.fetch(at, &mut window)?;
        window.truncate(count);
        self.window = window;
        self.window_at = at;
        Ok(from(self, buffer).unwrap_or(0))
    }

    /// Reads a body, first from the window and the rest from the file.
    fn read(&mut self, at: u64, buffer: &mut [u8]) -> Result<usize> {
        let mut count = 0;
        if let Some(start) = at
            .checked_sub(self.window_at)
            .and_then(|start| usize::try_from(start).ok())
            && let Some(bytes) = self.window.get(start..)
        {
            count = bytes.len().min(buffer.len());
            buffer[..count].copy_from_slice(&bytes[..count]);
        }
        if count < buffer.len() {
            count += self.fetch(at.saturating_add(count as u64), &mut buffer[count..])?;
        }
        Ok(count)
    }

    fn fetch(&mut self, at: u64, buffer: &mut [u8]) -> Result<usize> {
        let mut count = 0;
        while count < buffer.len() {
            let result = self
                .input
                .read_at(&mut buffer[count..], at.saturating_add(count as u64));
            match result {
                Ok(0) => break,
                Ok(more) => count += more,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(Error::Unavailable(error.kind())),
            }
        }
        self.read_bytes += count as u64;
        Ok(count)
    }
}

/// Nothing instead of damage, for a search that can do without.
fn or_damaged<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    match result {
        Err(Error::Corrupt) => Ok(None),
        result => result,
    }
}

/// An EBML number and its length. The marker bit stays in an element ID.
fn number(bytes: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let length = first.leading_zeros() as usize + 1;
    if length > if keep_marker { 4 } else { 8 } {
        return None;
    }
    let mut value = u64::from(first);
    if !keep_marker {
        value &= (1 << (8 - length)) - 1;
    }
    for byte in bytes.get(1..length)? {
        value = value << 8 | u64::from(*byte);
    }
    Some((value, length))
}

/// The elements in a body that was read whole. Stops at the first damaged one.
fn children(mut body: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (id, id_length) = number(body, true)?;
        let (size, size_length) = number(&body[id_length..], false)?;
        let rest = &body[id_length + size_length..];
        let content = rest.get(..usize::try_from(size).ok()?)?;
        body = &rest[content.len()..];
        Some((u32::try_from(id).ok()?, content))
    })
}

fn find(body: &[u8], id: u32) -> Option<&[u8]> {
    children(body)
        .find(|child| child.0 == id)
        .map(|child| child.1)
}

fn unsigned(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .take(8)
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

fn float(bytes: &[u8]) -> Option<f64> {
    match bytes.len() {
        4 => Some(f32::from_be_bytes(bytes.try_into().ok()?).into()),
        8 => Some(f64::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

/// The default video track, or the first one.
fn video_track(tracks: &[u8]) -> Result<Track> {
    let entries = || {
        children(tracks)
            .filter(|child| child.0 == 0xAE)
            .filter_map(|child| Some((child.1, unsigned(find(child.1, 0x83)?))))
    };
    let videos = || entries().filter(|entry| entry.1 == 1).map(|entry| entry.0);
    let entry = videos()
        .find(|entry| find(entry, 0x88).map(unsigned) != Some(0))
        .or_else(|| videos().next())
        // A file with only sound is fine. Without any track it is damaged.
        .ok_or_else(|| match entries().next() {
            Some(_) => Error::Unsupported,
            None => Error::Corrupt,
        })?;
    let codec = match find(entry, 0x86).unwrap_or_default() {
        b"V_MPEG4/ISO/AVC" => Codec::H264,
        b"V_MPEGH/ISO/HEVC" => Codec::Hevc,
        b"V_AV1" => Codec::Av1,
        _ => return Err(Error::Unsupported),
    };
    let video = find(entry, 0xE0).ok_or(Error::Corrupt)?;
    let side = |id, default: u32| {
        let value = find(video, id).map_or(default.into(), unsigned);
        u32::try_from(value).map_err(|_| Error::TooLarge)
    };
    let (width, height) = (side(0xB0, 0)?, side(0xBA, 0)?);
    let crop = [
        side(0x54CC, 0)?,
        side(0x54BB, 0)?,
        side(0x54DD, 0)?,
        side(0x54AA, 0)?,
    ];
    let shown = (
        width.saturating_sub(crop[0].saturating_add(crop[2])),
        height.saturating_sub(crop[1].saturating_add(crop[3])),
    );
    // Unit 3 is an aspect ratio, and 4 is unknown. Others describe a real size.
    let silent = find(video, 0x54B0).or(find(video, 0x54BA)).is_none();
    let unknown = find(video, 0x54B2).map(unsigned) == Some(4);
    let display = match (side(0x54B0, shown.0)?, side(0x54BA, shown.1)?) {
        (0, _) | (_, 0) => (0, 0),
        _ if silent || unknown => (0, 0),
        size => size,
    };
    let color = find(video, 0x55B0).unwrap_or_default();
    let code = |id| find(color, id).map_or(2, unsigned);
    let roll = find(video, 0x7670)
        .and_then(|projection| find(projection, 0x7675))
        .and_then(float)
        .filter(|roll| roll.is_finite())
        .unwrap_or(0.0);
    Ok(Track {
        number: find(entry, 0xD7).map(unsigned).ok_or(Error::Corrupt)?,
        codec,
        private: find(entry, 0x63A2).unwrap_or_default().to_vec(),
        width,
        height,
        crop,
        display,
        // The roll is counterclockwise.
        rotation: ((-roll / 90.0).round().rem_euclid(4.0) * 90.0) as u16,
        frame_ns: find(entry, 0x23_E383).map(unsigned).filter(|ns| *ns > 0),
        color: [code(0x55BB), code(0x55BA), code(0x55B1)],
        stripped: stripped(entry)?,
    })
}

/// The prefix that header stripping removed from each packet. Compression and
/// encryption are not supported.
fn stripped(entry: &[u8]) -> Result<Vec<u8>> {
    let Some(encodings) = find(entry, 0x6D80) else {
        return Ok(Vec::new());
    };
    let mut prefix = Vec::new();
    for (_, encoding) in children(encodings).filter(|child| child.0 == 0x6240) {
        let compression = find(encoding, 0x5034);
        let settings = match compression {
            Some(settings) if find(encoding, 0x5033).map_or(0, unsigned) == 0 => settings,
            _ => return Err(Error::Unsupported),
        };
        let affects_packets = find(encoding, 0x5032).map_or(1, unsigned) & 1 != 0;
        if find(settings, 0x4254).map_or(0, unsigned) != 3 {
            return Err(Error::Unsupported);
        }
        if affects_packets {
            prefix.splice(0..0, find(settings, 0x4255).unwrap_or_default().to_vec());
        }
    }
    match prefix.len() {
        0..=1024 => Ok(prefix),
        _ => Err(Error::Corrupt),
    }
}

/// The parameter sets in an `avcC` or `hvcC` record, and the size of the length
/// in front of each unit in a packet.
pub fn parameter_sets(codec: Codec, record: &[u8]) -> Option<(Vec<&[u8]>, i32)> {
    let mut sets = Vec::new();
    let mut take = |at: usize, count: usize, wanted: bool| {
        (0..count).try_fold(at, |at, _| {
            let length = u16::from_be_bytes(*record.get(at..)?.first_chunk()?);
            let end = at + 2 + usize::from(length);
            let set = record.get(at + 2..end)?;
            if wanted {
                sets.push(set);
            }
            Some(end)
        })
    };
    let length_size = match codec {
        Codec::H264 => {
            let at = take(6, usize::from(record.get(5)? & 0x1F), true)?;
            take(at + 1, usize::from(*record.get(at)?), true)?;
            record.get(4)? & 3
        }
        Codec::Hevc => {
            (0..*record.get(22)?).try_fold(23, |at, _| {
                let [kind, count @ ..] = *record.get(at..)?.first_chunk::<3>()?;
                // Video, sequence and picture parameters. The rest is optional.
                let wanted = (32..=34).contains(&(kind & 0x3F));
                take(at + 3, u16::from_be_bytes(count).into(), wanted)
            })?;
            record.get(21)? & 3
        }
        Codec::Av1 => return None,
    };
    // A unit has at least a header, and real files have a handful of them.
    let valid = !sets.is_empty() && sets.len() <= 64 && sets.iter().all(|set| set.len() > 2);
    valid.then_some((sets, i32::from(length_size) + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Input for Vec<u8> {
        fn len(&self) -> u64 {
            self.len() as u64
        }

        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
            let rest = usize::try_from(offset)
                .ok()
                .and_then(|offset| self.get(offset..))
                .unwrap_or_default();
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            Ok(count)
        }
    }

    const GO_ON: &dyn Fn() -> bool = &|| false;
    const MS: i64 = 1_000_000;

    fn element(id: u32, body: &[u8]) -> Vec<u8> {
        let mut bytes = open_ended(id);
        bytes.pop();
        bytes.push(0x08);
        bytes.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        let marker = bytes.len() - 8;
        bytes[marker] = 0x01;
        bytes.extend_from_slice(body);
        bytes
    }

    /// The header of an element of unknown size.
    fn open_ended(id: u32) -> Vec<u8> {
        let mut bytes: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|byte| *byte == 0)
            .collect();
        bytes.push(0xFF);
        bytes
    }

    fn block(track: u8, time: i16, flags: u8, data: &[u8]) -> Vec<u8> {
        let [high, low] = time.to_be_bytes();
        [&[0x80 | track, high, low, flags], data].concat()
    }

    /// Three clusters of a second each, with a keyframe at 0 and 2 seconds, sound
    /// in between, and a gap of 100 ms between frames.
    fn film(track_extra: &[u8], indexed: bool, open: bool) -> Vec<u8> {
        let video = element(0xE0, &[element(0xB0, &[64]), element(0xBA, &[32])].concat());
        let entry = [
            element(0xD7, &[1]),
            element(0x83, &[1]),
            element(0x86, b"V_MPEG4/ISO/AVC"),
            video,
            track_extra.to_vec(),
        ]
        .concat();
        let mut segment = element(id::TRACKS, &element(0xAE, &entry));
        let mut clusters = Vec::new();
        let mut places = Vec::new();
        let head = segment.len() + 64;
        for second in 0..3_u16 {
            let mut body = element(id::TIMESTAMP, &(second * 1000).to_be_bytes());
            for frame in 0..10_i16 {
                let key = frame == 0 && second != 1;
                body.extend(element(
                    id::SIMPLE_BLOCK,
                    &block(
                        1,
                        frame * 100,
                        if key { 0x80 } else { 0 },
                        &[second as u8, frame as u8],
                    ),
                ));
                body.extend(element(
                    id::SIMPLE_BLOCK,
                    &block(2, frame * 100, 0x80, &[9; 5]),
                ));
            }
            places.push((second, head + clusters.len()));
            clusters.extend(match open {
                true => [open_ended(id::CLUSTER), body].concat(),
                false => element(id::CLUSTER, &body),
            });
        }
        let mut index = Vec::new();
        for (second, place) in places.iter().filter(|place| place.0 != 1) {
            for track in [2, 1] {
                let position = [
                    element(0xF7, &[track]),
                    element(0xF1, &(*place as u32).to_be_bytes()),
                ]
                .concat();
                let time = element(0xB3, &(second * 1000).to_be_bytes());
                index.extend(element(0xBB, &[time, element(0xB7, &position)].concat()));
            }
        }
        if indexed {
            let at = (head + clusters.len()) as u32;
            let seek = [
                element(0x53AB, &id::CUES.to_be_bytes()),
                element(0x53AC, &at.to_be_bytes()),
            ]
            .concat();
            segment.extend(element(id::SEEK_HEAD, &element(0x4DBB, &seek)));
        }
        let padding = head - segment.len();
        segment.extend(match padding {
            0 => Vec::new(),
            padding => element(0xEC, &vec![0; padding - 9]),
        });
        assert_eq!(segment.len(), head);
        segment.extend(clusters);
        if indexed {
            segment.extend(element(id::CUES, &index));
        }
        [element(id::EBML, &[]), element(id::SEGMENT, &segment)].concat()
    }

    fn packets(reader: &mut Matroska<Vec<u8>>) -> Vec<Packet> {
        std::iter::from_fn(|| reader.next_packet(GO_ON).unwrap()).collect()
    }

    #[test]
    fn packets_of_the_video_track_come_in_file_order() {
        for open in [false, true] {
            let mut reader = Matroska::open(film(&[], true, open), GO_ON).unwrap();
            let packets = packets(&mut reader);
            let times: Vec<i64> = packets.iter().map(|packet| packet.pts_ns / MS).collect();
            assert_eq!(times, (0..30).map(|frame| frame * 100).collect::<Vec<_>>());
            let keys = packets.iter().filter(|packet| packet.key);
            assert_eq!(
                keys.map(|key| &key.data[..]).collect::<Vec<_>>(),
                [[0, 0], [2, 0]]
            );
        }
    }

    #[test]
    fn a_seek_lands_on_the_keyframe_before_with_and_without_an_index() {
        for (indexed, open) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut reader = Matroska::open(film(&[], indexed, open), GO_ON).unwrap();
            for (target, expected) in [
                (2_950, 2_000),
                (0, 0),
                (1_999, 0),
                (2_000, 2_000),
                (-5, 0),
                (i64::MAX / MS, 2_000),
            ] {
                reader.seek(target * MS, GO_ON).unwrap();
                let packet = reader.next_packet(GO_ON).unwrap().unwrap();
                assert!(packet.key);
                assert_eq!(packet.pts_ns / MS, expected, "{target} {indexed} {open}");
            }
        }
    }

    #[test]
    fn a_stripped_prefix_is_put_back_and_compression_is_refused() {
        let encoding = |algorithm: u8| {
            let compression = [element(0x4254, &[algorithm]), element(0x4255, &[7, 8])].concat();
            element(0x6D80, &element(0x6240, &element(0x5034, &compression)))
        };
        let mut reader = Matroska::open(film(&encoding(3), true, false), GO_ON).unwrap();
        let packet = reader.next_packet(GO_ON).unwrap().unwrap();
        assert_eq!(packet.data, [7, 8, 0, 0]);
        let zlib = Matroska::open(film(&encoding(0), true, false), GO_ON);
        assert_eq!(zlib.err(), Some(Error::Unsupported));
    }

    #[test]
    fn only_sound_is_unsupported_and_no_track_is_damage() {
        let sound = element(0xAE, &[element(0xD7, &[1]), element(0x83, &[2])].concat());
        assert_eq!(video_track(&sound).err(), Some(Error::Unsupported));
        for damaged in [&[][..], &[0xAE, 0xFF], &element(0xAE, &[])] {
            assert_eq!(video_track(damaged).err(), Some(Error::Corrupt));
        }
    }

    #[test]
    fn a_file_that_was_cut_off_plays_to_its_last_whole_packet() {
        let whole = film(&[], false, false);
        let mut fewer = usize::MAX;
        for end in (1..whole.len()).rev().step_by(7) {
            let Ok(mut reader) = Matroska::open(whole[..end].to_vec(), GO_ON) else {
                continue;
            };
            let count = std::iter::from_fn(|| reader.next_packet(GO_ON).ok().flatten()).count();
            assert!(count <= fewer);
            fewer = count;
        }
        assert_eq!(fewer, 0);
    }

    #[test]
    fn garbage_ends_the_file_only_behind_the_last_cluster() {
        for (indexed, open) in [(true, false), (false, false), (false, true)] {
            let whole = film(&[], indexed, open);
            let clusters: Vec<usize> = (0..whole.len())
                .filter(|at| whole[*at..].starts_with(&id::CLUSTER.to_be_bytes()))
                .collect();
            assert_eq!(clusters.len(), 3);
            for (cluster, frames, expected) in [
                (Some(1), 10, Err(Error::Corrupt)),
                (
                    Some(2),
                    20,
                    if indexed {
                        Err(Error::Corrupt)
                    } else {
                        Ok(None)
                    },
                ),
                (None, 30, Ok(None)),
            ] {
                let mut bytes = whole.clone();
                match cluster {
                    // The start of a cluster is lost, and what is in it with it.
                    Some(cluster) => bytes[clusters[cluster]] = 0,
                    None => bytes.extend([0; 4096]),
                }
                // The segment has to cover what was added.
                let size = bytes.len() as u64 - 24;
                bytes[16..24].copy_from_slice(&(size | 1 << 56).to_be_bytes());
                let mut reader = Matroska::open(bytes, GO_ON).unwrap();
                reader.seek(0, GO_ON).unwrap();
                for _ in 0..frames {
                    assert!(reader.next_packet(GO_ON).unwrap().is_some());
                }
                let case = format!("{cluster:?} {indexed} {open}");
                assert_eq!(reader.next_packet(GO_ON), expected, "{case}");
                // A seek beyond it finds a keyframe in front of it.
                reader.seek(i64::MAX, GO_ON).unwrap();
                assert!(reader.next_packet(GO_ON).unwrap().unwrap().key, "{case}");
            }
        }
    }

    #[test]
    fn reading_stops_when_asked() {
        let opened = Matroska::open(film(&[], false, false), &|| true);
        assert_eq!(opened.err(), Some(Error::Cancelled));
        let mut reader = Matroska::open(film(&[], false, false), GO_ON).unwrap();
        assert_eq!(reader.next_packet(&|| true), Err(Error::Cancelled));
        assert_eq!(reader.seek(2_000 * MS, &|| true), Err(Error::Cancelled));
    }

    #[test]
    fn a_seek_in_a_long_recording_without_an_index_stays_near_the_target() {
        let track = [
            element(0xD7, &[1]),
            element(0x83, &[1]),
            element(0x86, b"V_AV1"),
            element(0xE0, &[]),
        ]
        .concat();
        // Three hours with one frame a second and a keyframe every 100 seconds.
        for open in [false, true] {
            let mut film = [element(id::EBML, &[]), open_ended(id::SEGMENT)].concat();
            film.extend(element(id::TRACKS, &element(0xAE, &track)));
            for second in 0..10_800_u32 {
                let flags = if second % 100 == 0 { 0x80 } else { 0 };
                let time = element(id::TIMESTAMP, &(second * 1000).to_be_bytes());
                let frame = element(id::SIMPLE_BLOCK, &block(1, 0, flags, &[7; 1500]));
                let body = [time, frame].concat();
                film.extend(match open {
                    true => [open_ended(id::CLUSTER), body].concat(),
                    false => element(id::CLUSTER, &body),
                });
            }
            let mut reader = Matroska::open(film, GO_ON).unwrap();
            for (target, expected) in [
                (10_799, 10_700),
                (10_000, 10_000),
                (5_099, 5_000),
                (99, 0),
                (0, 0),
                (1_000_000, 10_700),
            ] {
                let before = reader.read_bytes();
                reader.seek(target * 1000 * MS, GO_ON).unwrap();
                let packet = reader.next_packet(GO_ON).unwrap().unwrap();
                assert!(packet.key);
                assert_eq!(packet.pts_ns / MS, expected * 1000, "{target} {open}");
                let read = reader.read_bytes() - before;
                assert!(read < 16 << 20, "{read} for {target}");
            }
            assert_eq!(reader.seek(MS, &|| true), Err(Error::Cancelled));
        }
    }

    #[test]
    fn a_part_of_the_file_leads_to_the_next_keyframe() {
        for open in [false, true] {
            let mut reader = Matroska::open(film(&[], false, open), GO_ON).unwrap();
            // The second cluster has no keyframe, and none follows the third.
            for (part, expected) in [(0.0, 0), (0.1, 2_000), (0.5, 2_000), (0.9, 0), (0.0, 0)] {
                reader.seek_part(part, GO_ON).unwrap();
                let packet = reader.next_packet(GO_ON).unwrap().unwrap();
                assert!(packet.key);
                assert_eq!(packet.pts_ns / MS, expected, "{part} {open}");
            }
            assert_eq!(reader.seek_part(0.5, &|| true), Err(Error::Cancelled));
        }
    }

    #[test]
    fn a_rotation_is_read_from_the_projection() {
        for (roll, expected) in [(-90.0_f64, 90), (90.0, 270), (180.0, 180), (f64::NAN, 0)] {
            let projection = element(0x7670, &element(0x7675, &roll.to_be_bytes()));
            let video = element(0xE0, &projection);
            let entry = [
                element(0xD7, &[1]),
                element(0x83, &[1]),
                element(0x86, b"V_AV1"),
                video,
            ]
            .concat();
            assert_eq!(
                video_track(&element(0xAE, &entry)).unwrap().rotation,
                expected
            );
        }
    }

    /// Damages real and synthetic files in many ways and reads all there is. The
    /// amount of work has to stay bounded as well, which the counter shows.
    /// `VM_FUZZ_ROUNDS` and `VM_FUZZ_SEED` make it longer and different:
    /// `VM_FUZZ_ROUNDS=2000000 VM_FUZZ_SEED=7 cargo test --release damage`.
    #[test]
    fn damage_never_panics_or_runs_away() {
        let option = |name| {
            let value = std::env::var(name).ok();
            value.map(|value| value.parse::<u64>().expect("a number"))
        };
        let rounds = option("VM_FUZZ_ROUNDS").unwrap_or(10_000) as usize;
        let fixture = |name: &str| {
            let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../video/tests/fixtures/");
            std::fs::read(format!("{folder}{name}")).unwrap()
        };
        let sources = [
            film(&[], true, false),
            film(&[], false, true),
            fixture("h264.mkv"),
            fixture("live.mkv"),
            fixture("hevc10.mkv"),
        ];
        // xorshift, so that a failure can be repeated.
        let mut state = 0x2545_F491_4F6C_DD1D_u64 ^ option("VM_FUZZ_SEED").unwrap_or(0);
        let mut random = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let (mut opened, mut read) = (0, 0);
        for round in 0..rounds {
            let mut bytes = sources[round % sources.len()].clone();
            // Damage in the first part is more likely to matter.
            let area = if round % 2 == 0 {
                bytes.len()
            } else {
                512.min(bytes.len())
            };
            for _ in 0..=random(4) {
                let at = random(area);
                let end = (at + 1 + random(64)).min(bytes.len());
                match random(8) {
                    0 => bytes[at] = 0xFF,
                    1 => bytes[at] = 0,
                    2 => bytes[at] ^= 1 << random(8),
                    3 => bytes.truncate(at.max(1)),
                    // An unknown or an enormous size, where one is expected.
                    4 => bytes[at..end.min(at + 8)].fill([0xFF, 0x01][random(2)]),
                    // Elements that are missing, or there again.
                    5 => drop(bytes.drain(at..end)),
                    6 => {
                        let part = bytes[at..end].to_vec();
                        let to = random(bytes.len());
                        bytes.splice(to..to, part);
                    }
                    _ => bytes[at] = random(256) as u8,
                }
                if bytes.len() < area {
                    break;
                }
            }
            let size = bytes.len() as u64;
            let Ok(mut reader) = Matroska::open(bytes, GO_ON) else {
                continue;
            };
            opened += 1;
            let _ = parameter_sets(reader.track.codec, &reader.track.private);
            for target in [0, 700 * MS, i64::MAX] {
                let _ = reader.seek(target, GO_ON);
                for _ in 0..100 {
                    match reader.next_packet(GO_ON) {
                        Ok(Some(_)) => read += 1,
                        _ => break,
                    }
                }
            }
            assert!(reader.read_bytes() < 4_000 * size, "round {round}");
        }
        assert!(opened > rounds / 10 && read > 5 * rounds, "{opened} {read}");
    }

    #[test]
    fn numbers_of_every_length_are_read_and_impossible_ones_refused() {
        for length in 1..=8 {
            let mut bytes = [0xFF_u8; 8];
            bytes[0] = (0xFF_u16 >> (length - 1)) as u8;
            let largest = (1_u64 << (7 * length)) - 1;
            assert_eq!(number(&bytes, false), Some((largest, length)));
            assert_eq!(number(&bytes[..length], false), Some((largest, length)));
            assert_eq!(number(&bytes[..length - 1], false), None);
            assert_eq!(number(&bytes, true).is_some(), length <= 4);
        }
        assert_eq!(number(&[0; 9], false), None);
        assert_eq!(number(&[], false), None);
    }

    /// Anything that stands for eight megabytes of a file must not make this read
    /// gigabytes, however it is arranged.
    #[test]
    fn data_full_of_cluster_ids_is_not_read_over_and_over() {
        let mut bytes = film(&[], false, false);
        // Each looks like a cluster with one element that ends far away.
        let bait = [0x1F, 0x43, 0xB6, 0x75, 0x8F, 0xEC, 0x10, 0x20, 0, 0];
        while bytes.len() < 9 << 20 {
            bytes.extend(bait);
        }
        let size = bytes.len() as u64;
        let mut reader = Matroska::open(bytes, GO_ON).unwrap();
        for part in [0.0, 0.3, 0.9] {
            let _ = reader.seek_part(part, GO_ON);
        }
        let _ = reader.seek(i64::MAX, GO_ON);
        while let Ok(Some(_)) = reader.next_packet(GO_ON) {}
        let times = reader.read_bytes() / size;
        assert!(times < 40, "read {times} times");
    }

    #[test]
    fn parameter_sets_outside_the_record_are_refused() {
        let avc = [
            1, 100, 0, 31, 0xFF, 0xE1, 0, 3, 0x67, 1, 2, 1, 0, 3, 0x68, 3, 4,
        ];
        let (sets, length) = parameter_sets(Codec::H264, &avc).unwrap();
        assert_eq!((sets, length), (vec![&[0x67, 1, 2][..], &[0x68, 3, 4]], 4));
        for end in 0..avc.len() {
            assert_eq!(parameter_sets(Codec::H264, &avc[..end]), None);
        }
        assert_eq!(parameter_sets(Codec::Hevc, &[1; 22]), None);
        assert_eq!(parameter_sets(Codec::Hevc, &[0; 23]), None);
    }
}
