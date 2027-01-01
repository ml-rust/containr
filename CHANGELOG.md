# Changelog

All notable changes to this project are documented here. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.1] - 2027-01-01

### Changed

- Updated the MP4 box parsing dependency to the latest release.

### Fixed

- MP4 demuxing now leaves unknown track durations unset instead of reporting a placeholder value.
- MP4 reading now rejects overflowing box sizes and limits box nesting depth on damaged files.

## [0.2.0] - 2026-12-27

### Breaking

- HLS initialization segments moved from the media playlist to each media segment.
- HLS initialization segments now carry the active encryption key, and encryption keys are reference counted.
- DASH segment start times are now signed nanoseconds relative to the start of the enclosing period.

### Changed

- MP4 streaming demuxing now reads sample tables incrementally as samples arrive instead of buffering every sample upfront.

### Fixed

- MP4 streaming demuxing now reports an error when media data precedes the movie header or when the stream ends before declared samples arrive.
- MP4 streaming demuxing now handles zero-length samples without reporting an inconsistent offset.
- DASH manifest parsing now calculates segment counts and start times from exact ticks instead of rounded durations.
- DASH manifest parsing now ends a period without an explicit duration at the next period start.
- DASH manifest parsing now expands negative timeline repeat counts up to the next entry or period end.
- DASH manifest parsing now inherits segment settings, base addresses, video dimensions, frame rates, and audio sampling rates across period, adaptation set, and representation levels.
- DASH manifest parsing now subtracts presentation time offsets from timeline segment start times.
- DASH manifest parsing now accepts ISO durations containing zero years or months.
- HLS playlist parsing now preserves every initialization segment map instead of keeping only the last one.

## [0.1.3] - 2026-12-27

### Added

- Fragmented MP4 demuxing now reads movie extension defaults, movie fragments, and top-level segment indexes with bounded sample and byte limits.
- Streaming push demuxers for MP4, fragmented MP4, Matroska, and WebM process arbitrary input chunks under a caller-chosen buffer limit.
- Optional HLS playlist parsing reads master and media playlists with exact integer nanosecond durations and rational frame rates.
- Optional MPEG-DASH manifest parsing reads manifests with exact integer timing and bounded XML nesting.

### Fixed

- MP4 audio sample entries now reject deeply nested QuickTime wave containers to prevent stack overflow on damaged files.

## [0.1.2] - 2026-12-07

### Changed

- `mkv::Demuxer`: packets and `CodecPrivate` of header-stripped and zlib tracks come out decoded. Callers that undid these encodings must stop, and check `MatroskaTrack::content_decoded` instead.
- `MatroskaTrack`: new field `content_decoded`. Code that builds a `MatroskaTrack` with a struct literal must set it.
- Updated `mp4-atom` to `0.17.1`.

## [0.1.1] - 2026-11-06

### Changed

- `README`, crate description: state what the crate does.

## [0.1.0] - 2026-11-05

First release.

### Added

- `mp4` feature: read and write MP4 and QuickTime MOV, with sample tables, edit lists, metadata, chapters, and faststart. Fragmented MP4 demux returns `Error::Fragmented`.
- `mkv` feature: read and write Matroska and WebM, with lacing, `DiscardPadding`, `Cues`, chapters, tags, attachments, and Clusters of unknown size. WebM refuses codecs and attachments it cannot hold.
- `StreamCopy`: copy tracks within and between both families, with edit lists, codec delay, colour tags, languages, and titles. Stream copy drops MP4 `sgpd` and `sbgp` boxes. MP4 has no form for Matroska attachments, so a caller copying to MP4 must check `Demuxer::attachments()`. A last Matroska audio or video packet with no stored duration, as in FFmpeg 8 audio, takes the gap between the last two timestamps, less its `DiscardPadding`. A track with one timestamp or a subtitle track with no duration stays refused, so set `PacketIn::duration` for it.
- `mkv::StreamCopy::plan`: copy timestamps exactly. It refuses a value no `TimestampScale` holds.
- `mkv::StreamCopy::plan_rounded`: opt in to rounding. Each timestamp stays within half a tick.
- `ContainerColour`: read and write `colr` and `Colour` tags. The type is in the default build. Reading and writing need `mp4` or `mkv`.
- `mp4::first_track_timing`, `mkv::first_track_timing`: read trims with no sample tables or packet index. The MP4 function accepts a fragmented file.
- `buffered_bytes`: read the bytes a muxer holds back on `mp4::Muxer` and `mkv::Muxer`. `max_buffer` in each muxer's options bounds them.
- Mux errors: each error names the container that can hold the refused stream.
