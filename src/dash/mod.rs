//! MPEG-DASH (`.mpd`) manifest parser.
//!
//! Uses an in-house, bounded, zero-dependency XML parser and keeps all
//! durations, timestamps, and frame rates as exact integers.

mod parse;
mod types;
mod xml;

pub use parse::parse_mpd;
pub use types::{
    AdaptationSet, ByteRangeSegment, MAX_EXPANDED_SEGMENTS, MediaSegment, Mpd, MpdType, Period,
    Representation,
};
pub use xml::MAX_XML_DEPTH;
