//! Sans-I/O streaming MP4 and fragmented MP4 demuxer.

use std::collections::{HashMap, VecDeque};

use mp4_atom::Ftyp;

use crate::error::{Container, Error, Result};
use crate::mp4::boxes::RawBox;
use crate::mp4::demuxer::{MAX_FTYP_SIZE, MAX_MOOV_SIZE, MAX_SIDX_BOXES};
use crate::mp4::fragment::{
    MAX_FRAGMENT_SAMPLES, MAX_MOOF_SIZE, MAX_SIDX_SIZE, SegmentIndex, parse_moof, parse_sidx,
};
use crate::mp4::moov::{Movie, parse_moov};
use crate::mp4::tables::SampleCursor;
use crate::packet::Packet;
use crate::push::{OwnedPacket, PushStatus, StreamBuffer};
use crate::track::{FourCc, Track};

#[derive(Debug)]
struct PendingSample {
    packet: Packet,
}

/// A track whose sample tables are read as its samples arrive.
#[derive(Debug)]
struct TableSamples {
    next: Packet,
    rest: SampleCursor,
}

#[derive(Debug)]
enum State {
    Header,
    Box {
        kind: FourCc,
        offset: u64,
        box_len: u64,
    },
    Skip {
        kind: FourCc,
        offset: u64,
        remaining: u64,
    },
    Mdat {
        remaining: Option<u64>,
    },
    Done,
}

/// A sans-I/O streaming demuxer for MP4 and fragmented MP4.
///
/// Feed chunks of any size (including 1 byte at a time) to
/// [`PushDemuxer::push_bytes`], then drain decoded packets with
/// [`PushDemuxer::pop_packet`]. Call [`PushDemuxer::finish`] at end of stream.
///
/// The `moov` box must come before the media data, as in fragmented files and
/// those written with `faststart`. Otherwise `push_bytes` returns an error once
/// `moov` arrives: the media data has gone by, and [`Demuxer`] can read the file.
///
/// [`Demuxer`]: crate::mp4::Demuxer
#[derive(Debug)]
pub struct PushDemuxer {
    buf: StreamBuffer,
    state: State,
    major_brand: Option<FourCc>,
    compatible_brands: Vec<FourCc>,
    movie: Option<Movie>,
    segment_index: Vec<SegmentIndex>,
    running_dts: HashMap<u32, i64>,
    next_index: HashMap<u32, u64>,
    prev_implicit_offset: Option<u64>,
    /// Samples of `moov`, one read ahead for each track.
    table_samples: Vec<TableSamples>,
    /// Samples of fragments, and of tracks whose chunks are out of order.
    pending_samples: VecDeque<PendingSample>,
    total_fragment_samples: usize,
    active: Option<(PendingSample, Vec<u8>)>,
    output: VecDeque<OwnedPacket>,
    tracks_ready: bool,
}

impl PushDemuxer {
    /// Create a new streaming MP4/fMP4 demuxer capped at `max_buffered_bytes`.
    pub fn new(max_buffered_bytes: usize) -> Self {
        Self {
            buf: StreamBuffer::new(max_buffered_bytes),
            state: State::Header,
            major_brand: None,
            compatible_brands: Vec::new(),
            movie: None,
            segment_index: Vec::new(),
            running_dts: HashMap::new(),
            next_index: HashMap::new(),
            prev_implicit_offset: None,
            table_samples: Vec::new(),
            pending_samples: VecDeque::new(),
            total_fragment_samples: 0,
            active: None,
            output: VecDeque::new(),
            tracks_ready: false,
        }
    }

    /// Ingest `chunk` and advance the demuxer state machine.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Result<PushStatus> {
        if matches!(self.state, State::Done) {
            return Ok(PushStatus::EndOfStream);
        }
        let mut offset = 0usize;
        while offset < chunk.len() {
            let room = self
                .buf
                .max_buffered_bytes()
                .saturating_sub(self.buf.len())
                .max(1);
            let avail = chunk.len() - offset;
            // When streaming `mdat`, feed bytes incrementally so we never fill
            // the buffer with an entire `mdat` box.
            let take = match self.state {
                State::Mdat { remaining } => {
                    let bounded =
                        remaining.map_or(avail, |r| usize::try_from(r).unwrap_or(avail).min(avail));
                    bounded.min(room).max(1).min(avail)
                }
                State::Skip { remaining, .. } => {
                    let skip = usize::try_from(remaining).unwrap_or(avail).min(avail);
                    if self.buf.len() == 0 && skip > 0 {
                        // Fast-path: skip directly without copying into StreamBuffer.
                        self.buf.advance_offset(skip as u64);
                        self.advance_skip(skip as u64);
                        offset += skip;
                        continue;
                    }
                    avail.min(room)
                }
                _ => avail.min(room),
            };
            self.buf
                .push(&chunk[offset..offset + take], Container::Mp4, "stream")?;
            offset += take;
            self.pump()?;
        }
        self.pump()?;
        Ok(self.status())
    }

    /// Signal end of stream and validate that no box or sample is truncated.
    pub fn finish(&mut self) -> Result<PushStatus> {
        if matches!(self.state, State::Done) {
            return Ok(PushStatus::EndOfStream);
        }
        self.pump()?;
        match self.state {
            State::Header => {
                if self.buf.len() > 0 {
                    return Err(Error::mp4_malformed(
                        "top-level box",
                        self.buf.consumed_offset(),
                        format!("{} trailing bytes do not form a box header", self.buf.len()),
                    ));
                }
                if self.active.is_some() {
                    return Err(Error::mp4_malformed(
                        "mdat",
                        self.buf.consumed_offset(),
                        "stream ended inside a sample",
                    ));
                }
                self.end()
            }
            State::Mdat { remaining: None } => {
                if self.active.is_some() {
                    return Err(Error::mp4_malformed(
                        "mdat",
                        self.buf.consumed_offset(),
                        "stream ended inside a sample",
                    ));
                }
                self.end()
            }
            State::Box { kind, offset, .. } => Err(Error::mp4_malformed(
                kind.to_string(),
                offset,
                "stream ended before the box finished",
            )),
            State::Skip { kind, offset, .. } => Err(Error::mp4_malformed(
                kind.to_string(),
                offset,
                "stream ended before the box finished",
            )),
            State::Mdat { remaining: Some(_) } => Err(Error::mp4_malformed(
                "mdat",
                self.buf.consumed_offset(),
                "stream ended before the box finished",
            )),
            State::Done => Ok(PushStatus::EndOfStream),
        }
    }

    /// Pop the next ready packet, if any.
    pub fn pop_packet(&mut self) -> Option<OwnedPacket> {
        self.output.pop_front()
    }

    /// The parsed tracks, once `moov` has been decoded.
    pub fn tracks(&self) -> Option<&[Track]> {
        self.movie.as_ref().map(|m| m.tracks.as_slice())
    }

    /// Top-level `sidx` segment indexes seen so far, in stream order.
    pub fn segment_index(&self) -> &[SegmentIndex] {
        &self.segment_index
    }

    /// The `ftyp` major brand, once parsed.
    pub fn major_brand(&self) -> Option<FourCc> {
        self.major_brand
    }

    /// The `ftyp` compatible brands, once parsed.
    pub fn compatible_brands(&self) -> &[FourCc] {
        &self.compatible_brands
    }

    fn status(&self) -> PushStatus {
        if matches!(self.state, State::Done) {
            PushStatus::EndOfStream
        } else if self.tracks_ready {
            PushStatus::TracksReady
        } else {
            PushStatus::NeedMoreData
        }
    }

    fn advance_skip(&mut self, skipped: u64) {
        if let State::Skip { remaining, .. } = &mut self.state {
            *remaining = remaining.saturating_sub(skipped);
            if *remaining == 0 {
                self.state = State::Header;
            }
        }
    }

    fn pump(&mut self) -> Result<()> {
        loop {
            let progressed = match self.state {
                State::Header => self.pump_header()?,
                State::Box {
                    kind,
                    offset,
                    box_len,
                } => self.pump_box(kind, offset, box_len)?,
                State::Skip {
                    kind,
                    offset,
                    remaining,
                } => self.pump_skip(kind, offset, remaining),
                State::Mdat { remaining } => self.pump_mdat(remaining)?,
                State::Done => false,
            };
            if !progressed {
                break;
            }
        }
        Ok(())
    }

    fn pump_header(&mut self) -> Result<bool> {
        let offset = self.buf.consumed_offset();
        let Some((kind, total_len, header_len)) = parse_top_header(self.buf.as_slice(), offset)?
        else {
            return Ok(false);
        };
        let path = kind.to_string();
        match &kind.0 {
            b"ftyp" | b"moov" | b"sidx" | b"moof" => {
                let Some(box_len) = total_len else {
                    return Err(Error::mp4_malformed(
                        path,
                        offset,
                        "metadata box cannot have size 0 in a stream",
                    ));
                };
                let type_limit = match &kind.0 {
                    b"ftyp" => MAX_FTYP_SIZE,
                    b"moov" => MAX_MOOV_SIZE,
                    b"sidx" => MAX_SIDX_SIZE,
                    _ => MAX_MOOF_SIZE,
                };
                let limit = type_limit.min(self.buf.max_buffered_bytes() as u64);
                if box_len > limit {
                    return Err(Error::mp4_too_large(path, box_len, limit));
                }
                self.state = State::Box {
                    kind,
                    offset,
                    box_len,
                };
                Ok(true)
            }
            b"mdat" => {
                self.buf.consume(header_len);
                let remaining = total_len.map(|len| len.saturating_sub(header_len as u64));
                self.state = State::Mdat { remaining };
                Ok(true)
            }
            _ => {
                self.buf.consume(header_len);
                match total_len {
                    Some(len) => {
                        let body = len.saturating_sub(header_len as u64);
                        self.state = if body == 0 {
                            State::Header
                        } else {
                            State::Skip {
                                kind,
                                offset,
                                remaining: body,
                            }
                        };
                    }
                    None => {
                        self.state = State::Mdat { remaining: None };
                    }
                }
                Ok(true)
            }
        }
    }

    fn pump_box(&mut self, kind: FourCc, offset: u64, box_len: u64) -> Result<bool> {
        if (self.buf.len() as u64) < box_len {
            return Ok(false);
        }
        let len = box_len as usize;
        let bytes = self.buf.as_slice().get(..len).unwrap_or(&[]).to_vec();
        self.buf.consume(len);
        self.state = State::Header;

        match &kind.0 {
            b"ftyp" if self.major_brand.is_none() => {
                let ftyp = RawBox::whole(&bytes, offset, "ftyp")?.decode::<Ftyp>("ftyp")?;
                self.major_brand = Some(FourCc(ftyp.major_brand.into()));
                self.compatible_brands = ftyp
                    .compatible_brands
                    .into_iter()
                    .map(|b| FourCc(b.into()))
                    .collect();
            }
            b"moov" => {
                if self.movie.is_some() {
                    return Err(Error::mp4_malformed(
                        "moov",
                        offset,
                        "a second moov box follows the first",
                    ));
                }
                let movie = parse_moov(&bytes, offset)?;
                let seeded = self.seed_stbl_samples(&movie);
                self.movie = Some(movie);
                self.tracks_ready = true;
                seeded?;
            }
            b"sidx" => {
                if self.segment_index.len() >= MAX_SIDX_BOXES {
                    return Err(Error::mp4_too_large(
                        "sidx",
                        self.segment_index.len() as u64 + 1,
                        MAX_SIDX_BOXES as u64,
                    ));
                }
                self.segment_index.push(parse_sidx(&bytes, offset)?);
            }
            b"moof" => {
                self.handle_moof(&bytes, offset)?;
            }
            _ => {}
        }
        Ok(true)
    }

    fn seed_stbl_samples(&mut self, movie: &Movie) -> Result<()> {
        let mut seeded = Vec::new();
        for tables in &movie.tables {
            let mut cursor = SampleCursor::new(tables.clone());
            if tables.chunks.ascends() {
                if let Some(next) = cursor.next_packet()? {
                    self.table_samples.push(TableSamples { next, rest: cursor });
                }
                continue;
            }
            while let Some(packet) = cursor.next_packet()? {
                if seeded.len() >= MAX_FRAGMENT_SAMPLES {
                    return Err(Error::mp4_too_large(
                        "moov",
                        movie.tracks.iter().map(|t| t.sample_count).sum(),
                        MAX_FRAGMENT_SAMPLES as u64,
                    ));
                }
                seeded.push(PendingSample { packet });
            }
        }
        seeded.sort_by_key(|s| stream_order(&s.packet));
        self.pending_samples.extend(seeded);
        for track in &movie.tracks {
            if track.sample_count > 0 {
                self.next_index.insert(track.id, track.sample_count);
            }
        }
        let here = self.buf.consumed_offset();
        match self.next_sample() {
            Some((_, next)) if next.offset < here && next.size > 0 => Err(Error::mp4_inconsistent(
                "moov",
                format!(
                    "the media data came first: a sample starts at offset {}, before stream offset {here}. Write the file with `faststart`, or read it with `mp4::Demuxer`",
                    next.offset
                ),
            )),
            _ => Ok(()),
        }
    }

    /// The pending sample that starts first, and the slot of `table_samples` that
    /// holds it. `None` is the queue.
    fn next_sample(&self) -> Option<(Option<usize>, &Packet)> {
        let tables = self.table_samples.iter().enumerate();
        let queued = self.pending_samples.front().map(|s| (None, &s.packet));
        tables
            .map(|(slot, track)| (Some(slot), &track.next))
            .chain(queued)
            .min_by_key(|(_, packet)| stream_order(packet))
    }

    /// Take the sample [`next_sample`](Self::next_sample) points at.
    fn take_sample(&mut self, slot: Option<usize>) -> Result<Option<PendingSample>> {
        let Some(slot) = slot else {
            return Ok(self.pending_samples.pop_front());
        };
        let Some(track) = self.table_samples.get_mut(slot) else {
            return Ok(None);
        };
        let packet = match track.rest.next_packet()? {
            Some(next) => std::mem::replace(&mut track.next, next),
            None => self.table_samples.swap_remove(slot).next,
        };
        Ok(Some(PendingSample { packet }))
    }

    /// End the stream: every sample must have arrived. Empty ones need no bytes.
    fn end(&mut self) -> Result<PushStatus> {
        while let Some((slot, next)) = self.next_sample() {
            if next.size > 0 {
                return Err(Error::mp4_malformed(
                    "mdat",
                    self.buf.consumed_offset(),
                    format!(
                        "stream ended before sample {} of track {}, which starts at offset {}",
                        next.index, next.track_id, next.offset
                    ),
                ));
            }
            if let Some(sample) = self.take_sample(slot)? {
                self.output.push_back(OwnedPacket {
                    packet: sample.packet,
                    data: Vec::new(),
                });
            }
        }
        self.state = State::Done;
        Ok(PushStatus::EndOfStream)
    }

    fn handle_moof(&mut self, bytes: &[u8], moof_offset: u64) -> Result<()> {
        let Some(movie) = self.movie.as_mut() else {
            return Err(Error::mp4_missing("moov"));
        };
        let available: Vec<u32> = movie.tracks.iter().map(|t| t.id).collect();
        let base_implicit = self.prev_implicit_offset.unwrap_or(moof_offset);
        let (_, samples, end_offset) = parse_moof(
            bytes,
            moof_offset,
            base_implicit,
            movie.fragment_defaults.as_ref(),
            &mut self.running_dts,
        )?;
        self.prev_implicit_offset = Some(end_offset);

        let next_total = self
            .total_fragment_samples
            .checked_add(samples.len())
            .ok_or_else(|| Error::mp4_too_large("moof", u64::MAX, MAX_FRAGMENT_SAMPLES as u64))?;
        if next_total > MAX_FRAGMENT_SAMPLES {
            return Err(Error::mp4_too_large(
                "moof",
                next_total as u64,
                MAX_FRAGMENT_SAMPLES as u64,
            ));
        }
        self.total_fragment_samples = next_total;

        let mut added = Vec::with_capacity(samples.len());
        for sample in samples {
            if !available.contains(&sample.track_id) {
                return Err(Error::TrackNotFound {
                    track_id: sample.track_id,
                    available,
                });
            }
            let entry = self.next_index.entry(sample.track_id).or_insert(0);
            let index = *entry;
            *entry = entry.saturating_add(1);
            added.push(PendingSample {
                packet: Packet {
                    track_id: sample.track_id,
                    index,
                    dts: Some(sample.dts),
                    pts: sample.pts,
                    duration: Some(u64::from(sample.duration)),
                    sync: sample.sync,
                    discardable: false,
                    discard_padding: None,
                    lace: None,
                    offset: sample.offset,
                    size: sample.size,
                    description_index: sample.description_index,
                },
            });
            if let Some(track) = movie.tracks.iter_mut().find(|t| t.id == sample.track_id) {
                track.sample_count = track.sample_count.saturating_add(1);
            }
        }
        added.sort_by_key(|s| stream_order(&s.packet));
        self.pending_samples.extend(added);
        Ok(())
    }

    fn pump_skip(&mut self, kind: FourCc, offset: u64, remaining: u64) -> bool {
        let take = (self.buf.len() as u64).min(remaining);
        if take == 0 {
            return false;
        }
        self.buf.consume(take as usize);
        let next = remaining - take;
        self.state = if next == 0 {
            State::Header
        } else {
            State::Skip {
                kind,
                offset,
                remaining: next,
            }
        };
        true
    }

    fn pump_mdat(&mut self, remaining: Option<u64>) -> Result<bool> {
        let mut rem = remaining;
        let mut progressed = false;

        loop {
            // If we have an active sample being filled, copy available bytes into it.
            if let Some((sample, mut data)) = self.active.take() {
                let need = (sample.packet.size as usize).saturating_sub(data.len());
                let avail = self
                    .buf
                    .len()
                    .min(rem.map_or(usize::MAX, |r| usize::try_from(r).unwrap_or(usize::MAX)));
                let take = need.min(avail);
                if take > 0 {
                    if let Some(slice) = self.buf.as_slice().get(..take) {
                        data.extend_from_slice(slice);
                    }
                    self.buf.consume(take);
                    if let Some(r) = &mut rem {
                        *r = r.saturating_sub(take as u64);
                    }
                    progressed = true;
                }
                if data.len() == sample.packet.size as usize {
                    self.output.push_back(OwnedPacket {
                        packet: sample.packet,
                        data,
                    });
                    continue;
                }
                self.active = Some((sample, data));
                break;
            }

            let Some((slot, next)) = self.next_sample() else {
                // No pending samples: drain remaining mdat bytes.
                let avail = self
                    .buf
                    .len()
                    .min(rem.map_or(usize::MAX, |r| usize::try_from(r).unwrap_or(usize::MAX)));
                if avail > 0 {
                    self.buf.consume(avail);
                    if let Some(r) = &mut rem {
                        *r = r.saturating_sub(avail as u64);
                    }
                    progressed = true;
                }
                break;
            };

            let head_offset = self.buf.consumed_offset();
            let sample_offset = next.offset;
            if sample_offset > head_offset {
                let gap = sample_offset - head_offset;
                let avail = (self.buf.len() as u64).min(rem.unwrap_or(u64::MAX));
                let skip = gap.min(avail);
                if skip == 0 {
                    break;
                }
                self.buf.consume(skip as usize);
                if let Some(r) = &mut rem {
                    *r = r.saturating_sub(skip);
                }
                progressed = true;
                continue;
            }
            if sample_offset < head_offset {
                return Err(Error::mp4_inconsistent(
                    "mdat",
                    format!(
                        "sample {} of track {} starts at offset {sample_offset}, before stream offset {head_offset}",
                        next.index, next.track_id
                    ),
                ));
            }

            if let Some(sample) = self.take_sample(slot)? {
                let cap = sample.packet.size as usize;
                let data = Vec::with_capacity(cap.min(self.buf.max_buffered_bytes()));
                if cap == 0 {
                    self.output.push_back(OwnedPacket {
                        packet: sample.packet,
                        data,
                    });
                    progressed = true;
                    continue;
                }
                self.active = Some((sample, data));
                progressed = true;
            }
        }

        self.state = match rem {
            Some(0) => {
                progressed = true;
                State::Header
            }
            other => State::Mdat { remaining: other },
        };
        Ok(progressed)
    }
}

/// Where a sample comes in the stream. An empty one shares its offset with the
/// sample behind it, and comes first.
fn stream_order(packet: &Packet) -> (u64, bool, u32) {
    (packet.offset, packet.size > 0, packet.track_id)
}

/// Parse a top-level MP4 box header without consuming bytes.
/// Returns `Ok(None)` if more bytes are needed.
fn parse_top_header(bytes: &[u8], offset: u64) -> Result<Option<(FourCc, Option<u64>, usize)>> {
    if bytes.len() < 8 {
        return Ok(None);
    }
    let size32 = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let kind = FourCc([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if size32 == 1 {
        if bytes.len() < 16 {
            return Ok(None);
        }
        let size64 = u64::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        if size64 < 16 {
            return Err(Error::mp4_malformed(
                kind.to_string(),
                offset,
                format!("extended box size {size64} is smaller than its 16-byte header"),
            ));
        }
        Ok(Some((kind, Some(size64), 16)))
    } else if size32 == 0 {
        Ok(Some((kind, None, 8)))
    } else if size32 < 8 {
        Err(Error::mp4_malformed(
            kind.to_string(),
            offset,
            format!("box size {size32} is smaller than its 8-byte header"),
        ))
    } else {
        Ok(Some((kind, Some(u64::from(size32)), 8)))
    }
}
