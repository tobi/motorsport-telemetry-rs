//! MTJ 2 source-exact acquisition clocks (MTX retains its lattice).
use super::{
    align::{AlignedSeries, SeriesValues},
    json::invalid,
};
use crate::TelemetryFormatError;
use motorsport_telemetry_core::{
    Channel, Chunk, SampleTimes, SampleType, TelemetrySource, UnitSource,
};
use serde_json::{json, Value};
pub(super) fn descriptor(channel: &Channel, explicit: bool) -> Value {
    json!({"id":channel.id,"ty":channel.sample_type.code(),"us":channel.unit_source.name(),"dur":channel.duration_ns,"explicit":explicit,
 "runs":channel.chunks.iter().map(|c|[c.time_base_ns,c.sample_period_ns,c.sample_count]).collect::<Vec<_>>()})
}
pub(super) fn collect(
    source: &dyn TelemetrySource,
    index: usize,
    channel: &Channel,
    stage_times: bool,
) -> Result<AlignedSeries, TelemetryFormatError> {
    let explicit = matches!(source.sample_times(index), SampleTimes::Explicit(_));
    let clock = descriptor(channel, explicit);
    let checked = parse(&clock, &channel.name, &channel.unit, channel.sample_count)?;
    let capacity = usize::try_from(channel.sample_count).unwrap_or(0);
    let mut times = (explicit && stage_times).then(|| Vec::with_capacity(capacity));
    if let Some(t) = &mut times {
        for (i, chunk) in channel.chunks.iter().enumerate() {
            for local in 0..chunk.sample_count {
                t.push(source.sample_time_ns(index, i, local));
            }
        }
    }
    if stage_times {
        validate_times(&clock, times.as_deref(), capacity)?;
    }
    Ok(AlignedSeries {
        name: channel.name.clone(),
        unit: channel.unit.clone(),
        t0_ns: channel.chunks.first().map_or(0, |c| c.time_base_ns),
        period_ns: checked
            .chunks
            .first()
            .map_or(1, |c| c.sample_period_ns.max(1)),
        values: SeriesValues::Acquisition {
            index,
            count: channel.sample_count,
        },
        visible: source.channel_visible().get(index).copied().unwrap_or(true),
        labels: source.channel_labels(index).to_vec(),
        display: source.channel_display(index),
        clock: Some(clock),
        times,
    })
}
fn integer(v: &Value) -> Result<u64, TelemetryFormatError> {
    v.as_u64()
        .ok_or_else(|| invalid("invalid acquisition clock integer"))
}
pub(super) fn parse(
    value: &Value,
    name: &str,
    unit: &str,
    count: u64,
) -> Result<Channel, TelemetryFormatError> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid("clk must be an object"))?;
    let id = u32::try_from(integer(&value["id"])?).map_err(|_| invalid("clk id overflow"))?;
    let ty = integer(&value["ty"])?;
    if ty > 7 {
        return Err(invalid("invalid clk scalar type"));
    }
    let sample_type = SampleType::from_pds_code(ty as u32);
    let unit_source = match value["us"].as_str() {
        Some("declared") => UnitSource::Declared,
        Some("spec_default") => UnitSource::SpecDefault,
        Some("unknown") => UnitSource::Unknown,
        _ => return Err(invalid("invalid clk unit provenance")),
    };
    let duration_ns = integer(&value["dur"])?;
    if !obj.get("explicit").is_some_and(Value::is_boolean) {
        return Err(invalid("clk requires explicit boolean"));
    }
    let runs = value["runs"]
        .as_array()
        .ok_or_else(|| invalid("clk requires runs"))?;
    let mut chunks = Vec::with_capacity(runs.len());
    let mut base = 0u64;
    let mut previous = None;
    for run in runs {
        let row = run
            .as_array()
            .filter(|r| r.len() == 3)
            .ok_or_else(|| invalid("clk run must be [start, period, count]"))?;
        let start = integer(&row[0])?;
        let period = integer(&row[1])?;
        let n = integer(&row[2])?;
        if previous.is_some_and(|t| start < t) {
            return Err(invalid("clk runs must be time ordered"));
        }
        start
            .checked_add(
                period
                    .checked_mul(n)
                    .ok_or_else(|| invalid("clk run overflow"))?,
            )
            .ok_or_else(|| invalid("clk run overflow"))?;
        chunks.push(Chunk {
            time_base_ns: start,
            sample_period_ns: period,
            sample_count: n,
            sample_base: base,
            data_ptr: base,
        });
        base = base
            .checked_add(n)
            .ok_or_else(|| invalid("clk sample count overflow"))?;
        previous = Some(start);
    }
    if base != count {
        return Err(invalid("clk count differs from values"));
    }
    Ok(Channel {
        id,
        name: name.into(),
        unit: unit.into(),
        unit_source,
        sample_type,
        chunks,
        sample_count: count,
        duration_ns,
    })
}
pub(super) fn validate_times(
    clock: &Value,
    times: Option<&[u64]>,
    count: usize,
) -> Result<(), TelemetryFormatError> {
    if clock["explicit"] == true {
        let times = times.ok_or_else(|| invalid("explicit clk requires ts"))?;
        if times.len() != count || times.windows(2).any(|p| p[1] < p[0]) {
            return Err(invalid("ts count/order differs from acquisition clock"));
        }
    } else if times.is_some() {
        return Err(invalid("grid clk cannot carry ts"));
    }
    Ok(())
}
pub(super) fn same(a: &Channel, b: &Channel) -> bool {
    a.name == b.name
        && a.unit == b.unit
        && descriptor(a, false) == descriptor(b, false)
        && a.sample_count == b.sample_count
}
