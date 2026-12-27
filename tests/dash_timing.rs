//! DASH segment timing, attribute inheritance and base URLs.
#![cfg(all(feature = "hls", feature = "dash"))]

use containr::dash::{Mpd, parse_mpd};

fn mpd(attrs: &str, body: &str) -> Mpd {
    parse_mpd(&format!("<MPD {attrs}>{body}</MPD>")).expect("valid MPD")
}

fn starts(m: &Mpd, period: usize) -> Vec<i64> {
    m.periods[period].adaptation_sets[0].representations[0]
        .segments
        .iter()
        .map(|s| s.start_ns.unwrap())
        .collect()
}

#[test]
fn fixed_duration_segments_do_not_drift_or_overrun() {
    // Three segments of a third of a second fill one second exactly.
    let m = mpd(
        r#"mediaPresentationDuration="PT1S""#,
        r#"<Period><AdaptationSet><SegmentTemplate timescale="3" duration="1" media="$Number$"/>
           <Representation id="v" bandwidth="1"/></AdaptationSet></Period>"#,
    );
    assert_eq!(starts(&m, 0), [0, 333_333_333, 666_666_666]);

    // 1001/30000 s segments: start 3000 is exactly 100.1 s.
    let m = mpd(
        r#"mediaPresentationDuration="PT200S""#,
        r#"<Period><AdaptationSet><SegmentTemplate timescale="30000" duration="1001" media="$Number$"/>
           <Representation id="v" bandwidth="1"/></AdaptationSet></Period>"#,
    );
    assert_eq!(starts(&m, 0)[3000], 100_100_000_000);
}

#[test]
fn segment_list_starts_do_not_drift() {
    let urls = r#"<SegmentURL media="x"/>"#.repeat(4);
    let m = mpd(
        "",
        &format!(
            r#"<Period><AdaptationSet><Representation id="v" bandwidth="1">
               <SegmentList timescale="3" duration="1">{urls}</SegmentList>
               </Representation></AdaptationSet></Period>"#
        ),
    );
    assert_eq!(starts(&m, 0), [0, 333_333_333, 666_666_666, 1_000_000_000]);
}

#[test]
fn a_period_without_duration_ends_at_the_next_one() {
    let set = r#"<AdaptationSet><SegmentTemplate duration="2" media="$Number$"/>
                 <Representation id="v" bandwidth="1"/></AdaptationSet>"#;
    // The first and last ends come from the next start and the presentation end.
    let m = mpd(
        r#"mediaPresentationDuration="PT20S""#,
        &format!(
            r#"<Period start="PT0S">{set}</Period><Period duration="PT4S" start="PT6S">{set}</Period>
               <Period>{set}</Period>"#
        ),
    );
    let counts: Vec<_> = (0..3).map(|p| starts(&m, p).len()).collect();
    assert_eq!(counts, [3, 2, 5]);
}

#[test]
fn negative_repeat_fills_to_the_next_entry_and_the_period_end() {
    let m = mpd(
        r#"mediaPresentationDuration="PT10S""#,
        r#"<Period><AdaptationSet><SegmentTemplate timescale="10" presentationTimeOffset="100" media="$Time$">
           <SegmentTimeline><S t="100" d="20" r="-1"/><S t="160" d="15" r="-1"/></SegmentTimeline>
           </SegmentTemplate><Representation id="v" bandwidth="1"/></AdaptationSet></Period>"#,
    );
    let uris: Vec<_> = m.periods[0].adaptation_sets[0].representations[0]
        .segments
        .iter()
        .map(|s| s.uri.as_str())
        .collect();
    assert_eq!(uris, ["100", "120", "140", "160", "175", "190"]);
    // Starts count from the period, as they do without a timeline.
    let tenths: Vec<_> = starts(&m, 0).iter().map(|ns| ns / 100_000_000).collect();
    assert_eq!(tenths, [0, 20, 40, 60, 75, 90]);

    // Without a known end the count cannot be worked out.
    let open = r#"<MPD type="dynamic"><Period><AdaptationSet><SegmentTemplate media="$Time$">
        <SegmentTimeline><S t="0" d="2" r="-1"/></SegmentTimeline></SegmentTemplate>
        <Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    assert!(parse_mpd(open).is_err());

    // The segment limit still holds.
    let bomb = open.replace(
        r#"type="dynamic""#,
        r#"mediaPresentationDuration="PT99999999S""#,
    );
    assert!(matches!(
        parse_mpd(&bomb),
        Err(containr::Error::TooLarge { .. })
    ));
}

#[test]
fn representations_inherit_what_the_levels_above_declare() {
    let m = mpd(
        r#"mediaPresentationDuration="PT4S""#,
        r#"<Period><SegmentTemplate timescale="1000" startNumber="7"/>
           <AdaptationSet width="1280" height="720" frameRate="25" audioSamplingRate="48000">
           <SegmentTemplate duration="2000" initialization="$RepresentationID$-init"/>
           <Representation id="v" bandwidth="1"><SegmentTemplate media="$Number$"/></Representation>
           <Representation id="w" bandwidth="1" width="640" height="360"><SegmentTemplate media="$Number$"/></Representation>
           </AdaptationSet></Period>"#,
    );
    let reps = &m.periods[0].adaptation_sets[0].representations;
    assert_eq!(starts(&m, 0), [0, 2_000_000_000]);
    assert_eq!(reps[0].segments[1].uri, "8");
    let init = reps[0].init_segment.as_ref().unwrap();
    assert_eq!(init.uri.as_deref(), Some("v-init"));
    assert_eq!((reps[0].width, reps[0].height), (Some(1280), Some(720)));
    assert_eq!(reps[0].frame_rate, Some((25, 1)));
    assert_eq!(reps[0].audio_sampling_rate, Some(48_000));
    assert_eq!((reps[1].width, reps[1].height), (Some(640), Some(360)));
}

#[test]
fn a_representation_uses_its_own_kind_of_segment_list() {
    let m = mpd(
        r#"mediaPresentationDuration="PT4S""#,
        r#"<Period><AdaptationSet><SegmentTemplate duration="2" media="$Number$"/>
           <Representation id="v" bandwidth="1"><SegmentList duration="4"><SegmentURL media="own"/></SegmentList>
           </Representation></AdaptationSet></Period>"#,
    );
    let segs = &m.periods[0].adaptation_sets[0].representations[0].segments;
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].uri, "own");
}

#[test]
fn period_and_set_base_urls_reach_the_representation() {
    let m = mpd(
        "",
        r#"<BaseURL>https://a.test/x/</BaseURL><Period><BaseURL>p/</BaseURL>
           <AdaptationSet><BaseURL>s/</BaseURL>
           <Representation id="v" bandwidth="1"><BaseURL>v.mp4</BaseURL></Representation>
           <Representation id="w" bandwidth="1"/></AdaptationSet></Period>"#,
    );
    let reps = &m.periods[0].adaptation_sets[0].representations;
    assert_eq!(reps[0].base_url.as_deref(), Some("p/s/v.mp4"));
    assert_eq!(reps[1].base_url.as_deref(), Some("p/s/"));
}

#[test]
fn zero_years_and_months_are_a_valid_duration() {
    let m = mpd(
        r#"mediaPresentationDuration="P0Y0M1DT0H0M2.5S""#,
        "<Period/>",
    );
    assert_eq!(m.media_presentation_duration_ns, Some(86_402_500_000_000));
    assert!(parse_mpd(r#"<MPD mediaPresentationDuration="P1Y"/>"#).is_err());
}

#[test]
fn a_segment_can_start_before_its_period() {
    let m = mpd(
        r#"mediaPresentationDuration="PT4S""#,
        r#"<Period><AdaptationSet><SegmentTemplate timescale="3" presentationTimeOffset="10" media="$Time$">
           <SegmentTimeline><S t="9" d="6" r="1"/></SegmentTimeline>
           </SegmentTemplate><Representation id="v" bandwidth="1"/></AdaptationSet></Period>"#,
    );
    assert_eq!(starts(&m, 0), [-333_333_333, 1_666_666_666]);
    let segs = &m.periods[0].adaptation_sets[0].representations[0].segments;
    assert_eq!(segs[0].uri, "9");
}
