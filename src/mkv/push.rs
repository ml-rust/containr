//! Sans-I/O streaming Matroska and WebM demuxer.

use std::collections::{HashMap, VecDeque};

use crate::error::{Container, Error, Result};
use crate::mkv::block::{Lacing, block_header, lace};
use crate::mkv::cluster::MAX_LACED_BLOCK_SIZE;
use crate::mkv::ebml::{Element, child_path, header as ebml_header, indexed_path};
use crate::mkv::encoding::{Plan, frame_plans};
use crate::mkv::ids;
use crate::mkv::info::{EbmlHeader, SegmentInfo, parse_ebml_header, parse_info};
use crate::mkv::segment::MAX_ELEMENT_SIZE;
use crate::mkv::tracks::parse_tracks;
use crate::packet::{Lace, Packet};
use crate::push::{OwnedPacket, PushStatus, StreamBuffer};
use crate::track::{Timebase, Track};

#[derive(Clone, Debug)]
struct ClusterState {
    segment_end: Option<u64>,
    cluster_end: Option<u64>,
    cluster_index: u32,
    timestamp: Option<u64>,
    simple_count: usize,
    group_count: usize,
}

#[derive(Debug)]
enum AfterSkip {
    SeekSegment,
    Segment { end: Option<u64> },
    Cluster(ClusterState),
}

#[derive(Debug)]
enum BodyTarget {
    Ebml,
    Info { segment_end: Option<u64> },
    Tracks { segment_end: Option<u64> },
    ClusterTimestamp { cluster: ClusterState },
    SimpleBlock { cluster: ClusterState },
    BlockGroup { cluster: ClusterState },
}

#[derive(Debug)]
enum State {
    EbmlHeader,
    SeekSegment,
    Segment {
        end: Option<u64>,
    },
    Cluster(ClusterState),
    Skip {
        remaining: u64,
        next: Box<AfterSkip>,
    },
    ReadBody {
        id: u32,
        offset: u64,
        header_len: u64,
        size: u64,
        path: String,
        target: BodyTarget,
    },
    Done,
}

/// A sans-I/O streaming demuxer for Matroska and WebM.
///
/// Feed chunks of any size (including 1 byte at a time) to
/// [`PushDemuxer::push_bytes`], then drain decoded packets with
/// [`PushDemuxer::pop_packet`]. Call [`PushDemuxer::finish`] at end of stream.
#[derive(Debug)]
pub struct PushDemuxer {
    buf: StreamBuffer,
    state: State,
    ebml: Option<EbmlHeader>,
    info: SegmentInfo,
    seen_info: bool,
    segment_data: Option<u64>,
    tracks: Option<Vec<Track>>,
    decoders: Vec<(u32, Plan)>,
    next_index: HashMap<u32, u64>,
    cluster_count: u32,
    output: VecDeque<OwnedPacket>,
}

impl PushDemuxer {
    /// Create a new streaming Matroska/WebM demuxer capped at `max_buffered_bytes`.
    pub fn new(max_buffered_bytes: usize) -> Self {
        Self {
            buf: StreamBuffer::new(max_buffered_bytes),
            state: State::EbmlHeader,
            ebml: None,
            info: SegmentInfo::default(),
            seen_info: false,
            segment_data: None,
            tracks: None,
            decoders: Vec::new(),
            next_index: HashMap::new(),
            cluster_count: 0,
            output: VecDeque::new(),
        }
    }

    /// Ingest `chunk` and advance the demuxer state machine.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Result<PushStatus> {
        if matches!(self.state, State::Done) {
            return Ok(PushStatus::EndOfStream);
        }
        let mut offset = 0usize;
        while offset < chunk.len() {
            let avail = chunk.len() - offset;
            if let State::Skip { remaining, .. } = self.state
                && self.buf.len() == 0
            {
                let skip = usize::try_from(remaining).unwrap_or(avail).min(avail);
                if skip > 0 {
                    self.buf.advance_offset(skip as u64);
                    self.advance_skip(skip as u64);
                    offset += skip;
                    continue;
                }
            }
            let room = self
                .buf
                .max_buffered_bytes()
                .saturating_sub(self.buf.len())
                .max(1);
            let take = avail.min(room);
            self.buf.push(
                &chunk[offset..offset + take],
                Container::Matroska,
                "Segment",
            )?;
            offset += take;
            self.pump()?;
        }
        self.pump()?;
        Ok(self.status())
    }

    /// Signal end of stream and check that no element is truncated.
    pub fn finish(&mut self) -> Result<PushStatus> {
        if matches!(self.state, State::Done) {
            return Ok(PushStatus::EndOfStream);
        }
        self.pump()?;
        match &self.state {
            State::Segment { end: None } => {
                self.state = State::Done;
                Ok(PushStatus::EndOfStream)
            }
            State::Segment { end: Some(end) } => {
                if self.buf.consumed_offset() < *end {
                    return Err(Error::mkv_malformed(
                        "Segment",
                        self.buf.consumed_offset(),
                        "stream ended before the Segment finished",
                    ));
                }
                self.state = State::Done;
                Ok(PushStatus::EndOfStream)
            }
            State::Cluster(c) if c.cluster_end.is_none() => {
                self.state = State::Done;
                Ok(PushStatus::EndOfStream)
            }
            State::ReadBody { path, offset, .. } => Err(Error::mkv_malformed(
                path.clone(),
                *offset,
                "stream ended before the element finished",
            )),
            State::Skip { .. } => Err(Error::mkv_malformed(
                "Segment",
                self.buf.consumed_offset(),
                "stream ended while skipping an element",
            )),
            State::Cluster(_) => Err(Error::mkv_malformed(
                "Segment/Cluster",
                self.buf.consumed_offset(),
                "stream ended before the Cluster finished",
            )),
            State::EbmlHeader => Err(Error::mkv_missing("EBML")),
            State::SeekSegment => Err(Error::mkv_missing("Segment")),
            State::Done => Ok(PushStatus::EndOfStream),
        }
    }

    /// Pop the next ready packet, if any.
    pub fn pop_packet(&mut self) -> Option<OwnedPacket> {
        self.output.pop_front()
    }

    /// The parsed tracks, once `Segment/Tracks` has been decoded.
    pub fn tracks(&self) -> Option<&[Track]> {
        self.tracks.as_deref()
    }

    /// The parsed EBML header, once decoded.
    pub fn ebml_header(&self) -> Option<&EbmlHeader> {
        self.ebml.as_ref()
    }

    /// The parsed `Segment/Info` metadata (defaults until `Info` arrives).
    pub fn info(&self) -> &SegmentInfo {
        &self.info
    }

    fn status(&self) -> PushStatus {
        if matches!(self.state, State::Done) {
            PushStatus::EndOfStream
        } else if self.tracks.is_some() {
            PushStatus::TracksReady
        } else {
            PushStatus::NeedMoreData
        }
    }

    fn advance_skip(&mut self, skipped: u64) {
        let transition = if let State::Skip { remaining, next } = &mut self.state {
            *remaining = remaining.saturating_sub(skipped);
            if *remaining == 0 {
                Some(std::mem::replace(next.as_mut(), AfterSkip::SeekSegment))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(after) = transition {
            self.state = after_skip_state(after);
        }
    }

    fn pump(&mut self) -> Result<()> {
        loop {
            let progressed = match &self.state {
                State::EbmlHeader => self.pump_ebml_header()?,
                State::SeekSegment => self.pump_seek_segment()?,
                State::Segment { end } => self.pump_segment(*end)?,
                State::Cluster(cluster) => self.pump_cluster(cluster.clone())?,
                State::Skip { .. } => self.pump_skip(),
                State::ReadBody { .. } => self.pump_read_body()?,
                State::Done => false,
            };
            if !progressed {
                break;
            }
        }
        Ok(())
    }

    fn pump_ebml_header(&mut self) -> Result<bool> {
        let offset = self.buf.consumed_offset();
        let Some(hdr) = ebml_header(self.buf.as_slice(), offset, "EBML")? else {
            return Ok(false);
        };
        if hdr.id != ids::EBML {
            return Err(Error::mkv_malformed(
                "EBML",
                offset,
                format!(
                    "the input starts with element {:#X}, not the EBML header {:#X}",
                    hdr.id,
                    ids::EBML
                ),
            ));
        }
        let size = hdr.known_size("EBML", offset)?;
        let limit = MAX_ELEMENT_SIZE.min(self.buf.max_buffered_bytes() as u64);
        if size > limit {
            return Err(Error::mkv_too_large("EBML", size, limit));
        }
        self.buf.consume(hdr.len as usize);
        self.state = State::ReadBody {
            id: hdr.id,
            offset,
            header_len: hdr.len,
            size,
            path: "EBML".to_owned(),
            target: BodyTarget::Ebml,
        };
        Ok(true)
    }

    fn pump_seek_segment(&mut self) -> Result<bool> {
        let offset = self.buf.consumed_offset();
        let Some(hdr) = ebml_header(self.buf.as_slice(), offset, "Segment")? else {
            return Ok(false);
        };
        match hdr.id {
            ids::SEGMENT => {
                self.buf.consume(hdr.len as usize);
                let data = self.buf.consumed_offset();
                self.segment_data = Some(data);
                let end = hdr.size.map(|s| data.saturating_add(s));
                self.state = State::Segment { end };
                Ok(true)
            }
            ids::VOID | ids::CRC32 => {
                let size = hdr.known_size("Segment", offset)?;
                self.buf.consume(hdr.len as usize);
                self.state = if size == 0 {
                    State::SeekSegment
                } else {
                    State::Skip {
                        remaining: size,
                        next: Box::new(AfterSkip::SeekSegment),
                    }
                };
                Ok(true)
            }
            other => Err(Error::mkv_malformed(
                "Segment",
                offset,
                format!("element {other:#X} follows the EBML header, not a Segment"),
            )),
        }
    }

    fn pump_segment(&mut self, segment_end: Option<u64>) -> Result<bool> {
        let offset = self.buf.consumed_offset();
        if segment_end.is_some_and(|end| offset >= end) {
            self.state = State::Done;
            return Ok(true);
        }
        let Some(hdr) = ebml_header(self.buf.as_slice(), offset, "Segment")? else {
            return Ok(false);
        };
        if matches!(hdr.id, ids::EBML | ids::SEGMENT) {
            self.state = State::Done;
            return Ok(true);
        }
        if hdr.id == ids::CLUSTER {
            self.cluster_count = self.cluster_count.saturating_add(1);
            self.buf.consume(hdr.len as usize);
            let body_start = self.buf.consumed_offset();
            let cluster_end = hdr.size.map(|s| body_start.saturating_add(s));
            self.state = State::Cluster(ClusterState {
                segment_end,
                cluster_end,
                cluster_index: self.cluster_count,
                timestamp: None,
                simple_count: 0,
                group_count: 0,
            });
            return Ok(true);
        }
        let path = child_path("Segment", hdr.id);
        let size = hdr.known_size(&path, offset)?;
        match hdr.id {
            ids::INFO => {
                if self.seen_info {
                    return Err(Error::mkv_malformed(
                        "Segment/Info",
                        offset,
                        "a second Info follows the first",
                    ));
                }
                self.enter_read_body(
                    hdr.id,
                    offset,
                    hdr.len,
                    size,
                    path,
                    MAX_ELEMENT_SIZE,
                    BodyTarget::Info { segment_end },
                )?;
            }
            ids::TRACKS => {
                if self.tracks.is_some() {
                    return Err(Error::mkv_malformed(
                        "Segment/Tracks",
                        offset,
                        "a second Tracks follows the first",
                    ));
                }
                self.enter_read_body(
                    hdr.id,
                    offset,
                    hdr.len,
                    size,
                    path,
                    MAX_ELEMENT_SIZE,
                    BodyTarget::Tracks { segment_end },
                )?;
            }
            _ => {
                self.buf.consume(hdr.len as usize);
                self.state = if size == 0 {
                    State::Segment { end: segment_end }
                } else {
                    State::Skip {
                        remaining: size,
                        next: Box::new(AfterSkip::Segment { end: segment_end }),
                    }
                };
            }
        }
        Ok(true)
    }

    fn pump_cluster(&mut self, mut cluster: ClusterState) -> Result<bool> {
        let offset = self.buf.consumed_offset();
        if cluster.cluster_end.is_some_and(|end| offset >= end) {
            self.state = State::Segment {
                end: cluster.segment_end,
            };
            return Ok(true);
        }
        if cluster.segment_end.is_some_and(|end| offset >= end) {
            self.state = State::Done;
            return Ok(true);
        }
        let cluster_path = indexed_path("Segment", ids::CLUSTER, cluster.cluster_index as usize);
        let Some(hdr) = ebml_header(self.buf.as_slice(), offset, &cluster_path)? else {
            return Ok(false);
        };
        if cluster.cluster_end.is_none() && ids::ends_unknown_cluster(hdr.id) {
            self.state = State::Segment {
                end: cluster.segment_end,
            };
            return Ok(true);
        }
        let path = child_path(&cluster_path, hdr.id);
        let size = hdr.known_size(&path, offset)?;
        match hdr.id {
            ids::TIMESTAMP => {
                self.enter_read_body(
                    hdr.id,
                    offset,
                    hdr.len,
                    size,
                    path,
                    8,
                    BodyTarget::ClusterTimestamp { cluster },
                )?;
            }
            ids::SIMPLE_BLOCK => {
                cluster.simple_count += 1;
                let block_path =
                    indexed_path(&cluster_path, ids::SIMPLE_BLOCK, cluster.simple_count);
                self.enter_read_body(
                    hdr.id,
                    offset,
                    hdr.len,
                    size,
                    block_path,
                    MAX_LACED_BLOCK_SIZE,
                    BodyTarget::SimpleBlock { cluster },
                )?;
            }
            ids::BLOCK_GROUP => {
                cluster.group_count += 1;
                let group_path = indexed_path(&cluster_path, ids::BLOCK_GROUP, cluster.group_count);
                self.enter_read_body(
                    hdr.id,
                    offset,
                    hdr.len,
                    size,
                    group_path,
                    MAX_LACED_BLOCK_SIZE,
                    BodyTarget::BlockGroup { cluster },
                )?;
            }
            _ => {
                self.buf.consume(hdr.len as usize);
                self.state = if size == 0 {
                    State::Cluster(cluster)
                } else {
                    State::Skip {
                        remaining: size,
                        next: Box::new(AfterSkip::Cluster(cluster)),
                    }
                };
            }
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn enter_read_body(
        &mut self,
        id: u32,
        offset: u64,
        header_len: u64,
        size: u64,
        path: String,
        type_limit: u64,
        target: BodyTarget,
    ) -> Result<()> {
        let limit = type_limit.min(self.buf.max_buffered_bytes() as u64);
        if size > limit {
            return Err(Error::mkv_too_large(path, size, limit));
        }
        self.buf.consume(header_len as usize);
        self.state = State::ReadBody {
            id,
            offset,
            header_len,
            size,
            path,
            target,
        };
        Ok(())
    }

    fn pump_skip(&mut self) -> bool {
        let State::Skip { remaining, .. } = self.state else {
            return false;
        };
        let take = (self.buf.len() as u64).min(remaining);
        if take == 0 {
            return false;
        }
        self.buf.consume(take as usize);
        self.advance_skip(take);
        true
    }

    fn pump_read_body(&mut self) -> Result<bool> {
        let ready =
            matches!(&self.state, State::ReadBody { size, .. } if (self.buf.len() as u64) >= *size);
        if !ready {
            return Ok(false);
        }
        let State::ReadBody {
            id,
            offset,
            header_len,
            size,
            path,
            target,
        } = std::mem::replace(&mut self.state, State::Done)
        else {
            return Ok(false);
        };
        let len = size as usize;
        let bytes = self.buf.as_slice().get(..len).unwrap_or(&[]).to_vec();
        self.buf.consume(len);
        let body_offset = offset.saturating_add(header_len);
        let elem = Element {
            id,
            offset,
            body_offset,
            body: &bytes,
        };

        match target {
            BodyTarget::Ebml => {
                self.ebml = Some(parse_ebml_header(&elem)?);
                self.state = State::SeekSegment;
            }
            BodyTarget::Info { segment_end } => {
                self.info = parse_info(&elem)?;
                self.seen_info = true;
                self.state = State::Segment { end: segment_end };
            }
            BodyTarget::Tracks { segment_end } => {
                let ns = u32::try_from(self.info.timestamp_scale).unwrap_or(u32::MAX);
                let tracks = parse_tracks(&elem, Timebase::from_nanoseconds(ns))?;
                self.decoders = frame_plans(&tracks);
                self.tracks = Some(tracks);
                self.state = State::Segment { end: segment_end };
            }
            BodyTarget::ClusterTimestamp { mut cluster } => {
                cluster.timestamp = Some(elem.uint(&path)?);
                self.state = State::Cluster(cluster);
            }
            BodyTarget::SimpleBlock { cluster } => {
                let ts = cluster_ts(cluster.timestamp, &path, offset)?;
                self.emit_block(body_offset, &bytes, &path, ts, true, false, None, None)?;
                self.state = State::Cluster(cluster);
            }
            BodyTarget::BlockGroup { cluster } => {
                let ts = cluster_ts(cluster.timestamp, &path, offset)?;
                self.emit_block_group(&elem, &path, ts)?;
                self.state = State::Cluster(cluster);
            }
        }
        Ok(true)
    }

    fn emit_block_group(&mut self, group: &Element<'_>, path: &str, cluster_ts: u64) -> Result<()> {
        let mut block: Option<(u64, &[u8])> = None;
        let mut keyframe = true;
        let mut block_duration: Option<u64> = None;
        let mut discard_padding: Option<i64> = None;
        for child in group.children(path) {
            let child = child?;
            let child_at = child_path(path, child.id);
            match child.id {
                ids::BLOCK if block.is_some() => {
                    return Err(Error::mkv_malformed(
                        child_at,
                        child.offset,
                        "a second Block follows the first in one BlockGroup",
                    ));
                }
                ids::BLOCK => block = Some((child.body_offset, child.body)),
                ids::BLOCK_DURATION => block_duration = Some(child.uint(&child_at)?),
                ids::DISCARD_PADDING => discard_padding = Some(child.int(&child_at)?),
                ids::REFERENCE_BLOCK => keyframe = false,
                _ => {}
            }
        }
        let Some((block_offset, block_bytes)) = block else {
            return Err(Error::mkv_missing(format!("{path}/Block")));
        };
        let block_path = format!("{path}/Block");
        self.emit_block(
            block_offset,
            block_bytes,
            &block_path,
            cluster_ts,
            false,
            keyframe,
            block_duration,
            discard_padding,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_block(
        &mut self,
        body_offset: u64,
        bytes: &[u8],
        path: &str,
        cluster_ts: u64,
        simple: bool,
        group_keyframe: bool,
        block_duration: Option<u64>,
        discard_padding: Option<i64>,
    ) -> Result<()> {
        let malformed = |reason: String| Error::mkv_malformed(path, body_offset, reason);
        let header = block_header(bytes)
            .map_err(malformed)?
            .ok_or_else(|| malformed("the block ends inside its header".to_owned()))?;
        let timestamp = i64::try_from(cluster_ts)
            .ok()
            .and_then(|ts| ts.checked_add(i64::from(header.relative)))
            .ok_or_else(|| {
                malformed(format!(
                    "the Cluster Timestamp {cluster_ts} plus {} overflows 63 bits",
                    header.relative
                ))
            })?;
        let track_id = u32::try_from(header.track).map_err(|_| {
            Error::mkv_malformed(
                path,
                body_offset,
                format!("track number {} exceeds u32", header.track),
            )
        })?;
        let sync = if simple {
            header.keyframe()
        } else {
            group_keyframe
        };
        let discardable = header.discardable();
        let data = bytes.get(header.len..).unwrap_or(&[]);
        let lacing = header.lacing();
        if lacing == Lacing::None {
            self.push_frame(
                track_id,
                timestamp,
                block_duration,
                sync,
                discardable,
                discard_padding,
                None,
                body_offset.saturating_add(header.len as u64),
                data.to_vec(),
            )?;
            return Ok(());
        }

        let lace_frames = lace(lacing, data).map_err(malformed)?;
        let count = lace_frames.sizes.len();
        let mut rel = lace_frames.header_len;
        let mut file_offset = body_offset
            .saturating_add(header.len as u64)
            .saturating_add(lace_frames.header_len as u64);
        for (idx, &size_u64) in lace_frames.sizes.iter().enumerate() {
            let size = usize::try_from(size_u64)
                .map_err(|_| Error::mkv_too_large(path, size_u64, u64::from(u32::MAX)))?;
            let end = rel
                .checked_add(size)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| malformed("lace frame runs past block body".to_owned()))?;
            let frame_bytes = data.get(rel..end).unwrap_or(&[]).to_vec();
            let padding =
                discard_padding.filter(|&p| if p < 0 { idx == 0 } else { idx + 1 == count });
            self.push_frame(
                track_id,
                timestamp,
                block_duration,
                sync,
                discardable,
                padding,
                Some(Lace {
                    index: idx as u16,
                    count: count as u16,
                }),
                file_offset,
                frame_bytes,
            )?;
            rel = end;
            file_offset = file_offset.saturating_add(size_u64);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_frame(
        &mut self,
        track_id: u32,
        timestamp: i64,
        block_duration: Option<u64>,
        sync: bool,
        discardable: bool,
        discard_padding: Option<i64>,
        lace: Option<Lace>,
        offset: u64,
        mut data: Vec<u8>,
    ) -> Result<()> {
        let size = u32::try_from(data.len())
            .map_err(|_| Error::mkv_too_large("block", data.len() as u64, u64::from(u32::MAX)))?;
        let default_duration = self
            .tracks
            .as_ref()
            .and_then(|tracks| tracks.iter().find(|t| t.id == track_id))
            .and_then(|track| track.matroska.as_ref())
            .and_then(|mkv| mkv.default_duration);
        let (shift, duration) = lace_timing(
            lace,
            block_duration,
            default_duration,
            self.info.timestamp_scale,
        );
        let pts = timestamp.checked_add(shift).ok_or_else(|| {
            Error::mkv_inconsistent(
                "Segment/Cluster",
                format!(
                    "the block timestamp {timestamp} plus the lace offset {shift} overflows 64 bits"
                ),
            )
        })?;
        let entry = self.next_index.entry(track_id).or_insert(0);
        let index = *entry;
        *entry = entry.saturating_add(1);
        if let Some(track) = self
            .tracks
            .as_mut()
            .and_then(|tracks| tracks.iter_mut().find(|t| t.id == track_id))
        {
            track.sample_count = *entry;
        }
        let packet = Packet {
            track_id,
            index,
            dts: None,
            pts,
            duration,
            sync,
            discardable,
            discard_padding,
            lace,
            offset,
            size,
            description_index: 1,
        };
        if let Some((_, plan)) = self.decoders.iter().find(|(id, _)| *id == track_id) {
            plan.decode_frame(&packet, &mut data)?;
        }
        self.output.push_back(OwnedPacket { packet, data });
        Ok(())
    }
}

fn cluster_ts(timestamp: Option<u64>, path: &str, offset: u64) -> Result<u64> {
    timestamp.ok_or_else(|| {
        Error::mkv_malformed(
            path,
            offset,
            "a block precedes the Cluster Timestamp, so its timestamp is unknown",
        )
    })
}

fn after_skip_state(after: AfterSkip) -> State {
    match after {
        AfterSkip::SeekSegment => State::SeekSegment,
        AfterSkip::Segment { end } => State::Segment { end },
        AfterSkip::Cluster(cluster) => State::Cluster(cluster),
    }
}

fn lace_timing(
    lace: Option<Lace>,
    block_duration: Option<u64>,
    default_duration: Option<u64>,
    scale: u64,
) -> (i64, Option<u64>) {
    let (index, count) = lace.map_or((0u128, 1u128), |lace| {
        (u128::from(lace.index), u128::from(lace.count))
    });
    let (numerator, denominator) = match (block_duration, default_duration) {
        (Some(ticks), _) => (u128::from(ticks), count),
        (None, Some(nanoseconds)) => (u128::from(nanoseconds), u128::from(scale)),
        (None, None) => return (0, None),
    };
    if denominator == 0 {
        return (0, None);
    }
    let start = index * numerator / denominator;
    let end = (index + 1) * numerator / denominator;
    let shift = i64::try_from(start).unwrap_or(i64::MAX);
    let duration = u64::try_from(end.saturating_sub(start)).ok();
    (shift, duration)
}
