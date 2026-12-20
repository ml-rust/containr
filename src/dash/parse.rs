//! MPEG-DASH MPD parsing, ISO 8601 duration decoding, and template expansion.

use crate::dash::types::{
    AdaptationSet, ByteRangeSegment, MAX_EXPANDED_SEGMENTS, MediaSegment, Mpd, MpdType, Period,
    Representation,
};
use crate::dash::xml::{XmlElement, parse_xml};
use crate::error::{Container, Error, Result};

const NS_PER_SEC: u64 = 1_000_000_000;
const MAX_FORMAT_WIDTH: usize = 64;

fn dash_malformed(path: &str, offset: u64, reason: impl Into<String>) -> Error {
    Error::Malformed {
        container: Container::Dash,
        path: path.to_string(),
        offset,
        reason: reason.into(),
    }
}

fn dash_too_large(path: &str, declared: u64, limit: u64) -> Error {
    Error::TooLarge {
        container: Container::Dash,
        path: path.to_string(),
        declared,
        limit,
    }
}

fn dash_missing(path: &str) -> Error {
    Error::MissingBox {
        container: Container::Dash,
        path: path.to_string(),
    }
}

/// Parses an MPEG-DASH (`.mpd`) manifest into a typed [`Mpd`].
///
/// Uses an in-house bounded XML parser, preserves all durations, timestamps, and
/// frame rates as exact integers, and enforces [`MAX_EXPANDED_SEGMENTS`] before
/// expanding `SegmentTimeline` repeat counts.
pub fn parse_mpd(input: &str) -> Result<Mpd> {
    let root = parse_xml(input)?;
    if root.name != "MPD" {
        return Err(dash_malformed(
            &root.path,
            root.offset,
            format!("expected root element `<MPD>`, found `<{}>`", root.name),
        ));
    }

    let mpd_type = match root.attr("type").unwrap_or("static") {
        "static" => MpdType::Static,
        "dynamic" => MpdType::Dynamic,
        other => {
            return Err(dash_malformed(
                &root.path,
                root.offset,
                format!("expected `static` or `dynamic` for MPD `type`, found `{other}`"),
            ));
        }
    };

    let media_presentation_duration_ns = root
        .attr("mediaPresentationDuration")
        .map(|v| parse_iso_duration_ns(v, &root.path, root.offset))
        .transpose()?;

    let min_buffer_time_ns = root
        .attr("minBufferTime")
        .map(|v| parse_iso_duration_ns(v, &root.path, root.offset))
        .transpose()?;

    let profiles = root.attr("profiles").map(parse_csv).unwrap_or_default();

    let base_url = read_base_url(&root);

    let mut periods = Vec::new();
    for p_elem in root.children_named("Period") {
        periods.push(parse_period(p_elem, media_presentation_duration_ns)?);
    }

    Ok(Mpd {
        mpd_type,
        media_presentation_duration_ns,
        min_buffer_time_ns,
        profiles,
        base_url,
        periods,
    })
}

fn parse_period(elem: &XmlElement, mpd_duration_ns: Option<u64>) -> Result<Period> {
    let id = elem.attr("id").map(str::to_string);
    let start_ns = elem
        .attr("start")
        .map(|v| parse_iso_duration_ns(v, &elem.path, elem.offset))
        .transpose()?;
    let duration_ns = elem
        .attr("duration")
        .map(|v| parse_iso_duration_ns(v, &elem.path, elem.offset))
        .transpose()?;

    let effective_duration = duration_ns.or(mpd_duration_ns);
    let mut adaptation_sets = Vec::new();
    for as_elem in elem.children_named("AdaptationSet") {
        adaptation_sets.push(parse_adaptation_set(as_elem, effective_duration)?);
    }

    Ok(Period {
        id,
        start_ns,
        duration_ns,
        adaptation_sets,
    })
}

fn parse_adaptation_set(
    elem: &XmlElement,
    period_duration_ns: Option<u64>,
) -> Result<AdaptationSet> {
    let content_type = elem.attr("contentType").map(str::to_string);
    let mime_type = elem.attr("mimeType").map(str::to_string);
    let codecs = elem.attr("codecs").map(parse_csv).unwrap_or_default();
    let lang = elem.attr("lang").map(str::to_string);

    let inherited_template = elem.child("SegmentTemplate");
    let inherited_list = elem.child("SegmentList");
    let inherited_base = elem.child("SegmentBase");

    let mut representations = Vec::new();
    for rep_elem in elem.children_named("Representation") {
        let rep = parse_representation(
            rep_elem,
            &codecs,
            period_duration_ns,
            inherited_template,
            inherited_list,
            inherited_base,
        )?;
        representations.push(rep);
    }

    Ok(AdaptationSet {
        content_type,
        mime_type,
        codecs,
        lang,
        representations,
    })
}

fn parse_representation(
    elem: &XmlElement,
    parent_codecs: &[String],
    period_duration_ns: Option<u64>,
    parent_template: Option<&XmlElement>,
    parent_list: Option<&XmlElement>,
    parent_base: Option<&XmlElement>,
) -> Result<Representation> {
    let id = elem
        .attr("id")
        .ok_or_else(|| dash_missing(&format!("{}/@id", elem.path)))?
        .to_string();
    let bandwidth = elem
        .attr("bandwidth")
        .ok_or_else(|| dash_missing(&format!("{}/@bandwidth", elem.path)))
        .and_then(|v| parse_u64(v, &elem.path, elem.offset))?;

    let width = elem
        .attr("width")
        .map(|v| parse_u32(v, &elem.path, elem.offset))
        .transpose()?;
    let height = elem
        .attr("height")
        .map(|v| parse_u32(v, &elem.path, elem.offset))
        .transpose()?;
    let frame_rate = elem
        .attr("frameRate")
        .map(|v| parse_frame_rate(v, &elem.path, elem.offset))
        .transpose()?;
    let audio_sampling_rate = elem
        .attr("audioSamplingRate")
        .map(|v| parse_u32(v, &elem.path, elem.offset))
        .transpose()?;
    let codecs = elem
        .attr("codecs")
        .map(parse_csv)
        .unwrap_or_else(|| parent_codecs.to_vec());
    let base_url = read_base_url(elem);

    let (init_segment, segments) = resolve_segments(
        elem,
        &id,
        bandwidth,
        base_url.as_deref(),
        period_duration_ns,
        parent_template,
        parent_list,
        parent_base,
    )?;

    Ok(Representation {
        id,
        bandwidth,
        width,
        height,
        frame_rate,
        audio_sampling_rate,
        codecs,
        base_url,
        init_segment,
        segments,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_segments(
    rep_elem: &XmlElement,
    rep_id: &str,
    bandwidth: u64,
    base_url: Option<&str>,
    period_duration_ns: Option<u64>,
    parent_template: Option<&XmlElement>,
    parent_list: Option<&XmlElement>,
    parent_base: Option<&XmlElement>,
) -> Result<(Option<ByteRangeSegment>, Vec<MediaSegment>)> {
    if let Some(tpl) = rep_elem.child("SegmentTemplate").or(parent_template) {
        return parse_segment_template(tpl, rep_id, bandwidth, period_duration_ns);
    }
    if let Some(list) = rep_elem.child("SegmentList").or(parent_list) {
        return parse_segment_list(list, base_url);
    }
    if let Some(base) = rep_elem.child("SegmentBase").or(parent_base) {
        return parse_segment_base(base, base_url);
    }
    Ok((None, Vec::new()))
}

fn parse_segment_base(
    elem: &XmlElement,
    rep_base_url: Option<&str>,
) -> Result<(Option<ByteRangeSegment>, Vec<MediaSegment>)> {
    let init_segment = elem
        .child("Initialization")
        .map(parse_init_element)
        .transpose()?;

    let mut segments = Vec::new();
    if let Some(idx_range_str) = elem.attr("indexRange") {
        let range = parse_dash_byte_range(idx_range_str, &elem.path, elem.offset)?;
        segments.push(MediaSegment {
            uri: rep_base_url.unwrap_or_default().to_string(),
            start_ns: None,
            duration_ns: None,
            range: Some(range),
        });
    }

    Ok((init_segment, segments))
}

fn parse_segment_list(
    elem: &XmlElement,
    rep_base_url: Option<&str>,
) -> Result<(Option<ByteRangeSegment>, Vec<MediaSegment>)> {
    let init_segment = elem
        .child("Initialization")
        .map(parse_init_element)
        .transpose()?;

    let timescale = match elem.attr("timescale") {
        Some(v) => {
            let ts = parse_u64(v, &elem.path, elem.offset)?;
            if ts == 0 {
                return Err(dash_malformed(
                    &elem.path,
                    elem.offset,
                    "timescale must be > 0",
                ));
            }
            ts
        }
        None => 1,
    };
    let seg_duration_ns = elem
        .attr("duration")
        .map(|v| {
            let ticks = parse_u64(v, &elem.path, elem.offset)?;
            ticks_to_ns(ticks, timescale, &elem.path, elem.offset)
        })
        .transpose()?;

    let mut segments = Vec::new();
    let mut current_start_ns = Some(0u64);
    for url_elem in elem.children_named("SegmentURL") {
        if segments.len() >= MAX_EXPANDED_SEGMENTS {
            return Err(dash_too_large(
                &url_elem.path,
                segments.len() as u64 + 1,
                MAX_EXPANDED_SEGMENTS as u64,
            ));
        }
        let uri = url_elem
            .attr("media")
            .or(rep_base_url)
            .unwrap_or_default()
            .to_string();
        let range = url_elem
            .attr("mediaRange")
            .map(|v| parse_dash_byte_range(v, &url_elem.path, url_elem.offset))
            .transpose()?;
        segments.push(MediaSegment {
            uri,
            start_ns: seg_duration_ns.and(current_start_ns),
            duration_ns: seg_duration_ns,
            range,
        });
        if let (Some(cur), Some(dur)) = (current_start_ns, seg_duration_ns) {
            current_start_ns = cur.checked_add(dur);
        }
    }

    Ok((init_segment, segments))
}

fn parse_segment_template(
    elem: &XmlElement,
    rep_id: &str,
    bandwidth: u64,
    period_duration_ns: Option<u64>,
) -> Result<(Option<ByteRangeSegment>, Vec<MediaSegment>)> {
    let timescale = match elem.attr("timescale") {
        Some(v) => {
            let ts = parse_u64(v, &elem.path, elem.offset)?;
            if ts == 0 {
                return Err(dash_malformed(
                    &elem.path,
                    elem.offset,
                    "timescale must be > 0",
                ));
            }
            ts
        }
        None => 1,
    };
    let start_number = elem
        .attr("startNumber")
        .map(|v| parse_u64(v, &elem.path, elem.offset))
        .transpose()?
        .unwrap_or(1);

    let init_segment = elem.attr("initialization").map(|tpl| ByteRangeSegment {
        uri: Some(expand_template(tpl, rep_id, bandwidth, start_number, 0)),
        range: None,
    });

    let Some(media_tpl) = elem.attr("media") else {
        return Ok((init_segment, Vec::new()));
    };

    if let Some(timeline) = elem.child("SegmentTimeline") {
        let segs = expand_timeline(
            timeline,
            media_tpl,
            rep_id,
            bandwidth,
            timescale,
            start_number,
        )?;
        return Ok((init_segment, segs));
    }

    if let (Some(dur_attr), Some(total_ns)) = (elem.attr("duration"), period_duration_ns) {
        let dur_ticks = parse_u64(dur_attr, &elem.path, elem.offset)?;
        if dur_ticks == 0 {
            return Err(dash_malformed(
                &elem.path,
                elem.offset,
                "duration must be > 0",
            ));
        }
        let seg_ns = ticks_to_ns(dur_ticks, timescale, &elem.path, elem.offset)?;
        if seg_ns == 0 {
            return Err(dash_malformed(
                &elem.path,
                elem.offset,
                "segment duration rounded to 0 ns",
            ));
        }
        let count = total_ns.div_ceil(seg_ns);
        if count > MAX_EXPANDED_SEGMENTS as u64 {
            return Err(dash_too_large(
                &elem.path,
                count,
                MAX_EXPANDED_SEGMENTS as u64,
            ));
        }
        let mut segments = Vec::with_capacity(count as usize);
        for i in 0..count {
            let number = start_number.saturating_add(i);
            let time = i.saturating_mul(dur_ticks);
            segments.push(MediaSegment {
                uri: expand_template(media_tpl, rep_id, bandwidth, number, time),
                start_ns: Some(i.saturating_mul(seg_ns)),
                duration_ns: Some(seg_ns),
                range: None,
            });
        }
        return Ok((init_segment, segments));
    }

    Ok((init_segment, Vec::new()))
}

fn expand_timeline(
    timeline: &XmlElement,
    media_tpl: &str,
    rep_id: &str,
    bandwidth: u64,
    timescale: u64,
    start_number: u64,
) -> Result<Vec<MediaSegment>> {
    let mut segments = Vec::new();
    let mut current_time: u64 = 0;
    let mut current_number = start_number;

    for s_elem in timeline.children_named("S") {
        if let Some(t_str) = s_elem.attr("t") {
            current_time = parse_u64(t_str, &s_elem.path, s_elem.offset)?;
        }
        let d = s_elem
            .attr("d")
            .ok_or_else(|| dash_missing(&format!("{}/@d", s_elem.path)))
            .and_then(|v| parse_u64(v, &s_elem.path, s_elem.offset))?;
        if d == 0 {
            return Err(dash_malformed(
                &s_elem.path,
                s_elem.offset,
                "SegmentTimeline `<S>` duration `d` must be > 0",
            ));
        }
        let repeat_count: u64 = match s_elem.attr("r") {
            Some(r_str) => {
                let r = r_str.parse::<i64>().map_err(|_| {
                    dash_malformed(
                        &s_elem.path,
                        s_elem.offset,
                        format!("invalid repeat count `r={r_str}`"),
                    )
                })?;
                if r < 0 {
                    return Err(dash_malformed(
                        &s_elem.path,
                        s_elem.offset,
                        format!("negative repeat count `r={r}` is not supported"),
                    ));
                }
                (r as u64).checked_add(1).ok_or_else(|| {
                    dash_too_large(&s_elem.path, u64::MAX, MAX_EXPANDED_SEGMENTS as u64)
                })?
            }
            None => 1,
        };

        let new_total = (segments.len() as u64)
            .checked_add(repeat_count)
            .ok_or_else(|| dash_too_large(&s_elem.path, u64::MAX, MAX_EXPANDED_SEGMENTS as u64))?;
        if new_total > MAX_EXPANDED_SEGMENTS as u64 {
            return Err(dash_too_large(
                &s_elem.path,
                new_total,
                MAX_EXPANDED_SEGMENTS as u64,
            ));
        }

        let dur_ns = ticks_to_ns(d, timescale, &s_elem.path, s_elem.offset)?;
        for _ in 0..repeat_count {
            let start_ns = ticks_to_ns(current_time, timescale, &s_elem.path, s_elem.offset)?;
            segments.push(MediaSegment {
                uri: expand_template(media_tpl, rep_id, bandwidth, current_number, current_time),
                start_ns: Some(start_ns),
                duration_ns: Some(dur_ns),
                range: None,
            });
            current_time = current_time.checked_add(d).ok_or_else(|| {
                dash_malformed(&s_elem.path, s_elem.offset, "SegmentTimeline time overflow")
            })?;
            current_number = current_number.checked_add(1).ok_or_else(|| {
                dash_malformed(&s_elem.path, s_elem.offset, "segment number overflow")
            })?;
        }
    }

    Ok(segments)
}

fn parse_init_element(elem: &XmlElement) -> Result<ByteRangeSegment> {
    let uri = elem.attr("sourceURL").map(str::to_string);
    let range = elem
        .attr("range")
        .map(|v| parse_dash_byte_range(v, &elem.path, elem.offset))
        .transpose()?;
    Ok(ByteRangeSegment { uri, range })
}

fn read_base_url(elem: &XmlElement) -> Option<String> {
    elem.child("BaseURL").map(|b| b.text.trim().to_string())
}

fn parse_csv(val: &str) -> Vec<String> {
    val.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_dash_byte_range(val: &str, path: &str, offset: u64) -> Result<(u64, u64)> {
    let (s_str, e_str) = val
        .split_once('-')
        .ok_or_else(|| dash_malformed(path, offset, format!("invalid byte range `{val}`")))?;
    let start = parse_u64(s_str, path, offset)?;
    let end = parse_u64(e_str, path, offset)?;
    if start > end {
        return Err(dash_malformed(
            path,
            offset,
            format!("byte range start {start} exceeds end {end}"),
        ));
    }
    Ok((start, end))
}

fn parse_frame_rate(val: &str, path: &str, offset: u64) -> Result<(u64, u64)> {
    if let Some((num_s, den_s)) = val.split_once('/') {
        let num = parse_u64(num_s.trim(), path, offset)?;
        let den = parse_u64(den_s.trim(), path, offset)?;
        if den == 0 {
            return Err(dash_malformed(
                path,
                offset,
                "frame rate denominator must be > 0",
            ));
        }
        return Ok((num, den));
    }
    if val.contains('.') {
        let (int_s, frac_raw) = val.split_once('.').unwrap_or((val, ""));
        let frac_s = frac_raw.trim_end_matches('0');
        let mut num = parse_u64(int_s, path, offset)?;
        let mut den = 1u64;
        for b in frac_s.bytes() {
            if !b.is_ascii_digit() {
                return Err(dash_malformed(
                    path,
                    offset,
                    format!("invalid frame rate `{val}`"),
                ));
            }
            num = num
                .checked_mul(10)
                .and_then(|n| n.checked_add((b - b'0') as u64))
                .ok_or_else(|| dash_malformed(path, offset, "frame rate overflows u64"))?;
            den = den
                .checked_mul(10)
                .ok_or_else(|| dash_malformed(path, offset, "frame rate overflows u64"))?;
        }
        return Ok((num, den));
    }
    Ok((parse_u64(val.trim(), path, offset)?, 1))
}

/// Parses an ISO 8601 duration (`P[nD]T[nH][nM][n[.f]S]`) into exact integer nanoseconds.
fn parse_iso_duration_ns(val: &str, path: &str, offset: u64) -> Result<u64> {
    let Some(rest) = val.strip_prefix('P') else {
        return Err(dash_malformed(
            path,
            offset,
            format!("ISO 8601 duration must start with `P`, found `{val}`"),
        ));
    };
    if rest.is_empty() {
        return Err(dash_malformed(path, offset, "empty ISO 8601 duration"));
    }

    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };

    let mut total_ns: u64 = 0;
    let mut saw_component = false;

    if !date_part.is_empty() {
        total_ns = parse_date_components(date_part, total_ns, path, offset)?;
        saw_component = true;
    }

    if let Some(tp) = time_part {
        if tp.is_empty() {
            return Err(dash_malformed(
                path,
                offset,
                format!("ISO 8601 duration `{val}` has empty time section"),
            ));
        }
        total_ns = parse_time_components(tp, total_ns, path, offset)?;
        saw_component = true;
    }

    if !saw_component {
        return Err(dash_malformed(
            path,
            offset,
            format!("ISO 8601 duration `{val}` has no components"),
        ));
    }

    Ok(total_ns)
}

fn parse_date_components(part: &str, mut total_ns: u64, path: &str, offset: u64) -> Result<u64> {
    let mut num_start = 0;
    for (i, b) in part.bytes().enumerate() {
        if b.is_ascii_digit() {
            continue;
        }
        let num_str = &part[num_start..i];
        if num_str.is_empty() {
            return Err(dash_malformed(
                path,
                offset,
                format!("missing number before `{}` in duration", b as char),
            ));
        }
        match b {
            b'D' => {
                let days = parse_u64(num_str, path, offset)?;
                let add = days
                    .checked_mul(86_400)
                    .and_then(|s| s.checked_mul(NS_PER_SEC))
                    .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?;
                total_ns = total_ns
                    .checked_add(add)
                    .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?;
            }
            b'Y' | b'M' => {
                return Err(dash_malformed(
                    path,
                    offset,
                    format!("calendar duration unit `{}` is not supported", b as char),
                ));
            }
            other => {
                return Err(dash_malformed(
                    path,
                    offset,
                    format!("unexpected duration unit `{}`", other as char),
                ));
            }
        }
        num_start = i + 1;
    }
    if num_start != part.len() {
        return Err(dash_malformed(
            path,
            offset,
            "trailing digits without unit in ISO 8601 duration",
        ));
    }
    Ok(total_ns)
}

fn parse_time_components(part: &str, mut total_ns: u64, path: &str, offset: u64) -> Result<u64> {
    let mut num_start = 0;
    for (i, b) in part.bytes().enumerate() {
        if b.is_ascii_digit() || b == b'.' {
            continue;
        }
        let num_str = &part[num_start..i];
        if num_str.is_empty() {
            return Err(dash_malformed(
                path,
                offset,
                format!("missing number before `{}` in duration", b as char),
            ));
        }
        let add = match b {
            b'H' => parse_u64(num_str, path, offset)?
                .checked_mul(3_600)
                .and_then(|s| s.checked_mul(NS_PER_SEC))
                .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?,
            b'M' => parse_u64(num_str, path, offset)?
                .checked_mul(60)
                .and_then(|s| s.checked_mul(NS_PER_SEC))
                .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?,
            b'S' => parse_fractional_seconds_ns(num_str, path, offset)?,
            other => {
                return Err(dash_malformed(
                    path,
                    offset,
                    format!("unexpected time unit `{}` in duration", other as char),
                ));
            }
        };
        total_ns = total_ns
            .checked_add(add)
            .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?;
        num_start = i + 1;
    }
    if num_start != part.len() {
        return Err(dash_malformed(
            path,
            offset,
            "trailing digits without unit in ISO 8601 duration",
        ));
    }
    Ok(total_ns)
}

fn parse_fractional_seconds_ns(val: &str, path: &str, offset: u64) -> Result<u64> {
    let (int_str, frac_str) = match val.split_once('.') {
        Some((i, f)) => (i, f),
        None => (val, ""),
    };
    if int_str.is_empty() || !int_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(dash_malformed(
            path,
            offset,
            format!("invalid seconds `{val}`"),
        ));
    }
    if !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(dash_malformed(
            path,
            offset,
            format!("invalid fractional seconds `{val}`"),
        ));
    }
    let mut ns = parse_u64(int_str, path, offset)?
        .checked_mul(NS_PER_SEC)
        .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?;
    let mut scale = NS_PER_SEC / 10;
    for b in frac_str.bytes().take(9) {
        ns = ns
            .checked_add(((b - b'0') as u64) * scale)
            .ok_or_else(|| dash_malformed(path, offset, "duration overflows u64 ns"))?;
        scale /= 10;
    }
    Ok(ns)
}

fn ticks_to_ns(ticks: u64, timescale: u64, path: &str, offset: u64) -> Result<u64> {
    let ns = (ticks as u128)
        .checked_mul(NS_PER_SEC as u128)
        .map(|v| v / timescale as u128)
        .ok_or_else(|| dash_malformed(path, offset, "timestamp overflows u128"))?;
    u64::try_from(ns).map_err(|_| dash_malformed(path, offset, "timestamp overflows u64 ns"))
}

fn expand_template(tpl: &str, rep_id: &str, bandwidth: u64, number: u64, time: u64) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('$') else {
            out.push('$');
            out.push_str(after);
            return out;
        };
        let token = &after[..end];
        if token.is_empty() {
            out.push('$');
        } else if token == "RepresentationID" {
            out.push_str(rep_id);
        } else if let Some(width) = match_formatted_token(token, "Number") {
            push_formatted_u64(&mut out, number, width);
        } else if let Some(width) = match_formatted_token(token, "Time") {
            push_formatted_u64(&mut out, time, width);
        } else if let Some(width) = match_formatted_token(token, "Bandwidth") {
            push_formatted_u64(&mut out, bandwidth, width);
        } else {
            out.push('$');
            out.push_str(token);
            out.push('$');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn match_formatted_token(token: &str, name: &str) -> Option<usize> {
    if token == name {
        return Some(0);
    }
    let fmt = token.strip_prefix(name)?.strip_prefix("%0")?;
    let digits = fmt.strip_suffix('d')?;
    let width = digits.parse::<usize>().ok()?;
    Some(width.min(MAX_FORMAT_WIDTH))
}

fn push_formatted_u64(out: &mut String, value: u64, width: usize) {
    if width == 0 {
        out.push_str(&value.to_string());
    } else {
        out.push_str(&format!("{value:0width$}"));
    }
}

fn parse_u32(val: &str, path: &str, offset: u64) -> Result<u32> {
    val.parse::<u32>()
        .map_err(|_| dash_malformed(path, offset, format!("invalid unsigned integer `{val}`")))
}

fn parse_u64(val: &str, path: &str, offset: u64) -> Result<u64> {
    val.parse::<u64>()
        .map_err(|_| dash_malformed(path, offset, format!("invalid unsigned integer `{val}`")))
}
