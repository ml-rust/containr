//! MP4 and QuickTime MOV demux and mux.
//!
//! Fragmented MP4 (`moov/mvex`, `moof`, `sidx`) is supported by [`Demuxer`]
//! and [`PushDemuxer`]. [`first_track_timing`] reads only `moov` timing boxes.
//!
//! [`Muxer`] writes `ftyp`, `mdat` and `moov`, or `moov` before `mdat` with
//! [`MuxOptions::faststart`]. [`TrackSpec::copy_from`] and [`StreamCopy`]
//! stream copy a track from [`Demuxer`] or from the Matroska demuxer.

mod boxes;
mod chapters;
mod colour;
mod demuxer;
mod fragment;
mod metadata;
mod moov;
mod mux;
mod packets;
mod push;
mod sample_entry;
mod tables;
mod timing;
mod trak;

pub use chapters::{MAX_CHAPTER_SAMPLE, MAX_CHAPTERS};
pub use demuxer::{Demuxer, MAX_FTYP_SIZE, MAX_MOOV_SIZE};
pub use fragment::{
    MAX_FRAGMENT_SAMPLES, MAX_MOOF_SIZE, MAX_SIDX_SIZE, SegmentIndex, SegmentReference,
};
pub use mux::{
    AudioCodec, Brand, DEFAULT_CHUNK_DURATION_MS, DEFAULT_MAX_BUFFER, IDENTITY_MATRIX,
    MAX_CHPL_CHAPTERS, MAX_CHUNK_BYTES, MAX_CHUNK_DURATION_MS, MAX_CHUNK_SAMPLES, MAX_TRACKS,
    MOVE_BLOCK, MuxOptions, Muxer, PacketFormat, PacketIn, PacketTiming, SampleEntrySpec,
    StreamCopy, TrackId, TrackSpec, VisualCodec,
};
pub use packets::{Packets, TrackPackets};
pub use push::PushDemuxer;
pub use timing::{TrackTiming, first_track_timing};
