//! Deterministic mutation/fuzz harness over real and damaged container seeds.
//!
//! Feeds truncated, bit-flipped, size-corrupted, deeply nested, and spliced
//! inputs into every public parser and demuxer entry point. Any panic or slow
//! hang fails immediately and prints the seed name, mutation kind, and index.

use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::{Duration, Instant};

use containr::TrackKind;
use containr::dash::parse_mpd;
use containr::hls::parse_playlist;
use containr::mkv;
use containr::mp4;

const SEED_DIR_ENV: &str = "CONTAINR_FUZZ_SEEDS_DIR";
const PUSH_LIMIT: usize = 2 * 1024 * 1024;
const READ_PACKETS: usize = 8;
const SLOW_MUTATION: Duration = Duration::from_secs(2);
const RANDOM_MUTATIONS_PER_SEED: usize = 1500;
const CHUNK_SIZES: &[usize] = &[1, 7, 64, 4096];

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }
}

fn load_seeds() -> Vec<(String, Vec<u8>)> {
    let Some(seed_dir) = std::env::var_os(SEED_DIR_ENV) else {
        eprintln!("{SEED_DIR_ENV} is not set; skipping external seed sweep");
        return Vec::new();
    };
    let dir = Path::new(&seed_dir);
    if !dir.is_dir() {
        eprintln!(
            "seed dir {} not present; skipping external seed sweep",
            dir.display()
        );
        return Vec::new();
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("read seed dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    entries
        .into_iter()
        .map(|p| {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_owned();
            let bytes = std::fs::read(&p).expect("read seed file");
            (name, bytes)
        })
        .collect()
}

fn exercise_mp4(bytes: &[u8], chunk_size: usize) {
    if let Ok(mut demuxer) = mp4::Demuxer::open(Cursor::new(bytes)) {
        let ids: Vec<u32> = demuxer.tracks().iter().map(|t| t.id).collect();
        for id in ids {
            if let Ok(pkts) = demuxer.track_packets(id) {
                for pkt in pkts.take(64) {
                    if pkt.is_err() {
                        break;
                    }
                }
            }
        }
        let mut count = 0usize;
        for pkt in demuxer.packets() {
            let Ok(pkt) = pkt else {
                break;
            };
            if count < READ_PACKETS {
                let _ = demuxer.read_packet(&pkt);
            }
            count += 1;
            if count >= 256 {
                break;
            }
        }
        let _ = demuxer.chapters().len() + demuxer.metadata().len() + demuxer.segment_index().len();
    }

    for kind in [TrackKind::Video, TrackKind::Audio, TrackKind::Subtitle] {
        let _ = mp4::first_track_timing(Cursor::new(bytes), kind);
    }

    // Whole push
    let mut push = mp4::PushDemuxer::new(PUSH_LIMIT);
    if push.push_bytes(bytes).is_ok() {
        let _ = push.finish();
        while push.pop_packet().is_some() {}
    }

    // Chunked push
    let mut push = mp4::PushDemuxer::new(PUSH_LIMIT);
    let step = chunk_size.max(1);
    for chunk in bytes.chunks(step) {
        if push.push_bytes(chunk).is_err() {
            break;
        }
        while push.pop_packet().is_some() {}
    }
    let _ = push.finish();
    while push.pop_packet().is_some() {}
}

fn exercise_mkv(bytes: &[u8], chunk_size: usize) {
    if let Ok(mut demuxer) = mkv::Demuxer::open(Cursor::new(bytes)) {
        let ids: Vec<u32> = demuxer.tracks().iter().map(|t| t.id).collect();
        for id in ids {
            if let Ok(pkts) = demuxer.track_packets(id) {
                for pkt in pkts.take(64) {
                    if pkt.is_err() {
                        break;
                    }
                }
            }
        }
        let mut count = 0usize;
        for pkt in demuxer.packets() {
            let Ok(pkt) = pkt else {
                break;
            };
            if count < READ_PACKETS {
                let _ = demuxer.read_packet(&pkt);
            }
            count += 1;
            if count >= 256 {
                break;
            }
        }
        let attachments: Vec<_> = demuxer.attachments().iter().take(8).cloned().collect();
        for att in &attachments {
            let _ = demuxer.read_attachment(att);
        }
        let _ = demuxer.chapters().len()
            + demuxer.metadata().len()
            + demuxer.cues().len()
            + demuxer.seek_head().len();
    }

    for kind in [TrackKind::Video, TrackKind::Audio, TrackKind::Subtitle] {
        let _ = mkv::first_track_timing(Cursor::new(bytes), kind);
    }

    // Whole push
    let mut push = mkv::PushDemuxer::new(PUSH_LIMIT);
    if push.push_bytes(bytes).is_ok() {
        let _ = push.finish();
        while push.pop_packet().is_some() {}
    }

    // Chunked push
    let mut push = mkv::PushDemuxer::new(PUSH_LIMIT);
    let step = chunk_size.max(1);
    for chunk in bytes.chunks(step) {
        if push.push_bytes(chunk).is_err() {
            break;
        }
        while push.pop_packet().is_some() {}
    }
    let _ = push.finish();
    while push.pop_packet().is_some() {}
}

fn exercise_manifests(bytes: &[u8]) {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let _ = parse_playlist(text);
        let _ = parse_mpd(text);
    } else {
        let lossy = String::from_utf8_lossy(bytes);
        let _ = parse_playlist(&lossy);
        let _ = parse_mpd(&lossy);
    }
}

fn exercise_all(label: &str, bytes: &[u8], chunk_size: usize) {
    let start = Instant::now();
    let res = catch_unwind(AssertUnwindSafe(|| {
        exercise_mp4(bytes, chunk_size);
        exercise_mkv(bytes, chunk_size);
        exercise_manifests(bytes);
    }));
    let elapsed = start.elapsed();
    if res.is_err() {
        panic!("PANIC on {label} (len={})", bytes.len());
    }
    if elapsed > SLOW_MUTATION {
        panic!("SLOW/HANG ({elapsed:?}) on {label} (len={})", bytes.len());
    }
}

fn mutate(base: &[u8], other: &[u8], rng: &mut Rng) -> (Vec<u8>, &'static str) {
    if base.is_empty() {
        return (vec![rng.byte()], "empty-grow");
    }
    let mut out = base.to_vec();
    match rng.range(10) {
        // Single bit flip
        0 => {
            let idx = rng.range(out.len());
            out[idx] ^= 1 << rng.range(8);
            (out, "bit-flip")
        }
        // Multi-byte overwrite with boundary value
        1 => {
            let idx = rng.range(out.len());
            let vals: &[u8] = &[0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF];
            out[idx] = vals[rng.range(vals.len())];
            (out, "byte-boundary")
        }
        // u32 size/count field corruption
        2 => {
            if out.len() >= 4 {
                let idx = rng.range(out.len() - 3);
                let vals: &[u32] = &[
                    0,
                    1,
                    7,
                    8,
                    15,
                    16,
                    0x00FF_FFFF,
                    0x7FFF_FFFF,
                    0x8000_0000,
                    0xFFFF_FFFE,
                    0xFFFF_FFFF,
                ];
                let v = vals[rng.range(vals.len())];
                out[idx..idx + 4].copy_from_slice(&v.to_be_bytes());
            }
            (out, "u32-corrupt")
        }
        // u64 size field or EBML unknown-size corruption
        3 => {
            if out.len() >= 8 {
                let idx = rng.range(out.len() - 7);
                let patterns: &[[u8; 8]] = &[
                    [0x00; 8],
                    [0xFF; 8],
                    [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                    [0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                    [0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
                    [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01],
                    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0F],
                ];
                out[idx..idx + 8].copy_from_slice(&patterns[rng.range(patterns.len())]);
            }
            (out, "u64-corrupt")
        }
        // Truncate
        4 => {
            let cut = rng.range(out.len());
            out.truncate(cut);
            (out, "truncate")
        }
        // Delete slice
        5 => {
            let start = rng.range(out.len());
            let len = rng.range((out.len() - start).clamp(1, 256)) + 1;
            let end = (start + len).min(out.len());
            out.drain(start..end);
            (out, "delete")
        }
        // Duplicate slice
        6 => {
            if out.len() < 256 * 1024 {
                let start = rng.range(out.len());
                let len = rng.range((out.len() - start).clamp(1, 128)) + 1;
                let end = (start + len).min(out.len());
                let dup = out[start..end].to_vec();
                let at = rng.range(out.len() + 1);
                out.splice(at..at, dup);
            }
            (out, "duplicate")
        }
        // Splice with another seed
        7 => {
            if !other.is_empty() && out.len() < 256 * 1024 {
                let a = rng.range(out.len() + 1);
                let b_start = rng.range(other.len());
                let b_len = rng.range((other.len() - b_start).clamp(1, 512)) + 1;
                let b_end = (b_start + b_len).min(other.len());
                out.splice(a..a, other[b_start..b_end].iter().copied());
            }
            (out, "splice")
        }
        // Insert random bytes
        8 => {
            if out.len() < 256 * 1024 {
                let at = rng.range(out.len() + 1);
                let len = rng.range(16) + 1;
                let ins: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
                out.splice(at..at, ins);
            }
            (out, "insert-random")
        }
        // Swap bytes / burst flip
        _ => {
            let count = rng.range(8) + 1;
            for _ in 0..count {
                let idx = rng.range(out.len());
                out[idx] = rng.byte();
            }
            (out, "burst-overwrite")
        }
    }
}

fn mp4_nested(kind: &[u8; 4], depth: usize) -> Vec<u8> {
    let mut inner = Vec::new();
    for _ in 0..depth {
        let len = (inner.len() + 8) as u32;
        let mut box_bytes = Vec::with_capacity(inner.len() + 8);
        box_bytes.extend_from_slice(&len.to_be_bytes());
        box_bytes.extend_from_slice(kind);
        box_bytes.extend_from_slice(&inner);
        inner = box_bytes;
    }
    inner
}

fn mkv_ebml_nested(id: &[u8], depth: usize, wrap_segment: bool) -> Vec<u8> {
    let mut inner = vec![0xD7, 0x81, 0x01];
    for _ in 0..depth {
        let size = inner.len() as u64;
        let mut buf = Vec::new();
        buf.extend_from_slice(id);
        // 4-byte EBML vint size with marker 0x10
        buf.extend_from_slice(&((0x1000_0000u32 | size as u32).to_be_bytes()));
        buf.extend_from_slice(&inner);
        inner = buf;
    }
    if !wrap_segment {
        return inner;
    }
    // Minimal EBML header + Segment header (unknown size) + inner
    let mut out = vec![
        0x1A, 0x45, 0xDF, 0xA3, 0x8C, 0x42, 0x86, 0x81, 0x01, 0x42, 0x82, 0x88, b'm', b'a', b't',
        b'r', b'o', b's', b'k', b'a', 0x18, 0x53, 0x80, 0x67, 0xFF,
    ];
    out.extend_from_slice(&inner);
    out
}

#[test]
fn fuzz_empty_and_tiny_inputs() {
    exercise_all("empty", &[], 1);
    for len in 1..=16 {
        for fill in [0x00u8, 0x01, 0x1A, 0x80, 0xFF, b'<', b'#'] {
            let buf = vec![fill; len];
            exercise_all(&format!("tiny-len{len}-fill{fill:#04x}"), &buf, 7);
        }
    }
}

#[test]
fn fuzz_deep_recursion_and_nesting() {
    // Deep MP4 boxes
    for kind in [
        b"moov", b"trak", b"mdia", b"minf", b"stbl", b"udta", b"moof", b"traf", b"sidx",
    ] {
        let bytes = mp4_nested(kind, 200);
        exercise_all(
            &format!("mp4-nested-{}", String::from_utf8_lossy(kind)),
            &bytes,
            64,
        );
    }

    // Deep MKV chapters, tags, segments
    for (name, id) in [
        ("chapter-atom", &[0xB6u8][..]),
        ("edition", &[0x45, 0xB9][..]),
        ("simple-tag", &[0x67, 0xC8][..]),
        ("cluster", &[0x1F, 0x43, 0xB6, 0x75][..]),
        ("block-group", &[0xA0][..]),
    ] {
        let bytes = mkv_ebml_nested(id, 200, true);
        exercise_all(&format!("mkv-nested-{name}"), &bytes, 64);
    }

    // Deep XML for DASH
    let mut xml = String::new();
    for _ in 0..300 {
        xml.push_str("<MPD>");
    }
    for _ in 0..300 {
        xml.push_str("</MPD>");
    }
    exercise_all("dash-deep-xml", xml.as_bytes(), 64);
}

#[test]
fn fuzz_seed_files_mutations() {
    let seeds = load_seeds();
    if seeds.is_empty() {
        return;
    }

    let mut rng = Rng::new(0xC047_A12E_F022_0001);
    let mut total_cases = 0usize;

    for (si, (name, bytes)) in seeds.iter().enumerate() {
        // 1. Unmodified seed
        exercise_all(&format!("{name}:orig"), bytes, 4096);
        total_cases += 1;

        // 2. Truncations: first 256 bytes individually + sampled across the rest
        let head = bytes.len().min(256);
        for cut in 0..head {
            exercise_all(&format!("{name}:trunc-{cut}"), &bytes[..cut], 4096);
            total_cases += 1;
        }
        let step = (bytes.len() / 64).max(1);
        for cut in (head..bytes.len()).step_by(step) {
            exercise_all(&format!("{name}:trunc-{cut}"), &bytes[..cut], 4096);
            total_cases += 1;
        }

        // 3. Deterministic random mutations
        for mi in 0..RANDOM_MUTATIONS_PER_SEED {
            let other_idx = rng.range(seeds.len());
            let other = &seeds[other_idx].1;
            let (mutated, kind) = mutate(bytes, other, &mut rng);
            let chunk_size = CHUNK_SIZES[mi % CHUNK_SIZES.len()];
            exercise_all(
                &format!("{name}:mut-{mi}-{kind}-chunk{chunk_size}"),
                &mutated,
                chunk_size,
            );
            total_cases += 1;
        }

        // 4. Cross-seed splice check with next seed
        let next = &seeds[(si + 1) % seeds.len()].1;
        let half_a = bytes.len() / 2;
        let half_b = next.len() / 2;
        let mut combined = Vec::with_capacity(half_a + (next.len() - half_b));
        combined.extend_from_slice(&bytes[..half_a]);
        combined.extend_from_slice(&next[half_b..]);
        exercise_all(&format!("{name}:half-splice"), &combined, 64);
        total_cases += 1;
    }

    eprintln!(
        "damaged_fuzz completed {total_cases} cases across {} seeds",
        seeds.len()
    );
}

fn find_mp4_header_offsets(bytes: &[u8]) -> Vec<usize> {
    let known: &[&[u8; 4]] = &[
        b"ftyp", b"moov", b"mvhd", b"trak", b"tkhd", b"edts", b"elst", b"mdia", b"mdhd", b"hdlr",
        b"minf", b"stbl", b"stsd", b"stts", b"ctts", b"stsc", b"stsz", b"stz2", b"stco", b"co64",
        b"stss", b"mvex", b"trex", b"mehd", b"moof", b"mfhd", b"traf", b"tfhd", b"tfdt", b"trun",
        b"sidx", b"udta", b"meta", b"keys", b"ilst", b"chpl", b"colr", b"pasp", b"wave", b"avc1",
        b"hvc1", b"av01", b"vp09", b"mp4a", b"Opus", b"tx3g", b"tref", b"chap",
    ];
    let mut offsets = Vec::new();
    for i in 4..bytes.len() {
        if i + 4 > bytes.len() {
            break;
        }
        let tag = &bytes[i..i + 4];
        if known.iter().any(|k| k.as_slice() == tag) {
            offsets.push(i - 4);
        }
    }
    offsets
}

#[test]
fn fuzz_mp4_structure_aware_mutations() {
    let seeds = load_seeds();
    let mut count = 0usize;
    for (name, bytes) in &seeds {
        if !(name.ends_with(".mp4") || name.ends_with(".mov")) {
            continue;
        }
        let offsets = find_mp4_header_offsets(bytes);
        for &off in &offsets {
            // Corrupt box size
            for size in [0u32, 1, 7, 8, 15, 0x7FFF_FFFF, 0xFFFF_FFFF] {
                let mut copy = bytes.clone();
                copy[off..off + 4].copy_from_slice(&size.to_be_bytes());
                exercise_all(&format!("{name}:box@{off}-size{size:#x}"), &copy, 4096);
                count += 1;
            }
            // Corrupt first body words (version/flags, entry_count, timescale, duration)
            for delta in [8usize, 12, 16, 20] {
                if off + delta + 4 <= bytes.len() {
                    for val in [0u32, 1, 0x7FFF_FFFF, 0xFFFF_FFFF] {
                        let mut copy = bytes.clone();
                        copy[off + delta..off + delta + 4].copy_from_slice(&val.to_be_bytes());
                        exercise_all(
                            &format!("{name}:box@{off}+{delta}-val{val:#x}"),
                            &copy,
                            4096,
                        );
                        count += 1;
                    }
                }
            }
            // Truncate right around box boundary
            for cut in [off, off + 4, off + 8, off + 12]
                .into_iter()
                .filter(|&c| c < bytes.len())
            {
                exercise_all(&format!("{name}:box@{off}-cut{cut}"), &bytes[..cut], 4096);
                count += 1;
            }
        }
    }
    eprintln!("fuzz_mp4_structure_aware_mutations completed {count} cases");
}

#[test]
fn fuzz_mkv_structure_aware_mutations() {
    let seeds = load_seeds();
    let mut count = 0usize;
    let critical_ids: &[&[u8]] = &[
        &[0x1A, 0x45, 0xDF, 0xA3], // EBML
        &[0x18, 0x53, 0x80, 0x67], // Segment
        &[0x15, 0x49, 0xA9, 0x66], // Info
        &[0x16, 0x54, 0xAE, 0x6B], // Tracks
        &[0x1F, 0x43, 0xB6, 0x75], // Cluster
        &[0x1C, 0x53, 0xBB, 0x6B], // Cues
        &[0x10, 0x43, 0xA7, 0x70], // Chapters
        &[0x12, 0x54, 0xC3, 0x67], // Tags
        &[0x19, 0x41, 0xA4, 0x69], // Attachments
        &[0x6D, 0x80],             // ContentEncoding
        &[0xA0],                   // BlockGroup
        &[0xA3],                   // SimpleBlock
        &[0xA1],                   // Block
    ];
    for (name, bytes) in &seeds {
        if !(name.ends_with(".mkv") || name.ends_with(".webm")) {
            continue;
        }
        let scan_len = bytes.len().min(4096);
        let mut hits = Vec::new();
        for pos in 0..scan_len {
            for id in critical_ids {
                if bytes[pos..].starts_with(id) {
                    hits.push((pos, id.len()));
                    break;
                }
            }
        }
        for &(pos, id_len) in hits.iter().take(120) {
            let size_at = pos + id_len;
            if size_at >= bytes.len() {
                continue;
            }
            for &size_byte in &[0x00u8, 0x80, 0x81, 0xFE, 0xFF] {
                let mut copy = bytes.clone();
                copy[size_at] = size_byte;
                exercise_all(
                    &format!("{name}:ebml@{pos}-sz{size_byte:#04x}"),
                    &copy,
                    4096,
                );
                count += 1;
            }
            if size_at + 8 <= bytes.len() {
                let mut copy = bytes.clone();
                copy[size_at..size_at + 8]
                    .copy_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
                exercise_all(&format!("{name}:ebml@{pos}-unk8"), &copy, 4096);
                count += 1;
            }
            if size_at + 1 < bytes.len() {
                let mut copy = bytes.clone();
                copy[size_at + 1] ^= 0xFF;
                exercise_all(&format!("{name}:ebml@{pos}-bodyflip"), &copy, 4096);
                count += 1;
            }
        }
    }
    eprintln!("fuzz_mkv_structure_aware_mutations completed {count} cases");
}

#[test]
fn fuzz_manifests_adversarial() {
    let hls_cases = [
        "",
        "#EXTM3U\n",
        "#EXTM3U\n#EXT-X-VERSION:999999999999999999999999\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:18446744073709551615\n",
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:18446744073709551615\n#EXTINF:1.0,\na.ts\n#EXTINF:1.0,\nb.ts\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:18446744073709551615.9999999999999,\na.ts\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:-5.0,\na.ts\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:NaN,\na.ts\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-BYTERANGE:18446744073709551615@18446744073709551615\na.ts\n",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=99999999999x1,FRAME-RATE=1.0000000000000000000\nfoo.m3u8\n",
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"unclosed\n",
        "#EXTM3U\n#EXT-X-MAP:URI=\"a\"b\"\n",
        "\u{feff}#EXTM3U\r\n#EXT-X-TARGETDURATION:6\r\n#EXTINF:6.000,ééé\r\nseg.ts\r\n#EXT-X-ENDLIST\r\n",
    ];
    for (i, case) in hls_cases.iter().enumerate() {
        exercise_all(&format!("hls-adv-{i}"), case.as_bytes(), 7);
    }

    let dash_cases = [
        "",
        "<?xml version=\"1.0\"?><!DOCTYPE mpd [<!ENTITY a \"x\">]><MPD/>",
        "<MPD><!-- unclosed comment",
        "<MPD><!-- -- --></MPD>",
        "<MPD><![CDATA[ unclosed",
        "<MPD><?pi unclosed",
        "<MPD a=\"1\" a=\"2\"/>",
        "<MPD a=\"&amp;&lt;&gt;&quot;&apos;&#x1F600;&#65;&#x110000;&unknown;\"/>",
        "<MPD><Period><AdaptationSet><Representation><SegmentTemplate timescale=\"0\" duration=\"10\"/></Representation></AdaptationSet></Period></MPD>",
        "<MPD><Period><AdaptationSet><Representation><SegmentTemplate timescale=\"1\"><SegmentTimeline><S t=\"0\" d=\"1\" r=\"999999999\"/></SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>",
        "<MPD><Period><AdaptationSet><Representation><SegmentTemplate timescale=\"1\"><SegmentTimeline><S t=\"0\" d=\"1\" r=\"-1\"/></SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>",
        "<MPD><Period id=\"é\"><AdaptationSet/></Period></MPD>",
        "<MPD a='unclosed",
        "<MPD><A></B></MPD>",
        "<MPD>trailing</MPD>extra",
    ];
    for (i, case) in dash_cases.iter().enumerate() {
        exercise_all(&format!("dash-adv-{i}"), case.as_bytes(), 7);
    }
}

fn mp4_moov_before_mdat(bytes: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let sz = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"moov" {
            return true;
        }
        if kind == b"mdat" {
            return false;
        }
        if sz < 8 {
            return false;
        }
        pos += sz;
    }
    false
}

#[test]
fn push_demuxer_matches_seekable_on_seeds() {
    let seeds = load_seeds();
    for (name, bytes) in &seeds {
        if name.ends_with(".mp4") || name.ends_with(".mov") {
            let Ok(demuxer) = mp4::Demuxer::open(Cursor::new(bytes)) else {
                continue;
            };
            let seek_count = demuxer.packets().filter_map(|p| p.ok()).count();
            let mut push = mp4::PushDemuxer::new(PUSH_LIMIT);
            let mut push_count = 0usize;
            let mut failed = false;
            for chunk in bytes.chunks(128) {
                if push.push_bytes(chunk).is_err() {
                    failed = true;
                    break;
                }
                while push.pop_packet().is_some() {
                    push_count += 1;
                }
            }
            if !failed && push.finish().is_err() {
                failed = true;
            }
            while push.pop_packet().is_some() {
                push_count += 1;
            }
            if !failed && mp4_moov_before_mdat(bytes) {
                assert_eq!(
                    seek_count, push_count,
                    "mp4 packet count mismatch on {name}: seekable={seek_count}, push={push_count}"
                );
            }
        } else if name.ends_with(".mkv") || name.ends_with(".webm") {
            let Ok(demuxer) = mkv::Demuxer::open(Cursor::new(bytes)) else {
                continue;
            };
            let seek_count = demuxer.packets().filter_map(|p| p.ok()).count();
            let mut push = mkv::PushDemuxer::new(PUSH_LIMIT);
            let mut push_count = 0usize;
            let mut failed = false;
            for chunk in bytes.chunks(128) {
                if push.push_bytes(chunk).is_err() {
                    failed = true;
                    break;
                }
                while push.pop_packet().is_some() {
                    push_count += 1;
                }
            }
            if !failed && push.finish().is_err() {
                failed = true;
            }
            while push.pop_packet().is_some() {
                push_count += 1;
            }
            if !failed {
                assert_eq!(
                    seek_count, push_count,
                    "mkv packet count mismatch on {name}: seekable={seek_count}, push={push_count}"
                );
            }
        }
    }
}
