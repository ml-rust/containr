# Changelog

All notable changes to this project are documented here. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Breaking

- `hls::MediaPlaylist::init_segment` moved to `hls::MediaSegment::init_segment`, so read the initialization segment from each media segment.
- `hls::InitSegment` has a new `key` field with the encryption key that applies to it, and keys are now shared through `Arc`.
- `dash::MediaSegment::start_ns` is now a signed time from the start of the period, so add the period start to place a segment in the presentation.

### Changed

- `mp4::PushDemuxer` reads the sample tables as samples arrive, so its memory no longer grows with the number of samples.

### Fixed

- `mp4::PushDemuxer` returns an error when the media data comes before `moov` or the stream ends before its samples, where it returned no packets and no error.
- `mp4::PushDemuxer` reads files with empty samples, such as cleared subtitles, where it reported an inconsistent offset.
- `dash::parse_mpd` computes segment counts and start times from exact ticks, where rounding could add a segment that does not exist and made start times drift.
- `dash::parse_mpd` ends a period without a duration at the next period, where it used the length of the whole presentation.
- `dash::parse_mpd` reads a negative `SegmentTimeline` repeat count as repeating to the next entry or the end of the period, where it returned an error.
- `dash::parse_mpd` combines segment settings from the period, adaptation set and representation, and inherits width, height, frame rate and audio sampling rate.
- `dash::parse_mpd` includes the `BaseURL` of the period and adaptation set in `Representation::base_url`, where it dropped them.
- `dash::parse_mpd` subtracts `presentationTimeOffset` from the start times of `SegmentTimeline` segments.
- `hls::parse_playlist` keeps every `#EXT-X-MAP`, where it kept only the last one.
- `dash::parse_mpd` accepts durations with zero years or months, such as `P0Y0M0DT1M`.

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
