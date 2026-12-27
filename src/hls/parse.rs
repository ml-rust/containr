//! HLS playlist parsing.

use std::sync::Arc;

use crate::error::{Container, Error, Result};
use crate::hls::types::{
    ByteRange, InitSegment, KeyInfo, MAX_RENDITIONS, MAX_SEGMENTS, MAX_VARIANTS, MasterPlaylist,
    MediaPlaylist, MediaRendition, MediaSegment, Playlist, PlaylistType, VariantStream,
};

const NS_PER_SEC: u64 = 1_000_000_000;

fn hls_malformed(path: &str, offset: u64, reason: impl Into<String>) -> Error {
    Error::Malformed {
        container: Container::Hls,
        path: path.to_string(),
        offset,
        reason: reason.into(),
    }
}

fn hls_inconsistent(path: &str, reason: impl Into<String>) -> Error {
    Error::Inconsistent {
        container: Container::Hls,
        path: path.to_string(),
        reason: reason.into(),
    }
}

fn hls_too_large(path: &str, declared: u64, limit: u64) -> Error {
    Error::TooLarge {
        container: Container::Hls,
        path: path.to_string(),
        declared,
        limit,
    }
}

fn hls_missing(path: &str) -> Error {
    Error::MissingBox {
        container: Container::Hls,
        path: path.to_string(),
    }
}

/// Pending byte range waiting for its segment URI so implicit offsets can be resolved.
struct PendingByteRange {
    length: u64,
    offset: Option<u64>,
    line_offset: u64,
}

/// Pending `#EXTINF` waiting for its segment URI line.
struct PendingSegment {
    duration_ns: u64,
    title: Option<String>,
    line_offset: u64,
}

/// Mutable state maintained while scanning an HLS playlist line by line.
#[derive(Default)]
struct ParserState {
    version: Option<u32>,
    is_master: bool,
    is_media: bool,
    // Master state
    variants: Vec<VariantStream>,
    renditions: Vec<MediaRendition>,
    pending_variant: Option<(VariantStream, u64)>,
    // Media state
    target_duration_ns: Option<u64>,
    media_sequence: u64,
    playlist_type: Option<PlaylistType>,
    end_list: bool,
    current_init: Option<Arc<InitSegment>>,
    segments: Vec<MediaSegment>,
    pending_segment: Option<PendingSegment>,
    pending_byte_range: Option<PendingByteRange>,
    pending_discontinuity: bool,
    current_key: Option<Arc<KeyInfo>>,
    last_byte_range_end: Option<(String, u64)>,
}

/// Parses an HLS (`.m3u8`) master or media playlist.
///
/// Enforces a strict `#EXTM3U` header check, RFC 8216 attribute-list syntax,
/// exact integer nanosecond durations, exact rational frame rates, and
/// [`MAX_SEGMENTS`].
pub fn parse_playlist(input: &str) -> Result<Playlist> {
    let (body, base_offset) = match input.strip_prefix('\u{feff}') {
        Some(rest) => (rest, 3u64),
        None => (input, 0u64),
    };

    let mut state = ParserState::default();
    let mut seen_header = false;
    let mut offset = base_offset;

    for raw_line in body.split('\n') {
        let line_offset = offset;
        offset = offset.saturating_add(raw_line.len() as u64 + 1);
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();

        if trimmed.is_empty() {
            continue;
        }

        if !seen_header {
            if trimmed != "#EXTM3U" {
                return Err(hls_malformed(
                    "#EXTM3U",
                    line_offset,
                    "playlist must begin with `#EXTM3U`",
                ));
            }
            seen_header = true;
            continue;
        }

        if trimmed.starts_with('#') {
            parse_tag(&mut state, trimmed, line_offset)?;
        } else {
            handle_uri_line(&mut state, trimmed, line_offset)?;
        }
    }

    if !seen_header {
        return Err(hls_missing("#EXTM3U"));
    }

    finalize_playlist(state)
}

fn finalize_playlist(state: ParserState) -> Result<Playlist> {
    if let Some((_, off)) = state.pending_variant {
        return Err(hls_malformed(
            "#EXT-X-STREAM-INF",
            off,
            "missing variant playlist URI line",
        ));
    }
    if let Some(seg) = state.pending_segment {
        return Err(hls_malformed(
            "#EXTINF",
            seg.line_offset,
            "missing media segment URI line",
        ));
    }
    if state.is_master && state.is_media {
        return Err(hls_inconsistent(
            "#EXTM3U",
            "playlist mixes master-only and media-only tags",
        ));
    }
    if state.is_master {
        return Ok(Playlist::Master(MasterPlaylist {
            version: state.version,
            variants: state.variants,
            renditions: state.renditions,
        }));
    }
    if state.is_media {
        let target_duration_ns = state
            .target_duration_ns
            .ok_or_else(|| hls_missing("#EXT-X-TARGETDURATION"))?;
        return Ok(Playlist::Media(MediaPlaylist {
            version: state.version,
            target_duration_ns,
            media_sequence: state.media_sequence,
            playlist_type: state.playlist_type,
            end_list: state.end_list,
            segments: state.segments,
        }));
    }
    Err(hls_malformed(
        "#EXTM3U",
        0,
        "playlist contains no master or media tags",
    ))
}

fn parse_tag(state: &mut ParserState, line: &str, offset: u64) -> Result<()> {
    if let Some(val) = line.strip_prefix("#EXT-X-VERSION:") {
        let ver = parse_u32(val.trim(), "#EXT-X-VERSION", offset)?;
        state.version = Some(ver);
    } else if let Some(val) = line.strip_prefix("#EXT-X-STREAM-INF:") {
        mark_master(state, "#EXT-X-STREAM-INF")?;
        let variant = parse_stream_inf(val, offset)?;
        state.pending_variant = Some((variant, offset));
    } else if let Some(val) = line.strip_prefix("#EXT-X-MEDIA:") {
        mark_master(state, "#EXT-X-MEDIA")?;
        if state.renditions.len() >= MAX_RENDITIONS {
            return Err(hls_too_large(
                "#EXT-X-MEDIA",
                state.renditions.len() as u64 + 1,
                MAX_RENDITIONS as u64,
            ));
        }
        state.renditions.push(parse_media_rendition(val, offset)?);
    } else if let Some(val) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
        mark_media(state, "#EXT-X-TARGETDURATION")?;
        let secs = parse_u64(val.trim(), "#EXT-X-TARGETDURATION", offset)?;
        let ns = secs.checked_mul(NS_PER_SEC).ok_or_else(|| {
            hls_malformed("#EXT-X-TARGETDURATION", offset, "duration overflows u64 ns")
        })?;
        state.target_duration_ns = Some(ns);
    } else if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
        mark_media(state, "#EXT-X-MEDIA-SEQUENCE")?;
        state.media_sequence = parse_u64(val.trim(), "#EXT-X-MEDIA-SEQUENCE", offset)?;
    } else if let Some(val) = line.strip_prefix("#EXT-X-PLAYLIST-TYPE:") {
        mark_media(state, "#EXT-X-PLAYLIST-TYPE")?;
        state.playlist_type = Some(parse_playlist_type(val.trim(), offset)?);
    } else if line == "#EXT-X-ENDLIST" {
        mark_media(state, "#EXT-X-ENDLIST")?;
        state.end_list = true;
    } else if let Some(val) = line.strip_prefix("#EXT-X-MAP:") {
        mark_media(state, "#EXT-X-MAP")?;
        let init = parse_map(val, state.current_key.clone(), offset)?;
        state.current_init = Some(Arc::new(init));
    } else if let Some(val) = line.strip_prefix("#EXT-X-BYTERANGE:") {
        mark_media(state, "#EXT-X-BYTERANGE")?;
        state.pending_byte_range = Some(parse_pending_byte_range(val.trim(), offset)?);
    } else if line == "#EXT-X-DISCONTINUITY" {
        mark_media(state, "#EXT-X-DISCONTINUITY")?;
        state.pending_discontinuity = true;
    } else if let Some(val) = line.strip_prefix("#EXT-X-KEY:") {
        mark_media(state, "#EXT-X-KEY")?;
        state.current_key = parse_key(val, offset)?.map(Arc::new);
    } else if let Some(val) = line.strip_prefix("#EXTINF:") {
        mark_media(state, "#EXTINF")?;
        state.pending_segment = Some(parse_extinf(val, offset)?);
    }
    // Unknown `#` comments and extension tags are ignored per RFC 8216 §4.1.
    Ok(())
}

fn mark_master(state: &mut ParserState, tag: &str) -> Result<()> {
    if state.is_media {
        return Err(hls_inconsistent(
            tag,
            "master playlist tag found inside media playlist",
        ));
    }
    state.is_master = true;
    Ok(())
}

fn mark_media(state: &mut ParserState, tag: &str) -> Result<()> {
    if state.is_master {
        return Err(hls_inconsistent(
            tag,
            "media playlist tag found inside master playlist",
        ));
    }
    state.is_media = true;
    Ok(())
}

fn handle_uri_line(state: &mut ParserState, uri: &str, line_offset: u64) -> Result<()> {
    if let Some((mut variant, _)) = state.pending_variant.take() {
        if state.variants.len() >= MAX_VARIANTS {
            return Err(hls_too_large(
                "#EXT-X-STREAM-INF",
                state.variants.len() as u64 + 1,
                MAX_VARIANTS as u64,
            ));
        }
        variant.uri = uri.to_string();
        state.variants.push(variant);
        return Ok(());
    }

    if let Some(pending) = state.pending_segment.take() {
        if state.segments.len() >= MAX_SEGMENTS {
            return Err(hls_too_large(
                "#EXTINF",
                state.segments.len() as u64 + 1,
                MAX_SEGMENTS as u64,
            ));
        }
        let byte_range = resolve_pending_byte_range(
            state.pending_byte_range.take(),
            &mut state.last_byte_range_end,
            uri,
        )?;
        let discontinuity = state.pending_discontinuity;
        state.pending_discontinuity = false;
        state.segments.push(MediaSegment {
            uri: uri.to_string(),
            duration_ns: pending.duration_ns,
            title: pending.title,
            byte_range,
            discontinuity,
            key: state.current_key.clone(),
            init_segment: state.current_init.clone(),
        });
        return Ok(());
    }

    Err(hls_malformed(
        "#EXTM3U",
        line_offset,
        format!("unexpected URI `{uri}` without preceding `#EXT-X-STREAM-INF` or `#EXTINF`"),
    ))
}

fn resolve_pending_byte_range(
    pending: Option<PendingByteRange>,
    last_end: &mut Option<(String, u64)>,
    uri: &str,
) -> Result<Option<ByteRange>> {
    let Some(br) = pending else {
        return Ok(None);
    };
    let offset = match br.offset {
        Some(off) => off,
        None => match last_end {
            Some((prev_uri, prev_end)) if prev_uri == uri => *prev_end,
            _ => {
                return Err(hls_malformed(
                    "#EXT-X-BYTERANGE",
                    br.line_offset,
                    "implicit byte-range offset requires a previous byte range for the same URI",
                ));
            }
        },
    };
    let end = offset.checked_add(br.length).ok_or_else(|| {
        hls_malformed(
            "#EXT-X-BYTERANGE",
            br.line_offset,
            "byte range offset + length overflows u64",
        )
    })?;
    *last_end = Some((uri.to_string(), end));
    Ok(Some(ByteRange {
        length: br.length,
        offset,
    }))
}

fn parse_stream_inf(input: &str, offset: u64) -> Result<VariantStream> {
    let attrs = parse_attribute_list(input, "#EXT-X-STREAM-INF", offset)?;
    let mut bandwidth = None;
    let mut average_bandwidth = None;
    let mut codecs = Vec::new();
    let mut resolution = None;
    let mut frame_rate = None;
    let mut audio_group = None;
    let mut video_group = None;
    let mut subtitles_group = None;

    for (key, val) in attrs {
        match key.as_str() {
            "BANDWIDTH" => {
                bandwidth = Some(parse_u64(&val, "#EXT-X-STREAM-INF/BANDWIDTH", offset)?)
            }
            "AVERAGE-BANDWIDTH" => {
                average_bandwidth = Some(parse_u64(
                    &val,
                    "#EXT-X-STREAM-INF/AVERAGE-BANDWIDTH",
                    offset,
                )?);
            }
            "CODECS" => {
                codecs = val
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "RESOLUTION" => resolution = Some(parse_resolution(&val, offset)?),
            "FRAME-RATE" => {
                let rat = parse_decimal_rational(&val).ok_or_else(|| {
                    hls_malformed(
                        "#EXT-X-STREAM-INF/FRAME-RATE",
                        offset,
                        format!("invalid decimal frame rate `{val}`"),
                    )
                })?;
                frame_rate = Some(rat);
            }
            "AUDIO" => audio_group = Some(val),
            "VIDEO" => video_group = Some(val),
            "SUBTITLES" => subtitles_group = Some(val),
            _ => {}
        }
    }

    let bandwidth = bandwidth.ok_or_else(|| hls_missing("#EXT-X-STREAM-INF/BANDWIDTH"))?;

    Ok(VariantStream {
        uri: String::new(),
        bandwidth,
        average_bandwidth,
        codecs,
        resolution,
        frame_rate,
        audio_group,
        video_group,
        subtitles_group,
    })
}

fn parse_media_rendition(input: &str, offset: u64) -> Result<MediaRendition> {
    let attrs = parse_attribute_list(input, "#EXT-X-MEDIA", offset)?;
    let mut media_type = None;
    let mut group_id = None;
    let mut name = None;
    let mut language = None;
    let mut uri = None;
    let mut default = false;
    let mut autoselect = false;

    for (key, val) in attrs {
        match key.as_str() {
            "TYPE" => media_type = Some(val),
            "GROUP-ID" => group_id = Some(val),
            "NAME" => name = Some(val),
            "LANGUAGE" => language = Some(val),
            "URI" => uri = Some(val),
            "DEFAULT" => default = parse_yes_no(&val, "#EXT-X-MEDIA/DEFAULT", offset)?,
            "AUTOSELECT" => autoselect = parse_yes_no(&val, "#EXT-X-MEDIA/AUTOSELECT", offset)?,
            _ => {}
        }
    }

    Ok(MediaRendition {
        media_type: media_type.ok_or_else(|| hls_missing("#EXT-X-MEDIA/TYPE"))?,
        group_id: group_id.ok_or_else(|| hls_missing("#EXT-X-MEDIA/GROUP-ID"))?,
        name: name.ok_or_else(|| hls_missing("#EXT-X-MEDIA/NAME"))?,
        language,
        uri,
        default,
        autoselect,
    })
}

fn parse_playlist_type(val: &str, offset: u64) -> Result<PlaylistType> {
    match val {
        "EVENT" => Ok(PlaylistType::Event),
        "VOD" => Ok(PlaylistType::Vod),
        other => Err(hls_malformed(
            "#EXT-X-PLAYLIST-TYPE",
            offset,
            format!("expected `EVENT` or `VOD`, found `{other}`"),
        )),
    }
}

fn parse_map(input: &str, key_in_force: Option<Arc<KeyInfo>>, offset: u64) -> Result<InitSegment> {
    let attrs = parse_attribute_list(input, "#EXT-X-MAP", offset)?;
    let mut uri = None;
    let mut byte_range = None;

    for (key, val) in attrs {
        match key.as_str() {
            "URI" => uri = Some(val),
            "BYTERANGE" => {
                let pending = parse_pending_byte_range(&val, offset)?;
                let range_offset = pending.offset.ok_or_else(|| {
                    hls_malformed(
                        "#EXT-X-MAP/BYTERANGE",
                        offset,
                        "initialization byte range must include explicit `@offset`",
                    )
                })?;
                range_offset.checked_add(pending.length).ok_or_else(|| {
                    hls_malformed(
                        "#EXT-X-MAP/BYTERANGE",
                        offset,
                        "byte range offset + length overflows u64",
                    )
                })?;
                byte_range = Some(ByteRange {
                    length: pending.length,
                    offset: range_offset,
                });
            }
            _ => {}
        }
    }

    Ok(InitSegment {
        uri: uri.ok_or_else(|| hls_missing("#EXT-X-MAP/URI"))?,
        byte_range,
        key: key_in_force,
    })
}

fn parse_key(input: &str, offset: u64) -> Result<Option<KeyInfo>> {
    let attrs = parse_attribute_list(input, "#EXT-X-KEY", offset)?;
    let mut method = None;
    let mut uri = None;
    let mut iv = None;

    for (key, val) in attrs {
        match key.as_str() {
            "METHOD" => method = Some(val),
            "URI" => uri = Some(val),
            "IV" => iv = Some(val),
            _ => {}
        }
    }

    let method = method.ok_or_else(|| hls_missing("#EXT-X-KEY/METHOD"))?;
    if method == "NONE" {
        return Ok(None);
    }
    Ok(Some(KeyInfo { method, uri, iv }))
}

fn parse_extinf(input: &str, offset: u64) -> Result<PendingSegment> {
    let (dur_str, title) = match input.split_once(',') {
        Some((d, t)) => {
            let trimmed = t.trim();
            let title = (!trimmed.is_empty()).then(|| trimmed.to_string());
            (d.trim(), title)
        }
        None => (input.trim(), None),
    };
    let duration_ns = parse_decimal_ns(dur_str, "#EXTINF", offset)?;
    Ok(PendingSegment {
        duration_ns,
        title,
        line_offset: offset,
    })
}

fn parse_pending_byte_range(val: &str, offset: u64) -> Result<PendingByteRange> {
    let (len_str, off_str) = match val.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (val, None),
    };
    let length = parse_u64(len_str, "#EXT-X-BYTERANGE", offset)?;
    let range_offset = match off_str {
        Some(o) => Some(parse_u64(o, "#EXT-X-BYTERANGE", offset)?),
        None => None,
    };
    Ok(PendingByteRange {
        length,
        offset: range_offset,
        line_offset: offset,
    })
}

fn parse_attribute_list(input: &str, path: &str, offset: u64) -> Result<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(hls_malformed(path, offset, "attribute missing `=`"));
        }
        let key = input[key_start..i].trim();
        if key.is_empty() {
            return Err(hls_malformed(path, offset, "empty attribute name"));
        }
        i += 1; // skip '='

        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1; // skip opening quote
            let val_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(hls_malformed(
                    path,
                    offset,
                    format!("unclosed quoted value for attribute `{key}`"),
                ));
            }
            let s = input[val_start..i].to_string();
            i += 1; // skip closing quote
            s
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            input[val_start..i].trim().to_string()
        };

        attrs.push((key.to_string(), val));

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() {
            if bytes[i] == b',' {
                i += 1;
            } else {
                return Err(hls_malformed(
                    path,
                    offset,
                    format!("expected `,` after attribute `{key}`"),
                ));
            }
        }
    }

    Ok(attrs)
}

fn parse_resolution(val: &str, offset: u64) -> Result<(u32, u32)> {
    let (w_str, h_str) = val.split_once('x').ok_or_else(|| {
        hls_malformed(
            "#EXT-X-STREAM-INF/RESOLUTION",
            offset,
            format!("expected `WxH`, found `{val}`"),
        )
    })?;
    let w = parse_u32(w_str, "#EXT-X-STREAM-INF/RESOLUTION", offset)?;
    let h = parse_u32(h_str, "#EXT-X-STREAM-INF/RESOLUTION", offset)?;
    Ok((w, h))
}

fn parse_yes_no(val: &str, path: &str, offset: u64) -> Result<bool> {
    match val {
        "YES" => Ok(true),
        "NO" => Ok(false),
        other => Err(hls_malformed(
            path,
            offset,
            format!("expected `YES` or `NO`, found `{other}`"),
        )),
    }
}

fn parse_u32(val: &str, path: &str, offset: u64) -> Result<u32> {
    val.parse::<u32>()
        .map_err(|_| hls_malformed(path, offset, format!("invalid unsigned integer `{val}`")))
}

fn parse_u64(val: &str, path: &str, offset: u64) -> Result<u64> {
    val.parse::<u64>()
        .map_err(|_| hls_malformed(path, offset, format!("invalid unsigned integer `{val}`")))
}

/// Parses a non-negative decimal string as exact integer nanoseconds.
fn parse_decimal_ns(val: &str, path: &str, offset: u64) -> Result<u64> {
    if val.is_empty() {
        return Err(hls_malformed(path, offset, "empty duration"));
    }
    let (int_str, frac_str) = match val.split_once('.') {
        Some((i, f)) => (i, f),
        None => (val, ""),
    };
    if int_str.is_empty() || !int_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(hls_malformed(
            path,
            offset,
            format!("invalid duration `{val}`"),
        ));
    }
    if !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(hls_malformed(
            path,
            offset,
            format!("invalid fractional duration `{val}`"),
        ));
    }
    let secs = int_str
        .parse::<u64>()
        .map_err(|_| hls_malformed(path, offset, format!("duration overflows u64: `{val}`")))?;
    let mut ns = secs.checked_mul(NS_PER_SEC).ok_or_else(|| {
        hls_malformed(path, offset, format!("duration overflows u64 ns: `{val}`"))
    })?;

    let mut scale = NS_PER_SEC / 10;
    for b in frac_str.bytes().take(9) {
        let digit = (b - b'0') as u64;
        ns = ns.checked_add(digit * scale).ok_or_else(|| {
            hls_malformed(path, offset, format!("duration overflows u64 ns: `{val}`"))
        })?;
        scale /= 10;
    }
    Ok(ns)
}

/// Parses a non-negative decimal string as an exact integer rational `(num, den)`.
///
/// Trailing fractional zeros are stripped so `"29.97"` yields `(2997, 100)` and
/// `"60.000"` yields `(60, 1)`.
pub(crate) fn parse_decimal_rational(val: &str) -> Option<(u64, u64)> {
    if val.is_empty() {
        return None;
    }
    let (int_str, frac_raw) = match val.split_once('.') {
        Some((i, f)) => (i, f),
        None => (val, ""),
    };
    if int_str.is_empty() || !int_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac_raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac_str = frac_raw.trim_end_matches('0');
    let mut num = int_str.parse::<u64>().ok()?;
    let mut den = 1u64;
    for b in frac_str.bytes() {
        let digit = (b - b'0') as u64;
        num = num.checked_mul(10)?.checked_add(digit)?;
        den = den.checked_mul(10)?;
    }
    Some((num, den))
}
