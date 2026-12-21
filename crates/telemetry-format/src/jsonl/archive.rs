//! Seekable MTJ archive v3. The ZIP directory indexes independently compressed members.
use super::{align::SeriesValues, json::invalid, read, write, JsonlRecording};
use crate::TelemetryFormatError as Error;
use motorsport_telemetry_core::{Channel, TelemetrySource};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Cursor, Read, Seek, Write},
    path::Path,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

pub(super) const MAGIC: [u8; 4] = *b"PK\x03\x04";
const VERSION: &str = r#"{"archive":3}"#;
const BLOCK: usize = 4096;
const HEADER_MAX: u64 = 128 << 20;
const TRACK_MAX: u64 = 1 << 20;
type Result<T> = std::result::Result<T, Error>;
type Fields = BTreeMap<String, Box<RawValue>>;
fn err(e: impl std::fmt::Display) -> Error {
    invalid(e.to_string())
}
fn member(i: usize, name: &str) -> String {
    let mut slug = String::new();
    let mut sep = false;
    for c in name.bytes() {
        if c.is_ascii_alphanumeric() {
            if sep && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(char::from(c.to_ascii_lowercase()));
            sep = false;
        } else {
            sep = true;
        }
        if slug.len() >= 64 {
            break;
        }
    }
    if slug.is_empty() {
        slug.push_str("channel");
    }
    format!("channels/{i:06}-{slug}.jsonl")
}
fn row(w: &mut impl Write, v: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *w, v).map_err(err)?;
    w.write_all(b"\n")?;
    Ok(())
}
fn fields(w: &mut impl Write, key: &str, value: &RawValue) -> Result<()> {
    if value.get().starts_with('[') {
        row(w, &("set", key, Vec::<u8>::new()))?;
        for item in serde_json::from_str::<Vec<&RawValue>>(value.get()).map_err(err)? {
            row(w, &("add", key, item))?;
        }
    } else {
        row(w, &("set", key, value))?;
    }
    Ok(())
}
/// Write a v3 archive. Optional TRACK.yml bytes are preserved verbatim.
pub fn write_telemetry_archive(
    source: &dyn TelemetrySource,
    path: impl AsRef<Path>,
    track: Option<&[u8]>,
) -> Result<()> {
    write_telemetry_archive_with_level(source, path, track, super::JSONL_ZSTD_LEVEL)
}
/// Write a v3 archive at a specified zstd compression level (1 through 22).
pub fn write_telemetry_archive_with_level(
    source: &dyn TelemetrySource,
    path: impl AsRef<Path>,
    track: Option<&[u8]>,
    level: i32,
) -> Result<()> {
    if !(1..=22).contains(&level) {
        return Err(invalid("compression level must be 1..=22"));
    }
    if track.is_some_and(|v| v.len() as u64 > TRACK_MAX) {
        return Err(invalid("TRACK.yml exceeds 1 MiB"));
    }
    let mut header = Vec::new();
    let (series, origin, spans) = write::write_prefix(source, &mut header, false, false)?;
    let mut lines = header.split(|&b| b == b'\n');
    let map: Fields = serde_json::from_slice(lines.next().unwrap_or_default()).map_err(err)?;
    let laps: &RawValue = serde_json::from_slice(lines.next().unwrap_or_default()).map_err(err)?;
    let mut zip = ZipWriter::new(BufWriter::new(File::create(path)?));
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Zstd)
        .compression_level(Some(i64::from(level)))
        .large_file(true);
    zip.start_file("header.jsonl", opts).map_err(err)?;
    {
        let mut w = BufWriter::new(&mut zip);
        writeln!(w, "{VERSION}")?;
        for (k, v) in map {
            fields(&mut w, &k, &v)?;
        }
        fields(&mut w, "laps", laps)?;
        w.flush()?;
    }
    for (i, mut ch) in series.into_iter().enumerate() {
        zip.start_file(member(i, &ch.name), opts).map_err(err)?;
        let mut w = BufWriter::with_capacity(128 << 10, &mut zip);

        ch.values = SeriesValues::Lattice(Vec::new());
        write::write_channel(&mut w, source, &ch, origin, (!ch.visible).then_some(false))?;
        w.write_all(b"\n")?;
        let mut block = Vec::with_capacity(BLOCK);
        for (ci, c) in source.channels()[i].chunks.iter().enumerate() {
            for j in 0..c.sample_count {
                block.push(source.decode(i, ci, j));
                if block.len() == BLOCK {
                    samples(&mut w, &block)?;
                    block.clear();
                }
            }
        }
        samples(&mut w, &block)?;
        if matches!(
            source.sample_times(i),
            motorsport_telemetry_core::SampleTimes::Explicit(_)
        ) {
            let mut times = Vec::with_capacity(BLOCK);
            let mut prev = None;
            for (ci, c) in source.channels()[i].chunks.iter().enumerate() {
                for j in 0..c.sample_count {
                    let t = source.sample_time_ns(i, ci, j);
                    if prev.is_some_and(|p| p > t) {
                        return Err(invalid("unordered explicit clock"));
                    }
                    prev = Some(t);
                    times.push(t);
                    if times.len() == BLOCK {
                        write_times(&mut w, &times)?;
                        times.clear();
                    }
                }
            }
            if prev.is_none() || !times.is_empty() {
                write_times(&mut w, &times)?;
            }
        }
        w.flush()?;
    }
    if !spans.is_empty() {
        zip.start_file("spans.jsonl", opts).map_err(err)?;
        for s in spans {
            write::write_span(&mut zip, &s)?;
            zip.write_all(b"\n")?;
        }
    }
    if let Some(bytes) = track {
        zip.start_file("TRACK.yml", opts).map_err(err)?;
        zip.write_all(bytes)?;
    }
    zip.finish().map_err(err)?.flush()?;
    Ok(())
}
fn write_times(w: &mut impl Write, times: &[u64]) -> Result<()> {
    w.write_all(b"{\"times\":")?;
    serde_json::to_writer(&mut *w, times).map_err(err)?;
    w.write_all(b"}\n")?;
    Ok(())
}
fn number(w: &mut impl Write, x: f64) -> Result<()> {
    if x.to_bits() == (-0.0f64).to_bits() {
        w.write_all(b"-0.0")?;
    } else if x.to_bits() == (i64::MAX as f64).to_bits() {
        w.write_all(b"9223372036854775808")?;
    } else {
        write::write_number(w, x)?;
    }
    Ok(())
}
fn dense(w: &mut impl Write, v: &[f64]) -> Result<()> {
    if !v.is_empty() {
        w.write_all(b"{\"values\":[")?;
        for (i, &x) in v.iter().enumerate() {
            if i != 0 {
                w.write_all(b",")?;
            }
            number(w, x)?;
        }
        w.write_all(b"]}\n")?;
    }
    Ok(())
}
fn samples(w: &mut impl Write, v: &[f64]) -> Result<()> {
    let (mut start, mut i) = (0, 0);
    while i < v.len() {
        let mut end = i + 1;
        while end < v.len()
            && (v[i].to_bits() == v[end].to_bits() || (!v[i].is_finite() && !v[end].is_finite()))
        {
            end += 1;
        }
        if end - i >= 8 {
            dense(w, &v[start..i])?;
            write!(w, "{{\"repeat\":{},\"value\":", end - i)?;
            number(w, v[i])?;
            w.write_all(b"}\n")?;
            start = end;
        }
        i = end;
    }
    dense(w, &v[start..])
}

fn line(r: &mut impl BufRead, buf: &mut String, max: u64) -> Result<bool> {
    buf.clear();
    let n = r.take(max + 1).read_line(buf)? as u64;
    if n > max {
        return Err(invalid("archive record exceeds size limit"));
    }
    Ok(n != 0)
}
struct Header {
    fields: Fields,
    laps: Box<RawValue>,
    channels: Vec<Channel>,
}
impl Header {
    fn prefix(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        row(&mut buf, &self.fields)?;
        row(&mut buf, &self.laps)?;
        Ok(buf)
    }
    fn load<R: Read + Seek>(z: &mut ZipArchive<R>) -> Result<Self> {
        let f = z.by_name("header.jsonl").map_err(err)?;
        if f.size() > HEADER_MAX {
            return Err(invalid("archive header exceeds limit"));
        }
        let mut r = BufReader::new(f.take(HEADER_MAX + 1));
        let mut buf = String::new();
        let mut total = 0;
        if !line(&mut r, &mut buf, 128)? || buf.trim_end() != VERSION {
            return Err(invalid("unsupported telemetry archive version"));
        }
        let mut map = BTreeMap::<String, String>::new();
        while line(&mut r, &mut buf, HEADER_MAX)? {
            total += buf.len() as u64;
            if total > HEADER_MAX {
                return Err(invalid("archive header exceeds limit"));
            }
            let (op, key, v): (&str, String, &RawValue) =
                serde_json::from_str(&buf).map_err(err)?;
            match op {
                "set" => {
                    if map.insert(key, v.get().into()).is_some() {
                        return Err(invalid("duplicate header field"));
                    }
                }
                "add" => {
                    let a = map
                        .get_mut(&key)
                        .ok_or_else(|| invalid("append to unknown header field"))?;
                    if !a.starts_with('[') || a.pop() != Some(']') {
                        return Err(invalid("append to non-array"));
                    }
                    if a.len() > 1 {
                        a.push(',');
                    }
                    a.push_str(v.get());
                    a.push(']');
                }
                _ => return Err(invalid("unknown header operation")),
            }
        }
        let mut fields: Fields = map
            .into_iter()
            .map(|(k, v)| RawValue::from_string(v).map(|r| (k, r)))
            .collect::<std::result::Result<_, _>>()
            .map_err(err)?;
        let laps = fields
            .remove("laps")
            .ok_or_else(|| invalid("missing archive laps"))?;
        let parsed = read::parse_header_line(&serde_json::to_string(&fields).map_err(err)?)?;
        if parsed.extension || parsed.version != 2 {
            return Err(invalid("invalid acquisition header in archive"));
        }
        let channels = parsed
            .directory
            .ok_or_else(|| invalid("missing archive channel directory"))?;
        let total = channels
            .iter()
            .try_fold(0u64, |n, c| n.checked_add(c.sample_count))
            .ok_or_else(|| invalid("archive count overflow"))?;
        if parsed.counts
            != Some((
                channels.len() as u64,
                channels.iter().filter(|c| c.sample_count != 0).count() as u64,
                total,
            ))
        {
            return Err(invalid("archive summary disagrees with directory"));
        }
        Ok(Self {
            fields,
            laps,
            channels,
        })
    }
}
pub(super) fn prefix(r: impl Read + Seek) -> Result<Vec<u8>> {
    Header::load(&mut ZipArchive::new(r).map_err(err)?)?.prefix()
}
/// Read the optional archive TRACK.yml without accessing sample members.
pub fn archive_track_yml(path: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    if super::file_magic(&mut file)? != MAGIC {
        return Ok(None);
    }
    let mut z = ZipArchive::new(file).map_err(err)?;
    let result = match z.by_name("TRACK.yml") {
        Ok(f) => {
            let mut b = Vec::new();
            f.take(TRACK_MAX + 1).read_to_end(&mut b)?;
            if b.len() as u64 > TRACK_MAX {
                return Err(invalid("TRACK.yml exceeds limit"));
            }
            Ok(Some(b))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(err(e)),
    };
    result
}
/// Open selected archive channels by directory ordinal, in the requested order.
/// Unselected channel members are never decompressed. Use `read_channels` for the directory.
pub fn open_archive_channels(path: impl AsRef<Path>, indices: &[usize]) -> Result<JsonlRecording> {
    let path = path.as_ref();
    open(
        File::open(path)?,
        path.to_string_lossy().into_owned(),
        Some(indices),
    )
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Block {
    Values { values: Vec<Option<f64>> },
    Repeat { repeat: usize, value: Value },
    Times { times: Vec<u64> },
}
fn channel(r: impl Read, count: usize) -> Result<read::DecodedLine> {
    let mut r = BufReader::new(r);
    let mut buf = String::new();
    if !line(&mut r, &mut buf, HEADER_MAX)? {
        return Err(invalid("missing channel descriptor"));
    }
    let read::DecodedLine::Channel(mut ch) = read::deserialize_record_line(buf.trim_end(), 0)?
    else {
        return Err(invalid("invalid channel descriptor"));
    };
    if ch.values.as_ref().is_none_or(|v| !v.is_empty()) || ch.has_ts {
        return Err(invalid("invalid descriptor sample payload"));
    }
    let mut samples = Vec::new();
    let mut ts = None::<Vec<u64>>;
    while line(&mut r, &mut buf, 1 << 20)? {
        let block: Block = serde_json::from_str(&buf).map_err(err)?;
        match block {
            Block::Values { values } => {
                if values.is_empty() || values.len() > BLOCK || values.len() > count - samples.len()
                {
                    return Err(invalid("invalid values block count"));
                }
                samples.extend(values.into_iter().map(|x| x.unwrap_or(f64::NAN)));
            }
            Block::Repeat { repeat, value } => {
                if repeat == 0 || repeat > BLOCK || repeat > count - samples.len() {
                    return Err(invalid("invalid repeat count"));
                }
                let v = if value.is_null() {
                    f64::NAN
                } else {
                    value
                        .as_f64()
                        .ok_or_else(|| invalid("repeat requires number or null"))?
                };
                samples.resize(samples.len() + repeat, v);
            }
            Block::Times { times } => {
                let t = ts.get_or_insert_with(Vec::new);
                if times.len() > BLOCK || times.len() > count - t.len() {
                    return Err(invalid("invalid times count"));
                }
                t.extend(times);
            }
        }
    }
    if samples.len() != count {
        return Err(invalid("archive sample count mismatch"));
    }
    ch.has_ts = ts.is_some();
    ch.times = ts;
    ch.values = Some(samples);
    Ok(read::DecodedLine::Channel(ch))
}
pub(super) fn open(
    r: impl Read + Seek,
    path: String,
    selection: Option<&[usize]>,
) -> Result<JsonlRecording> {
    let mut z = ZipArchive::new(r).map_err(err)?;
    let mut h = Header::load(&mut z)?;
    let ids: Vec<_> = selection.map_or_else(|| (0..h.channels.len()).collect(), ToOwned::to_owned);
    let dir: Vec<&RawValue> = serde_json::from_str(h.fields["ch"].get()).map_err(err)?;
    let mut chosen = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for &i in &ids {
        let c = h
            .channels
            .get(i)
            .ok_or_else(|| invalid("channel index outside directory"))?;
        if !seen.insert(i) {
            return Err(invalid("duplicate selected channel"));
        }
        total = total
            .checked_add(c.sample_count)
            .ok_or_else(|| invalid("archive sample count overflow"))?;
        if total > 268_435_456 {
            return Err(invalid(
                "eager read exceeds 256M samples; select fewer channels",
            ));
        }
        chosen.push(dir[i]);
    }
    let filtered = serde_json::value::to_raw_value(&chosen).map_err(err)?;
    h.fields.insert("ch".into(), filtered);
    let prefix = h.prefix()?;
    let mut iter = ids.into_iter();
    let mut out = JsonlRecording::from_records(path, Cursor::new(prefix), |_, _, n| {
        let Some(i) = iter.next() else {
            return Ok(None);
        };
        channel(z.by_name(&member(i, &h.channels[i].name)).map_err(err)?, n).map(Some)
    })?;
    match z.by_name("spans.jsonl") {
        Ok(f) => {
            let mut r = BufReader::new(f);
            let mut buf = String::new();
            while line(&mut r, &mut buf, 1 << 20)? {
                let v: Value = serde_json::from_str(&buf).map_err(err)?;
                let o = v
                    .as_object()
                    .filter(|o| o.get("k").and_then(Value::as_str) == Some("s"))
                    .ok_or_else(|| invalid("invalid archive span"))?;
                out.spans.push(read::parse_span(o, out.quantum_ns, false)?);
            }
        }
        Err(zip::result::ZipError::FileNotFound) => {}
        Err(e) => return Err(err(e)),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_blocks_are_bounded_by_the_directory_and_block_limit() {
        for (count, block) in [
            (1, r#"{"repeat":0,"value":5}"#),
            (2, r#"{"repeat":3,"value":5}"#),
            (BLOCK + 1, r#"{"repeat":4097,"value":5}"#),
            (1, r#"{"repeat":1,"value":"5"}"#),
            (1, r#"{"values":[1,2]}"#),
            (2, r#"{"values":[1]}"#),
            (1, r#"{"values":[1],"repeat":1}"#),
        ] {
            let text = format!("{{\"n\":\"test\",\"hz\":1,\"v\":[]}}\n{block}\n");
            assert!(channel(text.as_bytes(), count).is_err(), "{block}");
        }
    }
}
