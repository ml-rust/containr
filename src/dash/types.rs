//! Typed MPEG-DASH MPD structures.

/// Maximum number of segments expanded from a `SegmentTemplate` or `SegmentList`.
pub const MAX_EXPANDED_SEGMENTS: usize = 100_000;

/// Presentation type declared on the `<MPD type="...">` element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MpdType {
    /// Static (VOD) presentation.
    Static,
    /// Dynamic (live) presentation.
    Dynamic,
}

/// A parsed MPEG-DASH Media Presentation Description (`<MPD>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mpd {
    /// Presentation type (`static` or `dynamic`).
    pub mpd_type: MpdType,
    /// Total presentation duration in nanoseconds (`mediaPresentationDuration`).
    pub media_presentation_duration_ns: Option<u64>,
    /// Minimum buffer time in nanoseconds (`minBufferTime`).
    pub min_buffer_time_ns: Option<u64>,
    /// Profile URIs declared in `profiles`.
    pub profiles: Vec<String>,
    /// Top-level `<BaseURL>` text, if present.
    pub base_url: Option<String>,
    /// Ordered list of `<Period>` elements.
    pub periods: Vec<Period>,
}

/// A `<Period>` inside an MPD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Period {
    /// Optional period identifier (`id`).
    pub id: Option<String>,
    /// Optional start time in nanoseconds (`start`).
    pub start_ns: Option<u64>,
    /// Optional duration in nanoseconds (`duration`).
    pub duration_ns: Option<u64>,
    /// Adaptation sets contained in this period.
    pub adaptation_sets: Vec<AdaptationSet>,
}

/// An `<AdaptationSet>` inside a period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptationSet {
    /// Optional media content type (`contentType`, e.g. `video`, `audio`).
    pub content_type: Option<String>,
    /// Optional MIME type (`mimeType`).
    pub mime_type: Option<String>,
    /// Codec strings declared in `codecs`.
    pub codecs: Vec<String>,
    /// Optional language tag (`lang`).
    pub lang: Option<String>,
    /// Representations contained in this adaptation set.
    pub representations: Vec<Representation>,
}

/// An initialization or sub-range segment reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByteRangeSegment {
    /// Segment URI, if specified separately from the representation `BaseURL`.
    pub uri: Option<String>,
    /// Optional inclusive byte range `(start, end)`.
    pub range: Option<(u64, u64)>,
}

/// A resolved media segment inside a representation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaSegment {
    /// Resolved segment URI.
    pub uri: String,
    /// Segment start in nanoseconds from the start of its period, if known. It is
    /// negative when the segment begins before the period does.
    pub start_ns: Option<i64>,
    /// Segment duration in nanoseconds, if known.
    pub duration_ns: Option<u64>,
    /// Optional inclusive byte range `(start, end)`.
    pub range: Option<(u64, u64)>,
}

/// A `<Representation>` inside an adaptation set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Representation {
    /// Representation identifier (`id`).
    pub id: String,
    /// Bitrate in bits per second (`bandwidth`).
    pub bandwidth: u64,
    /// Optional video width in pixels (`width`).
    pub width: Option<u32>,
    /// Optional video height in pixels (`height`).
    pub height: Option<u32>,
    /// Exact rational frame rate `(numerator, denominator)` (`frameRate`).
    pub frame_rate: Option<(u64, u64)>,
    /// Optional audio sampling rate in Hz (`audioSamplingRate`).
    pub audio_sampling_rate: Option<u32>,
    /// Codec strings declared on this representation (or inherited from its adaptation set).
    pub codecs: Vec<String>,
    /// `<BaseURL>` text joined onto those of the adaptation set and period, if any is
    /// present. Resolve it against [`Mpd::base_url`] and the manifest's own address.
    pub base_url: Option<String>,
    /// Optional initialization segment reference.
    pub init_segment: Option<ByteRangeSegment>,
    /// Ordered list of resolved media segments.
    pub segments: Vec<MediaSegment>,
}
