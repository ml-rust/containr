//! Typed HLS playlist structures.

use std::sync::Arc;

/// Maximum number of media segments allowed in a single HLS media playlist.
pub const MAX_SEGMENTS: usize = 100_000;

/// Maximum number of variant streams allowed in an HLS master playlist.
pub(crate) const MAX_VARIANTS: usize = 10_000;

/// Maximum number of media renditions allowed in an HLS master playlist.
pub(crate) const MAX_RENDITIONS: usize = 10_000;

/// A parsed HLS playlist (master or media).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Playlist {
    /// A master playlist listing variant streams and alternative renditions.
    Master(MasterPlaylist),
    /// A media playlist listing playable segments.
    Media(MediaPlaylist),
}

/// An HLS master playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MasterPlaylist {
    /// Optional `#EXT-X-VERSION` value.
    pub version: Option<u32>,
    /// Variant streams declared with `#EXT-X-STREAM-INF`.
    pub variants: Vec<VariantStream>,
    /// Alternative renditions declared with `#EXT-X-MEDIA`.
    pub renditions: Vec<MediaRendition>,
}

/// A variant stream declared by `#EXT-X-STREAM-INF`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantStream {
    /// Playlist URI for this variant.
    pub uri: String,
    /// Peak segment bit rate in bits per second (`BANDWIDTH`).
    pub bandwidth: u64,
    /// Average segment bit rate in bits per second (`AVERAGE-BANDWIDTH`).
    pub average_bandwidth: Option<u64>,
    /// Codec strings declared in `CODECS`.
    pub codecs: Vec<String>,
    /// Video resolution `(width, height)` in pixels (`RESOLUTION`).
    pub resolution: Option<(u32, u32)>,
    /// Exact rational frame rate `(numerator, denominator)` (`FRAME-RATE`).
    pub frame_rate: Option<(u64, u64)>,
    /// Associated audio rendition group (`AUDIO`).
    pub audio_group: Option<String>,
    /// Associated video rendition group (`VIDEO`).
    pub video_group: Option<String>,
    /// Associated subtitles rendition group (`SUBTITLES`).
    pub subtitles_group: Option<String>,
}

/// An alternative media rendition declared by `#EXT-X-MEDIA`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaRendition {
    /// Rendition type (`AUDIO`, `VIDEO`, `SUBTITLES`, `CLOSED-CAPTIONS`).
    pub media_type: String,
    /// Group identifier (`GROUP-ID`).
    pub group_id: String,
    /// Human-readable rendition name (`NAME`).
    pub name: String,
    /// Optional RFC 5646 language tag (`LANGUAGE`).
    pub language: Option<String>,
    /// Optional playlist URI (`URI`).
    pub uri: Option<String>,
    /// Whether this rendition is the default (`DEFAULT=YES`).
    pub default: bool,
    /// Whether clients may select this rendition automatically (`AUTOSELECT=YES`).
    pub autoselect: bool,
}

/// Media playlist type declared by `#EXT-X-PLAYLIST-TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistType {
    /// Segments may only be appended (`EVENT`).
    Event,
    /// Playlist is complete and immutable (`VOD`).
    Vod,
}

/// Initialization segment declared by `#EXT-X-MAP`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitSegment {
    /// URI of the media initialization section.
    pub uri: String,
    /// Optional byte range inside the initialization resource.
    pub byte_range: Option<ByteRange>,
    /// Encryption key in force at the `#EXT-X-MAP` tag, if any. It can differ from the
    /// key of the segments.
    pub key: Option<Arc<KeyInfo>>,
}

/// A byte range (`length@offset`) within a media resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    /// Range length in bytes.
    pub length: u64,
    /// Start offset in bytes from the beginning of the resource.
    pub offset: u64,
}

/// Encryption key metadata declared by `#EXT-X-KEY`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInfo {
    /// Encryption method (e.g. `AES-128`, `SAMPLE-AES`).
    pub method: String,
    /// Optional key URI (`URI`).
    pub uri: Option<String>,
    /// Optional hexadecimal initialization vector (`IV`).
    pub iv: Option<String>,
}

/// A media segment described by `#EXTINF` and its following URI line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaSegment {
    /// Segment URI.
    pub uri: String,
    /// Exact segment duration in nanoseconds.
    pub duration_ns: u64,
    /// Optional human-readable segment title from `#EXTINF`.
    pub title: Option<String>,
    /// Optional byte range from `#EXT-X-BYTERANGE`.
    pub byte_range: Option<ByteRange>,
    /// Whether `#EXT-X-DISCONTINUITY` preceded this segment.
    pub discontinuity: bool,
    /// Active encryption key from the preceding `#EXT-X-KEY`, if any.
    pub key: Option<Arc<KeyInfo>>,
    /// Initialization segment from the preceding `#EXT-X-MAP`, if any. Segments under the
    /// same tag share it.
    pub init_segment: Option<Arc<InitSegment>>,
}

/// An HLS media playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaPlaylist {
    /// Optional `#EXT-X-VERSION` value.
    pub version: Option<u32>,
    /// Upper bound on segment duration in nanoseconds (`#EXT-X-TARGETDURATION`).
    pub target_duration_ns: u64,
    /// Sequence number of the first segment (`#EXT-X-MEDIA-SEQUENCE`).
    pub media_sequence: u64,
    /// Optional playlist type (`#EXT-X-PLAYLIST-TYPE`).
    pub playlist_type: Option<PlaylistType>,
    /// Whether `#EXT-X-ENDLIST` is present.
    pub end_list: bool,
    /// Ordered list of media segments.
    pub segments: Vec<MediaSegment>,
}
