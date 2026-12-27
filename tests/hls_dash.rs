use containr::dash::{MAX_EXPANDED_SEGMENTS, MAX_XML_DEPTH, MpdType, parse_mpd};
use containr::error::{Container, Error};
use containr::hls::{ByteRange, KeyInfo, Playlist, PlaylistType, parse_playlist, resolve_uri};

#[test]
fn hls_master_playlist_variants_and_renditions() {
    let input = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio-opus\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio/en/index.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio-opus\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,AUTOSELECT=YES,URI=\"audio/es/index.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4500000,AVERAGE-BANDWIDTH=4100000,CODECS=\"av01.0.08M.08,opus\",RESOLUTION=1920x1080,FRAME-RATE=29.97,AUDIO=\"audio-opus\"
video/1080p_av1.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2200000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1280x720,FRAME-RATE=60.000,AUDIO=\"audio-opus\"
video/720p_h264.m3u8
";

    let playlist = parse_playlist(input).expect("valid master playlist");
    let Playlist::Master(master) = playlist else {
        panic!("expected master playlist");
    };

    assert_eq!(master.version, Some(7));
    assert_eq!(master.renditions.len(), 2);
    assert_eq!(master.renditions[0].media_type, "AUDIO");
    assert_eq!(master.renditions[0].group_id, "audio-opus");
    assert_eq!(master.renditions[0].name, "English");
    assert_eq!(master.renditions[0].language.as_deref(), Some("en"));
    assert_eq!(
        master.renditions[0].uri.as_deref(),
        Some("audio/en/index.m3u8")
    );
    assert!(master.renditions[0].default);
    assert!(master.renditions[0].autoselect);
    assert!(!master.renditions[1].default);

    assert_eq!(master.variants.len(), 2);
    let v0 = &master.variants[0];
    assert_eq!(v0.uri, "video/1080p_av1.m3u8");
    assert_eq!(v0.bandwidth, 4_500_000);
    assert_eq!(v0.average_bandwidth, Some(4_100_000));
    assert_eq!(v0.codecs, vec!["av01.0.08M.08", "opus"]);
    assert_eq!(v0.resolution, Some((1920, 1080)));
    assert_eq!(v0.frame_rate, Some((2997, 100)));
    assert_eq!(v0.audio_group.as_deref(), Some("audio-opus"));

    let v1 = &master.variants[1];
    assert_eq!(v1.uri, "video/720p_h264.m3u8");
    assert_eq!(v1.bandwidth, 2_200_000);
    assert_eq!(v1.codecs, vec!["avc1.640028", "mp4a.40.2"]);
    assert_eq!(v1.resolution, Some((1280, 720)));
    assert_eq!(v1.frame_rate, Some((60, 1)));
}

#[test]
fn hls_media_playlist_map_byterange_key_discontinuity() {
    let input = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:42
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-MAP:URI=\"main.mp4\",BYTERANGE=\"720@0\"
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/seg.key\",IV=0x0000000000000000000000000000002a
#EXTINF:6.006,Segment One
#EXT-X-BYTERANGE:1024@720
main.mp4
#EXTINF:5.500000001,
#EXT-X-BYTERANGE:2048
main.mp4
#EXT-X-DISCONTINUITY
#EXT-X-KEY:METHOD=NONE
#EXTINF:4,Final
#EXT-X-BYTERANGE:512
main.mp4
#EXT-X-ENDLIST
";

    let playlist = parse_playlist(input).expect("valid media playlist");
    let Playlist::Media(media) = playlist else {
        panic!("expected media playlist");
    };

    assert_eq!(media.version, Some(7));
    assert_eq!(media.target_duration_ns, 6_000_000_000);
    assert_eq!(media.media_sequence, 42);
    assert_eq!(media.playlist_type, Some(PlaylistType::Vod));
    assert!(media.end_list);

    let init = (media.segments[0].init_segment.as_deref()).expect("init segment");
    assert_eq!(init.uri, "main.mp4");
    assert_eq!(
        init.byte_range,
        Some(ByteRange {
            length: 720,
            offset: 0
        })
    );

    assert_eq!(media.segments.len(), 3);
    let expected_key = KeyInfo {
        method: "AES-128".to_string(),
        uri: Some("keys/seg.key".to_string()),
        iv: Some("0x0000000000000000000000000000002a".to_string()),
    };

    assert_eq!(media.segments[0].duration_ns, 6_006_000_000);
    assert_eq!(media.segments[0].title.as_deref(), Some("Segment One"));
    assert_eq!(
        media.segments[0].byte_range,
        Some(ByteRange {
            length: 1024,
            offset: 720
        })
    );
    assert!(!media.segments[0].discontinuity);
    assert_eq!(media.segments[0].key.as_deref(), Some(&expected_key));

    // Implicit contiguous offset: 720 + 1024 = 1744
    assert_eq!(media.segments[1].duration_ns, 5_500_000_001);
    assert_eq!(media.segments[1].title, None);
    assert_eq!(
        media.segments[1].byte_range,
        Some(ByteRange {
            length: 2048,
            offset: 1744
        })
    );
    assert_eq!(media.segments[1].key.as_deref(), Some(&expected_key));

    // Implicit contiguous offset: 1744 + 2048 = 3792; discontinuity + key cleared
    assert_eq!(media.segments[2].duration_ns, 4_000_000_000);
    assert_eq!(media.segments[2].title.as_deref(), Some("Final"));
    assert_eq!(
        media.segments[2].byte_range,
        Some(ByteRange {
            length: 512,
            offset: 3792
        })
    );
    assert!(media.segments[2].discontinuity);
    assert_eq!(media.segments[2].key, None);
}

#[test]
fn hls_segments_keep_the_map_and_key_in_force() {
    let input = "\
#EXTM3U
#EXT-X-TARGETDURATION:4
#EXTINF:4,
plain.ts
#EXT-X-KEY:METHOD=AES-128,URI=\"a.key\",IV=0x01
#EXT-X-MAP:URI=\"a.mp4\"
#EXT-X-KEY:METHOD=NONE
#EXTINF:4,
a1.m4s
#EXTINF:4,
a2.m4s
#EXT-X-DISCONTINUITY
#EXT-X-MAP:URI=\"b.mp4\"
#EXTINF:4,
b1.m4s
";
    let Playlist::Media(media) = parse_playlist(input).expect("valid media playlist") else {
        panic!("expected media playlist");
    };
    let maps: Vec<_> = (media.segments.iter())
        .map(|s| s.init_segment.as_deref().map(|i| i.uri.as_str()))
        .collect();
    assert_eq!(maps, [None, Some("a.mp4"), Some("a.mp4"), Some("b.mp4")]);

    // A map is encrypted with the key in force where it stands.
    let a = media.segments[1].init_segment.as_deref().unwrap();
    let a_key = a.key.as_deref().and_then(|k| k.uri.as_deref());
    assert_eq!(a_key, Some("a.key"));
    assert_eq!(media.segments[1].key, None);
    let b = media.segments[3].init_segment.as_deref().unwrap();
    assert_eq!(b.key, None);
}

#[test]
fn hls_resolve_uri_rfc3986() {
    let base = "https://cdn.example.com/live/v1/master.m3u8";
    assert_eq!(
        resolve_uri(base, "video/1080p.m3u8"),
        "https://cdn.example.com/live/v1/video/1080p.m3u8"
    );
    assert_eq!(
        resolve_uri(base, "../v2/seg.m4s"),
        "https://cdn.example.com/live/v2/seg.m4s"
    );
    assert_eq!(
        resolve_uri(base, "/root/init.mp4"),
        "https://cdn.example.com/root/init.mp4"
    );
    assert_eq!(
        resolve_uri(base, "//other.example.net/a/b.m3u8"),
        "https://other.example.net/a/b.m3u8"
    );
    assert_eq!(
        resolve_uri(base, "https://abs.example.org/x.m3u8"),
        "https://abs.example.org/x.m3u8"
    );
}

#[test]
fn dash_mpd_segment_base_list_and_template() {
    let mpd_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- Sample MPD with all three segment modes -->
<MPD type="static"
     mediaPresentationDuration="PT1M30.5S"
     minBufferTime="PT2S"
     profiles="urn:mpeg:dash:profile:isoff-live:2011,urn:mpeg:dash:profile:isoff-on-demand:2011">
  <BaseURL>https://cdn.example.com/stream/</BaseURL>
  <Period id="p0" start="PT0S" duration="PT1M30.5S">
    <AdaptationSet contentType="video" mimeType="video/mp4" codecs="avc1.640028">
      <Representation id="vbase" bandwidth="3000000" width="1920" height="1080" frameRate="30000/1001">
        <BaseURL>video_base.mp4</BaseURL>
        <SegmentBase indexRange="832-1200">
          <Initialization range="0-831"/>
        </SegmentBase>
      </Representation>
      <Representation id="vlist" bandwidth="1500000" width="1280" height="720" frameRate="60">
        <SegmentList timescale="1000" duration="2000">
          <Initialization sourceURL="list_init.mp4"/>
          <SegmentURL media="list_1.m4s"/>
          <SegmentURL media="list_2.m4s" mediaRange="1000-5000"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" codecs="mp4a.40.2" lang="en">
      <SegmentTemplate timescale="48000" startNumber="1"
                       initialization="$RepresentationID$/init.m4s"
                       media="$RepresentationID$/seg_$Number%04d$_$Time$_$Bandwidth$.m4s">
        <SegmentTimeline>
          <S t="0" d="96000" r="2"/>
          <S d="48000"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="a_en" bandwidth="128000" audioSamplingRate="48000"/>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let mpd = parse_mpd(mpd_xml).expect("valid MPD");
    assert_eq!(mpd.mpd_type, MpdType::Static);
    assert_eq!(mpd.media_presentation_duration_ns, Some(90_500_000_000));
    assert_eq!(mpd.min_buffer_time_ns, Some(2_000_000_000));
    assert_eq!(mpd.profiles.len(), 2);
    assert_eq!(
        mpd.base_url.as_deref(),
        Some("https://cdn.example.com/stream/")
    );
    assert_eq!(mpd.periods.len(), 1);

    let video_as = &mpd.periods[0].adaptation_sets[0];
    assert_eq!(video_as.content_type.as_deref(), Some("video"));

    // SegmentBase
    let rep_base = &video_as.representations[0];
    assert_eq!(rep_base.id, "vbase");
    assert_eq!(rep_base.frame_rate, Some((30000, 1001)));
    assert_eq!(
        rep_base.init_segment.as_ref().and_then(|s| s.range),
        Some((0, 831))
    );
    assert_eq!(rep_base.segments.len(), 1);
    assert_eq!(rep_base.segments[0].uri, "video_base.mp4");
    assert_eq!(rep_base.segments[0].range, Some((832, 1200)));

    // SegmentList
    let rep_list = &video_as.representations[1];
    assert_eq!(rep_list.id, "vlist");
    assert_eq!(rep_list.frame_rate, Some((60, 1)));
    assert_eq!(
        rep_list
            .init_segment
            .as_ref()
            .and_then(|s| s.uri.as_deref()),
        Some("list_init.mp4")
    );
    assert_eq!(rep_list.segments.len(), 2);
    assert_eq!(rep_list.segments[0].uri, "list_1.m4s");
    assert_eq!(rep_list.segments[0].start_ns, Some(0));
    assert_eq!(rep_list.segments[0].duration_ns, Some(2_000_000_000));
    assert_eq!(rep_list.segments[1].uri, "list_2.m4s");
    assert_eq!(rep_list.segments[1].start_ns, Some(2_000_000_000));
    assert_eq!(rep_list.segments[1].range, Some((1000, 5000)));

    // SegmentTemplate + SegmentTimeline
    let audio_as = &mpd.periods[0].adaptation_sets[1];
    let rep_audio = &audio_as.representations[0];
    assert_eq!(rep_audio.audio_sampling_rate, Some(48_000));
    assert_eq!(rep_audio.codecs, vec!["mp4a.40.2"]);
    assert_eq!(
        rep_audio
            .init_segment
            .as_ref()
            .and_then(|s| s.uri.as_deref()),
        Some("a_en/init.m4s")
    );
    assert_eq!(rep_audio.segments.len(), 4);
    assert_eq!(rep_audio.segments[0].uri, "a_en/seg_0001_0_128000.m4s");
    assert_eq!(rep_audio.segments[0].start_ns, Some(0));
    assert_eq!(rep_audio.segments[0].duration_ns, Some(2_000_000_000));
    assert_eq!(rep_audio.segments[2].uri, "a_en/seg_0003_192000_128000.m4s");
    assert_eq!(rep_audio.segments[2].start_ns, Some(4_000_000_000));
    assert_eq!(rep_audio.segments[3].uri, "a_en/seg_0004_288000_128000.m4s");
    assert_eq!(rep_audio.segments[3].start_ns, Some(6_000_000_000));
    assert_eq!(rep_audio.segments[3].duration_ns, Some(1_000_000_000));
}

#[test]
fn dash_xml_entities_and_cdata() {
    let mpd_xml = r#"<MPD type="dynamic">
  <BaseURL>https://cdn.example.com/a?x=1&amp;y=2&#x26;z=3</BaseURL>
  <Period id="p&quot;1&quot;">
    <AdaptationSet contentType="video">
      <Representation id="r1" bandwidth="1000">
        <BaseURL><![CDATA[https://cdn.example.com/raw?a=1&b=2]]></BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let mpd = parse_mpd(mpd_xml).expect("valid MPD with entities and CDATA");
    assert_eq!(mpd.mpd_type, MpdType::Dynamic);
    assert_eq!(
        mpd.base_url.as_deref(),
        Some("https://cdn.example.com/a?x=1&y=2&z=3")
    );
    assert_eq!(mpd.periods[0].id.as_deref(), Some("p\"1\""));
    assert_eq!(
        mpd.periods[0].adaptation_sets[0].representations[0]
            .base_url
            .as_deref(),
        Some("https://cdn.example.com/raw?a=1&b=2")
    );
}

#[test]
fn malformed_hls_rejected() {
    // Missing #EXTM3U header
    let err = parse_playlist("#EXTINF:4.0,\nseg.ts\n").unwrap_err();
    assert!(matches!(
        err,
        Error::Malformed {
            container: Container::Hls,
            ..
        }
    ));

    // Unclosed quoted attribute
    let err = parse_playlist("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100,CODECS=\"avc1\na.m3u8\n")
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Malformed {
            container: Container::Hls,
            ..
        }
    ));

    // Implicit byte range with no previous range
    let err = parse_playlist(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\n#EXT-X-BYTERANGE:100\nseg.ts\n",
    )
    .unwrap_err();
    assert!(matches!(
        err,
        Error::Malformed {
            container: Container::Hls,
            ..
        }
    ));

    // Mixed master and media tags
    let err = parse_playlist(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nv.m3u8\n#EXT-X-TARGETDURATION:4\n",
    )
    .unwrap_err();
    assert!(matches!(
        err,
        Error::Inconsistent {
            container: Container::Hls,
            ..
        }
    ));
}

#[test]
fn malformed_dash_and_dos_repeat_rejected() {
    // DoS repeat bomb r="999999999"
    let dos_mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet contentType="video">
      <Representation id="v1" bandwidth="500000">
        <SegmentTemplate timescale="1000" media="$Number$.m4s">
          <SegmentTimeline>
            <S t="0" d="1000" r="999999999"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let err = parse_mpd(dos_mpd).unwrap_err();
    match err {
        Error::TooLarge {
            container,
            declared,
            limit,
            ..
        } => {
            assert_eq!(container, Container::Dash);
            assert_eq!(declared, 1_000_000_000);
            assert_eq!(limit, MAX_EXPANDED_SEGMENTS as u64);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }

    // Mismatched XML closing tag
    let err = parse_mpd("<MPD><Period></MPD>").unwrap_err();
    assert!(matches!(
        err,
        Error::Malformed {
            container: Container::Dash,
            ..
        }
    ));

    // Deeply nested XML exceeding MAX_XML_DEPTH
    let mut deep = String::new();
    for _ in 0..=MAX_XML_DEPTH {
        deep.push_str("<A>");
    }
    for _ in 0..=MAX_XML_DEPTH {
        deep.push_str("</A>");
    }
    let err = parse_mpd(&deep).unwrap_err();
    assert!(matches!(
        err,
        Error::TooLarge {
            container: Container::Dash,
            ..
        }
    ));

    // DOCTYPE rejected
    let err = parse_mpd("<!DOCTYPE MPD><MPD/>").unwrap_err();
    assert!(matches!(
        err,
        Error::Malformed {
            container: Container::Dash,
            ..
        }
    ));
}
