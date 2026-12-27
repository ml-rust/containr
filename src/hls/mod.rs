//! HLS (`.m3u8`) playlist parser.
//!
//! Parses RFC 8216 master and media playlists into typed structures with exact
//! integer nanosecond durations and rational frame rates.

mod parse;
mod types;

pub use crate::uri::resolve_uri;
pub use parse::parse_playlist;
pub use types::{
    ByteRange, InitSegment, KeyInfo, MAX_SEGMENTS, MasterPlaylist, MediaPlaylist, MediaRendition,
    MediaSegment, Playlist, PlaylistType, VariantStream,
};
