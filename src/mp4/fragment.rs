//! Fragmented MP4 boxes: `moov/mvex` defaults, top-level `sidx` segment
//! indexes, and `moof` (`mfhd`, `traf`, `tfhd`, `tfdt`, `trun`) samples.

use std::collections::HashMap;

use mp4_atom::{Moof, Mvex, Sidx, Tfhd, Trun};

use crate::error::{Error, Result};
use crate::mp4::boxes::RawBox;

/// The largest `moof` box read, in bytes.
pub const MAX_MOOF_SIZE: u64 = 16 * 1024 * 1024;
/// The largest `sidx` box read, in bytes.
pub const MAX_SIDX_SIZE: u64 = 4 * 1024 * 1024;
/// The most fragment samples allowed in one `moof` box.
pub const MAX_FRAGMENT_SAMPLES: usize = 1_000_000;

/// Per-track fragment defaults declared by `moov/mvex/trex`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TrackDefaults {
    /// Target track identifier.
    pub track_id: u32,
    /// Default 1-based sample description index.
    pub default_sample_description_index: u32,
    /// Default sample duration in track timescale ticks.
    pub default_sample_duration: u32,
    /// Default sample size in bytes.
    pub default_sample_size: u32,
    /// Default ISO BMFF sample flags.
    pub default_sample_flags: u32,
}

/// Movie-extends defaults declared by `moov/mvex`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FragmentDefaults {
    /// Optional total duration from `mehd`, in movie timescale ticks.
    pub fragment_duration: Option<u64>,
    /// Track defaults from `trex` children.
    pub tracks: Vec<TrackDefaults>,
}

impl FragmentDefaults {
    /// Look up the `trex` defaults for `track_id`.
    pub fn get(&self, track_id: u32) -> Option<&TrackDefaults> {
        self.tracks.iter().find(|entry| entry.track_id == track_id)
    }
}

/// One entry in a top-level `sidx` segment index box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentReference {
    /// True when this entry references another `sidx` box rather than media.
    pub reference_type: bool,
    /// Byte length of the referenced subsegment or nested `sidx`.
    pub referenced_size: u32,
    /// Duration of the referenced subsegment in the `sidx` timescale.
    pub subsegment_duration: u32,
    /// True when the referenced subsegment starts with a stream access point.
    pub starts_with_sap: bool,
    /// ISO BMFF SAP type (`0..=7`).
    pub sap_type: u8,
    /// Offset from the earliest presentation time to the first SAP, in `sidx` ticks.
    pub sap_delta_time: u32,
}

/// A parsed top-level `sidx` segment index box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentIndex {
    /// Track identifier of the reference stream.
    pub reference_id: u32,
    /// Ticks per second for `earliest_presentation_time`, `subsegment_duration`, and `sap_delta_time`.
    pub timescale: u32,
    /// Earliest presentation time of the first referenced subsegment, in `timescale` ticks.
    pub earliest_presentation_time: u64,
    /// Byte offset from the end of this `sidx` box to the first referenced item.
    pub first_offset: u64,
    /// Ordered subsegment or nested `sidx` references.
    pub references: Vec<SegmentReference>,
}

/// One resolved sample declared inside a `moof/traf/trun` box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FragmentSample {
    pub track_id: u32,
    pub dts: i64,
    pub pts: i64,
    pub duration: u32,
    pub sync: bool,
    pub offset: u64,
    pub size: u32,
    pub description_index: u32,
}

/// Parse `moov/mvex` into [`FragmentDefaults`].
pub(crate) fn parse_mvex(raw: &RawBox<'_>, path: &str) -> Result<FragmentDefaults> {
    let mvex = raw.decode::<Mvex>(path)?;
    let tracks = mvex
        .trex
        .into_iter()
        .map(|trex| TrackDefaults {
            track_id: trex.track_id,
            default_sample_description_index: trex.default_sample_description_index,
            default_sample_duration: trex.default_sample_duration,
            default_sample_size: trex.default_sample_size,
            default_sample_flags: trex.default_sample_flags,
        })
        .collect();
    Ok(FragmentDefaults {
        fragment_duration: mvex.mehd.map(|mehd| mehd.fragment_duration),
        tracks,
    })
}

/// Parse a whole top-level `sidx` box read from `offset`.
pub(crate) fn parse_sidx(bytes: &[u8], offset: u64) -> Result<SegmentIndex> {
    let len = bytes.len() as u64;
    if len > MAX_SIDX_SIZE {
        return Err(Error::mp4_too_large("sidx", len, MAX_SIDX_SIZE));
    }
    let sidx = RawBox::whole(bytes, offset, "sidx")?.decode::<Sidx>("sidx")?;
    let references = sidx
        .references
        .into_iter()
        .map(|r| SegmentReference {
            reference_type: r.reference_type,
            referenced_size: r.referenced_size,
            subsegment_duration: r.subsegment_duration,
            starts_with_sap: r.starts_with_sap,
            sap_type: r.sap_type,
            sap_delta_time: r.sap_delta_time,
        })
        .collect();
    Ok(SegmentIndex {
        reference_id: sidx.reference_id,
        timescale: sidx.timescale,
        earliest_presentation_time: sidx.earliest_presentation_time,
        first_offset: sidx.first_offset,
        references,
    })
}

/// Parse a whole top-level `moof` box read from `moof_offset`.
///
/// Returns `(sequence_number, samples, end_offset)` where `end_offset` is the
/// byte offset immediately past the last referenced sample (or
/// `prev_implicit_offset` if no sample run was present).
pub(crate) fn parse_moof(
    bytes: &[u8],
    moof_offset: u64,
    prev_implicit_offset: u64,
    defaults: Option<&FragmentDefaults>,
    running_dts: &mut HashMap<u32, i64>,
) -> Result<(u32, Vec<FragmentSample>, u64)> {
    let len = bytes.len() as u64;
    if len > MAX_MOOF_SIZE {
        return Err(Error::mp4_too_large("moof", len, MAX_MOOF_SIZE));
    }
    let moof = RawBox::whole(bytes, moof_offset, "moof")?.decode::<Moof>("moof")?;
    let mut implicit_offset = prev_implicit_offset;
    let mut samples = Vec::new();

    for (traf_idx, traf) in moof.traf.iter().enumerate() {
        let traf_path = format!("moof/traf[{}]", traf_idx + 1);
        let tfhd = &traf.tfhd;
        let trex = defaults.and_then(|d| d.get(tfhd.track_id));
        let base_data_offset = if let Some(explicit) = tfhd.base_data_offset {
            explicit
        } else if tfhd.default_base_is_moof {
            moof_offset
        } else {
            implicit_offset
        };

        let mut dts = resolve_initial_dts(
            traf.tfdt.as_ref().map(|t| t.base_media_decode_time),
            tfhd.track_id,
            running_dts,
            &traf_path,
            moof_offset,
        )?;
        let mut current_offset = base_data_offset;
        let mut traf_wrote_offset = false;

        for (trun_idx, trun) in traf.trun.iter().enumerate() {
            let trun_path = format!("{traf_path}/trun[{}]", trun_idx + 1);
            let next_offset = append_trun_samples(
                trun,
                tfhd,
                trex,
                base_data_offset,
                current_offset,
                moof_offset,
                &trun_path,
                &mut dts,
                &mut samples,
            )?;
            current_offset = next_offset;
            traf_wrote_offset = true;
        }

        if traf_wrote_offset {
            implicit_offset = current_offset;
        }
        running_dts.insert(tfhd.track_id, dts);
    }

    Ok((moof.mfhd.sequence_number, samples, implicit_offset))
}

fn resolve_initial_dts(
    tfdt: Option<u64>,
    track_id: u32,
    running_dts: &HashMap<u32, i64>,
    traf_path: &str,
    moof_offset: u64,
) -> Result<i64> {
    match tfdt {
        Some(base) => i64::try_from(base).map_err(|_| {
            Error::mp4_malformed(
                format!("{traf_path}/tfdt"),
                moof_offset,
                format!("base_media_decode_time {base} overflows signed 64-bit integer"),
            )
        }),
        None => Ok(*running_dts.get(&track_id).unwrap_or(&0)),
    }
}

#[allow(clippy::too_many_arguments)]
fn append_trun_samples(
    trun: &Trun,
    tfhd: &Tfhd,
    trex: Option<&TrackDefaults>,
    base_data_offset: u64,
    current_offset: u64,
    moof_offset: u64,
    trun_path: &str,
    dts: &mut i64,
    out: &mut Vec<FragmentSample>,
) -> Result<u64> {
    let run_len = trun.samples.len();
    let total = out.len().saturating_add(run_len);
    if total > MAX_FRAGMENT_SAMPLES {
        return Err(Error::mp4_too_large(
            trun_path,
            total as u64,
            MAX_FRAGMENT_SAMPLES as u64,
        ));
    }

    let mut sample_offset = match trun.data_offset {
        Some(rel) => add_signed_offset(base_data_offset, i64::from(rel), trun_path, moof_offset)?,
        None => current_offset,
    };

    let default_duration = tfhd
        .default_sample_duration
        .or_else(|| trex.map(|t| t.default_sample_duration))
        .unwrap_or(0);
    let default_size = tfhd
        .default_sample_size
        .or_else(|| trex.map(|t| t.default_sample_size))
        .unwrap_or(0);
    let default_flags = tfhd
        .default_sample_flags
        .or_else(|| trex.map(|t| t.default_sample_flags))
        .unwrap_or(0);
    let description_index = tfhd
        .sample_description_index
        .or_else(|| trex.map(|t| t.default_sample_description_index))
        .unwrap_or(1);

    out.reserve(run_len);
    for (idx, entry) in trun.samples.iter().enumerate() {
        let duration = entry.duration.unwrap_or(default_duration);
        let size = entry.size.unwrap_or(default_size);
        let flags = entry.flags.unwrap_or(default_flags);
        let sync = (flags & (1 << 16)) == 0;
        let cts = entry.cts.unwrap_or(0);
        let pts = dts.checked_add(cts).ok_or_else(|| {
            Error::mp4_inconsistent(
                trun_path,
                format!(
                    "sample {idx}: dts {} plus cts {cts} overflows 64 bits",
                    *dts
                ),
            )
        })?;

        out.push(FragmentSample {
            track_id: tfhd.track_id,
            dts: *dts,
            pts,
            duration,
            sync,
            offset: sample_offset,
            size,
            description_index,
        });

        sample_offset = sample_offset.checked_add(u64::from(size)).ok_or_else(|| {
            Error::mp4_inconsistent(
                trun_path,
                format!("sample {idx}: offset {sample_offset} plus size {size} overflows 64 bits"),
            )
        })?;
        *dts = dts.checked_add(i64::from(duration)).ok_or_else(|| {
            Error::mp4_inconsistent(
                trun_path,
                format!(
                    "sample {idx}: dts {} plus duration {duration} overflows 64 bits",
                    *dts
                ),
            )
        })?;
    }

    Ok(sample_offset)
}

fn add_signed_offset(base: u64, delta: i64, path: &str, moof_offset: u64) -> Result<u64> {
    let sum = i128::from(base) + i128::from(delta);
    u64::try_from(sum).map_err(|_| {
        Error::mp4_malformed(
            path,
            moof_offset,
            format!("data_offset {delta} from base {base} falls outside 64-bit file range"),
        )
    })
}
