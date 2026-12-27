//! Integration tests for fragmented MP4 demuxing and sans-I/O `PushDemuxer`
//! (both MP4/fMP4 and Matroska/WebM).

#[allow(dead_code)]
#[path = "common/synth.rs"]
mod synth;

use std::io::Cursor;

use containr::error::Error;
use containr::mkv;
use containr::mp4;
use containr::push::{OwnedPacket, PushStatus};

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let total = (8 + body.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn mp4_full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.extend_from_slice(&flags.to_be_bytes()[1..]);
    full.extend_from_slice(body);
    mp4_box(kind, &full)
}

fn build_ftyp() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"iso5");
    body.extend_from_slice(&0x200u32.to_be_bytes());
    body.extend_from_slice(b"iso5");
    body.extend_from_slice(b"iso6");
    body.extend_from_slice(b"mp41");
    mp4_box(b"ftyp", &body)
}

fn build_init_moov() -> Vec<u8> {
    // mvhd v0 (timescale=1000, duration=0, next_track_id=2)
    let mut mvhd_body = Vec::new();
    mvhd_body.extend_from_slice(&0u32.to_be_bytes()); // creation_time
    mvhd_body.extend_from_slice(&0u32.to_be_bytes()); // modification_time
    mvhd_body.extend_from_slice(&1000u32.to_be_bytes()); // timescale
    mvhd_body.extend_from_slice(&0u32.to_be_bytes()); // duration
    mvhd_body.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate
    mvhd_body.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd_body.extend_from_slice(&[0u8; 10]); // reserved
    for v in [0x0001_0000i32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        mvhd_body.extend_from_slice(&v.to_be_bytes());
    }
    mvhd_body.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd_body.extend_from_slice(&2u32.to_be_bytes()); // next_track_id
    let mvhd = mp4_full_box(b"mvhd", 0, 0, &mvhd_body);

    // tkhd v0 (track_id=1, 640x360)
    let mut tkhd_body = Vec::new();
    tkhd_body.extend_from_slice(&0u32.to_be_bytes()); // creation_time
    tkhd_body.extend_from_slice(&0u32.to_be_bytes()); // modification_time
    tkhd_body.extend_from_slice(&1u32.to_be_bytes()); // track_id
    tkhd_body.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd_body.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd_body.extend_from_slice(&[0u8; 8]); // reserved
    tkhd_body.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd_body.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    tkhd_body.extend_from_slice(&0u16.to_be_bytes()); // volume
    tkhd_body.extend_from_slice(&0u16.to_be_bytes()); // reserved
    for v in [0x0001_0000i32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd_body.extend_from_slice(&v.to_be_bytes());
    }
    tkhd_body.extend_from_slice(&(640u32 << 16).to_be_bytes()); // width
    tkhd_body.extend_from_slice(&(360u32 << 16).to_be_bytes()); // height
    let tkhd = mp4_full_box(b"tkhd", 0, 3, &tkhd_body);

    // mdhd v0 (timescale=90000)
    let mut mdhd_body = Vec::new();
    mdhd_body.extend_from_slice(&0u32.to_be_bytes());
    mdhd_body.extend_from_slice(&0u32.to_be_bytes());
    mdhd_body.extend_from_slice(&90_000u32.to_be_bytes());
    mdhd_body.extend_from_slice(&0u32.to_be_bytes());
    mdhd_body.extend_from_slice(&0x55C4u16.to_be_bytes()); // und
    mdhd_body.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = mp4_full_box(b"mdhd", 0, 0, &mdhd_body);

    // hdlr (vide)
    let mut hdlr_body = Vec::new();
    hdlr_body.extend_from_slice(&0u32.to_be_bytes());
    hdlr_body.extend_from_slice(b"vide");
    hdlr_body.extend_from_slice(&[0u8; 12]);
    hdlr_body.extend_from_slice(b"Video\0");
    let hdlr = mp4_full_box(b"hdlr", 0, 0, &hdlr_body);

    // stsd with one avc1 sample entry
    let mut avc1_body = Vec::new();
    avc1_body.extend_from_slice(&[0u8; 6]); // reserved
    avc1_body.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1_body.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    avc1_body.extend_from_slice(&640u16.to_be_bytes());
    avc1_body.extend_from_slice(&360u16.to_be_bytes());
    avc1_body.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horiz res
    avc1_body.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vert res
    avc1_body.extend_from_slice(&0u32.to_be_bytes()); // reserved
    avc1_body.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1_body.extend_from_slice(&[0u8; 32]); // compressor name
    avc1_body.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    avc1_body.extend_from_slice(&(-1i16).to_be_bytes()); // pre_defined
    let avc1 = mp4_box(b"avc1", &avc1_body);

    let mut stsd_body = Vec::new();
    stsd_body.extend_from_slice(&1u32.to_be_bytes());
    stsd_body.extend_from_slice(&avc1);
    let stsd = mp4_full_box(b"stsd", 0, 0, &stsd_body);

    let empty_count = 0u32.to_be_bytes();
    let stts = mp4_full_box(b"stts", 0, 0, &empty_count);
    let stsc = mp4_full_box(b"stsc", 0, 0, &empty_count);
    let mut stsz_body = Vec::new();
    stsz_body.extend_from_slice(&0u32.to_be_bytes());
    stsz_body.extend_from_slice(&0u32.to_be_bytes());
    let stsz = mp4_full_box(b"stsz", 0, 0, &stsz_body);
    let stco = mp4_full_box(b"stco", 0, 0, &empty_count);

    let mut stbl_body = Vec::new();
    stbl_body.extend_from_slice(&stsd);
    stbl_body.extend_from_slice(&stts);
    stbl_body.extend_from_slice(&stsc);
    stbl_body.extend_from_slice(&stsz);
    stbl_body.extend_from_slice(&stco);
    let stbl = mp4_box(b"stbl", &stbl_body);

    let vmhd = mp4_full_box(b"vmhd", 0, 1, &[0u8; 8]);
    let url = mp4_full_box(b"url ", 0, 1, &[]);
    let mut dref_body = Vec::new();
    dref_body.extend_from_slice(&1u32.to_be_bytes());
    dref_body.extend_from_slice(&url);
    let dref = mp4_full_box(b"dref", 0, 0, &dref_body);
    let dinf = mp4_box(b"dinf", &dref);

    let mut minf_body = Vec::new();
    minf_body.extend_from_slice(&vmhd);
    minf_body.extend_from_slice(&dinf);
    minf_body.extend_from_slice(&stbl);
    let minf = mp4_box(b"minf", &minf_body);

    let mut mdia_body = Vec::new();
    mdia_body.extend_from_slice(&mdhd);
    mdia_body.extend_from_slice(&hdlr);
    mdia_body.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_body);

    let mut trak_body = Vec::new();
    trak_body.extend_from_slice(&tkhd);
    trak_body.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_body);

    // mvex with mehd + trex
    let mehd = mp4_full_box(b"mehd", 0, 0, &6000u32.to_be_bytes());
    let mut trex_body = Vec::new();
    trex_body.extend_from_slice(&1u32.to_be_bytes()); // track_id
    trex_body.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
    trex_body.extend_from_slice(&3000u32.to_be_bytes()); // default_sample_duration
    trex_body.extend_from_slice(&0u32.to_be_bytes()); // default_sample_size
    trex_body.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // default_sample_flags (non-sync)
    let trex = mp4_full_box(b"trex", 0, 0, &trex_body);
    let mut mvex_body = Vec::new();
    mvex_body.extend_from_slice(&mehd);
    mvex_body.extend_from_slice(&trex);
    let mvex = mp4_box(b"mvex", &mvex_body);

    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&mvhd);
    moov_body.extend_from_slice(&trak);
    moov_body.extend_from_slice(&mvex);
    mp4_box(b"moov", &moov_body)
}

fn build_sidx(seg1_size: u32, seg2_size: u32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u32.to_be_bytes()); // reference_id
    body.extend_from_slice(&90_000u32.to_be_bytes()); // timescale
    body.extend_from_slice(&0u32.to_be_bytes()); // earliest_presentation_time
    body.extend_from_slice(&0u32.to_be_bytes()); // first_offset
    body.extend_from_slice(&0u16.to_be_bytes()); // reserved
    body.extend_from_slice(&2u16.to_be_bytes()); // reference_count
    // Ref 1
    body.extend_from_slice(&seg1_size.to_be_bytes());
    body.extend_from_slice(&6000u32.to_be_bytes());
    body.extend_from_slice(&0x9000_0000u32.to_be_bytes()); // starts_with_sap=1, sap_type=1
    // Ref 2
    body.extend_from_slice(&seg2_size.to_be_bytes());
    body.extend_from_slice(&6000u32.to_be_bytes());
    body.extend_from_slice(&0x9000_0000u32.to_be_bytes());
    mp4_full_box(b"sidx", 0, 0, &body)
}

fn build_fragment(
    seq: u32,
    base_dts: u64,
    trun_version: u8,
    samples: &[(&[u8], i64)],
    first_is_sync: bool,
) -> Vec<u8> {
    let mdat_payload: Vec<u8> = samples
        .iter()
        .flat_map(|(data, _)| *data)
        .copied()
        .collect();
    let mdat = mp4_box(b"mdat", &mdat_payload);

    let mfhd = mp4_full_box(b"mfhd", 0, 0, &seq.to_be_bytes());
    // default_base_is_moof = 0x020000
    let tfhd = mp4_full_box(b"tfhd", 0, 0x020000, &1u32.to_be_bytes());
    let tfdt = mp4_full_box(b"tfdt", 1, 0, &base_dts.to_be_bytes());

    // trun flags: data_offset (0x1) | first_sample_flags (0x4) | sample_size (0x200) | sample_cts (0x800)
    let trun_flags = 0x0001 | 0x0004 | 0x0200 | 0x0800;
    let build_trun = |data_offset: i32| -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        body.extend_from_slice(&data_offset.to_be_bytes());
        let first_flags: u32 = if first_is_sync {
            0x0200_0000
        } else {
            0x0001_0000
        };
        body.extend_from_slice(&first_flags.to_be_bytes());
        for (data, cts) in samples {
            body.extend_from_slice(&(data.len() as u32).to_be_bytes());
            if trun_version == 1 {
                body.extend_from_slice(&(*cts as i32).to_be_bytes());
            } else {
                body.extend_from_slice(&(*cts as u32).to_be_bytes());
            }
        }
        mp4_full_box(b"trun", trun_version, trun_flags, &body)
    };

    let placeholder_trun = build_trun(0);
    let mut traf_body = Vec::new();
    traf_body.extend_from_slice(&tfhd);
    traf_body.extend_from_slice(&tfdt);
    traf_body.extend_from_slice(&placeholder_trun);
    let traf = mp4_box(b"traf", &traf_body);
    let mut moof_body = Vec::new();
    moof_body.extend_from_slice(&mfhd);
    moof_body.extend_from_slice(&traf);
    let moof_len = mp4_box(b"moof", &moof_body).len() as i32;

    let real_trun = build_trun(moof_len + 8);
    let mut traf_body = Vec::new();
    traf_body.extend_from_slice(&tfhd);
    traf_body.extend_from_slice(&tfdt);
    traf_body.extend_from_slice(&real_trun);
    let traf = mp4_box(b"traf", &traf_body);
    let mut moof_body = Vec::new();
    moof_body.extend_from_slice(&mfhd);
    moof_body.extend_from_slice(&traf);
    let mut moof = mp4_box(b"moof", &moof_body);
    moof.extend_from_slice(&mdat);
    moof
}

fn build_synthetic_fmp4() -> Vec<u8> {
    let ftyp = build_ftyp();
    let moov = build_init_moov();
    let frag1 = build_fragment(1, 0, 1, &[(b"KEY1", 3000), (b"DEL1", -1500)], true);
    let frag2 = build_fragment(2, 6000, 0, &[(b"KEY2", 0), (b"DEL2", 1000)], true);
    let sidx = build_sidx(frag1.len() as u32, frag2.len() as u32);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&sidx);
    out.extend_from_slice(&frag1);
    out.extend_from_slice(&frag2);
    out
}

fn build_synthetic_webm() -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    let options = mkv::MkvOptions {
        doc_type: mkv::DocType::WebM,
        timestamp_scale: 1_000_000,
        ..mkv::MkvOptions::default()
    };
    let mut mux = mkv::Muxer::new(&mut cursor, options).expect("create mkv muxer");
    let mut spec = mkv::TrackSpec::new(
        containr::TrackKind::Video,
        "V_VP9",
        containr::Timebase::from_nanoseconds(1_000_000),
    );
    spec.matroska.default_duration = Some(33_000_000);
    spec.matroska.video = Some(containr::matroska::MatroskaVideo {
        pixel_width: 640,
        pixel_height: 360,
        display_width: None,
        display_height: None,
        display_unit: containr::matroska::DisplayUnit::Pixels,
        crop: [0; 4],
        interlaced: 0,
        projection: None,
        colour: None,
        extra: Vec::new(),
    });
    let track = mux.add_track(spec).expect("add track");
    mux.write_packet(
        track,
        &mkv::PacketIn {
            data: b"VP9-FRAME-0",
            pts: 0,
            duration: Some(33),
            sync: true,
            discardable: false,
            discard_padding: None,
        },
    )
    .expect("write frame 0");
    mux.write_packet(
        track,
        &mkv::PacketIn {
            data: b"VP9-FRAME-1",
            pts: 33,
            duration: Some(33),
            sync: false,
            discardable: false,
            discard_padding: None,
        },
    )
    .expect("write frame 1");
    mux.finish().expect("finish webm");
    cursor.into_inner()
}

#[test]
fn fmp4_demuxer_reads_sidx_and_fragments() {
    let data = build_synthetic_fmp4();
    let mut demux = mp4::Demuxer::open(Cursor::new(&data)).expect("open fmp4");

    assert_eq!(demux.tracks().len(), 1);
    assert_eq!(demux.tracks()[0].sample_count, 4);

    let sidx = demux.segment_index();
    assert_eq!(sidx.len(), 1);
    assert_eq!(sidx[0].reference_id, 1);
    assert_eq!(sidx[0].timescale, 90_000);
    assert_eq!(sidx[0].references.len(), 2);
    assert!(sidx[0].references[0].starts_with_sap);

    let packets: Vec<_> = demux.packets().map(|p| p.expect("packet")).collect();
    assert_eq!(packets.len(), 4);

    assert_eq!(packets[0].dts, Some(0));
    assert_eq!(packets[0].pts, 3000);
    assert!(packets[0].sync);
    assert_eq!(demux.read_packet(&packets[0]).expect("data 0"), b"KEY1");

    assert_eq!(packets[1].dts, Some(3000));
    assert_eq!(packets[1].pts, 1500);
    assert!(!packets[1].sync);
    assert_eq!(demux.read_packet(&packets[1]).expect("data 1"), b"DEL1");

    assert_eq!(packets[2].dts, Some(6000));
    assert_eq!(packets[2].pts, 6000);
    assert!(packets[2].sync);
    assert_eq!(demux.read_packet(&packets[2]).expect("data 2"), b"KEY2");

    assert_eq!(packets[3].dts, Some(9000));
    assert_eq!(packets[3].pts, 10_000);
    assert!(!packets[3].sync);
    assert_eq!(demux.read_packet(&packets[3]).expect("data 3"), b"DEL2");
}

#[test]
fn mp4_push_demuxer_one_byte_at_a_time_matches_demuxer() {
    let data = build_synthetic_fmp4();
    let mut ref_demux = mp4::Demuxer::open(Cursor::new(&data)).expect("open ref fmp4");
    let expected: Vec<OwnedPacket> = ref_demux
        .packets()
        .map(|res| {
            let packet = res.expect("ref packet");
            let payload = ref_demux.read_packet(&packet).expect("ref payload");
            OwnedPacket {
                packet,
                data: payload,
            }
        })
        .collect();

    let mut push = mp4::PushDemuxer::new(64 * 1024);
    let mut got = Vec::new();
    for byte in data.chunks(1) {
        let status = push.push_bytes(byte).expect("push 1 byte");
        assert!(matches!(
            status,
            PushStatus::NeedMoreData | PushStatus::TracksReady | PushStatus::EndOfStream
        ));
        while let Some(pkt) = push.pop_packet() {
            got.push(pkt);
        }
    }
    assert_eq!(push.finish().expect("finish"), PushStatus::EndOfStream);
    while let Some(pkt) = push.pop_packet() {
        got.push(pkt);
    }

    assert_eq!(push.segment_index(), ref_demux.segment_index());
    assert_eq!(got, expected);
}

#[test]
fn mkv_push_demuxer_one_byte_at_a_time_matches_demuxer() {
    let data = build_synthetic_webm();
    let mut ref_demux = mkv::Demuxer::open(Cursor::new(&data)).expect("open ref webm");
    let expected: Vec<OwnedPacket> = ref_demux
        .packets()
        .map(|res| {
            let packet = res.expect("ref mkv packet");
            let payload = ref_demux.read_packet(&packet).expect("ref mkv payload");
            OwnedPacket {
                packet,
                data: payload,
            }
        })
        .collect();

    let mut push = mkv::PushDemuxer::new(64 * 1024);
    let mut got = Vec::new();
    for byte in data.chunks(1) {
        let status = push.push_bytes(byte).expect("push 1 byte");
        assert!(matches!(
            status,
            PushStatus::NeedMoreData | PushStatus::TracksReady | PushStatus::EndOfStream
        ));
        while let Some(pkt) = push.pop_packet() {
            got.push(pkt);
        }
    }
    assert_eq!(push.finish().expect("finish"), PushStatus::EndOfStream);
    while let Some(pkt) = push.pop_packet() {
        got.push(pkt);
    }

    assert_eq!(got, expected);
}

#[test]
fn push_demuxer_enforces_max_buffered_bytes() {
    let data = build_synthetic_fmp4();
    let mut mp4_push = mp4::PushDemuxer::new(16);
    let err = mp4_push.push_bytes(&data).expect_err("must enforce cap");
    assert!(matches!(err, Error::TooLarge { .. }), "got {err:?}");

    let webm = build_synthetic_webm();
    let mut mkv_push = mkv::PushDemuxer::new(16);
    let err = mkv_push.push_bytes(&webm).expect_err("must enforce cap");
    assert!(matches!(err, Error::TooLarge { .. }), "got {err:?}");
}

#[test]
fn a_faststart_file_streams_like_the_demuxer() {
    let (data, _) = synth::movie(true);
    let mut demuxer = mp4::Demuxer::open(Cursor::new(&data)).expect("open");
    let expected: Vec<OwnedPacket> = demuxer
        .packets()
        .map(|packet| {
            let packet = packet.expect("packet");
            let data = demuxer.read_packet(&packet).expect("payload");
            OwnedPacket { packet, data }
        })
        .collect();
    for step in [1, 7, data.len()] {
        let mut push = mp4::PushDemuxer::new(64 * 1024);
        for chunk in data.chunks(step) {
            push.push_bytes(chunk).expect("push");
        }
        push.finish().expect("finish");
        let mut got: Vec<OwnedPacket> = std::iter::from_fn(|| push.pop_packet()).collect();
        let mut expected = expected.clone();
        got.sort_by_key(|p| (p.packet.track_id, p.packet.index));
        expected.sort_by_key(|p| (p.packet.track_id, p.packet.index));
        assert_eq!(got, expected, "chunks of {step}");
    }
}

#[test]
fn a_stream_with_its_moov_last_is_an_error() {
    let (data, _) = synth::movie(false);
    let mut push = mp4::PushDemuxer::new(64 * 1024);
    let err = push
        .push_bytes(&data)
        .expect_err("the media data has gone by");
    assert!(err.to_string().contains("faststart"), "{err}");
    assert!(push.tracks().is_some());
}

#[test]
fn a_stream_that_ends_before_its_samples_is_an_error() {
    let (data, _) = synth::movie(true);
    let moov_end = data.windows(4).position(|w| w == b"mdat").expect("mdat") - 4;
    let mut push = mp4::PushDemuxer::new(64 * 1024);
    push.push_bytes(&data[..moov_end]).expect("push");
    assert!(push.finish().is_err());
}

#[test]
fn an_empty_sample_streams_before_the_one_behind_it() {
    let (data, _) = synth::movie(true);
    let mut input = mp4::Demuxer::open(Cursor::new(&data)).expect("open");
    let options = mp4::MuxOptions {
        faststart: true,
        ..Default::default()
    };
    let scale = options.movie_timescale;
    let mut output = mp4::Muxer::new(Cursor::new(Vec::new()), options).expect("muxer");
    let mut plans = Vec::new();
    for track in input.tracks() {
        let packets = input.track_packets(track.id).expect("track");
        let packets: Vec<_> = packets.collect::<Result<_, _>>().expect("packets");
        let plan = mp4::StreamCopy::plan(track, &packets, scale).expect("plan");
        let id = output.add_track(plan.spec.clone()).expect("add");
        plans.push((track.id, plan, id));
    }
    // The last track is behind the others in the order of ties.
    let empty = plans.iter().map(|p| p.0).max().expect("tracks");
    let mut count = 0;
    for packet in input.packets() {
        let packet = packet.expect("packet");
        let (_, plan, id) = plans.iter().find(|p| p.0 == packet.track_id).expect("plan");
        let data = match packet.track_id == empty {
            true => Vec::new(),
            false => input.read_packet(&packet).expect("read"),
        };
        let packet = plan.packet(&packet, &data).expect("plan");
        output.write_packet(*id, &packet).expect("write");
        count += 1;
    }
    let data = output.finish().expect("finish").into_inner();
    let mut push = mp4::PushDemuxer::new(64 * 1024);
    push.push_bytes(&data).expect("push");
    push.finish().expect("finish");
    assert_eq!(std::iter::from_fn(|| push.pop_packet()).count(), count);
}
