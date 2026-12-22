use super::align::{collect_aligned, snap_laps, snap_spans, snap_up};
use super::write::{write_jsonl_document, write_number};
use super::*;
use motorsport_telemetry_core::{
    Channel, ChannelPlot, Chunk, LapKind, LapMetadata, SampleTimes, SampleType, SourceIdentity,
    SourceLapMetadata, Span, SpanMetaValue, SpanPrimary, TelemetrySource, UnitSource, VideoFileRef,
    VideoSyncPoint, VideoSyncSegment,
};

struct TinySource {
    path: String,
    identity: SourceIdentity,
    extra: MetadataMap,
    clock: Option<AbsoluteTimeRange>,
    channels: Vec<Channel>,
    values: Vec<Vec<f64>>,
    laps: Vec<LapMetadata>,
    utc_start_ns: Option<u64>,
    timezone: String,
    videos: Vec<VideoFileRef>,
    video_times: Vec<u64>,
    video_offset_ns: Option<i128>,
    video_timeline: Option<VideoTimeline>,
    sample_times: Vec<Vec<u64>>,
    spans: Vec<Span>,
}

impl TelemetrySource for TinySource {
    fn path(&self) -> &str {
        &self.path
    }
    fn format(&self) -> &'static str {
        "pds"
    }
    fn channels(&self) -> &[Channel] {
        &self.channels
    }
    fn decode(&self, channel_index: usize, chunk_index: usize, local_index: u64) -> f64 {
        let base = self.channels[channel_index].chunks[chunk_index].sample_base;
        self.values[channel_index][(base + local_index) as usize]
    }
    fn sample_times(&self, channel_index: usize) -> SampleTimes<'_> {
        match self.sample_times.get(channel_index) {
            Some(times) if !times.is_empty() => SampleTimes::Explicit(times),
            _ => SampleTimes::Grid,
        }
    }
    fn identity(&self) -> SourceIdentity {
        self.identity.clone()
    }
    fn extra_metadata(&self) -> MetadataMap {
        self.extra.clone()
    }
    fn absolute_time_range(&self) -> Option<AbsoluteTimeRange> {
        self.clock.clone()
    }
    fn utc_start_ns(&self) -> Option<u64> {
        self.utc_start_ns
    }
    fn timezone(&self) -> String {
        self.timezone.clone()
    }
    fn spans(&self) -> &[Span] {
        &self.spans
    }
    fn source_lap_metadata(&self) -> Option<SourceLapMetadata> {
        Some(SourceLapMetadata {
            laps: self.laps.clone(),
            fastest_lap: None,
        })
    }
    fn video_files(&self) -> &[VideoFileRef] {
        &self.videos
    }
    fn video_timeline(&self) -> Option<&VideoTimeline> {
        self.video_timeline.as_ref()
    }
    fn video_presentation_times_ns(&self) -> Option<&[u64]> {
        (!self.video_times.is_empty()).then_some(self.video_times.as_slice())
    }
    fn video_frame_count(&self) -> Option<u64> {
        (!self.video_times.is_empty()).then_some(self.video_times.len() as u64)
    }
    fn video_frame_at(&self, time_ns: u64) -> Option<u64> {
        if self.video_times.is_empty() {
            return None;
        }
        let stamp = self.video_presentation_time_ns(time_ns)?;
        let index = self.video_times.partition_point(|time| *time <= stamp);
        Some(index.saturating_sub(1) as u64)
    }
    fn video_presentation_offset_ns(&self) -> Option<i128> {
        self.video_offset_ns
    }
}

fn channel(name: &str, unit: &str, period_ns: u64, count: u64, t0: u64) -> Channel {
    Channel {
        id: 1,
        name: name.into(),
        unit: unit.into(),
        unit_source: if unit.is_empty() {
            UnitSource::Unknown
        } else {
            UnitSource::Declared
        },
        sample_type: SampleType::F64,
        chunks: vec![Chunk {
            sample_period_ns: period_ns,
            sample_count: count,
            data_ptr: 0,
            sample_base: 0,
            time_base_ns: t0,
        }],
        sample_count: count,
        duration_ns: t0 + count * period_ns,
    }
}

fn tiny() -> TinySource {
    TinySource {
        path: "tiny".into(),
        identity: SourceIdentity {
            driver: "Tobi".into(),
            venue: "Road America".into(),
            ..SourceIdentity::default()
        },
        extra: MetadataMap::new(),
        clock: None,
        channels: vec![
            channel("Speed", "km/h", 10_000_000, 4, 0),
            channel("GPS Speed", "m/s", 40_000_000, 1, 0),
        ],
        values: vec![vec![10.0, 11.0, 12.5, 13.0], vec![2.8]],
        utc_start_ns: None,
        timezone: String::new(),
        videos: Vec::new(),
        video_times: Vec::new(),
        video_offset_ns: None,
        video_timeline: None,
        sample_times: Vec::new(),
        spans: Vec::new(),
        laps: vec![LapMetadata {
            number: 1,
            start_ns: 0,
            end_ns: 40_000_000,
            duration_ns: 40_000_000,
            complete: false,
            first_video_frame: None,
            stint: 0,
            stint_lap: 1,
            kind: LapKind::Unknown,
            start_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
            end_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
        }],
    }
}

fn assert_exact_acquisition(source: &dyn TelemetrySource, opened: &JsonlRecording) {
    assert_eq!(opened.channels().len(), source.channels().len());
    for (i, (a, b)) in source.channels().iter().zip(opened.channels()).enumerate() {
        assert!(acquisition::same(a, b), "channel {i}");
        assert_eq!(
            matches!(source.sample_times(i), SampleTimes::Explicit(_)),
            matches!(opened.sample_times(i), SampleTimes::Explicit(_))
        );
        for (j, c) in a.chunks.iter().enumerate() {
            for local in 0..c.sample_count {
                let original = source.decode(i, j, local);
                let converted = opened.decode(i, j, local);
                assert!(
                    original == converted || original.is_nan() && converted.is_nan(),
                    "decode channel{i}"
                );
                let stamp = source.sample_time_ns(i, j, local);
                assert_eq!(opened.sample_time_ns(i, j, local), stamp);
                for at in [
                    stamp.saturating_sub(1),
                    stamp,
                    stamp.saturating_add(1),
                    stamp.saturating_add(c.sample_period_ns / 2),
                ] {
                    for linear in [false, true] {
                        let x = source.sample_at(i, at, linear);
                        let y = opened.sample_at(i, at, linear);
                        assert!(
                            match (x, y) {
                                (None, None) => true,
                                (Some(x), Some(y)) => x == y || x.is_nan() && y.is_nan(),
                                _ => false,
                            },
                            "clock channel{i} at{at}"
                        );
                    }
                }
            }
        }
    }
}
fn jittered_times(period_ns: u64, count: u64, t0_ns: u64, jitter_ns: i64) -> Vec<u64> {
    (0..count)
        .map(|index| {
            let expected = t0_ns + index * period_ns;
            let signed = if index % 2 == 0 {
                jitter_ns
            } else {
                -jitter_ns
            };
            u64::try_from(i128::from(expected) + i128::from(signed)).unwrap()
        })
        .collect()
}

fn alignment_span(name: &str, start_ns: u64, end_ns: u64) -> Span {
    Span {
        name: name.into(),
        start_ns,
        end_ns,
        visible: true,
        color: String::new(),
        primary: SpanPrimary::default(),
        meta: Vec::new(),
    }
}

fn write_alignment_jsonl(source: &TinySource) -> (Vec<u8>, JsonlRecording) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("align.telemetry.jsonl");
    write_jsonl_from_source_with(source, &dest, false).unwrap();
    let bytes = std::fs::read(&dest).unwrap();
    assert_eq!(bytes.first().copied(), Some(b'{'));
    let opened = JsonlRecording::open(&dest).unwrap();
    let from_bytes = JsonlRecording::from_bytes("align.telemetry.jsonl", &bytes).unwrap();
    assert_eq!(from_bytes.quantum_ns(), opened.quantum_ns());
    assert_eq!(from_bytes.origin_ns(), opened.origin_ns());
    assert_eq!(from_bytes.duration_ns(), opened.duration_ns());
    assert_eq!(from_bytes.channels().len(), opened.channels().len());
    (bytes, opened)
}

#[test]
fn promoted_f32_values_keep_their_binary64_numeric_value() {
    let mut short = Vec::new();
    write_number(&mut short, f64::from(0.2f32)).unwrap();
    assert_eq!(
        String::from_utf8(short).unwrap(),
        format!("{}", f64::from(0.2f32))
    );
    let mut exact = Vec::new();
    write_number(&mut exact, 1.0 / 3.0).unwrap();
    assert_eq!(String::from_utf8(exact).unwrap(), format!("{}", 1.0 / 3.0));
}

#[test]
fn period_from_integer_hz_is_exact() {
    assert_eq!(period_ns_from_hz(100.0), Some(10_000_000));
    assert_eq!(period_ns_from_hz(25.0), Some(40_000_000));
    assert_eq!(period_ns_from_hz(1.0), Some(1_000_000_000));
}

#[test]
fn writes_header_laps_then_compact_channels() {
    let source = tiny();
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].starts_with("{\"mtj\":2,\"q\":1,\"dur\":40000000"));
    assert!(lines[0].contains("\"src\":\"pds\""));
    assert!(lines[0].contains("\"drv\":\"Tobi\""));
    assert!(
        !lines[0].contains(": ") && !lines[0].contains(", "),
        "header has insignificant whitespace: {}",
        lines[0]
    );
    assert_eq!(lines[1], "[[1,0,40000000,0,null,1,1,\"out-in\"]]");
    for (i, line) in lines[2..].iter().enumerate() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(
            row["clk"],
            acquisition::descriptor(&source.channels[i], false)
        );
        assert_eq!(
            row["v"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect::<Vec<_>>(),
            source.values[i]
        );
        assert_eq!(row["n"], source.channels[i].name);
    }
}

#[test]
fn boundary_evidence_and_uncertain_activity_survive_header_only_reads() {
    use motorsport_telemetry_core::LapBoundary;
    for (kind, boundary) in [
        (LapKind::Uncertain, LapBoundary::CounterReset),
        (LapKind::Stopped, LapBoundary::MotionDeparture),
        (LapKind::OutIn, LapBoundary::GpsPitEntry),
        (LapKind::Pit, LapBoundary::GpsPitExit),
    ] {
        let mut source = tiny();
        let lap = &mut source.laps[0];
        lap.kind = kind;
        lap.stint = 1;
        lap.start_boundary = boundary;
        lap.end_boundary = LapBoundary::RecordingEdge;
        let (bytes, opened) = write_alignment_jsonl(&source);
        let text = String::from_utf8(bytes).unwrap();
        let prefix = text.lines().take(2).collect::<Vec<_>>().join("\n");
        let damaged = format!("{prefix}\n{{invalid channel data\n");
        let metadata = JsonlRecording::header_metadata_from_bytes("evidence", damaged.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(metadata.laps, opened.metadata().laps);
        assert_eq!(metadata.laps[0].kind, kind);
        assert_eq!(metadata.laps[0].start_boundary, boundary);
        assert_eq!(metadata.laps[0].end_boundary, LapBoundary::RecordingEdge);
        assert_eq!(metadata.valid_laps, 0);
        let laps: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(laps[0][8], boundary.as_str());
        assert_eq!(laps[0][9], "recording-edge");
    }
}

#[test]
fn round_trip_preserves_alignment_and_values() {
    let source = tiny();
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let opened = JsonlRecording::from_bytes("tiny.jsonl", &bytes).unwrap();
    assert_eq!(opened.quantum_ns(), 1);
    assert_eq!(opened.format(), "pds");
    assert_eq!(opened.identity().driver, "Tobi");
    assert_eq!(opened.channels().len(), 2);
    assert_eq!(opened.decode(0, 0, 0), 10.0);
    assert_eq!(opened.decode(0, 0, 2), 12.5);
    assert_eq!(opened.sample_time_ns(0, 0, 1), 10_000_000);
    assert_eq!(opened.sample_time_ns(1, 0, 0), 0);
    assert_eq!(opened.metadata().laps[0].end_ns, 40_000_000);
}

#[test]
fn source_values_are_preserved_when_exactly_representable_as_f32() {
    let mut source = tiny();
    // Real VBO coordinates are binary64 source values. Their incidental
    // binary32 representability must not select a lossy decimal encoding.
    source.channels[0].name = "latitude".into();
    source.channels[0].unit = "min".into();
    source.values[0] = vec![2048.34375, 5029.03125, f64::from(0.2f32), 1.0 / 3.0];
    for compressed in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("precision.telemetry");
        write_jsonl_from_source_with(&source, &path, compressed).unwrap();
        let opened = JsonlRecording::open(&path).unwrap();
        for (index, expected) in source.values[0].iter().enumerate() {
            assert_eq!(
                opened.decode(0, 0, index as u64).to_bits(),
                expected.to_bits(),
                "source sample {index}, compressed={compressed}"
            );
        }
    }
}

#[test]
fn rejects_channel_off_the_lattice() {
    let text = concat!(
        "{\"mtj\":1,\"q\":10000000,\"dur\":40000000}\n",
        "[]\n",
        "{\"n\":\"Speed\",\"hz\":30,\"v\":[1,2,3]}\n",
    );
    let err = JsonlRecording::from_bytes("bad.jsonl", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("not a multiple of q"));
}

#[test]
fn video_linkage_round_trips() {
    let mut source = tiny();
    source.videos = vec![VideoFileRef {
        filename: "SCHD0060.MP4".into(),
        index: 1,
        blake3: Some([0xab; 32]),
        frame_count: 4,
        presentation_offset_ns: Some(101_333_333),
    }];
    source.video_times = vec![101_333_333, 134_700_000, 168_066_666, 201_433_333];
    source.video_offset_ns = Some(101_333_333);

    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    let header = text.lines().next().unwrap();
    assert!(header.contains(",\"vo\":101333333,"));
    assert!(header.contains(&format!(
        ",\"vf\":[{{\"n\":\"SCHD0060.MP4\",\"i\":1,\"fc\":4,\"b3\":\"{}\",\"po\":101333333}}]",
        "ab".repeat(32)
    )));
    assert!(header.contains(",\"vpts\":[101333333,134700000,168066666,201433333]"));
    assert!(header.ends_with('}'));
    assert!(
        header.rfind("\"hash\":").unwrap() > header.rfind("\"vpts\":").unwrap(),
        "hash must stay the last header key"
    );
    // The lap line picks up the first video frame (5th element).
    assert_eq!(
        text.lines().nth(1).unwrap(),
        "[[1,0,40000000,0,0,1,1,\"out-in\"]]"
    );

    let opened = JsonlRecording::from_bytes("tiny.mtj", &bytes).unwrap();
    assert_eq!(opened.video_files(), source.videos.as_slice());
    assert_eq!(
        opened.video_presentation_times_ns().unwrap(),
        source.video_times.as_slice()
    );
    assert_eq!(opened.video_presentation_offset_ns(), Some(101_333_333));
    assert_eq!(opened.video_frame_count(), Some(4));
    // Frame lookup uses the same presentation timestamps.
    assert_eq!(opened.video_frame_at(0), Some(0));
    assert_eq!(opened.video_frame_at(40_000_000), Some(1));
    assert_eq!(opened.video_frame_at(u64::MAX / 2), Some(3));
    assert_eq!(opened.metadata().video_frame_count, Some(4));

    // A compressed write keeps the linkage bit for bit.
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("tiny.telemetry");
    crate::write_telemetry(&opened, &dest).unwrap();
    let compressed = JsonlRecording::open(&dest).unwrap();
    assert_eq!(compressed.video_files(), source.videos.as_slice());
    assert_eq!(
        compressed.video_presentation_times_ns().unwrap(),
        source.video_times.as_slice()
    );
    assert_eq!(compressed.video_presentation_offset_ns(), Some(101_333_333));
    assert_eq!(compressed.video_frame_at(40_000_000), Some(1));
}

#[test]
fn normalized_split_video_clock_survives_full_header_and_native_round_trips() {
    use motorsport_telemetry_core::{VideoMappingError, VideoSyncPoint, VideoSyncSegment};
    let mut source = tiny();
    source.videos = [1, 2]
        .into_iter()
        .map(|index| VideoFileRef {
            filename: format!("run_{index:04}.mp4"),
            index,
            blake3: None,
            frame_count: 0,
            presentation_offset_ns: None,
        })
        .collect();
    source.video_timeline = Some(
        VideoTimeline::from_segments(vec![
            VideoSyncSegment {
                file_index: 1,
                points: vec![
                    VideoSyncPoint {
                        telemetry_time_ns: 0,
                        presentation_time_ns: 16_233_000_000,
                    },
                    VideoSyncPoint {
                        telemetry_time_ns: 10_000_000,
                        presentation_time_ns: 16_266_000_000,
                    },
                ],
            },
            VideoSyncSegment {
                file_index: 2,
                points: vec![
                    VideoSyncPoint {
                        telemetry_time_ns: 30_000_000,
                        presentation_time_ns: 0,
                    },
                    VideoSyncPoint {
                        telemetry_time_ns: 39_000_000,
                        presentation_time_ns: 33_000_000,
                    },
                ],
            },
        ])
        .unwrap(),
    );
    let clock = source.video_timeline().unwrap();
    for compressed in [false, true] {
        let destination = tempfile::NamedTempFile::new().unwrap();
        write_jsonl_from_source_with(&source, destination.path(), compressed).unwrap();
        let opened = JsonlRecording::open(destination.path()).unwrap();
        let header = JsonlRecording::read_header_metadata(destination.path())
            .unwrap()
            .unwrap();
        assert_eq!(opened.video_timeline(), Some(clock));
        assert_eq!(header.video_timeline.as_ref(), Some(clock));
        assert_eq!(opened.metadata().video_timeline.as_ref(), Some(clock));
        assert_eq!(opened.video_reference_at(30_000_000).file_index, Some(2));
        assert_eq!(
            opened.video_reference_at(30_000_000).presentation_time_ns,
            Some(0)
        );
        assert_eq!(
            opened.video_timeline().unwrap().presentation_at(20_000_000),
            Err(VideoMappingError::Unmapped)
        );
        let rewritten = tempfile::NamedTempFile::new().unwrap();
        write_jsonl_from_source_with(&opened, rewritten.path(), compressed).unwrap();
        assert_eq!(
            JsonlRecording::open(rewritten.path())
                .unwrap()
                .video_timeline(),
            Some(clock)
        );
    }
}

#[test]
fn rejects_invalid_normalized_video_clocks_and_sidecar_clocks() {
    for mapping in [
        "[]",
        "[[0,[[0,0]]]]",
        "[[2,[[0,0]]]]",
        "[[1,[]]]",
        "[[1,[[0,5],[0,6]]]]",
        "[[1,[[0,5],[10,4]]]]",
        "[[1,[[0,0],[10,10]]],[1,[[10,0]]]]",
        "[[1,[[0,-1]]]]",
        "[[1,[[0,0.5]]]]",
    ] {
        let document = format!("{{\"mtj\":1,\"q\":10000000,\"dur\":40000000,\"vf\":[{{\"n\":\"run.mp4\",\"i\":1}}],\"vmap\":{mapping}}}\n{{\"laps\":[]}}\n");
        assert!(
            JsonlRecording::from_bytes("bad", document.as_bytes()).is_err(),
            "{mapping}"
        );
    }
    let document = b"{\"mtx\":1,\"q\":10000000,\"dur\":40000000,\"n\":\"Extra\",\"vis\":true,\"utc\":1,\"tz\":\"UTC\",\"vmap\":[[1,[[0,0]]]]}\n";
    assert!(JsonlRecording::from_bytes("sidecar", document)
        .unwrap_err()
        .to_string()
        .contains("video belongs to the host"));
}

#[test]
fn writer_rejects_missing_and_duplicate_timeline_catalog_entries() {
    let mut source = tiny();
    source.video_timeline = Some(
        VideoTimeline::from_segments(vec![VideoSyncSegment {
            file_index: 1,
            points: vec![VideoSyncPoint {
                telemetry_time_ns: 0,
                presentation_time_ns: 0,
            }],
        }])
        .unwrap(),
    );
    let reference = |index| VideoFileRef {
        filename: format!("run_{index:04}.mp4"),
        index,
        blake3: None,
        frame_count: 0,
        presentation_offset_ns: None,
    };
    for videos in [vec![], vec![reference(2)], vec![reference(1), reference(1)]] {
        source.videos = videos;
        let destination = tempfile::NamedTempFile::new().unwrap();
        assert!(write_jsonl_from_source(&source, destination.path()).is_err());
    }
}

#[test]
fn conversion_does_not_implicitly_hash_linked_video_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let mut source = tiny();
    source.path = directory
        .path()
        .join("run.vbo")
        .to_string_lossy()
        .into_owned();
    std::fs::write(
        directory.path().join("run_0001.mp4"),
        b"video payload is not conversion input",
    )
    .unwrap();
    source.videos = vec![VideoFileRef {
        filename: "run_0001.mp4".into(),
        index: 1,
        blake3: None,
        frame_count: 0,
        presentation_offset_ns: None,
    }];
    let destination = directory.path().join("cache.telemetry");
    write_jsonl_from_source(&source, &destination).unwrap();
    assert_eq!(
        JsonlRecording::open(&destination).unwrap().video_files()[0].blake3,
        None
    );
}

#[test]
fn sidecars_reject_video_linkage() {
    let text = concat!(
        "{\"mtx\":1,\"q\":10000000,\"dur\":40000000,",
        "\"n\":\"tires\",\"vis\":true,\"utc\":1700000000000000000,\"tz\":\"UTC\",",
        "\"vf\":[{\"n\":\"clip.mp4\",\"i\":1,\"fc\":1}]}\n",
    );
    let err = JsonlRecording::from_bytes("bad.mtjx", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("video belongs to the host"));
}

#[test]
fn rejects_vpts_without_vf() {
    let text = concat!(
        "{\"mtj\":1,\"q\":10000000,\"dur\":40000000,\"vpts\":[0,1]}\n",
        "[]\n",
    );
    let err = JsonlRecording::from_bytes("bad.mtj", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("vpts requires vf"));
}

#[test]
fn rejects_decreasing_vpts() {
    let text = concat!(
        "{\"mtj\":1,\"q\":10000000,\"dur\":40000000,",
        "\"vf\":[{\"n\":\"clip.mp4\",\"i\":1,\"fc\":2}],\"vpts\":[5,4]}\n",
        "[]\n",
    );
    let err = JsonlRecording::from_bytes("bad.mtj", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("non-decreasing"));
}

#[test]
fn rejects_unaligned_lap() {
    let text = concat!(
        "{\"mtj\":1,\"q\":10000000,\"dur\":40000000}\n",
        "[[1,1,40000000,0]]\n",
    );
    let err = JsonlRecording::from_bytes("bad.jsonl", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("not on the time lattice"));
}

#[test]
fn fills_gaps_with_null_and_keeps_indexes() {
    let mut source = tiny();
    source.channels[0].chunks = vec![
        Chunk {
            sample_period_ns: 10_000_000,
            sample_count: 2,
            data_ptr: 0,
            sample_base: 0,
            time_base_ns: 0,
        },
        Chunk {
            sample_period_ns: 10_000_000,
            sample_count: 1,
            data_ptr: 0,
            sample_base: 2,
            time_base_ns: 30_000_000,
        },
    ];
    source.channels[0].sample_count = 3;
    source.values[0] = vec![10.0, 11.0, 13.0];
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains("\"v\":[10,11,13]"));
    let opened = JsonlRecording::from_bytes("gap.jsonl", &bytes).unwrap();
    assert_eq!(opened.sample_at(0, 20_000_000, true), None);
    assert_eq!(opened.decode(0, 1, 0), 13.0);
    assert!(opened.decode(0, 0, 2).is_nan());
    assert!(opened.decode(0, usize::MAX, u64::MAX).is_nan());
    assert_eq!(opened.sample_time_ns(0, 1, 0), 30_000_000);
    assert_exact_acquisition(&source, &opened);
}

#[test]
fn retains_irregular_channels() {
    let mut source = tiny();
    source.channels.push(Channel {
        id: 3,
        name: "Beacon".into(),
        unit: String::new(),
        unit_source: UnitSource::Unknown,
        sample_type: SampleType::F64,
        chunks: vec![Chunk {
            sample_period_ns: 0,
            sample_count: 2,
            data_ptr: 0,
            sample_base: 0,
            time_base_ns: 0,
        }],
        sample_count: 2,
        duration_ns: 1,
    });
    source.values.push(vec![1.0, 2.0]);
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let opened = JsonlRecording::from_bytes("skip.jsonl", &bytes).unwrap();
    assert_eq!(opened.channels().len(), 3);
    assert_exact_acquisition(&source, &opened);
}

#[test]
fn recognizes_telemetry_jsonl_and_zstd_names() {
    assert!(is_jsonl_path("run.telemetry.jsonl"));
    assert!(is_jsonl_path("run.telemetry.jsonl.zstd"));
    assert!(is_jsonl_path("run.TELEMETRY.JSONL.ZST"));
    assert!(is_jsonl_zstd_path("run.telemetry.jsonl.zstd"));
    assert!(is_jsonl_zstd_path("run.jsonl.zst"));
    assert!(!is_jsonl_zstd_path("run.telemetry.jsonl"));
    assert!(!is_jsonl_path("run.telemetry"));
    assert!(!is_jsonl_path("run.pds"));
    assert!(is_jsonl_ext_path("run.telemetry.ext.jsonl"));
    assert!(is_jsonl_ext_path("run.telemetry.ext.jsonl.zstd"));
    assert!(is_jsonl_zstd_path("run.telemetry.ext.jsonl.zstd"));
    assert!(!is_jsonl_ext_path("run.telemetry.jsonl"));
}

#[test]
fn write_jsonl_from_source_compresses_at_level_11_by_default() {
    assert_eq!(JSONL_ZSTD_LEVEL, 11);
    let source = tiny();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("tiny.telemetry.jsonl");
    write_jsonl_from_source(&source, &dest).unwrap();
    let bytes = std::fs::read(&dest).unwrap();
    assert_eq!(&bytes[..4], &ZSTD_MAGIC);
    let opened = JsonlRecording::open(&dest).unwrap();
    assert_eq!(opened.decode(0, 0, 0), 10.0);
    write_jsonl_from_source_with(&source, &dest, false).unwrap();
    let plain = std::fs::read(&dest).unwrap();
    assert_eq!(plain[0], b'{');
}

#[test]
fn zstd_round_trip_is_sniffed_by_magic() {
    let source = tiny();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("tiny.telemetry.jsonl.zstd");
    write_jsonl_from_source(&source, &dest).unwrap();
    let bytes = std::fs::read(&dest).unwrap();
    assert_eq!(&bytes[..4], &ZSTD_MAGIC);
    assert!(bytes.len() < 400);
    let opened = JsonlRecording::open(&dest).unwrap();
    assert_eq!(opened.decode(0, 0, 0), 10.0);
    assert_eq!(opened.channels()[0].name, "Speed");
    let renamed = dir.path().join("tiny.telemetry.jsonl");
    std::fs::copy(&dest, &renamed).unwrap();
    let sniffed = JsonlRecording::open(&renamed).unwrap();
    assert_eq!(sniffed.decode(0, 0, 2), 12.5);
}

#[test]
fn jsonl_and_zstd_decompress_to_identical_bytes_and_payload() {
    let source = tiny();
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("tiny.telemetry.jsonl");
    let zstd = dir.path().join("tiny.telemetry.jsonl.zstd");
    write_jsonl_from_source_with(&source, &plain, false).unwrap();
    write_jsonl_from_source(&source, &zstd).unwrap();

    let plain_bytes = std::fs::read(&plain).unwrap();
    let mut decoded = Vec::new();
    zstd::Decoder::new(File::open(&zstd).unwrap())
        .unwrap()
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(
        decoded, plain_bytes,
        "zstd frame must be the same UTF-8 document"
    );

    let a = JsonlRecording::open(&plain).unwrap();
    let b = JsonlRecording::open(&zstd).unwrap();
    assert_ne!(a.path(), b.path());
    assert_eq!(a.source_format, b.source_format);
    assert_eq!(a.identity, b.identity);
    assert_eq!(a.clock, b.clock);
    assert_eq!(a.utc_start_ns, b.utc_start_ns);
    assert_eq!(a.timezone, b.timezone);
    assert_eq!(a.laps, b.laps);
    assert_eq!(a.quantum_ns, b.quantum_ns);
    assert_eq!(a.origin_ns, b.origin_ns);
    assert_eq!(a.duration_ns, b.duration_ns);
    assert_eq!(a.schema_hash, b.schema_hash);
    assert_eq!(a.channels.len(), b.channels.len());
    for (left, right) in a.channels.iter().zip(&b.channels) {
        assert_eq!(left.name, right.name);
        assert_eq!(left.unit, right.unit);
        assert_eq!(left.sample_count, right.sample_count);
        assert_eq!(left.duration_ns, right.duration_ns);
        assert_eq!(
            left.chunks[0].sample_period_ns,
            right.chunks[0].sample_period_ns
        );
        assert_eq!(left.chunks[0].time_base_ns, right.chunks[0].time_base_ns);
    }
    assert_eq!(a.values.len(), b.values.len());
    for (left, right) in a.values.iter().zip(&b.values) {
        assert_eq!(left.len(), right.len());
        for (l, r) in left.iter().zip(right) {
            assert_eq!(l.to_bits(), r.to_bits());
        }
    }
}

#[test]
fn extension_is_header_then_channels() {
    let text = concat!(
        "{\"mtx\":1,\"n\":\"Ride height\",\"q\":10000000,\"dur\":50000000,\"vis\":1,\"utc\":1700000000000000000,\"tz\":\"America/New_York\"}\n",
        "{\"n\":\"Ride Height FL\",\"hz\":100,\"u\":\"mm\",\"vis\":1,\"v\":[42,41,40,39],\"t0\":10000000}\n",
    );
    let opened = JsonlRecording::from_bytes("ride.telemetry.ext.jsonl", text.as_bytes()).unwrap();
    assert!(opened.is_extension());
    assert_eq!(opened.sidecar_groups()[0].header.name, "Ride height");
    assert!(opened.sidecar_groups()[0].header.visible);
    assert_eq!(
        opened.metadata().laps,
        [] as [motorsport_telemetry_core::LapMetadata; 0]
    );
    assert_eq!(opened.channels().len(), 1);
    assert_eq!(opened.channel_visible(), [true]);
    assert_eq!(opened.channels()[0].name, "Ride Height FL");
    assert_eq!(opened.sample_time_ns(0, 0, 0), 10_000_000);
    assert_eq!(opened.decode(0, 0, 0), 42.0);
    assert_eq!(opened.decode(0, 0, 3), 39.0);
}

#[test]
fn repeated_mtx_headers_start_independent_groups() {
    let text = concat!(
        "{\"mtx\":1,\"n\":\"Ride height\",\"q\":10000000,\"dur\":20000000,\"vis\":1,\"utc\":1000,\"tz\":\"UTC\"}\n",
        "{\"n\":\"Ride Height FL\",\"hz\":100,\"vis\":1,\"v\":[42,41]}\n",
        "{\"k\":\"s\",\"n\":\"Bottoming\",\"s\":0,\"e\":10000000,\"vis\":1}\n",
        "{\"mtx\":1,\"n\":\"Stints\",\"q\":5000000,\"dur\":10000000,\"vis\":0,\"utc\":20001000,\"tz\":\"UTC\"}\n",
        "{\"n\":\"Fuel Delta\",\"hz\":200,\"vis\":1,\"v\":[3,2]}\n",
        "{\"k\":\"s\",\"n\":\"Driver A\",\"s\":0,\"e\":5000000,\"vis\":1}\n",
    );
    let extension =
        JsonlRecording::from_bytes("groups.telemetry.ext.jsonl", text.as_bytes()).unwrap();
    let groups = extension.sidecar_groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].header.name, "Ride height");
    assert_eq!(groups[0].channel_range, 0..1);
    assert_eq!(groups[0].span_range, 0..1);
    assert_eq!(groups[1].header.name, "Stints");
    assert!(!groups[1].header.visible);
    assert_eq!(groups[1].quantum_ns, 5_000_000);
    assert_eq!(groups[1].channel_range, 1..2);
    assert_eq!(groups[1].span_range, 1..2);

    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":5000000,\"dur\":50000000,\"utc\":1000,\"tz\":\"UTC\"}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":200,\"v\":[1,2]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&extension).unwrap();
    assert_eq!(merged.sample_time_ns(1, 0, 0), 0);
    assert_eq!(merged.sample_time_ns(2, 0, 0), 20_000_000);
    assert_eq!(merged.spans()[0].start_ns, 0);
    assert_eq!(merged.spans()[1].start_ns, 20_000_000);
    assert_eq!(merged.spans()[1].end_ns, 25_000_000);
}

#[test]
fn writes_extension_without_laps() {
    let mut source = tiny();
    source.utc_start_ns = Some(1_700_000_000_000_000_000);
    source.timezone = "America/Chicago".into();
    let mut bytes = Vec::new();
    write_jsonl_document(&source, &mut bytes, true).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let mut lines = text.lines();
    let header = lines.next().unwrap();
    assert!(header.starts_with("{\"mtx\":1,\"n\":"));
    assert!(header.contains("\"vis\":1"));
    assert!(header.contains("\"utc\":1700000000000000000"));
    assert!(header.contains("\"tz\":\"America/Chicago\""));
    assert!(!header.contains("\"mtj\""));
    let second = lines.next().unwrap();
    assert!(second.contains("\"vis\":1"), "{second}");
}

#[test]
fn attach_joins_on_file_relative_time() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"u\":\"km/h\",\"v\":[10,11,12,13]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let ext = JsonlRecording::from_bytes(
        "extra.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Ride\",\"q\":10000000,\"dur\":40000000,\"vis\":1,\"utc\":1700000000000000000,\"tz\":\"America/New_York\"}\n",
            "{\"n\":\"Ride Height FL\",\"hz\":100,\"u\":\"mm\",\"vis\":1,\"v\":[42,41],\"t0\":20000000}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&ext).unwrap();
    assert!(!merged.is_extension());
    assert_eq!(merged.channels().len(), 2);
    assert_eq!(merged.sample_time_ns(1, 0, 0), 20_000_000);
    assert_eq!(merged.decode(1, 0, 0), 42.0);
    assert_eq!(merged.sample_at(1, 20_000_000, false), Some(42.0));
    assert_eq!(merged.sample_at(1, 0, false), None);
}

#[test]
fn attach_translates_on_utc_nanoseconds() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000,\"utc\":1000,\"tz\":\"UTC\"}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"v\":[1,2,3,4]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let ext = JsonlRecording::from_bytes(
        "extra.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Extra group\",\"q\":10000000,\"dur\":20000000,\"vis\":1,\"utc\":20001000,\"tz\":\"UTC\"}\n",
            "{\"n\":\"Extra\",\"hz\":100,\"vis\":1,\"v\":[9,8]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&ext).unwrap();
    assert_eq!(merged.sample_time_ns(1, 0, 0), 20_000_000);
    assert_eq!(merged.decode(1, 0, 0), 9.0);
}

#[test]
fn parses_and_attaches_channel_labels() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000,\"utc\":1000,\"tz\":\"UTC\"}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"v\":[1,2,3,4],\"lbl\":[[10000000,\"brake lock\"]]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(host.channel_labels(0)[0].time_ns, 10_000_000);
    assert_eq!(host.channel_labels(0)[0].text, "brake lock");
    let ext = JsonlRecording::from_bytes(
        "extra.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Notes\",\"q\":10000000,\"dur\":20000000,\"vis\":1,\"utc\":20001000,\"tz\":\"UTC\"}\n",
            "{\"n\":\"Ride\",\"hz\":100,\"vis\":1,\"v\":[9,8],\"lbl\":[[0,\"pit in\"]]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&ext).unwrap();
    assert_eq!(merged.channel_labels(0)[0].text, "brake lock");
    assert_eq!(merged.channel_labels(1)[0].time_ns, 20_000_000);
    assert_eq!(merged.channel_labels(1)[0].text, "pit in");
}

#[test]
fn rejects_labels_on_foreign_plot() {
    let err = JsonlRecording::from_bytes(
        "bad.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":1000000000,\"dur\":2000000000}\n",
            "[]\n",
            "{\"n\":\"Heart Rate\",\"hz\":1,\"plt\":\"gauge\",\"v\":[140],\"lbl\":[[0,\"spike\"]]}\n",
        )
        .as_bytes(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("only allowed on plt=trace"),
        "{err}"
    );
}

#[test]
fn parses_foreign_channel_display() {
    let opened = JsonlRecording::from_bytes(
        "bio.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":1000000000,\"dur\":2000000000}\n",
            "[]\n",
            "{\"n\":\"Water Temp\",\"hz\":1,\"u\":\"°C\",\"plt\":\"gauge\",\"sc\":[60,120],\"rnd\":1,\"fmt\":\"0.0°C\",\"v\":[88.4,89.1]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let display = opened.channel_display(0);
    assert_eq!(display.plot, ChannelPlot::Gauge);
    assert_eq!(display.scale_min, Some(60.0));
    assert_eq!(display.scale_max, Some(120.0));
    assert_eq!(display.decimals, Some(1));
    assert_eq!(display.format, "0.0°C");
    assert_eq!(opened.channel_labels(0), []);
}

#[test]
fn rejects_label_off_the_lattice() {
    let err = JsonlRecording::from_bytes(
        "bad.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"v\":[1,2],\"lbl\":[[1,\"x\"]]}\n",
        )
        .as_bytes(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("lattice"), "{err}");
}

#[test]
fn attach_joins_on_utc_ns_not_clk_abs() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000,\"utc\":1000,\"tz\":\"UTC\",",
            "\"clk\":\"gps\",\"abs\":1}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"v\":[1,2,3,4]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let ext = JsonlRecording::from_bytes(
        "extra.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Extra group\",\"q\":10000000,\"dur\":20000000,\"vis\":1,",
            "\"utc\":1000,\"tz\":\"UTC\",\"clk\":\"gps\",\"abs\":999999}\n",
            "{\"n\":\"Extra\",\"hz\":100,\"vis\":1,\"v\":[9,8],\"t0\":10000000}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&ext).unwrap();
    assert_eq!(merged.sample_time_ns(1, 0, 0), 10_000_000);
}

#[test]
fn attach_rejects_duplicate_channel_names() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":10000000,\"dur\":40000000}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":100,\"v\":[1,2]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let ext = JsonlRecording::from_bytes(
        "extra.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Dup\",\"q\":10000000,\"dur\":20000000,\"vis\":1,\"utc\":1700000000000000000,\"tz\":\"UTC\"}\n",
            "{\"n\":\"Speed\",\"hz\":100,\"vis\":0,\"v\":[9,8]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let err = host.attach(&ext).unwrap_err();
    assert!(err.to_string().contains("already exists"));
}

#[test]
fn parses_sidecar_group_of_stint_spans() {
    let text = concat!(
        "{\"mtx\":1,\"n\":\"Sebring 12H 2025\",\"q\":1000000,\"dur\":12600000000000,\"vis\":0,",
        "\"utc\":1742040000000000000,\"tz\":\"America/New_York\",",
        "\"r\":[{\"t\":\"LMP2 stints during the race\"},{\"p\":[\"Avg lap\",\"1:52.1\"]}]}\n",
        "{\"k\":\"s\",\"n\":\"443-1\",\"s\":0,\"e\":5400000000000,\"vis\":1,\"c\":\"#e11d48\",",
        "\"p\":{\"title\":\"#443\",\"sub\":\"EL · 1:52.1\"},",
        "\"m\":[[\"Laps\",\"28\"],[\"Best\",\"1:50.332\"],[\"Avg\",\"1:52.104\"],[\"License\",\"IMSA\"]]}\n",
        "{\"k\":\"s\",\"n\":\"443-2\",\"s\":5400000000000,\"e\":12600000000000,\"vis\":0,\"c\":\"#2563eb\",",
        "\"p\":{\"title\":\"#443\",\"sub\":\"MB · 1:51.8\"},",
        "\"m\":[[\"Laps\",\"38\"],[\"Best\",\"1:50.110\"],[\"Avg\",\"1:51.804\"],[\"License\",\"IMSA\"]]}\n",
    );
    let opened = JsonlRecording::from_bytes("lmp2.telemetry.ext.jsonl", text.as_bytes()).unwrap();
    assert!(opened.is_extension());
    let group = &opened.sidecar_groups()[0].header;
    assert_eq!(group.name, "Sebring 12H 2025");
    assert!(!group.visible);
    assert_eq!(
        group.right,
        [
            HeaderChrome::Text("LMP2 stints during the race".into()),
            HeaderChrome::Pill {
                label: "Avg lap".into(),
                value: "1:52.1".into()
            }
        ]
    );
    assert!(opened.channels().is_empty());
    assert_eq!(opened.spans().len(), 2);
    let stint = &opened.spans()[0];
    assert!(stint.visible);
    assert!(!opened.spans()[1].visible);
    assert_eq!(stint.primary.title, "#443");
    assert_eq!(stint.primary.subtitle, "EL · 1:52.1");
    assert_eq!(stint.color, "#e11d48");
    assert_eq!(
        stint.meta,
        [
            ("Laps".into(), SpanMetaValue::Text("28".into())),
            ("Best".into(), SpanMetaValue::TimeMs(110_332)),
            ("Avg".into(), SpanMetaValue::TimeMs(112_104)),
            ("License".into(), SpanMetaValue::Text("IMSA".into())),
        ]
    );
    assert_eq!(stint.end_ns - stint.start_ns, 5_400_000_000_000);
}

#[test]
fn timespan_ms_meta_is_integer_and_averages() {
    let opened = JsonlRecording::from_bytes(
        "stints.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Times\",\"q\":1000000,\"dur\":2000000,\"vis\":1,",
            "\"utc\":1742040000000000000,\"tz\":\"UTC\"}\n",
            "{\"k\":\"s\",\"n\":\"a\",\"s\":0,\"e\":1000000,\"vis\":1,\"m\":",
            "[[\"Best\",{\"v\":110332,\"u\":\"timespan_ms\"}]]}\n",
            "{\"k\":\"s\",\"n\":\"b\",\"s\":1000000,\"e\":2000000,\"vis\":1,\"m\":",
            "[[\"Best\",110110]]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let times: Vec<u32> = opened
        .spans()
        .iter()
        .map(|span| span.meta[0].1.as_timespan_ms().unwrap())
        .collect();
    assert_eq!(times, [110_332, 110_110]);
    assert_eq!(
        motorsport_telemetry_core::average_timespan_ms(&times),
        Some(110_221)
    );
    assert_eq!(
        motorsport_telemetry_core::format_timespan_ms(times[0]),
        "1:50.332"
    );
    assert_eq!(opened.spans()[0].meta[0].1.display(), "1:50.332");
}

#[test]
fn timeline_round_trip_preserves_primary_and_meta() {
    let header = SidecarHeader {
        name: "Sebring 12H 2025".into(),
        visible: true,
        right: vec![
            HeaderChrome::Text("LMP2 stints during the race".into()),
            HeaderChrome::Pill {
                label: "Avg lap".into(),
                value: "1:52.1".into(),
            },
        ],
        utc_start_ns: 1_742_040_000_000_000_000,
        timezone: "America/New_York".into(),
    };
    let spans = [Span {
        name: "443-1".into(),
        start_ns: 0,
        end_ns: 1_000_000_000,
        visible: true,
        color: "#e11d48".into(),
        primary: SpanPrimary {
            title: "#443".into(),
            subtitle: "EL".into(),
        },
        meta: vec![
            ("Laps".into(), SpanMetaValue::Text("18".into())),
            ("Total drive time".into(), SpanMetaValue::TimeMs(5_400_000)),
            ("Driver License".into(), SpanMetaValue::Text("IMSA".into())),
        ],
    }];
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("stints.telemetry.ext.jsonl");
    write_jsonl_timeline_with(&dest, &header, 1_000_000, 0, &spans, false).unwrap();
    let text = std::fs::read_to_string(&dest).unwrap();
    assert!(text.starts_with("{\"mtx\":1,\"n\":\"Sebring 12H 2025\""));
    assert!(text.contains("\"k\":\"s\""));
    assert!(!text.contains("\"k\":\"f\""));
    assert!(text.contains("\"title\":\"#443\""));
    assert!(text.contains("[\"Driver License\",\"IMSA\"]"));
    let opened = JsonlRecording::open(&dest).unwrap();
    assert_eq!(opened.sidecar_groups()[0].header, header);
    assert_eq!(opened.spans(), spans.as_slice());
}

#[test]
fn attach_shifts_span_times_with_utc_ns() {
    let host = JsonlRecording::from_bytes(
        "host.jsonl",
        concat!(
            "{\"mtj\":1,\"q\":1000000,\"dur\":4000000000,\"utc\":1000,\"tz\":\"UTC\"}\n",
            "[]\n",
            "{\"n\":\"Speed\",\"hz\":1,\"v\":[1,2,3,4]}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let ext = JsonlRecording::from_bytes(
        "stints.telemetry.ext.jsonl",
        concat!(
            "{\"mtx\":1,\"n\":\"Sebring 12H 2025\",\"q\":1000000,\"dur\":2000000,\"vis\":1,\"utc\":2001000,\"tz\":\"UTC\"}\n",
            "{\"k\":\"s\",\"s\":0,\"e\":1000000,\"vis\":1,\"p\":{\"title\":\"#443\"}}\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let merged = host.attach(&ext).unwrap();
    let span = &merged.spans()[0];
    assert_eq!(span.start_ns, 2_000_000);
    assert_eq!(span.end_ns, 3_000_000);
    assert_eq!(span.primary.title, "#443");
}

#[test]
fn rejects_invalid_span_color() {
    let text = concat!(
        "{\"mtx\":1,\"n\":\"Bad\",\"q\":1000000,\"dur\":2000000,\"vis\":1,\"utc\":1700000000000000000,\"tz\":\"UTC\"}\n",
        "{\"k\":\"s\",\"s\":0,\"e\":1000000,\"vis\":1,\"c\":\"red\"}\n",
    );
    let err = JsonlRecording::from_bytes("bad.ext.jsonl", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("#RRGGBB"));
}

#[test]
fn rejects_mtx_missing_utc_or_tz() {
    let missing_utc =
        "{\"mtx\":1,\"n\":\"X\",\"q\":1000000,\"dur\":1000000,\"vis\":1,\"tz\":\"UTC\"}\n";
    let err = JsonlRecording::from_bytes("bad.ext.jsonl", missing_utc.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("missing utc"), "{err}");
    let missing_tz =
        "{\"mtx\":1,\"n\":\"X\",\"q\":1000000,\"dur\":1000000,\"vis\":1,\"utc\":1700000000000000000}\n";
    let err = JsonlRecording::from_bytes("bad.ext.jsonl", missing_tz.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("missing tz"), "{err}");
}

#[test]
fn rejects_folder_records() {
    let text = concat!(
        "{\"mtx\":1,\"n\":\"X\",\"q\":1000000,\"dur\":1000000,\"vis\":1,\"utc\":1700000000000000000,\"tz\":\"UTC\"}\n",
        "{\"k\":\"f\",\"n\":\"LMP2\",\"x\":[]}\n",
    );
    let err = JsonlRecording::from_bytes("bad.ext.jsonl", text.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("folder records are not used"));
}

#[test]
fn acquisition_preserves_jittered_sample_stamps() {
    let period_ns = 10_000_000u64;
    // ±0.5 ms and ±3 ms of logger jitter both land every sample in its own
    // nearest slot; the old writer dropped the whole channel past 2 ms.
    for jitter_ns in [500_000_i64, 3_000_000_i64] {
        let mut source = tiny();
        source.sample_times = vec![jittered_times(period_ns, 4, 0, jitter_ns)];
        assert!(collect_aligned(&source, 0, &source.channels[0]).is_some());
        assert!(collect_aligned(&source, 1, &source.channels[1]).is_some());

        let (bytes, opened) = write_alignment_jsonl(&source);
        let names: Vec<&str> = opened
            .channels()
            .iter()
            .map(|ch| ch.name.as_str())
            .collect();
        assert_eq!(names, ["Speed", "GPS Speed"], "jitter_ns={jitter_ns}");
        assert_eq!(opened.quantum_ns(), 1);
        assert_eq!(opened.origin_ns(), 0);
        assert_eq!(opened.duration_ns(), 40_000_000);
        assert_eq!(opened.channels()[0].sample_count, 4);
        assert_eq!(opened.channels()[0].chunks[0].sample_period_ns, period_ns);
        assert_eq!(opened.decode(0, 0, 0), 10.0);
        assert_eq!(opened.decode(0, 0, 2), 12.5);
        assert_eq!(opened.decode(0, 0, 3), 13.0);
        for index in 0..4u64 {
            assert_eq!(
                opened.sample_time_ns(0, 0, index),
                source.sample_time_ns(0, 0, index)
            );
        }
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\"n\":\"Speed\""));
        assert!(text.contains("\"hz\":100"));
    }
}

#[test]
fn acquisition_preserves_mixed_period_chunks() {
    let mut source = tiny();
    source.channels.push(Channel {
        id: 3,
        name: "Beacon".into(),
        unit: String::new(),
        unit_source: UnitSource::Unknown,
        sample_type: SampleType::F64,
        chunks: vec![
            Chunk {
                sample_period_ns: 10_000_000,
                sample_count: 3,
                data_ptr: 0,
                sample_base: 0,
                time_base_ns: 0,
            },
            Chunk {
                sample_period_ns: 20_000_000,
                sample_count: 2,
                data_ptr: 0,
                sample_base: 3,
                time_base_ns: 40_000_000,
            },
        ],
        sample_count: 5,
        duration_ns: 60_000_000,
    });
    source.values.push(vec![1.0, 2.0, 3.0, 4.0, 5.0]);
    // Lattice is the 10 ms period (three samples beat two). Samples at 0, 10,
    // 20, 40, 60 ms occupy slots 0, 1, 2, 4, 6; slots 3 and 5 are null.
    let series = collect_aligned(&source, 2, &source.channels[2]).unwrap();
    assert_eq!(series.period_ns, 10_000_000);
    let align::SeriesValues::Lattice(slots) = series.values else {
        panic!("expected lattice")
    };
    assert_eq!(
        slots,
        vec![
            Some(1.0),
            Some(2.0),
            Some(3.0),
            None,
            Some(4.0),
            None,
            Some(5.0)
        ]
    );

    let (_, opened) = write_alignment_jsonl(&source);
    assert_eq!(opened.channels().len(), 3);
    let beacon = opened
        .channels()
        .iter()
        .position(|ch| ch.name == "Beacon")
        .unwrap();
    assert_eq!(opened.decode(beacon, 0, 0), 1.0);
    assert_eq!(opened.decode(beacon, 0, 2), 3.0);
    assert_eq!(opened.decode(beacon, 1, 0), 4.0);
    assert_eq!(opened.decode(beacon, 1, 1), 5.0);
    assert_eq!(opened.quantum_ns(), 1);
    assert_exact_acquisition(&source, &opened);
}
#[test]
fn acquisition_keeps_two_holes_distinct_from_recorded_nulls() {
    let period_ns = 10_000_000u64;
    let t0_ns = 10_000_000u64;
    let mut source = tiny();
    source.channels[0].chunks = vec![
        Chunk {
            sample_period_ns: period_ns,
            sample_count: 2,
            data_ptr: 0,
            sample_base: 0,
            time_base_ns: t0_ns,
        },
        Chunk {
            sample_period_ns: period_ns,
            sample_count: 1,
            data_ptr: 0,
            sample_base: 2,
            time_base_ns: t0_ns + 3 * period_ns,
        },
        Chunk {
            sample_period_ns: period_ns,
            sample_count: 1,
            data_ptr: 0,
            sample_base: 3,
            time_base_ns: t0_ns + 5 * period_ns,
        },
    ];
    source.channels[0].sample_count = 4;
    source.channels[0].duration_ns = t0_ns + 6 * period_ns;
    source.values[0] = vec![10.0, 11.0, 13.0, 15.0];

    let (bytes, opened) = write_alignment_jsonl(&source);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("\"v\":[10,11,13,15]"));
    assert!(text.contains("\"t0\":10000000"));
    assert_eq!(opened.quantum_ns(), 1);
    assert_eq!(opened.origin_ns(), 0);
    assert_eq!(opened.channels()[0].name, "Speed");
    assert_eq!(opened.channels()[0].sample_count, 4);
    assert_eq!(opened.channels()[0].chunks[0].sample_period_ns, period_ns);
    assert_eq!(opened.channels()[0].chunks[0].time_base_ns, t0_ns);
    assert_exact_acquisition(&source, &opened);
    assert_eq!(opened.sample_at(0, t0_ns + 2 * period_ns, true), None);
    assert_eq!(opened.sample_at(0, t0_ns + 4 * period_ns, true), None);
    assert_eq!(opened.decode(0, 1, 0), 13.0);
    assert_eq!(opened.decode(0, 2, 0), 15.0);
}

#[test]
fn acquisition_preserves_exact_laps_and_spans() {
    let quantum_ns = 10_000_000u64;
    let lap_cases = [
        (0, 40_000_000, 0, 40_000_000),
        (2_000_000, 38_000_000, 0, 40_000_000),
        (8_000_000, 42_000_000, 10_000_000, 40_000_000),
        (12_000_000, 13_000_000, 10_000_000, 20_000_000),
    ];
    for (start_ns, end_ns, expect_start, expect_end) in lap_cases {
        let snapped = snap_laps(
            &[LapMetadata {
                number: 1,
                start_ns,
                end_ns,
                duration_ns: end_ns - start_ns,
                complete: true,
                first_video_frame: None,
                stint: 0,
                stint_lap: 1,
                kind: LapKind::Unknown,
                start_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
                end_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
            }],
            quantum_ns,
        )
        .unwrap();
        assert_eq!(snapped[0].start_ns, expect_start, "lap start {start_ns}");
        assert_eq!(snapped[0].end_ns, expect_end, "lap end {end_ns}");
        assert_eq!(snapped[0].duration_ns, expect_end - expect_start);
    }

    let span_cases = [
        (0, 40_000_000, 0, 40_000_000),
        (1_000_000, 22_000_000, 0, 20_000_000),
        (8_000_000, 42_000_000, 10_000_000, 40_000_000),
        (12_000_000, 13_000_000, 10_000_000, 20_000_000),
    ];
    for (start_ns, end_ns, expect_start, expect_end) in span_cases {
        let snapped = snap_spans(&[alignment_span("pit", start_ns, end_ns)], quantum_ns).unwrap();
        assert_eq!(snapped[0].start_ns, expect_start, "span start {start_ns}");
        assert_eq!(snapped[0].end_ns, expect_end, "span end {end_ns}");
    }

    let mut source = tiny();
    source.laps = vec![
        LapMetadata {
            number: 1,
            start_ns: 2_000_000,
            end_ns: 38_000_000,
            duration_ns: 36_000_000,
            complete: false,
            first_video_frame: None,
            stint: 0,
            stint_lap: 1,
            kind: LapKind::Unknown,
            start_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
            end_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
        },
        LapMetadata {
            number: 2,
            start_ns: 12_000_000,
            end_ns: 13_000_000,
            duration_ns: 1_000_000,
            complete: true,
            first_video_frame: None,
            stint: 0,
            stint_lap: 2,
            kind: LapKind::Unknown,
            start_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
            end_boundary: motorsport_telemetry_core::LapBoundary::Unspecified,
        },
    ];
    source.spans = vec![
        alignment_span("near", 1_000_000, 22_000_000),
        alignment_span("collapse", 12_000_000, 13_000_000),
    ];
    let (bytes, opened) = write_alignment_jsonl(&source);
    assert_eq!(opened.quantum_ns(), 1);
    assert_eq!(opened.origin_ns(), 0);
    assert_eq!(opened.metadata().laps[0].start_ns, 2_000_000);
    assert_eq!(opened.metadata().laps[0].end_ns, 38_000_000);
    assert_eq!(opened.metadata().laps[0].duration_ns, 36_000_000);
    assert_eq!(opened.metadata().laps[1].start_ns, 12_000_000);
    assert_eq!(opened.metadata().laps[1].end_ns, 13_000_000);
    assert_eq!(opened.metadata().laps[1].duration_ns, 1_000_000);
    assert_eq!(opened.spans()[0].name, "near");
    assert_eq!(opened.spans()[0].start_ns, 1_000_000);
    assert_eq!(opened.spans()[0].end_ns, 22_000_000);
    assert_eq!(opened.spans()[1].name, "collapse");
    assert_eq!(opened.spans()[1].start_ns, 12_000_000);
    assert_eq!(opened.spans()[1].end_ns, 13_000_000);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains(
        "[[1,2000000,38000000,0,null,1,1,\"out\"],[2,12000000,13000000,1,null,1,2,\"flying\"]]"
    ));
    assert!(text.contains("\"s\":1000000,\"e\":22000000"));
    assert!(text.contains("\"s\":12000000,\"e\":13000000"));
}

#[test]
fn acquisition_preserves_exact_duration() {
    let quantum_ns = 10_000_000u64;
    let cases = [
        (0, 0),
        (10_000_000, 10_000_000),
        (10_000_001, 20_000_000),
        (45_000_000, 50_000_000),
        (7, 7),
    ];
    for (value, expect) in cases {
        let q = if value == 7 { 1 } else { quantum_ns };
        assert_eq!(snap_up(value, q).unwrap(), expect, "snap_up({value}, {q})");
    }

    let mut source = tiny();
    source.channels[0].duration_ns = 45_000_000;
    source.laps.clear();
    let (bytes, opened) = write_alignment_jsonl(&source);
    assert_eq!(opened.quantum_ns(), 1);
    assert_eq!(opened.origin_ns(), 0);
    assert_eq!(opened.duration_ns(), 45_000_000);
    assert_eq!(opened.channels()[0].name, "Speed");
    assert_eq!(opened.channels()[0].sample_count, 4);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("\"dur\":45000000"));
}

/// The header line alone answers `FileMetadata` and the channel directory.
/// Proven by cutting the document off right after the laps line: the
/// header-only readers still succeed on the truncated (and re-compressed)
/// bytes while the full parser cannot, so nothing past line 2 was needed.
#[test]
fn header_only_metadata_and_channels_need_only_the_first_two_lines() {
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/synthetic_cosworth.pds");
    let source = cosworth_telemetry::CosworthFile::open(&fixture).unwrap();
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    let header = text.lines().next().unwrap();
    for key in [
        "\"nc\":",
        "\"nsc\":",
        "\"ns\":",
        "\"dids\":[",
        "\"fl\":",
        "\"ch\":[[",
    ] {
        assert!(header.contains(key), "{key} missing from {header}");
    }

    let full = JsonlRecording::from_bytes("full.telemetry", &bytes).unwrap();
    let expected = full.metadata();
    let quick = JsonlRecording::header_metadata_from_bytes("full.telemetry", &bytes)
        .unwrap()
        .expect("header carries everything");
    assert_eq!(quick.channel_count, expected.channel_count);
    assert_eq!(quick.sampled_channel_count, expected.sampled_channel_count);
    assert_eq!(quick.sample_count, expected.sample_count);
    assert_eq!(quick.duration_ns, expected.duration_ns);
    assert_eq!(quick.schema_hash, expected.schema_hash);
    assert_eq!(quick.session_key, expected.session_key);
    assert_eq!(quick.absolute_clock, expected.absolute_clock);
    assert_eq!(quick.absolute_start_ns, expected.absolute_start_ns);
    assert_eq!(quick.absolute_end_ns, expected.absolute_end_ns);
    assert_eq!(quick.clock_offset_ns, expected.clock_offset_ns);
    assert_eq!(quick.identity, expected.identity);
    assert_eq!(quick.driver_ids, expected.driver_ids);
    assert_eq!(quick.laps, expected.laps);
    assert_eq!(quick.valid_laps, expected.valid_laps);
    assert_eq!(quick.fastest_lap, expected.fastest_lap);
    assert_eq!(quick.format, expected.format);
    assert_eq!(quick.source_format, expected.source_format);
    assert_eq!(quick.passes, expected.passes);

    // Truncate after line 2 and compress: header readers work, full parse fails.
    let cut = text.splitn(3, '\n').take(2).collect::<Vec<_>>().join("\n") + "\n";
    let compressed = zstd::encode_all(cut.as_bytes(), 3).unwrap();
    assert!(compressed.starts_with(&ZSTD_MAGIC));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut.telemetry");
    std::fs::write(&path, &compressed).unwrap();
    let from_cut = JsonlRecording::read_header_metadata(&path)
        .unwrap()
        .unwrap();
    assert_eq!(from_cut.laps, expected.laps);
    assert_eq!(from_cut.channel_count, expected.channel_count);
    assert_eq!(
        crate::read_metadata(&path).unwrap().sample_count,
        expected.sample_count
    );
    assert_eq!(crate::read_laps(&path).unwrap(), expected.laps);
    assert_eq!(crate::read_valid_laps(&path).unwrap(), expected.valid_laps);
    assert_eq!(
        crate::read_channels(&path).unwrap().len(),
        full.channels().len()
    );
    let channels = JsonlRecording::read_header_channels(&path)
        .unwrap()
        .unwrap();
    assert_eq!(channels.len(), full.channels().len());
    for (quick, full) in channels.iter().zip(full.channels()) {
        assert_eq!(quick.name, full.name);
        assert_eq!(quick.unit, full.unit);
        assert_eq!(quick.sample_count, full.sample_count);
        assert_eq!(
            quick.chunks[0].sample_period_ns,
            full.chunks[0].sample_period_ns
        );
        assert_eq!(quick.chunks[0].time_base_ns, full.chunks[0].time_base_ns);
    }
    assert!(
        JsonlRecording::open(&path).is_err()
            || JsonlRecording::open(&path).unwrap().channels().is_empty(),
        "the cut document must not parse as a complete recording with channels"
    );

    // A document from before the directory keys existed falls back (None).
    let old_header = header
        .replace(&format!(",\"nc\":{}", expected.channel_count), "")
        .replace(&format!(",\"nsc\":{}", expected.sampled_channel_count), "")
        .replace(&format!(",\"ns\":{}", expected.sample_count), "");
    assert!(!old_header.contains("\"nc\":"));
    let old = old_header + &text[header.len()..];
    assert!(
        JsonlRecording::header_metadata_from_bytes("old.telemetry", old.as_bytes())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        JsonlRecording::from_bytes("old.telemetry", old.as_bytes())
            .unwrap()
            .metadata()
            .laps,
        expected.laps
    );
}

#[test]
fn finite_extreme_values_survive_jsonl_round_trip() {
    let mut source = tiny();
    source.values[0] = vec![f64::MAX, -f64::MAX, 0.0, 1.0];
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let opened = JsonlRecording::from_bytes("extreme.telemetry.jsonl", &bytes).unwrap();
    for (index, value) in source.values[0].iter().enumerate() {
        assert_eq!(opened.decode(0, 0, index as u64), *value);
    }
}

fn tiny_with_extra_metadata() -> TinySource {
    let mut source = tiny();
    source.identity.vehicle = "Native car".into();
    source.identity.event = "Native event".into();
    source.identity.session = "Native session".into();
    source.identity.date = "15/03/2025".into();
    source.identity.time = "10:00:00".into();
    source.clock = Some(AbsoluteTimeRange {
        clock: "utc".into(),
        start_ns: 1_742_040_000_000_000_000,
        end_ns: 1_742_040_000_040_000_000,
        session_hint: "native-session".into(),
    });
    source.extra = serde_json::json!({
        "driver": {"name": "Context driver", "mappings": {"1": "Context driver", "2": null}},
        "car": {"name": "Context car"},
        "track": {"name": "Sebring"},
        "event": "Context event",
        "session": "Context session",
        "date": "2099-12-31",
        "time": "23:59:59",
        "setup": {
            "tyres": ["soft", null, {"pressure": 1.85}],
            "wet": false,
            "notes": "Quoted \"note\"\nsecond line",
            "empty": {}
        },
        "tags": [],
        "unknown": null,
        "counter": 18_446_744_073_709_551_615_u64
    })
    .as_object()
    .unwrap()
    .clone();
    source
}

fn assert_metadata_clock_eq(actual: &FileMetadata, expected: &FileMetadata) {
    assert_eq!(actual.session_key, expected.session_key);
    assert_eq!(actual.absolute_clock, expected.absolute_clock);
    assert_eq!(actual.absolute_start_ns, expected.absolute_start_ns);
    assert_eq!(actual.absolute_end_ns, expected.absolute_end_ns);
    assert_eq!(actual.clock_offset_ns, expected.clock_offset_ns);
    assert_eq!(actual.utc_start_ns, expected.utc_start_ns);
    assert_eq!(actual.timezone, expected.timezone);
}

#[test]
fn extra_metadata_round_trip_preserves_native_identity_and_clocks() {
    let mut source = tiny_with_extra_metadata();
    let extra = std::mem::take(&mut source.extra);
    let native = read_source_metadata(&source);
    source.extra = extra;
    let effective = read_source_metadata(&source);
    assert_metadata_clock_eq(&effective, &native);
    assert_eq!(effective.identity.driver, "Context driver");
    assert_eq!(effective.identity.venue, "Sebring");
    assert_eq!(effective.identity.session, "Context session");
    assert_eq!(effective.identity.date, "2099-12-31");

    let dir = tempfile::tempdir().unwrap();
    for compress in [false, true] {
        let path = dir.path().join("metadata.telemetry");
        write_jsonl_from_source_with(&source, &path, compress).unwrap();
        let opened = JsonlRecording::open(&path).unwrap();
        assert_eq!(opened.identity(), source.identity());
        assert_eq!(opened.extra_metadata(), source.extra);
        let full = opened.metadata();
        let quick = JsonlRecording::read_header_metadata(&path)
            .unwrap()
            .expect("meta does not require channel data");
        for metadata in [&full, &quick] {
            assert_eq!(metadata.extra, source.extra);
            assert_eq!(metadata.identity, effective.identity);
            assert_metadata_clock_eq(metadata, &native);
        }

        let mut rewritten = Vec::new();
        write_jsonl_to(&opened, &mut rewritten).unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(rewritten.split(|byte| *byte == b'\n').next().unwrap()).unwrap();
        assert_eq!(header["mtj"], JSONL_VERSION);
        assert_eq!(header["drv"], source.identity.driver);
        assert_eq!(header["ven"], source.identity.venue);
        assert_eq!(header["ses"], source.identity.session);
        assert_eq!(header["date"], source.identity.date);
        assert_eq!(header["meta"].as_object().unwrap(), &source.extra);
        let reopened = JsonlRecording::from_bytes("rewritten.telemetry", &rewritten).unwrap();
        assert_eq!(reopened.identity(), source.identity());
        assert_eq!(reopened.extra_metadata(), source.extra);
        assert_eq!(reopened.metadata().identity, effective.identity);
        assert_metadata_clock_eq(&reopened.metadata(), &native);
    }
}

#[test]
fn extra_metadata_header_only_ignores_malformed_channel_and_trailing_data() {
    let source = tiny_with_extra_metadata();
    let mut bytes = Vec::new();
    write_jsonl_to(&source, &mut bytes).unwrap();
    let expected = JsonlRecording::from_bytes("full.telemetry", &bytes)
        .unwrap()
        .metadata();
    let prefix = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .take(2)
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let dir = tempfile::tempdir().unwrap();
    for trailing in [b"{malformed channel}\n".as_slice(), &[0xff, b'\n']] {
        let mut broken = prefix.clone();
        broken.extend_from_slice(trailing);
        for compress in [false, true] {
            let document = if compress {
                zstd::encode_all(broken.as_slice(), 3).unwrap()
            } else {
                broken.clone()
            };
            let path = dir.path().join("header-only.telemetry");
            std::fs::write(&path, &document).unwrap();
            assert!(JsonlRecording::open(&path).is_err());
            let quick = JsonlRecording::header_metadata_from_bytes("header-only", &document)
                .unwrap()
                .unwrap();
            let disk = JsonlRecording::read_header_metadata(&path)
                .unwrap()
                .unwrap();
            let public = crate::read_metadata(&path).unwrap();
            for metadata in [&quick, &disk, &public] {
                assert_eq!(metadata.extra, expected.extra);
                assert_eq!(metadata.identity, expected.identity);
                assert_eq!(metadata.channel_count, expected.channel_count);
                assert_eq!(metadata.sample_count, expected.sample_count);
                assert_eq!(metadata.laps, expected.laps);
                assert_metadata_clock_eq(metadata, &expected);
            }
        }
    }
}

#[test]
fn extra_metadata_is_optional_and_empty_maps_are_omitted() {
    for meta in ["", ",\"meta\":{}"] {
        let text = format!(
            "{{\"mtj\":1,\"q\":1000000,\"dur\":0,\"nc\":0,\"nsc\":0,\"ns\":0{meta}}}\n[]\n"
        );
        let opened = JsonlRecording::from_bytes("v1.telemetry", text.as_bytes()).unwrap();
        assert!(opened.extra_metadata().is_empty());
        assert!(opened.metadata().extra.is_empty());
        assert!(
            JsonlRecording::header_metadata_from_bytes("v1.telemetry", text.as_bytes())
                .unwrap()
                .unwrap()
                .extra
                .is_empty()
        );
        let mut rewritten = Vec::new();
        write_jsonl_to(&opened, &mut rewritten).unwrap();
        assert!(!String::from_utf8(rewritten).unwrap().contains("\"meta\":"));
    }
}

#[test]
fn extra_metadata_must_be_an_object() {
    for meta in ["null", "[]", "1", "true", "\"text\""] {
        let text = format!(
            "{{\"mtj\":1,\"q\":1000000,\"dur\":0,\"nc\":0,\"nsc\":0,\"ns\":0,\"meta\":{meta}}}\n[]\n"
        );
        for error in [
            JsonlRecording::from_bytes("invalid.telemetry", text.as_bytes()).unwrap_err(),
            JsonlRecording::header_metadata_from_bytes("invalid.telemetry", text.as_bytes())
                .unwrap_err(),
        ] {
            assert!(error
                .to_string()
                .contains("header meta must be a JSON object"));
        }
    }
}

#[test]
fn acquisition_keeps_float_discrete_states_and_colliding_stamps() {
    let mut source = tiny();
    source.channels[0].name = "Gear".into();
    source.values[0] = vec![1.0, 2.0, 3.0, 4.0];
    source.sample_times = vec![vec![0, 5_000_000, 5_000_000, 35_000_000]];
    let (_, opened) = write_alignment_jsonl(&source);
    assert_exact_acquisition(&source, &opened);
    assert_eq!(
        opened.sample_at(0, 15_000_000, true),
        source.sample_at(0, 15_000_000, true)
    );
    assert_eq!(opened.decode(0, 0, 1), 2.0);
    assert_eq!(opened.decode(0, 0, 2), 3.0);
}
#[test]
fn acquisition_keeps_binary64_values_bit_exact() {
    let mut source = tiny();
    source.values[0] = (1..2048u64)
        .map(|i| f64::from_bits(i.wrapping_mul(0x9e3779b97f4a7c15)))
        .filter(|v| v.is_finite())
        .collect();
    let count = source.values[0].len() as u64;
    source.channels[0].sample_count = count;
    source.channels[0].chunks[0].sample_count = count;
    source.channels[0].duration_ns = count * 10_000_000;
    let (_, opened) = write_alignment_jsonl(&source);
    for (i, v) in source.values[0].iter().enumerate() {
        assert_eq!(opened.decode(0, 0, i as u64).to_bits(), v.to_bits());
    }
}
#[test]
fn acquisition_preserves_nan_empty_scalar_and_unit_provenance() {
    for ty in [
        SampleType::I8,
        SampleType::U8,
        SampleType::I16,
        SampleType::U16,
        SampleType::I32,
        SampleType::U32,
        SampleType::F32,
        SampleType::F64,
    ] {
        let mut source = tiny();
        source.channels[0].sample_type = ty;
        source.channels[0].unit_source = UnitSource::SpecDefault;
        source.values[0][1] = f64::NAN;
        source.channels.push(channel("unrecorded", "", 1, 0, 0));
        source.values.push(vec![]);
        let (_, opened) = write_alignment_jsonl(&source);
        assert_exact_acquisition(&source, &opened);
        assert!(opened.decode(0, 0, 1).is_nan());
        assert_eq!(opened.channels()[2].sample_count, 0);
    }
}
#[test]
fn acquisition_nan_is_not_an_absent_interval_and_lap_nanoseconds_survive() {
    let mut source = tiny();
    source.values[0][1] = f64::NAN;
    source.laps[0].end_ns = 39_999_997;
    source.laps[0].duration_ns = 39_999_997;
    source.channels[0].duration_ns = 39_999_999;
    let (_, opened) = write_alignment_jsonl(&source);
    assert_exact_acquisition(&source, &opened);
    assert!(opened.sample_at(0, 10_000_000, false).unwrap().is_nan());
    assert_eq!(opened.metadata().laps[0].end_ns, 39_999_997);
    assert_eq!(opened.channels()[0].duration_ns, 39_999_999);
}
#[test]
fn acquisition_header_is_sufficient_without_sample_or_timestamp_parsing() {
    let mut source = tiny();
    source.sample_times = vec![vec![1, 10_000_002, 20_000_003, 30_000_004]];
    source.laps[0].kind = LapKind::OutIn;
    source.laps[0].stint = 1;
    let (bytes, full) = write_alignment_jsonl(&source);
    let text = String::from_utf8(bytes).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("header.telemetry");
    let head = text.lines().take(2).collect::<Vec<_>>().join("\n");
    std::fs::write(&file, format!("{head}\n{{bad clock/sample body\n")).unwrap();
    let header = JsonlRecording::read_header_channels(&file)
        .unwrap()
        .unwrap();
    assert!(header
        .iter()
        .zip(full.channels())
        .all(|(a, b)| acquisition::same(a, b)));
    assert_eq!(
        JsonlRecording::read_header_metadata(&file)
            .unwrap()
            .unwrap()
            .laps,
        full.metadata().laps
    );
    assert!(JsonlRecording::open(&file).is_err());
}
#[test]
fn acquisition_rejects_corrupt_clocks_stamps_and_header_disagreements() {
    let mut source = tiny();
    source.sample_times = vec![vec![1, 10_000_002, 20_000_003, 30_000_004]];
    let (bytes, _) = write_alignment_jsonl(&source);
    let text = String::from_utf8(bytes).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for (key, value) in [
        ("ts", serde_json::json!([1, 2])),
        ("ts", serde_json::json!([1, 3, 2, 4])),
        ("ts", serde_json::json!([1, 2, -1, 4])),
        ("ts", serde_json::Value::Null),
        ("clk", serde_json::json!({})),
    ] {
        let mut bad = rows.clone();
        bad[2][key] = value;
        let bytes = bad
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            JsonlRecording::from_bytes("bad", bytes.as_bytes()).is_err(),
            "{key}"
        );
    }
    for field in ["ty", "dur", "explicit", "runs", "us"] {
        let mut bad = rows.clone();
        bad[0]["ch"][0][5][field] = match field {
            "ty" => serde_json::json!(7),
            "dur" => serde_json::json!(3),
            "explicit" => serde_json::json!(false),
            "runs" => serde_json::json!([[0, 1, 4]]),
            _ => serde_json::json!("unknown"),
        };
        // Tiny is F64 already: change to another valid scalar.
        if field == "ty" {
            bad[0]["ch"][0][5][field] = serde_json::json!(6);
        }
        let bytes = bad
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            JsonlRecording::from_bytes("mismatch", bytes.as_bytes()).is_err(),
            "{field}"
        );
    }
    for runs in [
        serde_json::json!([[0, u64::MAX, 4]]),
        serde_json::json!([[0, 1, 3]]),
        serde_json::json!([[2, 1, 2], [1, 1, 2]]),
    ] {
        let mut bad = rows.clone();
        bad[2]["clk"]["runs"] = runs;
        let bytes = bad
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(JsonlRecording::from_bytes("runs", bytes.as_bytes()).is_err());
    }
}

#[test]
fn archive_preserves_runs_explicit_clocks_names_and_header_only_reads() {
    let mut src = tiny();
    src.channels[0].name = "Gear / #".into();
    src.channels[1].name = "Gear #".into();
    src.values[0] = vec![5.; 4100];
    src.values[0][0] = -0.0;
    src.values[0][1] = f64::NAN;
    src.channels[0].sample_count = 4100;
    src.channels[0].chunks[0].sample_count = 4100;
    src.channels[0].duration_ns = 41_000_000_000;
    src.sample_times = vec![(0..4100).map(|i| (i / 2) * 20_000_000).collect()];
    src.laps[0].kind = LapKind::OutIn;
    src.laps[0].stint = 1;
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("record.telemetry");
    write_telemetry_archive(&src, &path, Some(b"car: Example\n")).unwrap();
    assert_eq!(
        archive_track_yml(&path).unwrap().unwrap(),
        b"car: Example\n"
    );
    let bytes = std::fs::read(&path).unwrap();
    let all = JsonlRecording::from_bytes("v3", &bytes).unwrap();
    assert_exact_acquisition(&src, &all);
    assert_eq!(all.decode(0, 0, 0).to_bits(), (-0.0f64).to_bits());
    assert_eq!(
        JsonlRecording::header_metadata_from_bytes("v3", &bytes)
            .unwrap()
            .unwrap()
            .channel_count,
        2
    );
    assert_eq!(
        open_archive_channels(&path, &[1]).unwrap().channels()[0].name,
        "Gear #"
    );
    assert!(open_archive_channels(&path, &[2]).is_err());
    assert!(open_archive_channels(&path, &[0, 0]).is_err());
    // Damage only channel 0: directory, metadata and channel 1 must still open.
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    let mut f = z.by_name("channels/000000-gear.jsonl").unwrap();
    let pos = f.data_start().unwrap() as usize;
    let mut text = String::new();
    f.read_to_string(&mut text).unwrap();
    assert!(text.contains("\"repeat\":4094"));
    drop(f);
    drop(z);
    let mut bad = bytes;
    bad[pos] ^= 255;
    std::fs::write(&path, bad).unwrap();
    assert_eq!(crate::read_channels(&path).unwrap().len(), 2);
    assert!(crate::read_metadata(&path).is_ok());
    assert!(open_archive_channels(&path, &[1]).is_ok());
    assert!(JsonlRecording::open(&path).is_err());
}
